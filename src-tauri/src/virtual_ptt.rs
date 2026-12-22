//! Virtual Push-to-Talk (PTT) emulation (ROADMAP-153).
//!
//! Synthesizes the press of a user-assigned PTT key or combination through
//! Win32 `SendInput` for the whole time combat audio is playing (TTS from
//! [`crate::playback::PlaybackManager`] and SoundPanel clips), so voice-chat
//! programs running in Push-to-Talk mode open the channel for the spoken
//! phrase. Local Lab previews and `background_input` cues never touch PTT —
//! they simply do not acquire a lease.
//!
//! Structure:
//! - [`PttKeyPlan`] — the ordered list of key events: modifiers first, then
//!   the main key; release happens in the reverse order. Scan codes are
//!   filled at send time through `MapVirtualKeyW`, and E0 keys carry
//!   `KEYEVENTF_EXTENDEDKEY`.
//! - [`PttKeySink`] — the injection seam. The production sink wraps
//!   `SendInput`; tests inject a recorder, so no unit test ever types into
//!   the operating system.
//! - [`PttController`] — the shared hold tracker. Combat sources hold a
//!   [`PttLease`] (RAII refcount), the Lab toggle holds `manual_hold`; the
//!   key is pressed while at least one holder exists and released
//!   `release_delay_ms` after the last one goes away (a new lease inside the
//!   delay cancels the timer without a redundant release/press cycle).
//! - [`PTT_EXTRA_INFO`] — the `dwExtraInfo` marker on every synthesized
//!   event; the app's own keyboard hook filters it out at the very top of
//!   `soundpanel_keyboard_proc`, so the synthesized input never re-triggers
//!   hotkeys, the hotkey recorder, capture or intercept.
//! - Recording handshake (ROADMAP-154): while a hotkey-recording session is
//!   prepared ([`crate::hotkey_sessions`]), [`PttController::press_locked`]
//!   withholds the combination — the hook passes synthesized input through to
//!   the OS, so the recording window's DOM cannot tell it from a real key.
//!   [`PttController::begin_recording_suppression`] arms the gate and reports
//!   an active hold (the preparation is rejected then); holders arriving
//!   mid-recording keep counting without injecting; [`PttController::end_recording_suppression`]
//!   lifts the gate and re-presses the combination for the holders that
//!   survived the session. Key-ups (the unreleased-debt retries) are never
//!   gated — stuck keys must still come up.
//!
//! Failure handling: when `SendInput` fails (typically UIPI against an
//! elevated game window) the sink reports how many leading events of the
//! batch were actually injected, the controller immediately releases those
//! keys, clears the active hold and reports the error through the state
//! event and [`VirtualPttStateDto::last_error`]. Keys that may remain down
//! are kept as a separate debt ([`VirtualPttStateDto::unreleased_keys`])
//! and retried a bounded number of times, with a final attempt at shutdown;
//! a new press never overwrites the debt.

use crate::config::{HotkeyModifier, VirtualPttSettings};
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Marker placed into `dwExtraInfo` of every synthesized key event (ASCII
/// `"VPTT0001"`). The low-level hook compares `dwExtraInfo` against this
/// exact value to recognize the app's own PTT input; the value is arbitrary
/// but must be stable and non-zero so it never collides with unset markers.
pub const PTT_EXTRA_INFO: usize = 0x5650_5454_3030_3031;

/// Whether a hook event was synthesized by this module: the very first check
/// of `soundpanel_keyboard_proc`, ahead of the recorder feed, capture and
/// intercept dispatch. Kept as a plain function so the rule is unit-testable
/// without a live hook.
pub fn is_ptt_synthesized(extra_info: usize) -> bool {
    extra_info == PTT_EXTRA_INFO
}

/// Tauri event emitted whenever the PTT state changes (press, scheduled or
/// completed release, error, manual toggle, configuration change). Payload:
/// [`VirtualPttStateDto`].
pub const VIRTUAL_PTT_STATE_EVENT: &str = "virtual-ptt://state";

/// Stable error codes of `lab_set_virtual_ptt_hold`, localized on the
/// frontend.
pub const ERR_NO_KEY: &str = "virtual_ptt_no_key";

/// Upper bound of the persisted release delay, in milliseconds. Kept in sync
/// with `VirtualPttSettings::sanitized` (config/lab.rs).
pub const RELEASE_DELAY_MS_MAX: u32 = 2000;

// ==================== Key plan ====================

/// One synthesized key event: the virtual-key code plus the E0 marker. The
/// scan code is resolved at send time through `MapVirtualKeyW`, so the plan
/// stays pure and platform-independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PttKeyEvent {
    pub vk: u32,
    pub extended: bool,
}

/// The full press sequence of a PTT combination: modifiers first (in stored
/// order), the main key last. Release walks this list in reverse.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PttKeyPlan {
    pub down: Vec<PttKeyEvent>,
}

impl PttKeyPlan {
    /// Empty plan: nothing to press or release (no key assigned).
    pub fn is_empty(&self) -> bool {
        self.down.is_empty()
    }

    /// The release sequence: the exact reverse of the press order.
    pub fn up_reverse(&self) -> Vec<PttKeyEvent> {
        self.down.iter().rev().copied().collect()
    }
}

/// A main key resolved from its canonical name: the virtual-key code and
/// whether the event carries the extended (`E0`) flag. `NUMPAD_ENTER` needs
/// the explicit override because it shares `VK_RETURN` with the main Enter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolvedKey {
    vk: u32,
    extended: bool,
}

/// Windows virtual-key codes the PTT name table needs (`WinUser.h`). Local
/// constants instead of the `windows` crate so the pure name/plan logic is
/// independent of the binding version.
mod vk {
    pub const CANCEL: u32 = 0x03;
    pub const BACK: u32 = 0x08;
    pub const TAB: u32 = 0x09;
    pub const RETURN: u32 = 0x0D;
    pub const SHIFT: u32 = 0x10;
    pub const CONTROL: u32 = 0x11;
    pub const MENU: u32 = 0x12;
    pub const PAUSE: u32 = 0x13;
    pub const CAPITAL: u32 = 0x14;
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
    pub const MULTIPLY: u32 = 0x6A;
    pub const ADD: u32 = 0x6B;
    pub const SUBTRACT: u32 = 0x6D;
    pub const DECIMAL: u32 = 0x6E;
    pub const DIVIDE: u32 = 0x6F;
    pub const F1: u32 = 0x70;
    pub const NUMLOCK: u32 = 0x90;
    pub const SCROLL: u32 = 0x91;
    pub const LSHIFT: u32 = 0xA0;
    pub const RSHIFT: u32 = 0xA1;
    pub const LCONTROL: u32 = 0xA2;
    pub const RCONTROL: u32 = 0xA3;
    pub const LMENU: u32 = 0xA4;
    pub const RMENU: u32 = 0xA5;
}

/// Keys whose hardware events carry the `E0` prefix: dedicated navigation
/// keys, the right-side Control/Alt, Win keys, NumPad `/`, PrintScreen,
/// Break and the application key.
fn is_extended_vk(vk: u32) -> bool {
    matches!(
        vk,
        vk::PRIOR
            | vk::NEXT
            | vk::END
            | vk::HOME
            | vk::LEFT
            | vk::UP
            | vk::RIGHT
            | vk::DOWN
            | vk::INSERT
            | vk::DELETE
            | vk::LWIN
            | vk::RWIN
            | vk::APPS
            | vk::RCONTROL
            | vk::RMENU
            | vk::DIVIDE
            | vk::SNAPSHOT
            | vk::CANCEL
    )
}

/// Resolve a stored key name to its virtual-key code. Deliberately
/// unrestricted: everything the app can store is accepted — the chord names
/// of `parse_key_code` (`config/hotkeys.rs`), the intercept canonical names
/// (`soundpanel::intercept`), `F13`–`F24`, `CAPSLOCK`, `RALT`, sided
/// modifiers and the generic `VK_XX` hex names of the unrestricted panel.
/// Matching is case-insensitive.
fn key_name_to_vk(name: &str) -> Option<ResolvedKey> {
    let upper = name.trim().to_ascii_uppercase();
    let resolved = |vk: u32| ResolvedKey {
        vk,
        extended: is_extended_vk(vk),
    };
    let plain = |vk: u32| ResolvedKey {
        vk,
        extended: false,
    };
    match upper.as_str() {
        // Chord names shared with the global-hotkey storage.
        "SPACE" => return Some(plain(vk::SPACE)),
        "ENTER" => return Some(plain(vk::RETURN)),
        "TAB" => return Some(plain(vk::TAB)),
        // Extras beyond `parse_key_code`: the keys the research recommends
        // for PTT and the remaining navigation block.
        "CAPSLOCK" => return Some(plain(vk::CAPITAL)),
        "NUMLOCK" => return Some(plain(vk::NUMLOCK)),
        "SCROLLLOCK" => return Some(plain(vk::SCROLL)),
        "PAUSE" => return Some(plain(vk::PAUSE)),
        "BREAK" => return Some(resolved(vk::CANCEL)),
        "ESCAPE" | "ESC" => return Some(plain(vk::ESCAPE)),
        "PRINTSCREEN" => return Some(resolved(vk::SNAPSHOT)),
        "APPS" | "MENU" => return Some(resolved(vk::APPS)),
        "PAGEUP" => return Some(resolved(vk::PRIOR)),
        "PAGEDOWN" => return Some(resolved(vk::NEXT)),
        "END" => return Some(resolved(vk::END)),
        "HOME" => return Some(resolved(vk::HOME)),
        "INSERT" => return Some(resolved(vk::INSERT)),
        "DELETE" | "DEL" => return Some(resolved(vk::DELETE)),
        "LEFT" => return Some(resolved(vk::LEFT)),
        "UP" => return Some(resolved(vk::UP)),
        "RIGHT" => return Some(resolved(vk::RIGHT)),
        "DOWN" => return Some(resolved(vk::DOWN)),
        "NUMPAD_ENTER" => {
            return Some(ResolvedKey {
                vk: vk::RETURN,
                extended: true,
            })
        }
        // Sided modifiers as single keys (unrestricted-panel naming).
        "LCONTROL" | "LCTRL" | "CTRL_L" => return Some(plain(vk::LCONTROL)),
        "RCONTROL" | "RCTRL" | "CTRL_R" => return Some(resolved(vk::RCONTROL)),
        "LSHIFT" | "SHIFT_L" => return Some(plain(vk::LSHIFT)),
        "RSHIFT" | "SHIFT_R" => return Some(plain(vk::RSHIFT)),
        "LALT" | "LMENU" | "ALT_L" => return Some(plain(vk::LMENU)),
        "RALT" | "RMENU" | "ALT_R" => return Some(resolved(vk::RMENU)),
        "LWIN" | "WIN_L" => return Some(resolved(vk::LWIN)),
        "RWIN" | "WIN_R" => return Some(resolved(vk::RWIN)),
        _ => {}
    }

    // A-Z and 0-9: single ASCII characters.
    if upper.len() == 1 {
        let byte = upper.as_bytes()[0];
        if byte.is_ascii_uppercase() || byte.is_ascii_digit() {
            return Some(plain(u32::from(byte)));
        }
    }

    // F1-F24.
    if let Some(number) = upper
        .strip_prefix('F')
        .and_then(|rest| rest.parse::<u32>().ok())
    {
        if (1..=24).contains(&number) {
            return Some(plain(vk::F1 + number - 1));
        }
    }

    // NumPad: digits and the operators, mirroring the canonical names.
    if let Some(number) = upper
        .strip_prefix("NUMPAD")
        .and_then(|rest| rest.parse::<u32>().ok())
    {
        if number <= 9 {
            return Some(plain(vk::NUMPAD0 + number));
        }
    }
    match upper.as_str() {
        "NUMPAD_MULTIPLY" => return Some(plain(vk::MULTIPLY)),
        "NUMPAD_ADD" => return Some(plain(vk::ADD)),
        "NUMPAD_SUBTRACT" => return Some(plain(vk::SUBTRACT)),
        "NUMPAD_DECIMAL" => return Some(plain(vk::DECIMAL)),
        "NUMPAD_DIVIDE" => return Some(resolved(vk::DIVIDE)),
        _ => {}
    }

    // Generic `VK_XX` hex name (unrestricted intercept naming), so a key
    // recorded outside the canonical tables is still usable.
    if let Some(hex) = upper.strip_prefix("VK_") {
        if (2..=4).contains(&hex.len()) {
            if let Ok(value) = u32::from_str_radix(hex, 16) {
                if (vk::BACK..=0xFE).contains(&value) {
                    return Some(resolved(value));
                }
            }
        }
    }

    None
}

/// Build the press plan of a PTT combination: modifiers first (stored
/// order), the main key last. An empty key name yields an empty plan —
/// the feature is unconfigured, not an error.
pub fn build_plan(modifiers: &[HotkeyModifier], key: &str) -> Result<PttKeyPlan, String> {
    let key = key.trim();
    if key.is_empty() {
        return Ok(PttKeyPlan::default());
    }
    let main = key_name_to_vk(key).ok_or_else(|| format!("virtual_ptt_unknown_key: {key}"))?;
    let mut down = Vec::with_capacity(modifiers.len() + 1);
    for modifier in modifiers {
        let vk = match modifier {
            HotkeyModifier::Ctrl => vk::CONTROL,
            HotkeyModifier::Shift => vk::SHIFT,
            HotkeyModifier::Alt => vk::MENU,
            HotkeyModifier::Super => vk::LWIN,
        };
        down.push(PttKeyEvent {
            vk,
            extended: is_extended_vk(vk),
        });
    }
    down.push(PttKeyEvent {
        vk: main.vk,
        extended: main.extended,
    });
    Ok(PttKeyPlan { down })
}

// ==================== Injection seam ====================

/// Failure of a sink batch. `SendInput` injects the events in order, so on a
/// partial delivery exactly the leading [`PttSinkFailure::delivered`] events
/// of the requested batch reached the OS; the rest may have never been sent.
/// Rolling the delivered prefix back and retrying is the controller's job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PttSinkFailure {
    /// Human-readable description for `VirtualPttStateDto::last_error`.
    pub message: String,
    /// How many leading events of the requested batch were actually injected.
    pub delivered: usize,
}

/// The key-injection seam: press a whole plan and send key-up events.
/// Implementations must be non-blocking and must mark every event with
/// [`PTT_EXTRA_INFO`].
pub trait PttKeySink: Send + Sync {
    /// Press the plan (modifiers first, main key last). A failure reports the
    /// delivered prefix via [`PttSinkFailure::delivered`].
    fn press(&self, plan: &PttKeyPlan) -> Result<(), PttSinkFailure>;
    /// Send key-up events in the given order (the caller passes the release
    /// order it wants, normally [`PttKeyPlan::up_reverse`]).
    fn release(&self, events: &[PttKeyEvent]) -> Result<(), PttSinkFailure>;
}

/// Production sink backed by Win32 `SendInput`. Scan codes are filled from
/// `MapVirtualKeyW` (`MAPVK_VK_TO_VSC`) for DirectInput compatibility; keys
/// whose hardware events carry the `E0` prefix are sent with
/// `KEYEVENTF_EXTENDEDKEY`.
#[cfg(windows)]
struct SendInputSink;

#[cfg(windows)]
impl SendInputSink {
    /// Build one `INPUT` for a key event. A scan code of `0` (the key has no
    /// mapping) is still deliverable through the virtual-key code.
    fn build_input(
        event: PttKeyEvent,
        key_up: bool,
    ) -> windows::Win32::UI::Input::KeyboardAndMouse::INPUT {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            MapVirtualKeyW, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
            KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY,
        };

        // SAFETY: pure VK → scan-code translation, no side effects.
        let scan = unsafe { MapVirtualKeyW(event.vk, MAPVK_VK_TO_VSC) } as u16;
        let mut flags = if event.extended {
            KEYEVENTF_EXTENDEDKEY.0
        } else {
            0
        };
        if key_up {
            flags |= KEYEVENTF_KEYUP.0;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(event.vk as u16),
                    wScan: scan,
                    dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: PTT_EXTRA_INFO,
                },
            },
        }
    }

    /// Send the whole batch in one `SendInput` call. On a partial delivery
    /// (the call reports fewer injected events than requested) the sink does
    /// not roll back on its own: the delivered prefix is reported through
    /// [`PttSinkFailure::delivered`] so the controller can track the keys
    /// that may remain down and retry them.
    fn send_batch(events: &[PttKeyEvent], key_up: bool) -> Result<(), PttSinkFailure> {
        use windows::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT};

        if events.is_empty() {
            return Ok(());
        }
        let inputs: Vec<_> = events
            .iter()
            .map(|event| Self::build_input(*event, key_up))
            .collect();
        let injected = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        if injected == inputs.len() as u32 {
            Ok(())
        } else {
            // Часть ввода не доставлена (как правило UIPI против окна с
            // повышенными правами). Доставленный префикс известен точно —
            // контроллер сохраняет остаток как долг и повторяет отпускание
            // ограниченное число раз.
            warn!(
                requested = inputs.len(),
                injected, "PTT SendInput delivered an incomplete batch"
            );
            Err(PttSinkFailure {
                message: format!(
                    "PTT: SendInput delivered {injected} of {} events (the target window may run with elevated rights)",
                    inputs.len()
                ),
                delivered: injected as usize,
            })
        }
    }
}

#[cfg(windows)]
impl PttKeySink for SendInputSink {
    fn press(&self, plan: &PttKeyPlan) -> Result<(), PttSinkFailure> {
        Self::send_batch(&plan.down, false)
    }

    fn release(&self, events: &[PttKeyEvent]) -> Result<(), PttSinkFailure> {
        Self::send_batch(events, true)
    }
}

/// Non-Windows placeholder: the feature reports an error instead of silently
/// doing nothing.
#[cfg(not(windows))]
struct UnsupportedSink;

#[cfg(not(windows))]
impl PttKeySink for UnsupportedSink {
    fn press(&self, _plan: &PttKeyPlan) -> Result<(), PttSinkFailure> {
        Err(PttSinkFailure {
            message: "PTT: keyboard synthesis is only supported on Windows".to_string(),
            delivered: 0,
        })
    }

    fn release(&self, _events: &[PttKeyEvent]) -> Result<(), PttSinkFailure> {
        Err(PttSinkFailure {
            message: "PTT: keyboard synthesis is only supported on Windows".to_string(),
            delivered: 0,
        })
    }
}

fn default_sink() -> Arc<dyn PttKeySink> {
    #[cfg(windows)]
    {
        Arc::new(SendInputSink)
    }
    #[cfg(not(windows))]
    {
        Arc::new(UnsupportedSink)
    }
}

// ==================== Controller ====================

/// Snapshot of the PTT runtime state, published with every change through
/// [`VIRTUAL_PTT_STATE_EVENT`] and returned by `lab_get_virtual_ptt_state`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct VirtualPttStateDto {
    /// The feature switch (`lab.virtual_ptt.enabled`).
    pub enabled: bool,
    /// A non-empty, resolvable PTT key is configured.
    pub key_configured: bool,
    /// The combination is currently held down.
    pub pressed: bool,
    /// The Lab manual toggle holds PTT.
    pub manual_hold: bool,
    /// Number of active combat sources (`PttLease` holders).
    pub active_sources: u32,
    /// A release timer is counting down the configured delay.
    pub release_pending: bool,
    /// Configured release delay, in milliseconds.
    pub release_delay_ms: u64,
    /// Keys of a previously sent combination may still be down in the OS:
    /// a `SendInput` batch was delivered only partially and the bounded
    /// retries (final one at shutdown) have not confirmed a release yet.
    /// While set, the OS key state is indeterminate — unconditional success
    /// is not promised while the input is blocked.
    pub unreleased_keys: bool,
    /// Last `SendInput` failure, cleared by the next successful press or
    /// release.
    pub last_error: Option<String>,
}

/// Bounded number of release retries for one unreleased-key debt. The final
/// attempt at shutdown ignores this cap.
const UNRELEASED_RETRY_ATTEMPTS_MAX: u32 = 3;

struct Inner {
    enabled: bool,
    plan: Option<Arc<PttKeyPlan>>,
    /// The plan that was actually sent down and has not been released
    /// successfully yet. Release always targets it, so a configuration
    /// change can never redirect the key-ups to a different combination.
    pressed_plan: Option<Arc<PttKeyPlan>>,
    /// Keys that may remain down in the OS after partially delivered
    /// press/release batches (press order). Kept separately from the current
    /// configuration, so a new press never overwrites the debt; retried a
    /// bounded number of times plus a final attempt at shutdown.
    unreleased: Option<Vec<PttKeyEvent>>,
    /// Retries already spent on the current debt.
    unreleased_attempts: u32,
    delay: Duration,
    /// Active combat sources.
    leases: u32,
    test_leases: u32,
    manual_hold: bool,
    /// The combination is currently held down.
    pressed: bool,
    /// Timer generation: every cancel bumps it, so a stale release thread
    /// that wakes after a new acquire does nothing.
    generation: u64,
    pending_release: bool,
    /// Hotkey-recording gate (ROADMAP-154): while set, `press_locked` must
    /// not inject anything — the recording window cannot tell synthesized
    /// input from a real key. Holders (`leases`, `manual_hold`) keep counting
    /// and the combination goes out when the gate lifts. Key-up retries are
    /// not gated.
    recording_suppressed: bool,
    last_error: Option<String>,
}

impl Inner {
    fn new() -> Self {
        Self {
            enabled: false,
            plan: None,
            pressed_plan: None,
            unreleased: None,
            unreleased_attempts: 0,
            delay: Duration::from_millis(200),
            leases: 0,
            test_leases: 0,
            manual_hold: false,
            pressed: false,
            generation: 0,
            pending_release: false,
            recording_suppressed: false,
            last_error: None,
        }
    }

    fn cancel_pending_release(&mut self) {
        self.generation += 1;
        self.pending_release = false;
    }

    /// Merge key events into the unreleased-key debt, deduplicating by the
    /// event identity. Existing debt is never overwritten or dropped.
    fn add_unreleased(&mut self, events: Vec<PttKeyEvent>) {
        if events.is_empty() {
            return;
        }
        let mut debt = self.unreleased.take().unwrap_or_default();
        for event in events {
            if !debt.contains(&event) {
                debt.push(event);
            }
        }
        self.unreleased = Some(debt);
    }

    /// Any holder (combat source or the manual toggle) is present.
    fn holds(&self) -> bool {
        (self.enabled && self.leases > 0) || self.test_leases > 0 || self.manual_hold
    }
}

/// Shared pieces of a [`PttController`] cloned into the release-timer thread,
/// so the timer keeps working even if the owning handle is dropped first.
struct Core {
    sink: Arc<dyn PttKeySink>,
    app: parking_lot::Mutex<Option<tauri::AppHandle>>,
    inner: parking_lot::Mutex<Inner>,
}

/// Shared hold tracker of the virtual PTT. Combat playback sources hold a
/// [`PttLease`]; the Lab toggle drives `manual_hold`; all state transitions
/// funnel through the single inner mutex, so the combination is pressed
/// exactly once and released exactly once.
#[derive(Clone)]
pub struct PttController {
    core: Arc<Core>,
}

impl PttController {
    /// Create a controller over an explicit sink. Production uses
    /// [`default_sink`]; tests inject recorders.
    pub fn new(sink: Arc<dyn PttKeySink>) -> Self {
        Self {
            core: Arc::new(Core {
                sink,
                app: parking_lot::Mutex::new(None),
                inner: parking_lot::Mutex::new(Inner::new()),
            }),
        }
    }

    /// Bind the Tauri app handle used for the state event. Best effort:
    /// without a handle the controller still tracks and sends keys.
    pub fn set_app_handle(&self, app: tauri::AppHandle) {
        *self.core.app.lock() = Some(app);
    }

    /// Apply a new `lab.virtual_ptt` snapshot. Order matters (ревью-требование
    /// ROADMAP-153): while held, the old combination is released before the
    /// configuration is replaced; disabling always clears `manual_hold` and
    /// releases the key, even with combat sources still playing or a
    /// simultaneous key change (review-110 №4). If the controller must stay
    /// held after a change with the feature still enabled (manual hold, or
    /// combat sources still playing), the new combination is pressed
    /// immediately.
    pub fn apply_settings(&self, settings: &VirtualPttSettings) {
        let new_enabled = settings.enabled;
        // Нераспознанное имя клавиши не блокирует настройку: план пустой —
        // удержание просто не нажимает клавиши, состояние видно в UI.
        // Пустая комбинация («клавиша не назначена») и нераспознанное имя
        // равнозначны: план отсутствует, удержание просто не нажимает
        // клавиши, состояние видно в UI.
        let new_plan = match build_plan(&settings.hotkey.modifiers, &settings.hotkey.key) {
            Ok(plan) if plan.is_empty() => None,
            Ok(plan) => Some(Arc::new(plan)),
            Err(error) => {
                warn!(target: "virtual_ptt", error, "PTT key name is not resolvable; holding is disabled");
                None
            }
        };
        let new_delay = Duration::from_millis(u64::from(
            settings.release_delay_ms.min(RELEASE_DELAY_MS_MAX),
        ));

        let mut inner = self.core.inner.lock();
        let plan_changed = inner.plan.as_deref() != new_plan.as_deref();
        let enabled_changed = inner.enabled != new_enabled;
        let delay_changed = inner.delay != new_delay;
        if !plan_changed && !enabled_changed && !delay_changed {
            return;
        }

        // Сначала отпустить старую комбинацию, затем обновить конфигурацию.
        // Выключение режима снимает удержание целиком: таймер отменён, ручной
        // тоггл сброшен и зажатый план отпущен до замены конфигурации — в том
        // числе при активном звуке и одновременной смене комбинации
        // (ROADMAP-153, строка 33; review-110 №4). Иначе `manual_hold`
        // пережил бы выключение, а заблокированная кнопка Lab не дала бы его
        // снять — голосовой канал остался бы открытым.
        inner.cancel_pending_release();
        if enabled_changed && !new_enabled {
            inner.manual_hold = false;
        }
        if inner.pressed {
            Self::release_now_locked(&self.core, &mut inner);
        }

        inner.enabled = new_enabled;
        inner.plan = new_plan;
        inner.delay = new_delay;

        // Клавиша снята («Очистить»): вручную удерживать больше нечего —
        // тоггл сбрасывается, чтобы UI не показывал удержание без клавиши.
        if inner.plan.is_none() {
            inner.manual_hold = false;
        }

        // Остаются держатели (manual-тоггл или боевое воспроизведение) —
        // сразу нажать новую комбинацию.
        if inner.plan.is_some() && inner.holds() && !inner.pressed {
            Self::press_locked(&self.core, &mut inner);
        }
        info!(
            target: "virtual_ptt",
            enabled = inner.enabled,
            has_key = inner.plan.is_some(),
            release_delay_ms = inner.delay.as_millis() as u64,
            "Virtual PTT settings applied"
        );
        self.emit_locked(&inner);
    }

    /// Manual hold of the Lab toggle. Requires
    /// a key to be configured; otherwise returns a stable error code.
    pub fn set_manual_hold(&self, hold: bool) -> Result<(), String> {
        let mut inner = self.core.inner.lock();
        if hold {
            if inner.plan.is_none() {
                return Err(ERR_NO_KEY.to_string());
            }
            if inner.manual_hold {
                return Ok(());
            }
            inner.manual_hold = true;
            // Отмена отложенного отпускания: удержание продолжается без
            // лишнего отпускания/повторного нажатия.
            inner.cancel_pending_release();
            if !inner.pressed {
                // Активного удержания нет — повтор долга безопасен (см.
                // комментарий в `acquire`).
                Self::retry_unreleased_locked(&self.core, &mut inner, false);
            }
            if !inner.pressed {
                Self::press_locked(&self.core, &mut inner);
            }
        } else {
            if !inner.manual_hold {
                return Ok(());
            }
            inner.manual_hold = false;
            if !inner.holds() && inner.pressed {
                self.schedule_release_locked(&mut inner);
            }
        }
        debug!(target: "virtual_ptt", hold, "Manual PTT hold toggled");
        self.emit_locked(&inner);
        Ok(())
    }

    /// Hotkey-recording handshake, phase 1 ([`crate::hotkey_sessions::prepare`]):
    /// arms the suppression of synthetic presses and reports whether an active
    /// hold forbids the recording preparation. The check and the arm are one
    /// critical section on the inner mutex — the same flag the gate in
    /// [`PttController::press_locked`] reads — so a hold that races the
    /// preparation either presses before the check (busy, nothing injected)
    /// or is withheld by the gate until the session ends; nothing can slip
    /// into the recording unnoticed.
    ///
    /// `true` — an active hold exists (the combination is pressed, a combat
    /// lease or the manual toggle holds it, a release is pending): the caller
    /// rejects the preparation and must call
    /// [`PttController::end_recording_suppression`] so a press withheld by the
    /// gate in the meantime is not lost. `false` — the suppression stays armed
    /// for the whole session.
    pub fn begin_recording_suppression(&self) -> bool {
        let mut inner = self.core.inner.lock();
        inner.recording_suppressed = true;
        inner.pressed || inner.holds()
    }

    /// Hotkey-recording handshake, phase 2: lifts the press suppression and
    /// re-presses the combination when holders survived the session (combat
    /// leases, the manual toggle) — the lease state is never lost across a
    /// recording. Idempotent; safe with no session at all. Key-up retries of
    /// the unreleased debt are not gated and need no resume here.
    pub fn end_recording_suppression(&self) {
        let mut inner = self.core.inner.lock();
        inner.recording_suppressed = false;
        if inner.plan.is_some() && inner.holds() && !inner.pressed {
            Self::press_locked(&self.core, &mut inner);
            self.emit_locked(&inner);
        }
    }

    /// Acquire a combat-source lease. The lease is a no-op when the feature
    /// is disabled or no key is configured — callers hold it unconditionally
    /// and never re-check. Fully disabled acquisitions do not touch any
    /// counter, so tests and disabled setups keep the controller pristine.
    pub fn acquire(&self) -> PttLease<'_> {
        self.acquire_source(false)
    }

    pub(crate) fn acquire_test(&self) -> PttLease<'_> {
        self.acquire_source(true)
    }

    fn acquire_source(&self, test: bool) -> PttLease<'_> {
        let mut inner = self.core.inner.lock();
        if (!test && !inner.enabled) || inner.plan.is_none() {
            return PttLease {
                controller: None,
                test,
            };
        }
        // Новый источник внутри окна задержки отменяет таймер отпускания
        // (поколение растёт) — клавиша не отпускается и повторно не нажимается.
        inner.cancel_pending_release();
        // Пока ничего не нажато, можно безопасно повторить отпускание долга
        // прошлых неудач: key-up не заденет активное удержание, которого нет.
        if !inner.pressed {
            Self::retry_unreleased_locked(&self.core, &mut inner, false);
        }
        if test {
            inner.test_leases += 1;
        } else {
            inner.leases += 1;
        }
        if !inner.pressed {
            Self::press_locked(&self.core, &mut inner);
        }
        self.emit_locked(&inner);
        PttLease {
            controller: Some(self),
            test,
        }
    }

    /// Drop one combat-source lease (called from [`PttLease::drop`]).
    fn release_lease(&self, test: bool) {
        let mut inner = self.core.inner.lock();
        if test {
            inner.test_leases = inner.test_leases.saturating_sub(1);
        } else {
            inner.leases = inner.leases.saturating_sub(1);
        }
        if !inner.holds() && inner.pressed {
            self.schedule_release_locked(&mut inner);
        }
        self.emit_locked(&inner);
    }

    /// Press the configured combination. Called with the inner lock held;
    /// the timer thread reaches this through a [`Core`] clone, hence the
    /// associated-function form.
    fn press_locked(core: &Core, inner: &mut Inner) {
        let Some(plan) = inner.plan.clone() else {
            return;
        };
        if inner.pressed || plan.is_empty() {
            return;
        }
        // A prepared hotkey recording cannot distinguish synthesized input
        // from a real key (the hook passes PTT events through to the OS), so
        // the press is withheld rather than sent: the holders keep counting
        // and the combination goes out when the gate lifts
        // (`end_recording_suppression`). Key-ups are deliberately not gated —
        // an unreleased-key retry must still unstick keys.
        if inner.recording_suppressed {
            debug!(
                target: "virtual_ptt",
                events = plan.down.len(),
                "PTT press withheld while a hotkey recording is prepared"
            );
            return;
        }
        match core.sink.press(&plan) {
            Ok(()) => {
                inner.pressed = true;
                inner.pressed_plan = Some(plan.clone());
                inner.last_error = None;
                debug!(target: "virtual_ptt", events = plan.down.len(), "PTT combination pressed");
            }
            Err(failure) => {
                // Ошибка SendInput (например UIPI): доставлен только префикс
                // батча, остальное не ушло. Префикс сохраняется как долг до
                // повторной попытки, чтобы её частичный провал не потерял
                // клавиши; сброс активного удержания и ошибка в UI. Счётчик
                // источников сохраняется — их Drop просто не инициирует
                // лишнего отпускания.
                let delivered = failure.delivered.min(plan.down.len());
                if delivered > 0 {
                    inner.add_unreleased(plan.down[..delivered].to_vec());
                    Self::retry_unreleased_locked(core, inner, false);
                }
                inner.pressed = false;
                inner.pressed_plan = None;
                inner.last_error = Some(failure.message.clone());
                warn!(target: "virtual_ptt", error = failure.message, "PTT press failed; active hold reset");
            }
        }
    }

    /// Release immediately (no delay). Called with the inner lock held.
    fn release_now_locked(core: &Core, inner: &mut Inner) {
        inner.pending_release = false;
        // Долг прошлых неудач не зависит от текущей конфигурации — повторная
        // попытка идёт первой (в пределах лимита).
        Self::retry_unreleased_locked(core, inner, false);
        if !inner.pressed {
            return;
        }
        let plan = inner
            .pressed_plan
            .take()
            .or_else(|| inner.plan.clone())
            .unwrap_or_default();
        let release_order = plan.up_reverse();
        match core.sink.release(&release_order) {
            Ok(()) => {
                inner.pressed = false;
                inner.last_error = None;
                debug!(target: "virtual_ptt", "PTT combination released");
            }
            Err(failure) => {
                // Доставлен префикс батча отпускания (в порядке отправки);
                // остаток в порядке нажатия может остаться зажатым в ОС —
                // сохраняем его как долг и сразу пробуем снова в пределах
                // лимита. Безусловный успех при блокировке ввода ОС не
                // обещается: неопределённое состояние видно в UI через
                // `unreleased_keys` и `last_error`.
                let delivered = failure.delivered.min(release_order.len());
                let still_down: Vec<PttKeyEvent> =
                    release_order[delivered..].iter().rev().copied().collect();
                inner.add_unreleased(still_down);
                inner.pressed = false;
                inner.pressed_plan = None;
                inner.last_error = Some(failure.message.clone());
                warn!(target: "virtual_ptt", error = failure.message, "PTT release failed");
                Self::retry_unreleased_locked(core, inner, false);
            }
        }
    }

    /// One bounded retry of the unreleased-key debt. `final_attempt` bypasses
    /// the attempts cap (shutdown). Called with the inner lock held.
    fn retry_unreleased_locked(core: &Core, inner: &mut Inner, final_attempt: bool) {
        if inner.unreleased.is_none() {
            return;
        }
        if !final_attempt && inner.unreleased_attempts >= UNRELEASED_RETRY_ATTEMPTS_MAX {
            return;
        }
        inner.unreleased_attempts += 1;
        let Some(debt) = inner.unreleased.take() else {
            return;
        };
        let release_order: Vec<PttKeyEvent> = debt.iter().rev().copied().collect();
        match core.sink.release(&release_order) {
            Ok(()) => {
                inner.unreleased_attempts = 0;
                debug!(
                    target: "virtual_ptt",
                    events = debt.len(),
                    "PTT unreleased keys delivered on retry"
                );
            }
            Err(failure) => {
                // Доставлен префикс батча повтора; остальное остаётся в долге.
                let delivered = failure.delivered.min(release_order.len());
                let remaining: Vec<PttKeyEvent> =
                    release_order[delivered..].iter().rev().copied().collect();
                if !remaining.is_empty() {
                    inner.add_unreleased(remaining);
                }
                warn!(
                    target: "virtual_ptt",
                    error = failure.message,
                    "PTT unreleased-key retry failed"
                );
            }
        }
    }

    /// Start (or restart) the delayed release. Called with the inner lock
    /// held. A zero delay releases synchronously.
    fn schedule_release_locked(&self, inner: &mut Inner) {
        if inner.delay.is_zero() {
            Self::release_now_locked(&self.core, inner);
            return;
        }
        inner.cancel_pending_release();
        inner.pending_release = true;
        let generation = inner.generation;
        let core = Arc::clone(&self.core);
        let delay = inner.delay;
        let spawned = std::thread::Builder::new()
            .name("virtual-ptt-release".to_string())
            .spawn(move || {
                std::thread::sleep(delay);
                let mut inner = core.inner.lock();
                if inner.generation == generation && inner.pending_release {
                    Self::release_now_locked(&core, &mut inner);
                    let app = core.app.lock().clone();
                    if let Some(app) = app {
                        Self::emit(&inner, &app);
                    }
                }
            });
        if spawned.is_err() {
            // Поток таймера не создан: отпустить сразу, чтобы клавиша не
            // осталась зажатой навсегда.
            warn!(target: "virtual_ptt", "Failed to spawn the PTT release timer; releasing immediately");
            Self::release_now_locked(&self.core, inner);
        }
    }

    /// Guaranteed release at application shutdown: pending timer cancelled,
    /// pressed keys released regardless of any holders, and the unreleased
    /// key debt gets a final attempt that ignores the retries cap. If the OS
    /// still blocks the input, the debt remains and stays visible as the
    /// indeterminate `unreleased_keys` state.
    pub fn release_all_for_shutdown(&self) {
        let mut inner = self.core.inner.lock();
        inner.cancel_pending_release();
        inner.leases = 0;
        inner.test_leases = 0;
        inner.manual_hold = false;
        if inner.pressed || inner.unreleased.is_some() {
            Self::release_now_locked(&self.core, &mut inner);
            Self::retry_unreleased_locked(&self.core, &mut inner, true);
            if inner.unreleased.is_some() {
                warn!(
                    target: "virtual_ptt",
                    "PTT shutdown release left unreleased keys; the debt stays visible"
                );
            } else {
                info!(target: "virtual_ptt", "PTT released on shutdown");
            }
        }
    }

    /// Current state snapshot.
    pub fn state_dto(&self) -> VirtualPttStateDto {
        let inner = self.core.inner.lock();
        Self::dto(&inner)
    }

    fn dto(inner: &Inner) -> VirtualPttStateDto {
        VirtualPttStateDto {
            enabled: inner.enabled,
            key_configured: inner.plan.as_ref().is_some_and(|p| !p.is_empty()),
            pressed: inner.pressed,
            manual_hold: inner.manual_hold,
            active_sources: inner.leases + inner.test_leases,
            release_pending: inner.pending_release,
            release_delay_ms: inner.delay.as_millis() as u64,
            unreleased_keys: inner.unreleased.is_some(),
            last_error: inner.last_error.clone(),
        }
    }

    /// Emit the state event; failures are ignored (the event is best effort).
    fn emit_locked(&self, inner: &Inner) {
        let app = self.core.app.lock().clone();
        if let Some(app) = app {
            Self::emit(inner, &app);
        }
    }

    fn emit(inner: &Inner, app: &tauri::AppHandle) {
        use tauri::Emitter;
        let _ = app.emit(VIRTUAL_PTT_STATE_EVENT, Self::dto(inner));
    }
}

/// RAII combat-source lease: one active playback source. While at least one
/// lease (or the manual hold) exists, the PTT combination stays pressed;
/// dropping the last lease starts the configured release delay.
///
/// The lease is bound to the controller it came from; the `'static` bound is
/// satisfied by the global controller in production.
pub struct PttLease<'a> {
    controller: Option<&'a PttController>,
    test: bool,
}

impl Drop for PttLease<'_> {
    fn drop(&mut self) {
        if let Some(controller) = self.controller {
            controller.release_lease(self.test);
        }
    }
}

/// The process-wide controller, created on first use with the production
/// `SendInput` sink. The Tauri handle and the initial settings are bound
/// during app setup.
pub fn controller() -> &'static PttController {
    static CONTROLLER: std::sync::OnceLock<PttController> = std::sync::OnceLock::new();
    CONTROLLER.get_or_init(|| PttController::new(default_sink()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// Recorder sink: log of `press`/`release` batches with programmable
    /// failures. No real keys are ever sent from tests. A failing batch
    /// reports how many leading events were "delivered": values queued via
    /// `queue_failed_*_delivery` are consumed one per failure, the default
    /// is `0` (a full UIPI-style block). Outcomes come either from the
    /// `fail_*_from` thresholds (fail from the N-th call on) or from a
    /// per-call script queued via `queue_*_outcomes` (`true` = fail), which
    /// overrides the threshold while non-empty.
    struct MockSink {
        calls: Mutex<VecDeque<(&'static str, Vec<u32>)>>,
        fail_presses_from: AtomicUsize,
        fail_releases_from: AtomicUsize,
        press_script: Mutex<VecDeque<bool>>,
        release_script: Mutex<VecDeque<bool>>,
        failed_press_delivered: Mutex<VecDeque<usize>>,
        failed_release_delivered: Mutex<VecDeque<usize>>,
    }

    impl MockSink {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(VecDeque::new()),
                fail_presses_from: AtomicUsize::new(usize::MAX),
                fail_releases_from: AtomicUsize::new(usize::MAX),
                press_script: Mutex::new(VecDeque::new()),
                release_script: Mutex::new(VecDeque::new()),
                failed_press_delivered: Mutex::new(VecDeque::new()),
                failed_release_delivered: Mutex::new(VecDeque::new()),
            })
        }

        fn with_failing_presses_from(count: usize) -> Arc<Self> {
            let sink = Self::new();
            sink.fail_presses_from.store(count, Ordering::SeqCst);
            sink
        }

        fn with_failing_releases_from(count: usize) -> Arc<Self> {
            let sink = Self::new();
            sink.fail_releases_from.store(count, Ordering::SeqCst);
            sink
        }

        /// Script the outcomes of the next press calls (`true` = fail).
        fn queue_press_outcomes(&self, outcomes: &[bool]) {
            self.press_script
                .lock()
                .unwrap()
                .extend(outcomes.iter().copied());
        }

        /// Script the outcomes of the next release calls (`true` = fail).
        fn queue_release_outcomes(&self, outcomes: &[bool]) {
            self.release_script
                .lock()
                .unwrap()
                .extend(outcomes.iter().copied());
        }

        /// Program the delivered prefix of the next failing press.
        fn queue_failed_press_delivery(&self, delivered: usize) {
            self.failed_press_delivered
                .lock()
                .unwrap()
                .push_back(delivered);
        }

        /// Program the delivered prefix of the next failing release.
        fn queue_failed_release_delivery(&self, delivered: usize) {
            self.failed_release_delivered
                .lock()
                .unwrap()
                .push_back(delivered);
        }

        fn next_failed_delivery(queue: &Mutex<VecDeque<usize>>) -> usize {
            queue.lock().unwrap().pop_front().unwrap_or(0)
        }

        fn scripted_or(
            script: &Mutex<VecDeque<bool>>,
            index: usize,
            threshold: &AtomicUsize,
        ) -> bool {
            script
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| index >= threshold.load(Ordering::SeqCst))
        }

        fn presses(&self) -> Vec<Vec<u32>> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(kind, _)| *kind == "press")
                .map(|(_, vks)| vks.clone())
                .collect()
        }

        fn releases(&self) -> Vec<Vec<u32>> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(kind, _)| *kind == "release")
                .map(|(_, vks)| vks.clone())
                .collect()
        }

        fn total_calls(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    impl PttKeySink for MockSink {
        fn press(&self, plan: &PttKeyPlan) -> Result<(), PttSinkFailure> {
            let vks: Vec<u32> = plan.down.iter().map(|event| event.vk).collect();
            let mut calls = self.calls.lock().unwrap();
            let index = calls.iter().filter(|(kind, _)| *kind == "press").count();
            calls.push_back(("press", vks));
            drop(calls);
            if Self::scripted_or(&self.press_script, index, &self.fail_presses_from) {
                return Err(PttSinkFailure {
                    message: "mock press failure".to_string(),
                    delivered: Self::next_failed_delivery(&self.failed_press_delivered),
                });
            }
            Ok(())
        }

        fn release(&self, events: &[PttKeyEvent]) -> Result<(), PttSinkFailure> {
            let vks: Vec<u32> = events.iter().map(|event| event.vk).collect();
            let mut calls = self.calls.lock().unwrap();
            let index = calls.iter().filter(|(kind, _)| *kind == "release").count();
            calls.push_back(("release", vks));
            drop(calls);
            if Self::scripted_or(&self.release_script, index, &self.fail_releases_from) {
                return Err(PttSinkFailure {
                    message: "mock release failure".to_string(),
                    delivered: Self::next_failed_delivery(&self.failed_release_delivered),
                });
            }
            Ok(())
        }
    }

    fn settings(enabled: bool, key: &str, delay_ms: u32) -> VirtualPttSettings {
        VirtualPttSettings {
            enabled,
            hotkey: crate::config::Hotkey {
                modifiers: Vec::new(),
                key: key.to_string(),
                enabled: true,
            },
            release_delay_ms: delay_ms,
        }
    }

    fn enabled_with_key(sink: &Arc<MockSink>, key: &str) -> PttController {
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(true, key, 0));
        controller
    }

    // ── Key plan ──

    #[test]
    fn plan_presses_modifiers_first_and_releases_in_reverse() {
        let plan = build_plan(&[HotkeyModifier::Ctrl, HotkeyModifier::Shift], "F13").unwrap();
        assert_eq!(
            plan.down,
            vec![
                PttKeyEvent {
                    vk: 0x11,
                    extended: false
                },
                PttKeyEvent {
                    vk: 0x10,
                    extended: false
                },
                PttKeyEvent {
                    vk: 0x7C,
                    extended: false
                },
            ]
        );
        assert_eq!(
            plan.up_reverse(),
            vec![0x7C, 0x10, 0x11]
                .into_iter()
                .map(|vk| PttKeyEvent {
                    vk,
                    extended: false
                })
                .collect::<Vec<_>>()
        );
    }

    #[cfg(windows)]
    #[test]
    fn send_input_preserves_extended_flag_on_press_and_release() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP};

        let plan = build_plan(&[HotkeyModifier::Shift], "F11").unwrap();
        let insert = build_plan(&[], "INSERT").unwrap();
        for (event, expected) in [
            (plan.down[0], 0),
            (plan.down[1], 0),
            (insert.down[0], KEYEVENTF_EXTENDEDKEY.0),
        ] {
            for (key_up, flags) in [(false, expected), (true, expected | KEYEVENTF_KEYUP.0)] {
                let input = SendInputSink::build_input(event, key_up);
                // SAFETY: build_input initializes the keyboard member of INPUT.
                let keyboard = unsafe { input.Anonymous.ki };
                assert_eq!(keyboard.dwFlags.0, flags, "{event:?}, key_up={key_up}");
            }
        }
    }

    #[test]
    fn plan_flags_extended_keys_and_keeps_plain_ones() {
        // RALT, HOME and NUMPAD_DIVIDE are E0 keys; F13, CAPSLOCK, A and
        // NUMPAD5 are not.
        for (name, expected_extended) in [
            ("RALT", true),
            ("HOME", true),
            ("NUMPAD_DIVIDE", true),
            ("NUMPAD_ENTER", true),
            ("DELETE", true),
            ("F13", false),
            ("CAPSLOCK", false),
            ("A", false),
            ("NUMPAD5", false),
            ("SPACE", false),
        ] {
            let plan = build_plan(&[], name).unwrap();
            assert_eq!(plan.down.len(), 1, "{name}");
            assert_eq!(
                plan.down[0].extended, expected_extended,
                "{name} extended flag"
            );
        }
    }

    #[test]
    fn win_modifier_is_extended_and_ctrl_is_not() {
        let plan = build_plan(&[HotkeyModifier::Super], "NUMPAD1").unwrap();
        assert!(plan.down[0].extended, "VK_LWIN carries the E0 prefix");
        assert!(!plan.down[1].extended);

        let plan = build_plan(&[HotkeyModifier::Ctrl], "NUMPAD1").unwrap();
        assert!(!plan.down[0].extended);
    }

    #[test]
    fn empty_key_yields_empty_plan_and_unknown_key_is_an_error() {
        assert!(build_plan(&[], "   ").unwrap().is_empty());
        assert!(build_plan(&[], "").unwrap().is_empty());
        assert!(build_plan(&[], "NOT_A_KEY_NAME").is_err());
    }

    #[test]
    fn key_table_covers_chord_names_and_the_unrestricted_extras() {
        // Everything `parse_key_code` accepts…
        for name in [
            "F12",
            "A",
            "Z",
            "0",
            "9",
            "NUMPAD0",
            "NUMPAD9",
            "NUMPAD_ADD",
            "SPACE",
            "ENTER",
            "TAB",
        ] {
            assert!(key_name_to_vk(name).is_some(), "{name}");
            let lowered = name.to_lowercase();
            assert!(
                key_name_to_vk(&lowered).is_some(),
                "{name} case-insensitive"
            );
        }
        // …plus the keys the research recommends for PTT.
        for number in 13..=24 {
            assert!(key_name_to_vk(&format!("F{number}")).is_some(), "F{number}");
        }
        for name in [
            "CAPSLOCK",
            "RALT",
            "RMENU",
            "VK_A5",
            "NUMPAD_ENTER",
            "PAGEUP",
            "PAGEDOWN",
            "INSERT",
        ] {
            assert!(key_name_to_vk(name).is_some(), "{name}");
        }
        assert_eq!(key_name_to_vk("VK_A5").unwrap().vk, 0xA5);
        assert_eq!(key_name_to_vk("F13").unwrap().vk, 0x7C);
        assert_eq!(key_name_to_vk("CAPSLOCK").unwrap().vk, 0x14);
        assert!(key_name_to_vk("").is_none());
        assert!(key_name_to_vk("VK_NOPE").is_none());
    }

    // ── Refcount ──

    #[test]
    fn first_lease_presses_and_last_drop_releases_with_zero_delay() {
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");

        let first = controller.acquire();
        assert_eq!(sink.presses().len(), 1, "the first lease presses");
        let second = controller.acquire();
        assert_eq!(sink.presses().len(), 1, "a second lease does not re-press");

        drop(first);
        assert_eq!(sink.releases().len(), 0, "one source must keep PTT held");
        drop(second);
        assert_eq!(
            sink.releases().len(),
            1,
            "the last lease drops and releases immediately (delay 0)"
        );
        let state = controller.state_dto();
        assert!(!state.pressed);
        assert_eq!(state.active_sources, 0);
    }

    #[test]
    fn disabled_or_unconfigured_lease_is_a_complete_no_op() {
        let sink = MockSink::new();

        // Feature disabled, key configured.
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(false, "F13", 0));
        let lease = controller.acquire();
        drop(lease);
        assert_eq!(sink.total_calls(), 0);

        // Enabled but no key.
        controller.apply_settings(&settings(true, "", 0));
        let lease = controller.acquire();
        drop(lease);
        assert_eq!(sink.total_calls(), 0);

        let state = controller.state_dto();
        assert!(state.enabled);
        assert!(!state.key_configured);
        assert!(!state.pressed);
    }

    // ── Release delay ──

    #[test]
    fn release_delay_fires_after_the_wait() {
        let sink = MockSink::new();
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(true, "F13", 80));

        let lease = controller.acquire();
        assert!(controller.state_dto().pressed);
        drop(lease);
        assert!(
            controller.state_dto().release_pending,
            "release is scheduled with a non-zero delay"
        );

        let deadline = std::time::Instant::now() + Duration::from_millis(2000);
        while sink.releases().is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "delayed release must fire after release_delay_ms"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let state = controller.state_dto();
        assert!(!state.pressed);
        assert!(
            !state.release_pending,
            "fired timer clears the pending flag"
        );
    }

    #[test]
    fn new_acquire_inside_the_delay_cancels_the_pending_release() {
        let sink = MockSink::new();
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(true, "F13", 120));

        let first = controller.acquire();
        drop(first);
        assert!(
            controller.state_dto().release_pending,
            "release is scheduled with a non-zero delay"
        );

        // Новый источник внутри окна задержки: таймер отменяется, клавиша
        // не отпускается и повторно не нажимается.
        let second = controller.acquire();
        std::thread::sleep(Duration::from_millis(220));
        assert_eq!(
            sink.releases().len(),
            0,
            "stale release timer must not fire after a new acquire"
        );
        assert_eq!(sink.presses().len(), 1, "no redundant second press");
        assert!(controller.state_dto().pressed);

        drop(second);
        let deadline = std::time::Instant::now() + Duration::from_millis(2000);
        while sink.releases().is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "the final release must eventually fire"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(sink.releases().len(), 1);
        assert_eq!(sink.presses().len(), 1);
    }

    // ── Manual hold ──

    #[test]
    fn manual_hold_presses_without_sound_and_releases_on_unset() {
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");

        controller.set_manual_hold(true).unwrap();
        assert_eq!(sink.presses().len(), 1, "manual hold presses the key");
        assert!(controller.state_dto().manual_hold);
        assert!(controller.state_dto().pressed);
        assert_eq!(controller.state_dto().active_sources, 0);

        // Боевой источник при ручном удержании: press/release не дёргаются.
        let lease = controller.acquire();
        assert_eq!(sink.presses().len(), 1);
        drop(lease);
        assert_eq!(sink.releases().len(), 0, "manual hold keeps the key down");
        assert!(controller.state_dto().pressed);

        controller.set_manual_hold(false).unwrap();
        assert_eq!(sink.releases().len(), 1);
        assert!(!controller.state_dto().manual_hold);
        assert!(!controller.state_dto().pressed);
    }

    #[test]
    fn tests_require_a_key_but_not_automatic_playback() {
        let sink = MockSink::new();

        let disabled_with_key = PttController::new(sink.clone());
        disabled_with_key.apply_settings(&settings(false, "F13", 0));
        disabled_with_key.set_manual_hold(true).unwrap();
        assert!(disabled_with_key.state_dto().pressed);
        disabled_with_key.set_manual_hold(false).unwrap();
        assert!(!disabled_with_key.state_dto().pressed);
        let test = disabled_with_key.acquire_test();
        assert!(disabled_with_key.state_dto().pressed);
        assert!(!disabled_with_key.state_dto().enabled);
        let _speech = disabled_with_key.acquire();
        drop(test);
        assert!(!disabled_with_key.state_dto().pressed);

        let sink = MockSink::new();
        let enabled_without_key = PttController::new(sink.clone());
        enabled_without_key.apply_settings(&settings(true, "", 0));
        assert_eq!(
            enabled_without_key.set_manual_hold(true).unwrap_err(),
            ERR_NO_KEY
        );
        assert_eq!(sink.total_calls(), 0);
    }

    #[test]
    fn manual_hold_set_twice_is_idempotent() {
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");

        controller.set_manual_hold(true).unwrap();
        controller.set_manual_hold(true).unwrap();
        assert_eq!(sink.presses().len(), 1);
        controller.set_manual_hold(false).unwrap();
        controller.set_manual_hold(false).unwrap();
        assert_eq!(sink.releases().len(), 1);
    }

    // ── Recording suppression (ROADMAP-154) ──

    #[test]
    fn suppression_withholds_the_press_and_keeps_the_holder() {
        let sink = MockSink::new();
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(true, "F13", 0));

        assert!(!controller.begin_recording_suppression(), "no active hold");
        assert_eq!(sink.total_calls(), 0);

        // Удержание, начавшееся во время записи: держатель учтён, ввод не
        // отправляется — DOM записи не видит синтетики.
        controller.set_manual_hold(true).unwrap();
        assert_eq!(
            sink.presses().len(),
            0,
            "press is withheld while the session is prepared"
        );
        let state = controller.state_dto();
        assert!(state.manual_hold);
        assert!(!state.pressed);

        // Восстановление: держатель пережил запись — комбинация нажимается.
        controller.end_recording_suppression();
        assert_eq!(sink.presses().len(), 1, "the surviving holder re-presses");
        assert!(controller.state_dto().pressed);

        controller.set_manual_hold(false).unwrap();
        assert_eq!(sink.releases().len(), 1);
        assert!(!controller.state_dto().pressed);
    }

    #[test]
    fn begin_reports_busy_for_pressed_hold_and_pending_release() {
        // Ручное удержание: активное нажатие — подготовка отклоняется,
        // end не дёргает лишнего повторного нажатия.
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");
        controller.set_manual_hold(true).unwrap();
        assert!(controller.begin_recording_suppression(), "a press is busy");
        controller.end_recording_suppression();
        assert!(
            controller.state_dto().pressed,
            "an active press is not disturbed"
        );
        assert_eq!(sink.presses().len(), 1, "no redundant second press");
        controller.set_manual_hold(false).unwrap();
        assert_eq!(sink.releases().len(), 1);

        // Боевая аренда.
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");
        let lease = controller.acquire();
        assert!(
            controller.begin_recording_suppression(),
            "a combat lease is busy"
        );
        controller.end_recording_suppression();
        assert!(controller.state_dto().pressed);
        drop(lease);

        // Отложенное отпускание: клавиша физически ещё нажата.
        let sink = MockSink::new();
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(true, "F13", 120));
        let lease = controller.acquire();
        drop(lease);
        assert!(controller.state_dto().release_pending);
        assert!(
            controller.begin_recording_suppression(),
            "a pending release is busy"
        );
        controller.end_recording_suppression();
    }

    #[test]
    fn rejected_preparation_does_not_lose_a_hold_that_raced_the_gate() {
        // Держатель появляется после begin, но до публикации сессии: press
        // подавлен гейтом, prepare видит busy и отклоняется, end обязан
        // дожать комбинацию — подавленное нажатие не теряется.
        let sink = MockSink::new();
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(true, "F13", 0));
        assert!(!controller.begin_recording_suppression());

        let lease = controller.acquire();
        assert_eq!(sink.presses().len(), 0, "the raced press is withheld");
        assert_eq!(controller.state_dto().active_sources, 1);

        assert!(
            controller.begin_recording_suppression(),
            "the new hold is busy"
        );
        controller.end_recording_suppression();
        assert_eq!(sink.presses().len(), 1, "the withheld press is not lost");
        assert!(controller.state_dto().pressed);

        drop(lease);
        assert_eq!(sink.releases().len(), 1);
    }

    #[test]
    fn end_without_holders_and_double_end_stay_quiet() {
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");
        assert!(!controller.begin_recording_suppression());
        controller.end_recording_suppression();
        controller.end_recording_suppression();
        assert_eq!(sink.total_calls(), 0, "nothing to resume");
    }

    #[test]
    fn key_up_retries_are_not_suppressed_by_the_recording_gate() {
        // Гейт подавляет только нажатия: повтор долга неотпущенных клавиш
        // во время записи доставляется, чтобы клавиши не остались зажатыми.
        let sink = MockSink::new();
        sink.queue_release_outcomes(&[true, true]);
        let controller = enabled_with_key(&sink, "F13");

        let lease = controller.acquire();
        drop(lease);
        assert!(
            controller.state_dto().unreleased_keys,
            "both attempts failed"
        );
        assert_eq!(sink.presses().len(), 1);
        assert_eq!(sink.releases().len(), 2, "the release and its retry failed");

        assert!(
            !controller.begin_recording_suppression(),
            "a debt is not a hold"
        );
        let second = controller.acquire();
        assert_eq!(
            sink.releases().len(),
            3,
            "the unreleased-key retry runs during the session"
        );
        assert_eq!(sink.presses().len(), 1, "the new press is withheld");
        assert!(!controller.state_dto().unreleased_keys);

        controller.end_recording_suppression();
        assert_eq!(
            sink.presses().len(),
            2,
            "the holder re-presses after the session"
        );
        drop(second);
    }

    #[test]
    fn settings_change_during_suppression_does_not_press_and_resumes_at_end() {
        let sink = MockSink::new();
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(true, "F13", 0));
        assert!(!controller.begin_recording_suppression());

        // Смена комбинации во время записи при живом держателе: press новой
        // комбинации подавлен, восстановление нажимает текущую конфигурацию.
        controller.set_manual_hold(true).unwrap();
        controller.apply_settings(&settings(true, "F14", 0));
        assert_eq!(sink.presses().len(), 0, "the new combination is withheld");
        assert!(controller.state_dto().manual_hold);

        controller.end_recording_suppression();
        let presses = sink.presses();
        assert_eq!(presses.len(), 1);
        assert_eq!(presses[0], vec![0x7D], "F14, the current configuration");
    }

    // ── Configuration changes while held ──

    #[test]
    fn key_change_while_held_releases_old_then_presses_new() {
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");
        controller.set_manual_hold(true).unwrap();
        assert_eq!(sink.presses().len(), 1);

        let next = VirtualPttSettings {
            enabled: true,
            hotkey: crate::config::Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "F14".to_string(),
                enabled: true,
            },
            release_delay_ms: 0,
        };
        controller.apply_settings(&next);

        let calls = sink.calls.lock().unwrap();
        let kinds: Vec<&'static str> = calls.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(
            kinds,
            vec!["press", "release", "press"],
            "old combination released before the new one is pressed"
        );
        let release_vks = calls[1].1.clone();
        assert_eq!(release_vks, vec![0x7C], "old F13 released");
        let press_vks = calls[2].1.clone();
        assert_eq!(
            press_vks,
            vec![0x11, 0x7D],
            "Ctrl+F14 pressed, modifiers first"
        );
    }

    #[test]
    fn disable_while_held_releases_and_clears_the_manual_hold() {
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");

        // Ручное удержание: выключение снимает тоггл и отпускает старый план —
        // исключения «manual hold переживает выключение» больше нет.
        controller.set_manual_hold(true).unwrap();
        assert!(controller.state_dto().pressed);
        controller.apply_settings(&settings(false, "F13", 0));

        let calls = sink.calls.lock().unwrap();
        let kinds: Vec<&'static str> = calls.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(
            kinds,
            vec!["press", "release"],
            "disable releases the held key"
        );
        assert_eq!(
            calls[1].1.clone(),
            vec![0x7C],
            "the old F13 plan is released"
        );
        drop(calls);

        let state = controller.state_dto();
        assert!(!state.enabled);
        assert!(!state.pressed);
        assert!(!state.manual_hold, "disable clears the manual toggle");
    }

    #[test]
    fn disable_with_key_change_while_held_releases_the_old_plan_first() {
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");
        controller.set_manual_hold(true).unwrap();
        assert!(controller.state_dto().pressed);

        // Одновременные выключение и смена комбинации: старый план отпущен до
        // замены конфигурации, новая комбинация не нажимается.
        controller.apply_settings(&VirtualPttSettings {
            enabled: false,
            hotkey: crate::config::Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "F14".to_string(),
                enabled: true,
            },
            release_delay_ms: 0,
        });

        let calls = sink.calls.lock().unwrap();
        let kinds: Vec<&'static str> = calls.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(
            kinds,
            vec!["press", "release"],
            "old plan released before replacement; the new combination stays silent"
        );
        assert_eq!(
            calls[1].1.clone(),
            vec![0x7C],
            "old F13 released, not the new Ctrl+F14"
        );
        drop(calls);

        let state = controller.state_dto();
        assert!(!state.pressed);
        assert!(!state.manual_hold);
        assert!(!state.enabled);
    }

    #[test]
    fn disable_with_active_sound_releases_and_the_late_lease_drop_is_quiet() {
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");

        // Боевой источник активен при выключении: клавиша отпускается сразу,
        // завершение источника после выключения не гонит второго отпускания.
        let lease = controller.acquire();
        assert!(controller.state_dto().pressed);
        controller.apply_settings(&settings(false, "F13", 0));
        assert_eq!(sink.releases().len(), 1);
        assert!(!controller.state_dto().pressed);
        drop(lease);
        assert_eq!(
            sink.releases().len(),
            1,
            "the lease drop after a disable must not release again"
        );
    }

    #[test]
    fn disable_cancels_the_pending_release_and_releases_immediately() {
        let sink = MockSink::new();
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(true, "F13", 120));

        let lease = controller.acquire();
        drop(lease);
        assert!(controller.state_dto().release_pending);

        // Выключение внутри окна задержки: немедленное отпускание, отложенный
        // таймер отменён и позже не срабатывает.
        controller.apply_settings(&settings(false, "F13", 0));
        assert_eq!(sink.releases().len(), 1, "disable releases immediately");
        assert!(!controller.state_dto().release_pending);
        assert!(!controller.state_dto().pressed);
        std::thread::sleep(Duration::from_millis(220));
        assert_eq!(
            sink.releases().len(),
            1,
            "the stale release timer must stay quiet after the disable"
        );
    }

    #[test]
    fn clearing_the_key_while_manually_held_releases_and_resets_the_toggle() {
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");
        controller.set_manual_hold(true).unwrap();
        assert!(controller.state_dto().pressed);

        // «Очистить»: ключ пуст — отпускание и сброс тоггла ручного
        // удержания (у UI не должно быть удержания без клавиши).
        controller.apply_settings(&settings(true, "", 0));
        assert_eq!(sink.releases().len(), 1);
        assert!(!controller.state_dto().pressed);
        assert!(!controller.state_dto().manual_hold);
        assert!(!controller.state_dto().key_configured);
    }

    #[test]
    fn apply_settings_without_changes_is_a_no_op() {
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");
        let before = sink.total_calls();
        controller.apply_settings(&settings(true, "F13", 0));
        assert_eq!(sink.total_calls(), before);
    }

    // ── SendInput failure ──

    #[test]
    fn full_press_failure_resets_hold_and_reports_the_error() {
        let sink = MockSink::with_failing_presses_from(1);
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(true, "F13", 0));

        // Первый источник нажимает успешно…
        let lease = controller.acquire();
        assert!(controller.state_dto().pressed);
        drop(lease);
        assert_eq!(sink.releases().len(), 1);
        assert!(controller.state_dto().last_error.is_none());

        // …второй проваливается целиком (доставлено 0 событий): нажатых
        // клавиш нет — ролбэк не нужен, долг не заводится, сброс удержания,
        // ошибка в состоянии.
        let failed = controller.acquire();
        let state = controller.state_dto();
        assert!(!state.pressed, "active hold must be reset after a failure");
        assert_eq!(
            state.last_error.as_deref(),
            Some("mock press failure"),
            "the UI-facing error must carry the failure"
        );
        assert!(
            !state.unreleased_keys,
            "a fully blocked press leaves no debt"
        );
        assert_eq!(
            sink.releases().len(),
            1,
            "no rollback release for a press that delivered nothing"
        );
        drop(failed);
        assert_eq!(
            sink.releases().len(),
            1,
            "a failed press must not schedule a redundant release"
        );

        // Успешное нажатие после сбоя очищает ошибку: имитируем исчезновение
        // препятствия (например, игра закрыла повышенное окно).
        sink.fail_presses_from.store(usize::MAX, Ordering::SeqCst);
        let recovered = controller.acquire();
        let state = controller.state_dto();
        assert!(state.pressed);
        assert!(state.last_error.is_none());
        drop(recovered);
    }

    #[test]
    fn partial_press_delivery_releases_the_delivered_prefix_and_clears_the_debt() {
        // Ctrl+F13: доставлен только Ctrl (первое событие батча), главная
        // клавиша не ушла. Контроллер регистрирует долг из Ctrl и сразу
        // повторяет отпускание — долг очищается.
        let sink = MockSink::new();
        sink.queue_press_outcomes(&[true]);
        sink.queue_failed_press_delivery(1);
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&VirtualPttSettings {
            enabled: true,
            hotkey: crate::config::Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "F13".to_string(),
                enabled: true,
            },
            release_delay_ms: 0,
        });

        let lease = controller.acquire();
        let state = controller.state_dto();
        assert!(!state.pressed, "a partially delivered press is not held");
        assert_eq!(state.last_error.as_deref(), Some("mock press failure"));
        assert!(
            !state.unreleased_keys,
            "the immediate retry must deliver the stuck Ctrl"
        );

        let calls = sink.calls.lock().unwrap();
        let kinds: Vec<&'static str> = calls.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(
            kinds,
            vec!["press", "release"],
            "the delivered prefix is rolled back by the immediate retry"
        );
        assert_eq!(calls[0].1.clone(), vec![0x11, 0x7C], "Ctrl+F13 pressed");
        assert_eq!(
            calls[1].1.clone(),
            vec![0x11],
            "only the delivered Ctrl is released, not the whole batch"
        );
        drop(calls);

        // Неудавшееся нажатие не держит источник — снимаем аренду, чтобы
        // последующее ручное отпускание было свободно от её влияния.
        drop(lease);

        // Повторное нажатие после исчезновения препятствия работает штатно:
        // сценарий исчерпан, порог сбоев не задействован, последующие
        // нажатие и отпускание доставляются целиком.
        controller.set_manual_hold(true).unwrap();
        let state = controller.state_dto();
        assert!(state.pressed);
        assert!(state.last_error.is_none());
        assert!(!state.unreleased_keys);
        controller.set_manual_hold(false).unwrap();
        let state = controller.state_dto();
        assert!(!state.pressed);
        assert!(!state.unreleased_keys);
        assert_eq!(sink.presses().len(), 2, "the follow-up press is delivered");
        assert_eq!(
            sink.releases().len(),
            2,
            "the follow-up release is delivered"
        );
    }

    #[test]
    fn partial_release_delivery_keeps_only_the_remainder_and_retry_clears_it() {
        // Ctrl+F13 зажат; отпускание доставило только key-up главной клавиши
        // (первое событие батча в обратном порядке), Ctrl мог остаться
        // зажатым. Долг — только Ctrl; повторная попытка доставляет его.
        let sink = MockSink::new();
        sink.queue_release_outcomes(&[true, false]);
        sink.queue_failed_release_delivery(1);
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&VirtualPttSettings {
            enabled: true,
            hotkey: crate::config::Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "F13".to_string(),
                enabled: true,
            },
            release_delay_ms: 0,
        });

        let lease = controller.acquire();
        assert!(controller.state_dto().pressed);
        drop(lease);

        let calls = sink.calls.lock().unwrap();
        let kinds: Vec<&'static str> = calls.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, vec!["press", "release", "release"]);
        assert_eq!(
            calls[1].1.clone(),
            vec![0x7C, 0x11],
            "the release batch is the reversed press order"
        );
        assert_eq!(
            calls[2].1.clone(),
            vec![0x11],
            "the retry releases only the stuck Ctrl"
        );
        drop(calls);

        let state = controller.state_dto();
        assert!(!state.pressed);
        assert!(
            !state.unreleased_keys,
            "the retry delivered the remaining Ctrl"
        );
        assert_eq!(
            state.last_error.as_deref(),
            Some("mock release failure"),
            "the original failure stays visible in the UI"
        );
    }

    #[test]
    fn release_failure_reports_the_error_and_clears_pressed() {
        // Первый release проваливается целиком (доставлено 0): pressed
        // сбрасывается, весь план остаётся как долг, ошибка видна в
        // состоянии, повторное нажатие начинает с чистого состояния.
        let sink = MockSink::with_failing_releases_from(0);
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(true, "F13", 0));

        let lease = controller.acquire();
        assert!(controller.state_dto().pressed);
        assert!(controller.state_dto().last_error.is_none());
        drop(lease);

        let state = controller.state_dto();
        assert!(!state.pressed, "a failed release must not keep pressed set");
        assert!(state.unreleased_keys, "the whole plan may remain down");
        assert_eq!(
            state.last_error.as_deref(),
            Some("mock release failure"),
            "the UI-facing error must carry the failure"
        );

        // Повторное нажатие успешно и очищает ошибку (долг живёт отдельно).
        let recovered = controller.acquire();
        let state = controller.state_dto();
        assert!(state.pressed);
        assert!(state.last_error.is_none());
        assert!(state.unreleased_keys, "a new press must not clear the debt");
        drop(recovered);
    }

    #[test]
    fn persistent_release_failures_are_bounded_and_shutdown_makes_a_final_attempt() {
        // Все отпускания проваливаются целиком: лимит повторов долга
        // исчерпывается, после чего новые попытки не тратятся, а shutdown
        // делает финальную попытку без лимита.
        let sink = MockSink::new();
        sink.fail_releases_from.store(0, Ordering::SeqCst);
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&settings(true, "F13", 0));

        // Каждый цикл удержания тратит попытки лимита; после его исчерпания
        // на цикл остаётся ровно один release-вызов — за самим текущим
        // планом, без повторов долга.
        for _ in 0..4 {
            let lease = controller.acquire();
            drop(lease);
        }
        let capped_releases = sink.releases().len();
        assert!(controller.state_dto().unreleased_keys);

        let lease = controller.acquire();
        drop(lease);
        assert_eq!(
            sink.releases().len() - capped_releases,
            1,
            "past the cap only the pressed-plan release runs, no debt retries"
        );
        assert!(controller.state_dto().unreleased_keys);

        // Ввод разблокировался: shutdown обязан сделать финальную попытку
        // без лимита и снять долг.
        sink.fail_releases_from.store(usize::MAX, Ordering::SeqCst);
        controller.release_all_for_shutdown();
        let state = controller.state_dto();
        assert!(
            !state.unreleased_keys,
            "the shutdown attempt must clear the debt"
        );
        assert!(!state.pressed);
    }

    #[test]
    fn unreleased_debt_survives_a_new_press_and_shutdown_releases_the_whole_debt() {
        // Долг по Ctrl+F13 не перезаписывается новым нажатием F14: накопление
        // идёт в общий долг (без дубликатов), а финальный shutdown-вызов
        // отпускает все три клавиши одним батчем.
        let sink = MockSink::new();
        sink.fail_releases_from.store(0, Ordering::SeqCst);
        let controller = PttController::new(sink.clone());
        controller.apply_settings(&VirtualPttSettings {
            enabled: true,
            hotkey: crate::config::Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "F13".to_string(),
                enabled: true,
            },
            release_delay_ms: 0,
        });

        let lease = controller.acquire();
        drop(lease);
        assert!(controller.state_dto().unreleased_keys);

        // Смена комбинации на F14 и ручное удержание: старый долг жив.
        controller.apply_settings(&settings(true, "F14", 0));
        controller.set_manual_hold(true).unwrap();
        assert!(controller.state_dto().pressed);
        assert!(controller.state_dto().unreleased_keys);
        controller.set_manual_hold(false).unwrap();

        // Ручное отпускание F14 тоже провалилось — его клавиша добавлена к
        // долгу без затирания Ctrl+F13.
        assert!(controller.state_dto().unreleased_keys);

        sink.fail_releases_from.store(usize::MAX, Ordering::SeqCst);
        controller.release_all_for_shutdown();

        let state = controller.state_dto();
        assert!(!state.unreleased_keys);
        assert!(!state.pressed);
        let debt_release = sink
            .releases()
            .last()
            .cloned()
            .expect("shutdown must attempt the debt release");
        assert_eq!(
            debt_release,
            vec![0x7D, 0x7C, 0x11],
            "F14, F13 and Ctrl released together, no duplicates"
        );
    }

    // ── Shutdown ──

    #[test]
    fn release_all_for_shutdown_releases_despite_holders() {
        let sink = MockSink::new();
        let controller = enabled_with_key(&sink, "F13");
        controller.set_manual_hold(true).unwrap();
        let _lease = controller.acquire();
        assert!(controller.state_dto().pressed);

        controller.release_all_for_shutdown();
        assert_eq!(sink.releases().len(), 1);
        assert!(!controller.state_dto().pressed);
        assert_eq!(controller.state_dto().active_sources, 0);
        assert!(!controller.state_dto().manual_hold);
    }

    // ── Marker ──

    #[test]
    fn ptt_extra_info_marker_matches_only_itself() {
        assert!(is_ptt_synthesized(PTT_EXTRA_INFO));
        assert!(!is_ptt_synthesized(0), "unset dwExtraInfo must pass");
        assert!(!is_ptt_synthesized(PTT_EXTRA_INFO.wrapping_add(1)));
        assert_ne!(PTT_EXTRA_INFO, 0);
    }
}

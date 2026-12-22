//! Recording hotkeys: the Rust session that watches keys on behalf of a panel.
//!
//! One session is recorded at a time. A session is started with a
//! [`RecordMode`] and an id, follows the key events the hook dispatcher feeds
//! into [`HotkeyRecorder::handle_key_for`], and reports what it keeps as a live
//! preview: every press before the first release emits a
//! [`RecorderEvent::Progress`] with the combination as it stands, the first
//! release latches that combination, and the release of the last recorded key
//! emits [`RecorderEvent::Completed`] and ends the session by itself. An
//! `Escape` pressed under the session, an explicit stop by id, or a session
//! that starts over it end it as
//! [`RecorderEvent::Cancelled`], keeping nothing. Every session ends exactly
//! once: whatever asks for its end again, and whatever arrives with a foreign
//! or closed id after it is over, changes nothing — the id decides, as in
//! the background-input sessions.
//!
//! The core is pure: no IPC, no threads, no hook of its own. The hook step
//! feeds it [`RawKeyEvent`]s and forwards the returned events; the
//! reconciler (see [`HotkeyRecorder::with_reconciler`]) is the seam that
//! lets the session check the held keys against the real keyboard state so
//! a `KEYUP` lost to UIPI or focus changes does not leave a ghost in the
//! combination.
//!
//! Key handling follows the recording rules of ROADMAP-151:
//!
//! * Keys held before the session (pre-held) are invisible: their repeats
//!   press nothing, their releases end nothing, and a repeat of a pre-held
//!   `Escape` cancels nothing. The first press of a key that was up when the
//!   session started works as usual.
//! * Modifiers take part as modifiers only: sides are tracked separately
//!   (Left Ctrl is not Right Ctrl while held) but collapse into the
//!   generic [`ModifierSet`] of the combination, and a modifier alone never
//!   completes a recording — a modifiers-only press-and-release leaves the
//!   session open and saves nothing. In the unrestricted intercept panel the
//!   sided modifier keys are themselves the admissible single keys
//!   (`VK_A0`..`VK_A5`, `VK_5B`, `VK_5C`, as the DOM path records them); the
//!   restricted panel has no names for them.
//! * NumPad keys are recognized under both Num Lock states, and a lock
//!   toggled under a held key does not lose it: the key comes up under the
//!   other code and still ends the session with what went down.
//! * NumPad Enter is told apart from Enter by the extended bit and is
//!   rejected: it joins nothing, saves nothing and is not an error.
//! * A key the destination storage cannot hold (per mode — see
//!   [`PhysicalKey::chord_name`] and [`PhysicalKey::intercept_name`]) is
//!   ignored, so an unrepresentable key never ends up in a saved binding.

// The pure core plus the runtime that wires it to the hook and the IPC: the
// runtime lives in `runtime`, the key classification in `keys`.
pub mod keys;
pub mod runtime;

use std::collections::HashSet;
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::soundpanel::intercept;

use keys::{classify, ClassifiedKey, ModSide, ModifierKind, PhysicalKey, RawKeyEvent};

/// The id of a recording session: what every call about a session goes by.
/// A stale id — one that was replaced, ended by its keys, cancelled or
/// never existed — ends and changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SessionId(u64);

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// What a session records for: a combination of modifiers and one main key
/// (the global-hotkey panels, Lab, OCR, background input), or a single key
/// from the admissible set of the intercept panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordMode {
    /// Modifiers + one main key from the global-hotkey storage
    /// (`parse_key_code` of `config/hotkeys.rs`).
    Chord,
    /// One key, only from the admissible set of the intercept panel; with
    /// `allow_any_key`, any keyboard virtual-key code in the panel's range.
    Intercept { allow_any_key: bool },
}

/// A main key the recording keeps: the canonical name of the destination
/// storage, the physical key behind it, and the virtual-key code the hook
/// reported (translated when Num Lock was off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedKey {
    /// The name the destination storage holds: `parse_key_code` names in
    /// chord mode, the intercept panel's canonical (or `VK_XX`) names in
    /// intercept mode.
    pub name: String,
    /// The physical key, the same under both Num Lock states.
    pub physical: PhysicalKey,
    /// The virtual-key code as the hook reported it for this press.
    pub vk: u32,
    /// The extended bit as the hook reported it for this press.
    pub extended: bool,
}

/// The combination a recording keeps, as the app's storages hold it:
/// generic modifiers (the sides collapsed) and one main key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedCombo {
    pub modifiers: keys::ModifierSet,
    /// `None` while only modifiers are held: a modifiers-only press never
    /// completes a recording.
    pub key: Option<RecordedKey>,
}

/// What a session reports to the panel: the live preview of the combination,
/// and the one final report of how it ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecorderEvent {
    /// The combination as it stands: every press before the first release
    /// reports.
    Progress {
        session: SessionId,
        combo: CapturedCombo,
    },
    /// The last recorded key came up: the session is over and keeps the
    /// latched combination.
    Completed {
        session: SessionId,
        combo: CapturedCombo,
    },
    /// The session was given up — an `Escape` under it, a stop by id, or a
    /// session that started over it —
    /// and keeps nothing.
    Cancelled { session: SessionId },
}

/// What [`HotkeyRecorder::start`] returns: the id of the session that runs,
/// and the reports that went out because of the start — the cancellation of
/// the session that was replaced, if there was one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedSession {
    pub id: SessionId,
    pub events: Vec<RecorderEvent>,
}

/// A key the session tracks as held: a modifier of a side, or a plain key.
/// The identity is the physical key, so a NumPad key held under a Num Lock
/// toggle stays the same key on the way up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackedKey {
    Mod(ModifierKind, ModSide),
    Key(PhysicalKey),
}

/// The role a classified key plays in the recording that runs: a modifier
/// of the combination (chord only), or a candidate for the single main key
/// with the name of the destination storage already resolved.
#[derive(Debug, Clone)]
enum Role {
    Modifier(ModifierKind, ModSide),
    Main { physical: PhysicalKey, name: String },
}

impl TrackedKey {
    /// The virtual-key codes the key can be down under: its own and, for a
    /// NumPad key, the one of its other Num Lock state.
    fn virtual_keys(self) -> Vec<u32> {
        use keys::vk;
        match self {
            TrackedKey::Mod(ModifierKind::Shift, ModSide::Left) => vec![vk::LSHIFT],
            TrackedKey::Mod(ModifierKind::Shift, ModSide::Right) => vec![vk::RSHIFT],
            TrackedKey::Mod(ModifierKind::Ctrl, ModSide::Left) => vec![vk::LCONTROL],
            TrackedKey::Mod(ModifierKind::Ctrl, ModSide::Right) => vec![vk::RCONTROL],
            TrackedKey::Mod(ModifierKind::Alt, ModSide::Left) => vec![vk::LMENU],
            TrackedKey::Mod(ModifierKind::Alt, ModSide::Right) => vec![vk::RMENU],
            TrackedKey::Mod(ModifierKind::Win, ModSide::Left) => vec![vk::LWIN],
            TrackedKey::Mod(ModifierKind::Win, ModSide::Right) => vec![vk::RWIN],
            TrackedKey::Key(key) => key.virtual_keys(),
        }
    }
}

/// The session that runs.
struct ActiveSession {
    id: SessionId,
    mode: RecordMode,
    /// The keys the session saw go down, in the order they went down.
    held: Vec<TrackedKey>,
    /// Whether a key has come up since the last press: the combination is
    /// latched as it stands, and keys pressed afterwards are not the
    /// recording's.
    latched: bool,
    /// The combination as the last press before the first release left it.
    combo: CapturedCombo,
    /// The raw virtual-key codes the keyboard already held when the session
    /// started: their auto-repeats press nothing, and a release takes a code
    /// out so that a genuine press of the same code later works as usual.
    preheld: HashSet<u32>,
}

impl ActiveSession {
    /// Whether the key is among the held ones.
    fn holds(&self, tracked: TrackedKey) -> bool {
        self.held.contains(&tracked)
    }

    /// Drops the held keys the OS no longer reports as down, so a KEYUP
    /// lost to UIPI or a focus change does not leave a ghost in the
    /// combination. The key of the event being processed is left alone: the
    /// hook saw it, the OS state may lag. The preview follows while the
    /// combination is not latched yet.
    fn prune_lost_keys(&mut self, reconciler: &IsKeyDown, keep: TrackedKey) {
        let before = self.held.len();
        self.held.retain(|&tracked| {
            tracked == keep || tracked.virtual_keys().iter().any(|&vk| reconciler(vk))
        });
        if self.held.len() != before && !self.latched {
            self.sync_preview();
        }
    }

    /// Rebuilds the preview from what is held: the sides collapse into the
    /// generic modifiers, and a main key that is no longer held leaves the
    /// preview.
    fn sync_preview(&mut self) {
        let sides: Vec<(ModifierKind, ModSide)> = self
            .held
            .iter()
            .filter_map(|tracked| match tracked {
                TrackedKey::Mod(kind, side) => Some((*kind, *side)),
                TrackedKey::Key(_) => None,
            })
            .collect();
        self.combo.modifiers = keys::ModifierSet::from_sides(&sides);
        if let Some(key) = &self.combo.key {
            let physical = key.physical;
            if !self.holds(TrackedKey::Key(physical)) {
                self.combo.key = None;
            }
        }
    }

    /// Ends the session when the last held key came up: a combination with a
    /// main key completes and the session is over, a modifiers-only press
    /// keeps nothing and leaves the session open and fresh for the next
    /// press.
    fn finalize_if_empty(&mut self, events: &mut Vec<RecorderEvent>) -> bool {
        if !self.held.is_empty() {
            return false;
        }
        if let Some(key) = self.combo.key.take() {
            let combo = CapturedCombo {
                modifiers: self.combo.modifiers,
                key: Some(key),
            };
            events.push(RecorderEvent::Completed {
                session: self.id,
                combo,
            });
            return true;
        }
        self.latched = false;
        self.combo.modifiers = keys::ModifierSet::default();
        false
    }

    /// Feeds one key event. Returns the reports the event produced: the
    /// session is over when the last report is a `Completed` or a
    /// `Cancelled`.
    fn handle(
        &mut self,
        event: &RawKeyEvent,
        reconciler: Option<&IsKeyDown>,
    ) -> Vec<RecorderEvent> {
        let mut events = Vec::new();
        let Some(classified) = classify(event.vk, event.extended) else {
            return events;
        };

        // A down of a code the keyboard already held when the session
        // started is the auto-repeat of a pre-held key: it presses nothing.
        if event.down && self.preheld.contains(&event.vk) {
            return events;
        }
        // A release takes the code out of the pre-held set, so that a
        // genuine press of the same code later counts as one.
        if !event.down {
            self.preheld.remove(&event.vk);
        }

        // The role the key plays in the recording: a modifier of the
        // combination (chord only) or a candidate for the single main key,
        // with the name of the destination storage resolved. A key the
        // storage cannot hold is not the recording's: it neither joins nor
        // saves.
        let role = match classified {
            ClassifiedKey::NumpadEnter => {
                // Told apart from Enter by the extended bit and rejected:
                // no binding can hold it, so it joins nothing and saves
                // nothing.
                return events;
            }
            ClassifiedKey::Modifier(kind, side) => match self.mode {
                RecordMode::Chord => Role::Modifier(kind, side),
                RecordMode::Intercept { allow_any_key } => {
                    // As the DOM path resolves it: the sided modifier keys
                    // are admissible single keys of the unrestricted panel
                    // only; the restricted panel has no names for them.
                    match intercept::vk_to_name_for_mode(event.vk, allow_any_key) {
                        Some(name) => Role::Main {
                            physical: PhysicalKey::Other(event.vk),
                            name,
                        },
                        None => return events,
                    }
                }
            },
            ClassifiedKey::Key(physical) => {
                // Escape is what cancels a recording with, and no part of
                // one: only a fresh press does — a repeat of an Escape held
                // before the session changes nothing, and cancels nothing.
                if physical == PhysicalKey::Escape {
                    if event.down {
                        events.push(RecorderEvent::Cancelled { session: self.id });
                    }
                    return events;
                }
                let name = match self.mode {
                    RecordMode::Chord => physical.chord_name().map(str::to_owned),
                    RecordMode::Intercept { allow_any_key } => {
                        physical.intercept_name(event.vk, allow_any_key)
                    }
                };
                match name {
                    Some(name) => Role::Main { physical, name },
                    None => return events,
                }
            }
        };
        let tracked = match &role {
            Role::Modifier(kind, side) => TrackedKey::Mod(*kind, *side),
            Role::Main { physical, .. } => TrackedKey::Key(*physical),
        };

        if let Some(reconciler) = reconciler {
            self.prune_lost_keys(reconciler, tracked);
        }

        if event.down {
            // The combination is latched, or the main key is taken: keys
            // pressed now are held no longer than their own release and
            // never join the recording.
            if self.latched || (matches!(role, Role::Main { .. }) && self.combo.key.is_some()) {
                return events;
            }
            if self.holds(tracked) {
                // Windows repeats the keydown of a held key: only the first
                // is a press.
                return events;
            }
            self.held.push(tracked);
            match role {
                Role::Modifier(kind, _) => {
                    self.combo.modifiers.set(kind);
                }
                Role::Main { physical, name } => {
                    self.combo.key = Some(RecordedKey {
                        name,
                        physical,
                        vk: event.vk,
                        extended: event.extended,
                    });
                }
            }
            events.push(RecorderEvent::Progress {
                session: self.id,
                combo: self.combo.clone(),
            });
            return events;
        }

        // A release of a key the session never saw go down — held before it
        // started, or not the recording's — ends nothing and starts
        // nothing.
        if !self.holds(tracked) {
            return events;
        }
        let index = self
            .held
            .iter()
            .position(|&held| held == tracked)
            .expect("the held key is present");
        self.held.remove(index);
        // The first release latches the combination as the last press left
        // it; the last one ends the session.
        self.latched = true;
        if self.finalize_if_empty(&mut events) {
            return events;
        }
        events
    }
}

/// Whether a virtual-key code is down in the OS right now. The seam the hook
/// step fills with `GetAsyncKeyState`; the tests fill it with a table.
pub type IsKeyDown = dyn Fn(u32) -> bool + Send + Sync;

/// The recording session: one at a time, replaced by the next one, ended
/// exactly once. Pure core — the hook step feeds it events and forwards the
/// returned reports.
pub struct HotkeyRecorder {
    inner: Mutex<RecorderInner>,
}

struct RecorderInner {
    session: Option<ActiveSession>,
    next_id: u64,
    reconciler: Option<Box<IsKeyDown>>,
}

impl Default for HotkeyRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl HotkeyRecorder {
    /// A recorder without the keyboard-state reconciler. Sessions work, but
    /// a KEYUP lost to UIPI or a focus change leaves a ghost in the
    /// combination, and keys held before a session are not recognized as
    /// pre-held. The hook step should prefer [`Self::with_reconciler`].
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(RecorderInner {
                session: None,
                next_id: 1,
                reconciler: None,
            }),
        }
    }

    /// A recorder whose sessions check the held keys against the real
    /// keyboard state at every event, so a lost KEYUP does not leave a ghost
    /// and the keys held before a session are recognized as pre-held.
    pub fn with_reconciler(is_key_down: impl Fn(u32) -> bool + Send + Sync + 'static) -> Self {
        Self {
            inner: Mutex::new(RecorderInner {
                session: None,
                next_id: 1,
                reconciler: Some(Box::new(is_key_down)),
            }),
        }
    }

    /// Starts a session and returns its id. The session that was running, if
    /// any, is replaced and reports itself as cancelled exactly once — in
    /// `events` of the result, so the caller forwards it even when it holds
    /// no id of the replaced session.
    pub fn start(&self, mode: RecordMode) -> StartedSession {
        let mut inner = self.lock();
        let events = Self::end(|_| true, &mut inner);
        let id = SessionId(inner.next_id);
        inner.next_id += 1;
        let mut preheld = HashSet::new();
        if let Some(reconciler) = inner.reconciler.as_deref() {
            // Whatever the keyboard holds now is pre-held for this session:
            // its auto-repeats press nothing, and a repeat of a held Escape
            // cancels nothing.
            for vk in 1..=0xFE_u32 {
                if reconciler(vk) {
                    preheld.insert(vk);
                }
            }
        }
        inner.session = Some(ActiveSession {
            id,
            mode,
            held: Vec::new(),
            latched: false,
            combo: CapturedCombo::default(),
            preheld,
        });
        StartedSession { id, events }
    }

    /// Cancels the session with this id: it keeps nothing and reports itself
    /// as cancelled exactly once. A foreign, replaced or already closed id
    /// ends nothing and reports nothing.
    pub fn cancel(&self, id: SessionId) -> Vec<RecorderEvent> {
        let mut inner = self.lock();
        Self::end(|session| session.id == id, &mut inner)
    }

    /// Feeds one key event into the session with this id, and only into it.
    /// The worker of a session answers for its own id: after the session was
    /// replaced or ended, its last queued events change nothing instead of
    /// pouring into the session that runs now.
    pub fn handle_key_for(&self, id: SessionId, event: RawKeyEvent) -> Vec<RecorderEvent> {
        let mut inner = self.lock();
        Self::feed(&mut inner, id, &event)
    }

    /// Feeds one event into the session that runs, only when it is the
    /// expected one. A `Completed` or `Cancelled` last report leaves the
    /// session ended; a `Progress` puts it back.
    fn feed(
        inner: &mut RecorderInner,
        expected: SessionId,
        event: &RawKeyEvent,
    ) -> Vec<RecorderEvent> {
        let Some(mut session) = inner.session.take() else {
            return Vec::new();
        };
        if session.id != expected {
            inner.session = Some(session);
            return Vec::new();
        }
        let events = session.handle(event, inner.reconciler.as_deref());
        if events
            .last()
            .is_some_and(|event| !matches!(event, RecorderEvent::Progress { .. }))
        {
            // The session is over by itself — completed or cancelled: its
            // keys, whatever comes after, are no session's.
            return events;
        }
        inner.session = Some(session);
        events
    }

    /// The id of the session that runs, if there is one.
    pub fn active_session(&self) -> Option<SessionId> {
        self.lock().session.as_ref().map(|session| session.id)
    }

    /// Ends the session `which` asks for, reporting it as cancelled. An
    /// empty result when there was no such session, so that what ends a
    /// session again ends nothing.
    fn end(
        which: impl FnOnce(&ActiveSession) -> bool,
        inner: &mut RecorderInner,
    ) -> Vec<RecorderEvent> {
        let Some(session) = inner.session.as_ref().filter(|session| which(session)) else {
            return Vec::new();
        };
        let event = RecorderEvent::Cancelled {
            session: session.id,
        };
        inner.session = None;
        vec![event]
    }

    fn lock(&self) -> MutexGuard<'_, RecorderInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::keys;
    use super::keys::vk;

    use super::*;

    /// A recorder whose OS says nothing is down: no reconciliation, no
    /// pre-held keys.
    fn recorder() -> HotkeyRecorder {
        HotkeyRecorder::new()
    }

    fn key(vk_code: u32, down: bool) -> RawKeyEvent {
        RawKeyEvent {
            vk: vk_code,
            scan_code: 0,
            extended: false,
            down,
        }
    }

    fn key_extended(vk_code: u32, down: bool) -> RawKeyEvent {
        RawKeyEvent {
            vk: vk_code,
            scan_code: 0,
            extended: true,
            down,
        }
    }

    fn combo_of(modifiers: keys::ModifierSet, key: Option<RecordedKey>) -> CapturedCombo {
        CapturedCombo { modifiers, key }
    }

    fn mods(ctrl: bool, alt: bool, shift: bool, win: bool) -> keys::ModifierSet {
        keys::ModifierSet {
            ctrl,
            alt,
            shift,
            win,
        }
    }

    fn named(physical: PhysicalKey, name: &str, vk_code: u32, extended: bool) -> RecordedKey {
        RecordedKey {
            name: name.to_owned(),
            physical,
            vk: vk_code,
            extended,
        }
    }

    #[test]
    fn a_session_reports_the_build_up_and_completes_once() {
        let recorder = recorder();
        let started = recorder.start(RecordMode::Chord);
        let id = started.id;
        assert!(started.events.is_empty());
        assert_eq!(recorder.active_session(), Some(id));

        assert_eq!(
            recorder.handle_key_for(id, key(vk::LCONTROL, true)),
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(mods(true, false, false, false), None),
            }]
        );
        assert_eq!(
            recorder.handle_key_for(id, key(0x74, true)), // F5
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(
                    mods(true, false, false, false),
                    Some(named(PhysicalKey::Function(5), "F5", 0x74, false)),
                ),
            }]
        );

        // The last key that comes up ends the session by itself, with the
        // whole combination, exactly once.
        recorder.handle_key_for(id, key(0x74, false));
        assert_eq!(
            recorder.handle_key_for(id, key(vk::LCONTROL, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(true, false, false, false),
                    Some(named(PhysicalKey::Function(5), "F5", 0x74, false)),
                ),
            }]
        );
        assert_eq!(recorder.active_session(), None);

        // Over: nothing brings it back, nothing reports again.
        assert!(recorder.handle_key_for(id, key(0x74, true)).is_empty());
        assert!(recorder.cancel(id).is_empty());
        assert_eq!(recorder.start(RecordMode::Chord).id, SessionId(2));
    }

    #[test]
    fn an_auto_repeat_of_a_held_key_reports_nothing() {
        let recorder = recorder();
        let id = recorder.start(RecordMode::Chord).id;
        recorder.handle_key_for(id, key(0x74, true));

        recorder.handle_key_for(id, key(0x74, true));
        recorder.handle_key_for(id, key(0x74, true));
        assert_eq!(
            recorder.handle_key_for(id, key(0x74, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Function(5), "F5", 0x74, false)),
                ),
            }]
        );
        assert_eq!(recorder.active_session(), None);
    }

    #[test]
    fn keys_held_before_the_session_press_nothing_and_end_nothing() {
        // The OS holds F5 when the session starts: its auto-repeat presses
        // nothing, its release ends nothing, and the session stays open for
        // the press that follows.
        let down_keys = [0x74_u32];
        let recorder = HotkeyRecorder::with_reconciler(move |vk_code| down_keys.contains(&vk_code));
        let id = recorder.start(RecordMode::Chord).id;

        assert!(recorder.handle_key_for(id, key(0x74, true)).is_empty());
        assert!(recorder.handle_key_for(id, key(0x74, false)).is_empty());
        assert_eq!(recorder.active_session(), Some(id));

        // The press that follows records as usual, without the pre-held key.
        assert_eq!(
            recorder.handle_key_for(id, key(vk::LCONTROL, true)),
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(mods(true, false, false, false), None),
            }]
        );
        // The release of a modifier-only press ends nothing and saves
        // nothing; the session is fresh after it.
        recorder.handle_key_for(id, key(vk::LCONTROL, false));
        assert_eq!(recorder.active_session(), Some(id));
        assert_eq!(
            recorder.handle_key_for(id, key(0x74, true)),
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Function(5), "F5", 0x74, false)),
                ),
            }]
        );
    }

    #[test]
    fn a_repeat_of_an_escape_held_before_the_session_cancels_nothing() {
        let down_keys = [vk::ESCAPE];
        let recorder = HotkeyRecorder::with_reconciler(move |vk_code| down_keys.contains(&vk_code));
        let id = recorder.start(RecordMode::Chord).id;

        recorder.handle_key_for(id, key(vk::ESCAPE, true));
        recorder.handle_key_for(id, key(vk::ESCAPE, true));
        recorder.handle_key_for(id, key(vk::ESCAPE, false));
        assert_eq!(recorder.active_session(), Some(id));

        // The key was released: the next press is a fresh one, and it
        // cancels.
        assert_eq!(
            recorder.handle_key_for(id, key(vk::ESCAPE, true)),
            vec![RecorderEvent::Cancelled { session: id }]
        );
        assert_eq!(recorder.active_session(), None);
    }

    #[test]
    fn a_fresh_escape_press_cancels_exactly_once() {
        let recorder = recorder();
        let id = recorder.start(RecordMode::Chord).id;
        recorder.handle_key_for(id, key(vk::LCONTROL, true));

        assert_eq!(
            recorder.handle_key_for(id, key(vk::ESCAPE, true)),
            vec![RecorderEvent::Cancelled { session: id }]
        );
        assert_eq!(recorder.active_session(), None);

        // Whatever asks for its end after — another Escape, its release, the
        // keys it held coming up, a stop by id — reports nothing.
        assert!(recorder
            .handle_key_for(id, key(vk::ESCAPE, true))
            .is_empty());
        assert!(recorder
            .handle_key_for(id, key(vk::ESCAPE, false))
            .is_empty());
        assert!(recorder
            .handle_key_for(id, key(vk::LCONTROL, false))
            .is_empty());
        assert!(recorder.cancel(id).is_empty());
    }

    #[test]
    fn a_session_that_starts_replaces_the_previous_one_exactly_once() {
        let recorder = recorder();
        let first = recorder.start(RecordMode::Chord).id;
        recorder.handle_key_for(first, key(0x74, true));

        let second = recorder.start(RecordMode::Intercept {
            allow_any_key: false,
        });
        assert_eq!(
            second.events,
            vec![RecorderEvent::Cancelled { session: first }]
        );
        assert_ne!(first, second.id);
        assert!(
            recorder.cancel(first).is_empty(),
            "a replaced id ends nothing"
        );

        // The keys go to the session that runs.
        assert_eq!(
            recorder.handle_key_for(second.id, key(0x65, true)), // NUMPAD5
            vec![RecorderEvent::Progress {
                session: second.id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(
                        PhysicalKey::Numpad(keys::NumpadKey::N5),
                        "NUMPAD5",
                        0x65,
                        false
                    )),
                ),
            }]
        );
        assert_eq!(
            recorder.cancel(second.id),
            vec![RecorderEvent::Cancelled { session: second.id }]
        );
        assert!(recorder.cancel(second.id).is_empty());
    }

    #[test]
    fn a_foreign_or_closed_id_changes_nothing() {
        let recorder = recorder();
        let id = recorder.start(RecordMode::Chord).id;
        let foreign = SessionId(9999);

        assert!(recorder.cancel(foreign).is_empty());
        assert_eq!(recorder.active_session(), Some(id));

        recorder.handle_key_for(id, key(0x74, true));
        recorder.handle_key_for(id, key(0x74, false));
        assert_eq!(recorder.active_session(), None);
        assert!(recorder.cancel(id).is_empty());
        assert!(recorder.cancel(foreign).is_empty());
        assert!(recorder.handle_key_for(id, key(0x74, true)).is_empty());
    }

    #[test]
    fn the_first_release_latches_and_extra_keys_join_nothing() {
        let recorder = recorder();
        let id = recorder.start(RecordMode::Chord).id;
        recorder.handle_key_for(id, key(vk::LCONTROL, true));
        recorder.handle_key_for(id, key(0x74, true)); // F5 is the main key

        // F5 comes up first: the combination is latched as it stood. An
        // extra key pressed afterwards is not the recording's, whatever it
        // does, and the session ends with the recorded keys alone.
        recorder.handle_key_for(id, key(0x74, false));
        assert!(recorder.handle_key_for(id, key(0x41, true)).is_empty()); // A
        assert!(recorder.handle_key_for(id, key(0x41, false)).is_empty());
        assert!(recorder
            .handle_key_for(id, key(vk::RSHIFT, true))
            .is_empty());
        recorder.handle_key_for(id, key(vk::RSHIFT, false));
        assert_eq!(
            recorder.handle_key_for(id, key(vk::LCONTROL, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(true, false, false, false),
                    Some(named(PhysicalKey::Function(5), "F5", 0x74, false)),
                ),
            }]
        );
    }

    #[test]
    fn the_release_order_does_not_change_what_the_recording_keeps() {
        // Ctrl+F5 with Ctrl let go before F5: what the recording keeps is
        // the combination as the last press left it.
        let recorder = recorder();
        let id = recorder.start(RecordMode::Chord).id;
        recorder.handle_key_for(id, key(vk::LCONTROL, true));
        recorder.handle_key_for(id, key(0x74, true));
        recorder.handle_key_for(id, key(vk::LCONTROL, false));
        assert_eq!(recorder.active_session(), Some(id), "F5 is still held");
        assert_eq!(
            recorder.handle_key_for(id, key(0x74, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(true, false, false, false),
                    Some(named(PhysicalKey::Function(5), "F5", 0x74, false)),
                ),
            }]
        );
    }

    #[test]
    fn modifiers_alone_never_complete_and_save_nothing() {
        let recorder = recorder();
        let id = recorder.start(RecordMode::Chord).id;
        recorder.handle_key_for(id, key(vk::LCONTROL, true));
        recorder.handle_key_for(id, key(vk::LMENU, true));
        assert!(recorder
            .handle_key_for(id, key(vk::LCONTROL, false))
            .is_empty());
        assert!(recorder
            .handle_key_for(id, key(vk::LMENU, false))
            .is_empty());
        assert_eq!(recorder.active_session(), Some(id), "nothing was pressed");

        // The session is fresh: the next press keeps no stale modifiers.
        assert_eq!(
            recorder.handle_key_for(id, key(0x41, true)), // A
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Letter('A'), "A", 0x41, false)),
                ),
            }]
        );
        assert_eq!(
            recorder.handle_key_for(id, key(0x41, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Letter('A'), "A", 0x41, false)),
                ),
            }]
        );
    }

    #[test]
    fn modifier_sides_are_tracked_apart_and_collapse_in_the_dto() {
        let recorder = recorder();
        let id = recorder.start(RecordMode::Chord).id;
        recorder.handle_key_for(id, key(vk::RSHIFT, true)); // Right Shift
        assert_eq!(
            recorder.handle_key_for(id, key_extended(vk::RCONTROL, true)), // Right Ctrl
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(mods(true, false, true, false), None),
            }]
        );

        // The sides come up in either order: modifiers alone complete
        // nothing and keep nothing.
        recorder.handle_key_for(id, key_extended(vk::RCONTROL, false));
        assert!(recorder
            .handle_key_for(id, key(vk::RSHIFT, false))
            .is_empty());
        assert_eq!(recorder.active_session(), Some(id));

        // The session is fresh: the next press keeps no stale modifiers.
        recorder.handle_key_for(id, key(0x74, true)); // F5
        assert_eq!(
            recorder.handle_key_for(id, key(0x74, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Function(5), "F5", 0x74, false)),
                ),
            }]
        );
    }

    #[test]
    fn a_numpad_key_survives_a_num_lock_toggle_under_it() {
        let recorder = recorder();
        let id = recorder.start(RecordMode::Chord).id;
        assert_eq!(
            recorder.handle_key_for(id, key(0x61, true)), // Numpad 1, Num Lock on
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(
                        PhysicalKey::Numpad(keys::NumpadKey::N1),
                        "NUMPAD1",
                        0x61,
                        false
                    )),
                ),
            }]
        );

        // Num Lock toggles under the key: a lock the chord storage cannot
        // hold joins nothing.
        assert!(recorder
            .handle_key_for(id, key(vk::NUMLOCK, true))
            .is_empty());
        assert!(recorder
            .handle_key_for(id, key(vk::NUMLOCK, false))
            .is_empty());

        // The key comes up as End and still ends the session with what went
        // down.
        assert_eq!(
            recorder.handle_key_for(id, key(vk::END, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(
                        PhysicalKey::Numpad(keys::NumpadKey::N1),
                        "NUMPAD1",
                        0x61,
                        false
                    )),
                ),
            }]
        );
    }

    #[test]
    fn a_numpad_key_pressed_with_num_lock_off_records_the_physical_key() {
        let recorder = recorder();
        let id = recorder.start(RecordMode::Chord).id;
        assert_eq!(
            recorder.handle_key_for(id, key(vk::END, true)), // Numpad 1, Num Lock off
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(
                        PhysicalKey::Numpad(keys::NumpadKey::N1),
                        "NUMPAD1",
                        vk::END,
                        false
                    )),
                ),
            }]
        );

        // Num Lock switched on under the key, and it comes up as Numpad 1:
        // the same physical key ends the session.
        recorder.handle_key_for(id, key(vk::NUMLOCK, true));
        recorder.handle_key_for(id, key(vk::NUMLOCK, false));
        assert_eq!(
            recorder.handle_key_for(id, key(0x61, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(
                        PhysicalKey::Numpad(keys::NumpadKey::N1),
                        "NUMPAD1",
                        vk::END,
                        false
                    )),
                ),
            }]
        );
    }

    #[test]
    fn numpad_enter_is_rejected_in_every_mode() {
        for mode in [
            RecordMode::Chord,
            RecordMode::Intercept {
                allow_any_key: false,
            },
            RecordMode::Intercept {
                allow_any_key: true,
            },
        ] {
            let recorder = recorder();
            let id = recorder.start(mode).id;
            assert!(
                recorder
                    .handle_key_for(id, key_extended(vk::RETURN, true))
                    .is_empty(),
                "{mode:?}: the press of Numpad Enter records nothing"
            );
            assert!(
                recorder
                    .handle_key_for(id, key_extended(vk::RETURN, false))
                    .is_empty(),
                "{mode:?}: its release ends nothing"
            );
            assert_eq!(
                recorder.active_session(),
                Some(id),
                "{mode:?}: the session is open for the next key"
            );
        }
    }

    #[test]
    fn enter_as_a_chord_main_key_is_ordinary_enter() {
        let recorder = recorder();
        let id = recorder.start(RecordMode::Chord).id;
        assert_eq!(
            recorder.handle_key_for(id, key(vk::RETURN, true)),
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Enter, "ENTER", vk::RETURN, false)),
                ),
            }]
        );
        assert_eq!(
            recorder.handle_key_for(id, key(vk::RETURN, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Enter, "ENTER", vk::RETURN, false)),
                ),
            }]
        );
    }

    #[test]
    fn keys_the_chord_storage_cannot_hold_save_nothing() {
        let recorder = recorder();
        let id = recorder.start(RecordMode::Chord).id;

        // An OEM key, F13 beyond `parse_key_code`, a dedicated navigation
        // key and Num Lock: none of them joins, none of them saves.
        for down in [
            key(0xBA, true),              // ;:
            key(0x7C, true),              // F13
            key_extended(vk::HOME, true), // dedicated Home
            key(vk::NUMLOCK, true),
            key(vk::ESCAPE, false), // a release of nothing
        ] {
            assert!(recorder.handle_key_for(id, down).is_empty());
        }
        for up in [key(0xBA, false), key(0x7C, false), key(vk::HOME, false)] {
            assert!(recorder.handle_key_for(id, up).is_empty());
        }
        assert_eq!(recorder.active_session(), Some(id));

        // A storable key still records, and completes without the rest.
        recorder.handle_key_for(id, key(0x74, true));
        assert_eq!(
            recorder.handle_key_for(id, key(0x74, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Function(5), "F5", 0x74, false)),
                ),
            }]
        );
    }

    #[test]
    fn intercept_records_only_the_panels_keys_without_modifiers() {
        let recorder = recorder();
        let id = recorder
            .start(RecordMode::Intercept {
                allow_any_key: false,
            })
            .id;

        // Modifiers are not part of a single intercept key.
        assert!(recorder
            .handle_key_for(id, key(vk::LCONTROL, true))
            .is_empty());
        // A key the panel cannot hold records nothing.
        assert!(recorder.handle_key_for(id, key(0x41, true)).is_empty()); // A
        assert!(recorder.handle_key_for(id, key(0x41, false)).is_empty());
        // F24 is beyond the chord storage but inside the panel's set.
        assert_eq!(
            recorder.handle_key_for(id, key(vk::F24, true)),
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Function(24), "F24", vk::F24, false)),
                ),
            }]
        );
        assert_eq!(
            recorder.handle_key_for(id, key(vk::F24, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Function(24), "F24", vk::F24, false)),
                ),
            }]
        );
    }

    #[test]
    fn intercept_with_allow_any_key_records_vk_names_but_still_cancels_on_escape() {
        let recorder = recorder();
        let id = recorder
            .start(RecordMode::Intercept {
                allow_any_key: true,
            })
            .id;
        assert_eq!(
            recorder.handle_key_for(id, key(0x41, true)), // A
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Letter('A'), "VK_41", 0x41, false)),
                ),
            }]
        );

        // Escape cancels before it could ever be a key of the recording,
        // with the recorded key still held.
        assert_eq!(
            recorder.handle_key_for(id, key(vk::ESCAPE, true)),
            vec![RecorderEvent::Cancelled { session: id }]
        );
        assert_eq!(recorder.active_session(), None);
    }

    #[test]
    fn a_released_key_the_hook_lost_leaves_no_ghost() {
        // The fake OS: exactly these virtual-key codes are down right now.
        let down = Arc::new(Mutex::new(HashSet::<u32>::new()));
        let os = down.clone();
        let recorder = HotkeyRecorder::with_reconciler(move |vk_code| {
            os.lock().expect("the fake OS locks").contains(&vk_code)
        });
        let id = recorder.start(RecordMode::Chord).id;

        // F5 goes down under the session, and the OS says so from here on.
        down.lock().expect("the fake OS locks").insert(0x74);
        assert_eq!(
            recorder.handle_key_for(id, key(0x74, true)),
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Function(5), "F5", 0x74, false)),
                ),
            }]
        );

        // Its KEYUP is lost to a focus change: the OS no longer holds F5.
        down.lock().expect("the fake OS locks").remove(&0x74);
        // Ctrl goes down: F5 is pruned out of the preview with it.
        down.lock().expect("the fake OS locks").insert(vk::LCONTROL);
        assert_eq!(
            recorder.handle_key_for(id, key(vk::LCONTROL, true)),
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(mods(true, false, false, false), None),
            }]
        );

        // A press records onto the clean state, and the late release of the
        // pruned key ends nothing.
        down.lock().expect("the fake OS locks").insert(0x41);
        recorder.handle_key_for(id, key(0x41, true)); // A becomes the main key
        recorder.handle_key_for(id, key(0x74, false));
        down.lock().expect("the fake OS locks").remove(&0x41);
        // A comes up while Ctrl is still held: the recording latches, and
        // the session ends with Ctrl.
        assert!(recorder.handle_key_for(id, key(0x41, false)).is_empty());
        down.lock()
            .expect("the fake OS locks")
            .remove(&vk::LCONTROL);
        assert_eq!(
            recorder.handle_key_for(id, key(vk::LCONTROL, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(true, false, false, false),
                    Some(named(PhysicalKey::Letter('A'), "A", 0x41, false)),
                ),
            }]
        );
    }

    #[test]
    fn a_numpad_key_records_its_locked_name_even_with_num_lock_off() {
        // The panel names a NumPad key by the physical key, as the DOM path
        // names it by the physical event.code: with Num Lock off the hook
        // reports the translated VK_END, and the recording keeps NUMPAD1.
        let recorder = recorder();
        let id = recorder
            .start(RecordMode::Intercept {
                allow_any_key: false,
            })
            .id;
        assert_eq!(
            recorder.handle_key_for(id, key(vk::END, true)), // Numpad 1, Num Lock off
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(
                        PhysicalKey::Numpad(keys::NumpadKey::N1),
                        "NUMPAD1",
                        vk::END,
                        false
                    )),
                ),
            }]
        );
        assert_eq!(
            recorder.handle_key_for(id, key(0x61, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(
                        PhysicalKey::Numpad(keys::NumpadKey::N1),
                        "NUMPAD1",
                        vk::END,
                        false
                    )),
                ),
            }]
        );
    }

    #[test]
    fn sided_modifiers_are_single_intercept_keys_only_in_the_unrestricted_mode() {
        let recorder = recorder();

        // Restricted: a sided modifier has no panel name, records nothing,
        // and is no modifier of the single key either.
        let restricted = recorder
            .start(RecordMode::Intercept {
                allow_any_key: false,
            })
            .id;
        assert!(recorder
            .handle_key_for(restricted, key_extended(vk::RCONTROL, true))
            .is_empty());
        assert!(recorder
            .handle_key_for(restricted, key_extended(vk::RCONTROL, false))
            .is_empty());
        assert_eq!(recorder.active_session(), Some(restricted));

        // Unrestricted: the sided modifiers are the admissible single keys,
        // the Win keys included — as the DOM path records them through its
        // sided-modifier table.
        let id = recorder
            .start(RecordMode::Intercept {
                allow_any_key: true,
            })
            .id;
        assert_eq!(
            recorder.handle_key_for(id, key_extended(vk::RCONTROL, true)), // Right Ctrl
            vec![RecorderEvent::Progress {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(
                        PhysicalKey::Other(vk::RCONTROL),
                        "VK_A3",
                        vk::RCONTROL,
                        true
                    )),
                ),
            }]
        );
        assert_eq!(
            recorder.handle_key_for(id, key_extended(vk::RCONTROL, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(
                        PhysicalKey::Other(vk::RCONTROL),
                        "VK_A3",
                        vk::RCONTROL,
                        true
                    )),
                ),
            }]
        );

        let id = recorder
            .start(RecordMode::Intercept {
                allow_any_key: true,
            })
            .id;
        recorder.handle_key_for(id, key(vk::LWIN, true));
        assert_eq!(
            recorder.handle_key_for(id, key(vk::LWIN, false)),
            vec![RecorderEvent::Completed {
                session: id,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(
                        PhysicalKey::Other(vk::LWIN),
                        "VK_5B",
                        vk::LWIN,
                        false
                    )),
                ),
            }]
        );
    }

    #[test]
    fn a_stale_worker_cannot_pour_its_events_into_the_session_that_runs() {
        let recorder = recorder();
        let first = recorder.start(RecordMode::Chord).id;
        recorder.handle_key_for(first, key(0x74, true)); // F5 held under the first session

        // A session starts over the first one while its worker still holds
        // queued events: those events change nothing, the session that runs
        // records only its own keys.
        let second = recorder.start(RecordMode::Chord).id;
        assert!(recorder.handle_key_for(first, key(0x74, false)).is_empty());
        assert_eq!(recorder.active_session(), Some(second));

        // The session that runs is fed through the same door, by its id.
        assert_eq!(
            recorder.handle_key_for(second, key(0x41, true)), // A
            vec![RecorderEvent::Progress {
                session: second,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Letter('A'), "A", 0x41, false)),
                ),
            }]
        );
        // The release of its own key completes it, once.
        assert_eq!(
            recorder.handle_key_for(second, key(0x41, false)),
            vec![RecorderEvent::Completed {
                session: second,
                combo: combo_of(
                    mods(false, false, false, false),
                    Some(named(PhysicalKey::Letter('A'), "A", 0x41, false)),
                ),
            }]
        );
        assert_eq!(recorder.active_session(), None);
    }

    #[test]
    fn the_dto_and_the_events_survive_a_serialization_roundtrip() {
        let combo = CapturedCombo {
            modifiers: mods(true, false, true, false),
            key: Some(named(
                PhysicalKey::Numpad(keys::NumpadKey::N5),
                "NUMPAD5",
                0x65,
                false,
            )),
        };
        let json = serde_json::to_value(&combo).expect("the combo serializes");
        assert_eq!(
            json,
            serde_json::json!({
                "modifiers": { "ctrl": true, "alt": false, "shift": true, "win": false },
                "key": {
                    "name": "NUMPAD5",
                    "physical": { "Numpad": "N5" },
                    "vk": 0x65,
                    "extended": false,
                },
            })
        );
        let back: CapturedCombo = serde_json::from_value(json).expect("the combo deserializes");
        assert_eq!(back, combo);

        let cancelled = RecorderEvent::Cancelled {
            session: SessionId(7),
        };
        let json = serde_json::to_value(&cancelled).expect("the event serializes");
        assert_eq!(json, serde_json::json!({ "Cancelled": { "session": 7 } }));
        let back: RecorderEvent = serde_json::from_value(json).expect("the event deserializes");
        assert_eq!(back, cancelled);
    }
}

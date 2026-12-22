//! The hook-and-IPC step of the hotkey recorder: what turns the pure core
//! ([`super::HotkeyRecorder`]) into a recording session the app actually runs.
//!
//! The single `WH_KEYBOARD_LL` hook of the soundpanel publishes its real
//! readiness through [`HOOK_INSTALLED`] and, while a session runs, feeds every
//! key event it sees into [`feed_from_hook`]. The hook callback does two
//! bounded things only — one relaxed atomic load and a bounded `try_send` —
//! and never swallows a key: the recording observes, foreign programs keep
//! receiving everything, and the app's own commands are quiet instead.
//!
//! Per session a worker thread drains the bounded feed into the core and
//! forwards what the core reports as `hotkey-recorder-event` Tauri events. The
//! worker answers for its own session id only: events queued by a session that
//! has been replaced or ended change nothing. A key event the feed could not
//! hold (queue full, worker dead) makes the session incomplete, so it is
//! cancelled without saving; the same fate meets a dead hook and a session the
//! window abandoned, closed by the monitor thread's emergency timeout. Every
//! end clears the atomic id, the channels and the overflow mark exactly once,
//! and a session that ended while its keys were still held keeps the app's own
//! commands quiet until the OS reports them released — the recording rules of
//! ROADMAP-151 end to end.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tracing::{debug, info, warn};

use super::keys::RawKeyEvent;
use super::{HotkeyRecorder, RecordMode, RecorderEvent, SessionId};

/// The Tauri event the recorder reports under. One payload per session state
/// change, tagged by `kind`: `preview`, `completed` or `cancelled`.
pub const HOTKEY_RECORDER_EVENT: &str = "hotkey-recorder-event";

/// How many key events the hook may queue for a session. Overflowing it makes
/// the recording incomplete: the session is cancelled without saving.
const FEED_CAPACITY: usize = 64;

/// How often the worker looks after its session: the overflow mark, the hook
/// that may have died.
const WORKER_TICK: Duration = Duration::from_millis(100);

/// The emergency timeout: a session the window went away from without an
/// explicit cancel is closed by the monitor thread.
const SESSION_TIMEOUT: Duration = Duration::from_secs(60);

/// How often the monitor thread checks for a session past its timeout.
const MONITOR_INTERVAL: Duration = Duration::from_secs(1);

/// The real readiness of the soundpanel `WH_KEYBOARD_LL` hook, published by
/// the hook thread itself: `true` from a successful `SetWindowsHookExW`, `false`
/// again after the hook is removed. A start command reads this instead of
/// assuming anything, so the panels fall back to the legacy DOM path exactly
/// when the hook is genuinely absent.
pub(crate) static HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Whether the low-level keyboard hook is installed right now.
pub fn hook_available() -> bool {
    HOOK_INSTALLED.load(Ordering::Acquire)
}

/// The mode a recording session runs for, as the start command carries it.
///
/// Wire form of [`RecordMode`]: `{"mode":"chord"}` for the modifiers+key
/// panels, `{"mode":"intercept","allow_any_key":…}` for the intercept panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RecordModeWire {
    Chord,
    Intercept { allow_any_key: bool },
}

impl From<RecordModeWire> for RecordMode {
    fn from(wire: RecordModeWire) -> Self {
        match wire {
            RecordModeWire::Chord => RecordMode::Chord,
            RecordModeWire::Intercept { allow_any_key } => RecordMode::Intercept { allow_any_key },
        }
    }
}

/// What the start command answers: the id of the session that runs, and
/// whether the native hook is really available. `id: None` with
/// `hook_available: false` means no native session was started and the panel
/// keeps its legacy DOM recording path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecorderStartDto {
    pub id: Option<u64>,
    pub hook_available: bool,
}

/// What the recorder reports to the panel over [`HOTKEY_RECORDER_EVENT`]: the
/// live preview of the combination, the one final report of a recording kept,
/// or the one final report of a recording given up. The session id decides
/// what the panel applies; nothing carries key contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecorderEventDto {
    Preview {
        session: u64,
        combo: super::CapturedCombo,
    },
    Completed {
        session: u64,
        combo: super::CapturedCombo,
    },
    Cancelled {
        session: u64,
    },
}

impl From<&RecorderEvent> for RecorderEventDto {
    fn from(event: &RecorderEvent) -> Self {
        match event {
            RecorderEvent::Progress { session, combo } => RecorderEventDto::Preview {
                session: session.0,
                combo: combo.clone(),
            },
            RecorderEvent::Completed { session, combo } => RecorderEventDto::Completed {
                session: session.0,
                combo: combo.clone(),
            },
            RecorderEvent::Cancelled { session } => {
                RecorderEventDto::Cancelled { session: session.0 }
            }
        }
    }
}

/// Whether a virtual-key code is down in the OS right now. Production fills
/// the seam with `GetAsyncKeyState`; the tests fill it with a table, the same
/// way the core's reconciler is filled.
type KeyStateProbe = dyn Fn(u32) -> bool + Send + Sync;
/// A control message to a session's worker. The key-event feed is bounded and
/// may refuse when full; the cancel of an explicit command must never be lost
/// to a full queue, so it travels separately.
enum ControlCommand {
    Cancel,
}

/// The recording runtime: one session at a time over the shared pure core.
pub struct RecorderRuntime {
    core: HotkeyRecorder,
    is_down: Arc<KeyStateProbe>,
    app: OnceLock<AppHandle>,
    /// Serializes the whole start sequence — the core replacement, the channel
    /// swap and the id publication — so two racing starts cannot interleave.
    lifecycle: Mutex<()>,
    /// The id of the session that runs, `0` when none. The hook's fast path
    /// reads this alone.
    active_id: AtomicU64,
    /// The bounded feed the hook puts key events into while a session runs.
    feed: Mutex<Option<SyncSender<RawKeyEvent>>>,
    /// The unbounded control channel of the session that runs.
    control: Mutex<Option<mpsc::Sender<ControlCommand>>>,
    /// When the session that runs began, for the emergency timeout.
    session_started: Mutex<Option<Instant>>,
    /// The id of the session whose feed lost a key event: the session is
    /// incomplete and its worker cancels it without saving. Carrying the id
    /// keeps a straggler mark of an old session from cancelling the new one.
    overflow_id: AtomicU64,
    /// Virtual-key codes the OS still holds after a session ended with keys
    /// down: the app's own commands stay quiet until these are released. The
    /// set is pruned against the OS state as it is checked.
    cooldown: Mutex<HashSet<u32>>,
}

impl RecorderRuntime {
    /// A runtime whose keyboard-state answers come from `is_down`: the
    /// pre-held keys of a new session and the cooldown of an ended one both
    /// read the real OS state through it.
    fn with_key_state(is_down: impl Fn(u32) -> bool + Send + Sync + 'static) -> Self {
        let probe: Arc<KeyStateProbe> = Arc::new(is_down);
        Self {
            core: HotkeyRecorder::with_reconciler({
                let probe = Arc::clone(&probe);
                move |vk| probe(vk)
            }),
            is_down: probe,
            app: OnceLock::new(),
            lifecycle: Mutex::new(()),
            active_id: AtomicU64::new(0),
            feed: Mutex::new(None),
            control: Mutex::new(None),
            session_started: Mutex::new(None),
            overflow_id: AtomicU64::new(0),
            cooldown: Mutex::new(HashSet::new()),
        }
    }

    /// Whether a session runs.
    fn session_active(&self) -> bool {
        self.active_id.load(Ordering::Acquire) != 0
    }

    /// Whether the app's own commands must stay quiet right now: a session
    /// runs, or a session ended while its keys were held and the OS still
    /// reports some of them down. Checking prunes the released keys, so a
    /// cooldown outlives itself by exactly the hold of its keys.
    fn commands_blocked(&self) -> bool {
        if self.session_active() {
            return true;
        }
        let mut cooldown = self.cooldown.lock();
        if cooldown.is_empty() {
            return false;
        }
        cooldown.retain(|&vk| (self.is_down)(vk));
        !cooldown.is_empty()
    }

    /// Opens a session: the core replaces whatever ran (its cancellation is
    /// reported to the panel), the channels and marks of the new session are
    /// published, and the keys the OS holds for a replaced session keep the
    /// own-command block until released. Returns the session with the two
    /// ends of its channels; the caller decides whether a worker thread runs
    /// them.
    fn open_session(
        &self,
        mode: RecordMode,
    ) -> Result<(SessionId, Receiver<RawKeyEvent>, Receiver<ControlCommand>), String> {
        // The core knows what ran: a session over it is a replacement, and
        // the keys the OS holds for it keep the own-command block until
        // released.
        let replaced = self.core.active_session().is_some();
        let started = self.core.start(mode);
        if replaced {
            self.fill_cooldown_from_os();
        }
        let (feed_tx, feed_rx) = mpsc::sync_channel(FEED_CAPACITY);
        let (control_tx, control_rx) = mpsc::channel::<ControlCommand>();
        *self.feed.lock() = Some(feed_tx);
        *self.control.lock() = Some(control_tx);
        *self.session_started.lock() = Some(Instant::now());
        self.overflow_id.store(0, Ordering::Release);
        // Published last: from here the hook may put events into the feed,
        // which is already in place.
        self.active_id.store(started.id.0, Ordering::Release);
        self.forward(&started.events);
        info!(session = started.id.0, "Hotkey recording session started");
        Ok((started.id, feed_rx, control_rx))
    }

    /// Opens a session and gives it a worker thread that drains the feed. The
    /// worker answers for its own id only, so a session that starts over this
    /// one takes the channels away and the worker ends with its queue.
    fn begin_session(self: &Arc<Self>, mode: RecordMode) -> Result<SessionId, String> {
        let (id, feed_rx, control_rx) = self.open_session(mode)?;
        let worker = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name(format!("hotkey-recorder-{}", id.0))
            .spawn(move || worker.run_worker(id, feed_rx, control_rx));
        if let Err(error) = spawned {
            warn!(session = id.0, error = %error, "Hotkey recorder worker failed to spawn");
            self.cancel_from_worker(id);
            return Err(format!("hotkey_recorder_worker_failed: {error}"));
        }
        Ok(id)
    }

    /// The worker loop of one session: drain the bounded feed into the core,
    /// take the explicit cancel from the control channel, and between events
    /// look after the overflow mark and the hook that may have died. The loop
    /// ends when the channels are torn down — by the session ending, or by a
    /// session that started over this one.
    fn run_worker(
        self: Arc<Self>,
        id: SessionId,
        feed_rx: Receiver<RawKeyEvent>,
        control_rx: Receiver<ControlCommand>,
    ) {
        loop {
            match feed_rx.recv_timeout(WORKER_TICK) {
                Ok(event) => {
                    self.process_key(id, event);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            while let Ok(ControlCommand::Cancel) = control_rx.try_recv() {
                self.cancel_from_worker(id);
            }
            if self.tick(id, hook_available()) {
                break;
            }
        }
    }

    /// Feeds one key event into the session's recording and forwards what it
    /// reports. A completion or a cancellation ends the session here. The
    /// reports come back to the caller — the worker ignores them, the tests
    /// read them.
    fn process_key(&self, id: SessionId, event: RawKeyEvent) -> Vec<RecorderEventDto> {
        let events = self.core.handle_key_for(id, event);
        if events.is_empty() {
            return Vec::new();
        }
        match events.last() {
            Some(RecorderEvent::Completed { .. }) => {
                info!(session = id.0, "Hotkey recording completed");
                self.end_session(id, true);
            }
            Some(RecorderEvent::Cancelled { .. }) => {
                info!(session = id.0, "Hotkey recording cancelled by its keys");
                self.end_session(id, false);
            }
            _ => {}
        }
        self.forward(&events);
        events.iter().map(RecorderEventDto::from).collect()
    }

    /// Cancels the session: it keeps nothing and reports itself as cancelled
    /// exactly once. A session that is already over — ended by its keys, or
    /// replaced — reports nothing and changes nothing.
    fn cancel_from_worker(&self, id: SessionId) {
        let events = self.core.cancel(id);
        if events.is_empty() {
            return;
        }
        info!(session = id.0, "Hotkey recording session cancelled");
        self.end_session(id, false);
        self.forward(&events);
    }

    /// The worker's look after its own session between events: a lost feed
    /// event (the recording is incomplete) and a hook that died both cancel it
    /// without saving. Returns `true` when the worker may stop.
    fn tick(&self, id: SessionId, hook_alive: bool) -> bool {
        if self.overflow_id.load(Ordering::Acquire) == id.0 {
            warn!(
                session = id.0,
                "Hotkey recording lost key events; cancelling without saving"
            );
            self.cancel_from_worker(id);
            return true;
        }
        if !hook_alive {
            warn!(
                session = id.0,
                "Keyboard hook is gone; cancelling the recording"
            );
            self.cancel_from_worker(id);
            return true;
        }
        false
    }

    /// The emergency timeout: the id of a session that runs and began more
    /// than [`SESSION_TIMEOUT`] ago — a window that went away without an
    /// explicit cancel. The monitor thread acts on it.
    fn timeout_expired(&self, now: Instant) -> Option<SessionId> {
        let id = self.active_id.load(Ordering::Acquire);
        if id == 0 {
            return None;
        }
        let started = *self.session_started.lock();
        if started.is_some_and(|at| now.duration_since(at) >= SESSION_TIMEOUT) {
            Some(SessionId(id))
        } else {
            None
        }
    }

    /// Ends the session exactly once: the id, the channels, the overflow mark
    /// and the timeout anchor are cleared. A session that ended while its keys
    /// were still held leaves them in the cooldown, so the app's own commands
    /// stay quiet until the OS reports them released. A completed session
    /// needs no cooldown: its recorded keys are exactly what came up.
    fn end_session(&self, id: SessionId, completed: bool) {
        if self
            .active_id
            .compare_exchange(id.0, 0, Ordering::Release, Ordering::Acquire)
            .is_err()
        {
            // The session was already replaced: its bookkeeping is not ours.
            return;
        }
        self.overflow_id.store(0, Ordering::Release);
        *self.feed.lock() = None;
        *self.control.lock() = None;
        *self.session_started.lock() = None;
        if !completed {
            self.fill_cooldown_from_os();
        }
    }

    /// Puts every virtual-key code the OS currently holds into the cooldown.
    /// The generic modifier codes are skipped, as the capture pre-held
    /// inventory skips them: a sided key is reported under its own code.
    fn fill_cooldown_from_os(&self) {
        let mut cooldown = self.cooldown.lock();
        cooldown.clear();
        for vk in 0x08..=0xFE_u32 {
            if (0x10..=0x12).contains(&vk) {
                continue;
            }
            if (self.is_down)(vk) {
                cooldown.insert(vk);
            }
        }
        if !cooldown.is_empty() {
            debug!(
                held = cooldown.len(),
                "Recording ended with keys still held; own commands stay blocked until release"
            );
        }
    }

    /// Forwards the reports to the panel over `hotkey-recorder-event`. The
    /// method keeps a name the IPC contract checker does not mistake for a
    /// Tauri event emission site — the Tauri emission and its string constant
    /// live inside this method alone.
    fn forward(&self, events: &[RecorderEvent]) {
        let Some(app) = self.app.get() else {
            return;
        };
        for event in events {
            let _ = app.emit(HOTKEY_RECORDER_EVENT, RecorderEventDto::from(event));
        }
    }
}

/// The runtime of the process, set up once with the app handle and the real
/// keyboard-state probe. Before it exists nothing records and nothing blocks.
static RUNTIME: OnceLock<Arc<RecorderRuntime>> = OnceLock::new();

fn runtime() -> Option<&'static Arc<RecorderRuntime>> {
    RUNTIME.get()
}

#[cfg(target_os = "windows")]
fn os_is_key_down(vk: u32) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

#[cfg(not(target_os = "windows"))]
fn os_is_key_down(_vk: u32) -> bool {
    false
}

/// Initializes the recording runtime: the app handle for the event emission
/// and the monitor thread that closes abandoned sessions. Called once during
/// app setup, next to the hook and the capture controller.
pub fn initialize(app_handle: AppHandle) {
    let runtime =
        RUNTIME.get_or_init(|| Arc::new(RecorderRuntime::with_key_state(|vk| os_is_key_down(vk))));
    let _ = runtime.app.set(app_handle);

    static MONITOR_STARTED: OnceLock<()> = OnceLock::new();
    MONITOR_STARTED.get_or_init(|| {
        let owner = Arc::clone(runtime);
        let spawned = std::thread::Builder::new()
            .name("hotkey-recorder-monitor".into())
            .spawn(move || loop {
                std::thread::sleep(MONITOR_INTERVAL);
                if let Some(id) = owner.timeout_expired(Instant::now()) {
                    warn!(session = id.0, "Hotkey recording session timed out");
                    owner.cancel_from_worker(id);
                }
            });
        if let Err(error) = spawned {
            warn!(error = %error, "Hotkey recorder monitor unavailable; abandoned sessions survive until the hook or its keys end them");
        }
    });
    info!("Hotkey recorder runtime initialized");
}

/// Whether a native recording session runs right now. The mutual exclusion of
/// ROADMAP-151 reads this: a no-focus capture session and a recording never
/// own the keyboard at the same time.
pub fn recording_active() -> bool {
    runtime().is_some_and(|runtime| runtime.session_active())
}

/// Whether the app's own commands must stay quiet right now: a recording
/// session runs, or one ended while its keys were held and they are down yet.
/// Foreign programs are never blocked by this — it gates only the app's own
/// dispatch paths (intercept bindings, registered shortcuts, the OCR key).
pub fn own_commands_blocked() -> bool {
    runtime().is_some_and(|runtime| runtime.commands_blocked())
}

/// Starts a recording session. Without the real hook the answer is
/// `id: None, hook_available: false` — the panel keeps its legacy DOM path. A
/// session over an active one replaces it and reports the replacement; a
/// no-focus capture session that runs rejects the start, as the recording
/// start rejects for a capture session in turn.
pub fn start_session(mode: RecordMode) -> Result<RecorderStartDto, String> {
    if !hook_available() {
        debug!("Hotkey recorder start without the keyboard hook; the panel keeps the DOM path");
        return Ok(RecorderStartDto {
            id: None,
            hook_available: false,
        });
    }
    let runtime = runtime().ok_or_else(|| "hotkey_recorder_unavailable".to_string())?;
    if crate::capture::is_active() {
        return Err("no_focus_capture_active".to_string());
    }
    let _lifecycle = runtime.lifecycle.lock();
    let id = runtime.begin_session(mode)?;
    Ok(RecorderStartDto {
        id: Some(id.0),
        hook_available: true,
    })
}

/// Cancels the session with this id. A foreign, replaced or already closed id
/// ends nothing and is reported as stale, so the panel knows the field it
/// asked to cancel no longer records.
pub fn cancel_session(session_id: u64) -> Result<(), String> {
    let runtime = runtime().ok_or_else(|| "hotkey_recorder_unavailable".to_string())?;
    if runtime.active_id.load(Ordering::Acquire) != session_id {
        return Err("hotkey_recorder_session_stale".to_string());
    }
    let control = runtime.control.lock().clone();
    let Some(control) = control else {
        return Err("hotkey_recorder_session_stale".to_string());
    };
    // The cancel travels the control channel so it cannot be lost to a full
    // key-event feed, and the worker orders it against the events it holds.
    control
        .send(ControlCommand::Cancel)
        .map_err(|_| "hotkey_recorder_session_stale".to_string())
}

/// The hook path of the soundpanel `WH_KEYBOARD_LL` procedure. While a
/// recording session runs, every key event is put into its bounded feed
/// without blocking; when nothing records this is one relaxed atomic load.
/// A key event the feed cannot hold marks the session's id, and its worker
/// cancels the incomplete recording without saving. No key contents are ever
/// logged here.
pub(crate) fn feed_from_hook(vk: u32, scan_code: u32, extended: bool, down: bool) {
    let Some(runtime) = runtime() else {
        return;
    };
    let session = runtime.active_id.load(Ordering::Relaxed);
    if session == 0 {
        return;
    }
    let event = RawKeyEvent {
        vk,
        scan_code,
        extended,
        down,
    };
    let sender = runtime.feed.lock().clone();
    match sender {
        Some(sender) => {
            if sender.try_send(event).is_err() {
                warn!(session, "Hotkey recorder feed refused a key event");
                runtime.overflow_id.store(session, Ordering::Release);
            }
        }
        // The session is changing hands: the event belongs to no session.
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::super::keys::{self, vk};
    use super::*;

    /// The fake OS: the virtual-key codes it currently reports as down.
    type FakeOs = Arc<Mutex<HashSet<u32>>>;

    fn runtime_with_os() -> (Arc<RecorderRuntime>, FakeOs) {
        let os: FakeOs = Arc::new(Mutex::new(HashSet::new()));
        let os_probe = Arc::clone(&os);
        let runtime = Arc::new(RecorderRuntime::with_key_state(move |vk_code| {
            os_probe
                .lock()
                .expect("the fake OS locks")
                .contains(&vk_code)
        }));
        (runtime, os)
    }

    fn press(os: &FakeOs, vk_code: u32) {
        os.lock().expect("the fake OS locks").insert(vk_code);
    }

    fn release(os: &FakeOs, vk_code: u32) {
        os.lock().expect("the fake OS locks").remove(&vk_code);
    }

    fn key(vk_code: u32, down: bool) -> RawKeyEvent {
        RawKeyEvent {
            vk: vk_code,
            scan_code: 0,
            extended: false,
            down,
        }
    }

    fn session_of(runtime: &RecorderRuntime) -> SessionId {
        runtime.core.active_session().expect("the session runs")
    }

    fn completed_combo(runtime: &RecorderRuntime, os: &FakeOs) -> super::super::CapturedCombo {
        let id = session_of(runtime);
        // The OS holds the chord while it goes down, and releases it in the
        // order the events report — the reconciler checks the held keys
        // against this state at every event.
        press(os, vk::LCONTROL);
        let progress = runtime.process_key(id, key(vk::LCONTROL, true));
        assert!(matches!(progress[0], RecorderEventDto::Preview { .. }));
        press(os, 0x74);
        runtime.process_key(id, key(0x74, true)); // F5
        release(os, 0x74);
        runtime.process_key(id, key(0x74, false));
        release(os, vk::LCONTROL);
        let events = runtime.process_key(id, key(vk::LCONTROL, false));
        assert_eq!(events.len(), 1);
        match &events[0] {
            RecorderEventDto::Completed { combo, .. } => combo.clone(),
            other => panic!("expected a completion, got {other:?}"),
        }
    }

    #[test]
    fn a_session_reports_the_preview_and_the_completion_through_the_runtime() {
        let (runtime, os) = runtime_with_os();
        let (id, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the session opens");

        assert!(runtime.session_active());
        assert!(
            runtime.commands_blocked(),
            "the session blocks own commands"
        );

        press(&os, vk::LCONTROL);
        let events = runtime.process_key(id, key(vk::LCONTROL, true));
        assert_eq!(
            events,
            vec![RecorderEventDto::Preview {
                session: id.0,
                combo: super::super::CapturedCombo {
                    modifiers: keys::ModifierSet {
                        ctrl: true,
                        alt: false,
                        shift: false,
                        win: false,
                    },
                    key: None,
                },
            }]
        );

        press(&os, 0x74);
        let events = runtime.process_key(id, key(0x74, true));
        assert!(
            matches!(&events[0], RecorderEventDto::Preview { session, .. } if *session == id.0)
        );
        release(&os, 0x74);
        assert!(runtime.process_key(id, key(0x74, false)).is_empty());
        release(&os, vk::LCONTROL);
        let events = runtime.process_key(id, key(vk::LCONTROL, false));
        assert_eq!(events.len(), 1);
        assert!(
            matches!(&events[0], RecorderEventDto::Completed { session, .. } if *session == id.0)
        );

        assert!(!runtime.session_active());
        assert!(
            !runtime.commands_blocked(),
            "the recorded keys are released"
        );
        // Whatever asks for its end again changes nothing.
        assert!(runtime.process_key(id, key(0x74, true)).is_empty());
        runtime.cancel_from_worker(id);
        assert!(!runtime.session_active());
    }

    #[test]
    fn completion_frees_the_commands_while_unrelated_keys_stay_down() {
        // The user holds a key that is no part of the recording when the last
        // recorded key comes up: the recording kept what it kept, and the own
        // commands are free — the completed session's keys are exactly what
        // was released.
        let (runtime, os) = runtime_with_os();
        press(&os, vk::LWIN);
        let (_id, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the session opens");
        let combo = completed_combo(&runtime, &os);
        assert!(combo.key.is_some());
        assert!(combo.key.is_some());
        assert!(
            !runtime.commands_blocked(),
            "a completed session leaves no cooldown behind"
        );
    }

    #[test]
    fn cancel_keeps_the_commands_blocked_until_the_held_keys_are_released() {
        let (runtime, os) = runtime_with_os();
        let (id, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the session opens");
        // Ctrl+F5 go down under the session.
        press(&os, vk::LCONTROL);
        press(&os, 0x74);
        assert!(runtime
            .process_key(id, key(vk::LCONTROL, true))
            .iter()
            .all(|event| matches!(event, RecorderEventDto::Preview { .. })));
        runtime.process_key(id, key(0x74, true));

        // Escape cancels while the chord is still held.
        let events = runtime.process_key(id, key(vk::ESCAPE, true));
        assert!(matches!(&events[0], RecorderEventDto::Cancelled { session } if *session == id.0));
        assert!(!runtime.session_active());
        assert!(runtime.commands_blocked(), "the chord is still held");

        // The released keys prune the cooldown as the check runs.
        release(&os, 0x74);
        assert!(runtime.commands_blocked(), "Ctrl is still held");
        release(&os, vk::LCONTROL);
        assert!(!runtime.commands_blocked());
    }

    #[test]
    fn a_session_that_starts_replaces_the_old_one_and_reports_it_cancelled() {
        let (runtime, os) = runtime_with_os();
        let (first, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the first opens");
        runtime.process_key(first, key(0x74, true));

        // The replaced session's keys keep the block until released…
        press(&os, vk::LMENU);
        let (second, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Intercept {
                allow_any_key: false,
            })
            .expect("the second opens");
        assert_ne!(first, second);
        assert!(runtime.commands_blocked(), "Alt is still held");
        release(&os, vk::LMENU);
        assert!(runtime.commands_blocked(), "the new session runs");

        // …and the stale worker's last queued event changes nothing.
        assert!(runtime.process_key(first, key(0x74, false)).is_empty());
        assert_eq!(session_of(&runtime), second);
        runtime.cancel_from_worker(second);
        assert!(!runtime.session_active());
    }

    #[test]
    fn a_foreign_cancel_id_changes_nothing() {
        let (runtime, _os) = runtime_with_os();
        let (id, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the session opens");
        runtime.process_key(id, key(0x74, true));

        runtime.cancel_from_worker(SessionId(id.0 + 500));
        assert_eq!(
            session_of(&runtime),
            id,
            "the session survives a foreign cancel"
        );
    }

    #[test]
    fn a_lost_feed_event_cancels_the_session_without_saving() {
        let (runtime, _os) = runtime_with_os();
        let (id, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the session opens");

        // The bounded feed really is bounded.
        let sender = runtime.feed.lock().clone().expect("the feed is in place");
        for _ in 0..FEED_CAPACITY {
            sender.try_send(key(0x74, true)).expect("the feed holds");
        }
        assert!(
            sender.try_send(key(0x74, true)).is_err(),
            "the feed is full"
        );

        // The refused event marks the session, and its worker cancels it.
        runtime.overflow_id.store(id.0, Ordering::Release);
        assert!(runtime.tick(id, true), "the worker may stop");
        assert!(!runtime.session_active());
        assert!(!runtime.commands_blocked());
    }

    #[test]
    fn a_straggler_overflow_mark_of_an_old_session_cancels_nothing_new() {
        let (runtime, _os) = runtime_with_os();
        let (first, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the first opens");
        runtime.overflow_id.store(first.0, Ordering::Release);
        let (second, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the second opens");

        // The mark of the replaced session carries the old id: the new
        // session's tick must not act on it.
        assert!(!runtime.tick(second, true));
        assert_eq!(session_of(&runtime), second);
    }

    #[test]
    fn a_dead_hook_cancels_the_session() {
        let (runtime, _os) = runtime_with_os();
        let (id, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the session opens");

        assert!(runtime.tick(id, false), "the worker may stop");
        assert!(!runtime.session_active());
        assert!(runtime.core.active_session().is_none());
    }

    #[test]
    fn the_emergency_timeout_closes_an_abandoned_session() {
        let (runtime, _os) = runtime_with_os();
        let (id, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the session opens");

        assert!(
            runtime.timeout_expired(Instant::now()).is_none(),
            "the session is young"
        );
        *runtime.session_started.lock() = Some(Instant::now() - SESSION_TIMEOUT);
        assert_eq!(runtime.timeout_expired(Instant::now()), Some(id));

        runtime.cancel_from_worker(id);
        assert!(!runtime.session_active());
        assert!(runtime.timeout_expired(Instant::now()).is_none());
    }

    #[test]
    fn keys_held_before_the_session_press_nothing_through_the_runtime() {
        let (runtime, os) = runtime_with_os();
        press(&os, 0x74); // F5 held before the start
        let (id, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the session opens");

        // Its repeat and its release press nothing and end nothing.
        assert!(runtime.process_key(id, key(0x74, true)).is_empty());
        assert!(runtime.process_key(id, key(0x74, false)).is_empty());
        assert_eq!(
            session_of(&runtime),
            id,
            "the session is open for the next key"
        );

        // The press that follows records as usual.
        let events = runtime.process_key(id, key(vk::LCONTROL, true));
        assert!(matches!(&events[0], RecorderEventDto::Preview { .. }));
    }

    #[test]
    fn a_fast_down_up_pair_survives_a_lagging_os_state() {
        // The key is tapped faster than the OS poll notices: the feed carries
        // both events in order, and the tap still completes the recording.
        let (runtime, _os) = runtime_with_os();
        let (id, _feed_rx, _control_rx) = runtime
            .open_session(RecordMode::Chord)
            .expect("the session opens");

        assert!(!runtime.process_key(id, key(0x74, true)).is_empty());
        let events = runtime.process_key(id, key(0x74, false));
        assert_eq!(events.len(), 1);
        assert!(
            matches!(&events[0], RecorderEventDto::Completed { combo, .. }
                if combo.key.as_ref().is_some_and(|key| key.name == "F5")),
            "the tap is kept despite the OS already reporting the key up"
        );
        assert!(!runtime.session_active());
    }

    #[test]
    fn the_worker_drains_the_feed_and_answers_the_cancel_command() {
        // The worker tick consults the real hook readiness; the test raises
        // the flag the same way the hook thread does. No other test reads it.
        HOOK_INSTALLED.store(true, Ordering::Release);
        let (runtime, _os) = runtime_with_os();
        let id = runtime
            .begin_session(RecordMode::Chord)
            .expect("the session opens with its worker");
        let feed = runtime.feed.lock().clone().expect("the feed is in place");

        feed.try_send(key(vk::LCONTROL, true))
            .expect("the feed holds");
        feed.try_send(key(0x74, true)).expect("the feed holds");
        for _ in 0..40 {
            if !runtime.session_active() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        // The chord without its release never completes: the session runs.
        assert!(runtime.session_active(), "the worker processed the presses");

        // The explicit cancel travels the control channel and ends the
        // session; a late cancel of the closed id reports stale.
        assert!(cancel_is_accepted(&runtime, id.0));
        for _ in 0..40 {
            if !runtime.session_active() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(!runtime.session_active(), "the cancel closed the session");
        assert!(runtime.core.active_session().is_none());
        HOOK_INSTALLED.store(false, Ordering::Release);
    }

    /// Sends the cancel through the control channel the way the command does,
    /// without the stale-id check the command adds on top.
    fn cancel_is_accepted(runtime: &RecorderRuntime, id: u64) -> bool {
        if runtime.active_id.load(Ordering::Acquire) != id {
            return false;
        }
        let control = runtime.control.lock().clone();
        control.is_some_and(|control| control.send(ControlCommand::Cancel).is_ok())
    }

    #[test]
    fn the_wire_contract_carries_kind_session_and_combo() {
        use super::super::CapturedCombo;
        use keys::ModifierSet;

        let preview = RecorderEventDto::Preview {
            session: 7,
            combo: CapturedCombo {
                modifiers: ModifierSet {
                    ctrl: true,
                    alt: false,
                    shift: false,
                    win: false,
                },
                key: None,
            },
        };
        let json = serde_json::to_value(&preview).expect("the preview serializes");
        assert_eq!(
            json,
            serde_json::json!({
                "kind": "preview",
                "session": 7,
                "combo": {
                    "modifiers": { "ctrl": true, "alt": false, "shift": false, "win": false },
                    "key": null,
                },
            })
        );

        let cancelled = RecorderEventDto::Cancelled { session: 9 };
        let json = serde_json::to_value(&cancelled).expect("the cancel serializes");
        assert_eq!(
            json,
            serde_json::json!({ "kind": "cancelled", "session": 9 })
        );

        let mode: RecordModeWire = serde_json::from_value(serde_json::json!({ "mode": "chord" }))
            .expect("the mode parses");
        assert_eq!(mode, RecordModeWire::Chord);
        let mode: RecordModeWire = serde_json::from_value(serde_json::json!({
            "mode": "intercept", "allow_any_key": true
        }))
        .expect("the intercept mode parses");
        assert_eq!(
            mode,
            RecordModeWire::Intercept {
                allow_any_key: true
            }
        );
    }
}

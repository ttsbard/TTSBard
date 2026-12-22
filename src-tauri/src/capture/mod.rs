//! Experimental no-focus editor keyboard capture.
//!
//! The main window stays visible without activation while an external game
//! keeps the foreground. A low-level keyboard hook owned by the existing
//! soundpanel hook decides synchronously whether a key belongs to the capture
//! session. Translation and IPC happen on a per-session dispatcher thread, not
//! inside the hook callback.
//!
//! This module deliberately does not inject input, read game memory, use
//! BlockInput/SendInput/UIAccess, or create any additional window.

use serde::Serialize;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tracing::{debug, info, warn};

pub const CAPTURE_REQUEST_EVENT: &str = "no-focus-capture-request";
pub const CAPTURE_KEY_EVENT: &str = "no-focus-capture-key";
pub const CAPTURE_ENDED_EVENT: &str = "no-focus-capture-ended";
pub const CAPTURE_PING_EVENT: &str = "no-focus-capture-ping";

pub mod cues;

const ACK_TIMEOUT: Duration = Duration::from_millis(1500);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_millis(3000);
const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(750);
const DRAIN_TIMEOUT: Duration = Duration::from_millis(750);
const QUEUE_CAPACITY: usize = 256;
const MONITOR_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Armed,
    Swallowing,
    Draining,
}

/// How the running session was triggered. The source decides which pre-held
/// keys the app itself consumed — and therefore which releases must stay
/// inside the session instead of being withheld from the game — and pairs
/// with the per-binding `enabled` switch and the intercept master switch
/// when matching the cancel gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureStart {
    /// A registered OS shortcut fired: the system consumed the chord press
    /// that completed the combination.
    GlobalHotkey,
    /// An intercept binding fired from the soundpanel hook: the hook
    /// swallowed the bound key it dispatched.
    Intercept,
    /// The explicit start button: no key press was consumed.
    Button,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortReason {
    Cancelled,
    Submitted,
    ForegroundLost,
    TargetClosed,
    HeartbeatExpired,
    AckTimeout,
    QueueOverflow,
    Shutdown,
    EditorNotReady,
    DispatcherFailed,
}

impl AbortReason {
    pub fn from_wire(value: &str) -> Self {
        match value {
            "submitted" => Self::Submitted,
            "editor_not_ready" => Self::EditorNotReady,
            "heartbeat_expired" => Self::HeartbeatExpired,
            "queue_overflow" => Self::QueueOverflow,
            _ => Self::Cancelled,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Submitted => "submitted",
            Self::ForegroundLost => "foreground_lost",
            Self::TargetClosed => "target_closed",
            Self::HeartbeatExpired => "heartbeat_expired",
            Self::AckTimeout => "ack_timeout",
            Self::QueueOverflow => "queue_overflow",
            Self::Shutdown => "shutdown",
            Self::EditorNotReady => "editor_not_ready",
            Self::DispatcherFailed => "dispatcher_failed",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CaptureRequestPayload {
    pub session_id: u64,
    pub target_hwnd: i64,
    pub layout_id: u32,
    pub layout_name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaptureEndedPayload {
    pub session_id: u64,
    pub reason: String,
    pub recoverable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaptureKeyPayload {
    pub session_id: u64,
    pub seq: u64,
    /// `text`, `command`, or `layout`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub repeat: bool,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub layout_id: u32,
    pub layout_name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaptureStateDto {
    pub active: bool,
    pub session_id: Option<u64>,
    pub phase: Option<String>,
    pub target_hwnd: Option<i64>,
    pub layout_name: Option<String>,
    pub last_reason: Option<String>,
}

#[derive(Debug, Clone)]
struct RawKeyEvent {
    vk: u32,
    scan: u32,
    flags: u32,
    down: bool,
    repeat: bool,
    /// Observe modifiers during arming/preheld release without typing them.
    forward: bool,
}

/// Pairing state for the hook callback. Kept independent of Win32 so the
/// swallow rules can be unit-tested directly.
#[derive(Debug, Default)]
struct KeyPairing {
    preheld: HashSet<u32>,
    swallowed: HashSet<u32>,
}

impl KeyPairing {
    fn new(preheld: HashSet<u32>) -> Self {
        Self {
            preheld,
            swallowed: HashSet::with_capacity(256),
        }
    }

    /// Returns `(swallow, newly_swallowed)`.
    fn on_down(&mut self, vk: u32) -> (bool, bool) {
        if self.preheld.contains(&vk) {
            // The game already saw this key go down before arming. Repeats and
            // its eventual release must stay outside the session.
            return (false, false);
        }
        let newly = self.swallowed.insert(vk);
        (true, newly)
    }

    fn on_up(&mut self, vk: u32) -> bool {
        self.preheld.remove(&vk);
        self.swallowed.remove(&vk)
    }

    fn down_keys(&self) -> HashSet<u32> {
        let mut keys = self.swallowed.clone();
        for vk in &self.preheld {
            keys.insert(*vk);
        }
        keys
    }

    fn drain_complete(&self) -> bool {
        self.swallowed.is_empty()
    }

    fn observe_armed(&mut self, vk: u32, down: bool) {
        if down {
            self.preheld.insert(vk);
        } else {
            self.on_up(vk);
        }
    }

    fn drain(&mut self, vk: u32, down: bool) -> bool {
        if down {
            self.swallowed.contains(&vk)
        } else {
            self.on_up(vk)
        }
    }

    /// Moves keys whose press the app itself consumed — the game never saw
    /// them go down — from the pre-held set into the swallowed set, so their
    /// auto-repeats and release stay inside the session. Only keys actually
    /// pre-held at arming are taken: everything else the player holds was
    /// delivered to the game and keeps its release.
    fn inherit_activation(&mut self, keys: &HashSet<u32>) {
        for vk in keys {
            if self.preheld.remove(vk) {
                self.swallowed.insert(*vk);
            }
        }
    }
}

/// Bounded queue wrapper used by the hook path. `false` means the session must
/// abort; the key is still swallowed so a partially queued sequence cannot
/// leak to the game.
struct KeyQueue {
    sender: SyncSender<RawKeyEvent>,
}

impl KeyQueue {
    fn push(&self, event: RawKeyEvent) -> bool {
        match self.sender.try_send(event) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
        }
    }
}

struct Session {
    id: u64,
    target_hwnd: isize,
    layout_hkl: isize,
    layout_id: u32,
    layout_name: String,
    phase: Phase,
    queue: KeyQueue,
    pairing: KeyPairing,
    caps_lock: bool,
    seq: u64,
    armed_at: Instant,
    last_heartbeat: Instant,
    last_probe: Instant,
    draining_since: Option<Instant>,
    abort_reason: Option<AbortReason>,
    /// Main key of the saved global combo, tracked so the OS shortcut handler
    /// can tell a held chord's automatic repeats (no release seen since
    /// arming) from a genuine re-press. `None` when the key name does not
    /// resolve to a VK.
    activation_vk: Option<u32>,
    /// Whether `activation_vk` has been observed released since the session
    /// armed, across every phase the keyboard hook serves.
    activation_released: bool,
    cancel_binding: crate::config::Hotkey,
    cancel_keys: HashSet<u32>,
}

impl Session {
    /// A release observed by the keyboard hook re-arms the OS-shortcut cancel
    /// gesture: while the combo key stays held, its automatic repeats must
    /// neither cancel nor restart the session.
    fn note_release(&mut self, vk: u32) {
        if self.activation_vk == Some(vk) {
            self.activation_released = true;
        }
    }

    /// Whether a fresh trigger of the saved combo may cancel the session.
    fn hotkey_retrigger_allowed(&self) -> bool {
        self.activation_released
    }

    fn expiry_reason(&self, now: Instant) -> Option<AbortReason> {
        match self.phase {
            Phase::Armed if now.duration_since(self.armed_at) >= ACK_TIMEOUT => {
                Some(AbortReason::AckTimeout)
            }
            Phase::Swallowing if now.duration_since(self.last_heartbeat) >= HEARTBEAT_TIMEOUT => {
                Some(AbortReason::HeartbeatExpired)
            }
            _ => None,
        }
    }

    fn phase_name(&self) -> &'static str {
        match self.phase {
            Phase::Armed => "armed",
            Phase::Swallowing => "swallowing",
            Phase::Draining => "draining",
        }
    }
}

struct PassiveWindowState {
    hwnd: isize,
    was_visible: bool,
    ex_style: isize,
}

struct Inner {
    next_id: u64,
    session: Option<Session>,
    window: Option<PassiveWindowState>,
    last_reason: Option<String>,
}

pub struct CaptureController {
    inner: parking_lot::Mutex<Inner>,
    /// Native show/restore is serialized here, never under the hook mutex.
    transition: parking_lot::Mutex<()>,
    app: OnceLock<AppHandle>,
    shutdown: AtomicBool,
    monitor_ready: AtomicBool,
}

static CONTROLLER: OnceLock<Arc<CaptureController>> = OnceLock::new();

/// The transition mutex, exposed for the hotkey recording lifecycle
/// (ROADMAP-154): `prepare_hotkey_recording` publishes its session and
/// re-checks `is_active` under this lock, and [`arm_for_target`] checks
/// `recording_active` under it — so a capture cannot arm into a prepared
/// recording and a recording cannot be prepared over an armed capture, in
/// either order.
pub(crate) fn recording_exclusion_lock() -> parking_lot::MutexGuard<'static, ()> {
    controller().transition.lock()
}

fn controller() -> &'static Arc<CaptureController> {
    CONTROLLER.get_or_init(|| {
        Arc::new(CaptureController {
            inner: parking_lot::Mutex::new(Inner {
                next_id: 0,
                session: None,
                window: None,
                last_reason: None,
            }),
            transition: parking_lot::Mutex::new(()),
            app: OnceLock::new(),
            shutdown: AtomicBool::new(false),
            monitor_ready: AtomicBool::new(false),
        })
    })
}

/// Initialize the capture controller and its bounded watchdog. Called once
/// during app setup, after the main window exists.
pub fn initialize(app_handle: AppHandle) {
    let controller = controller();
    let _ = controller.app.set(app_handle);
    controller.shutdown.store(false, Ordering::SeqCst);

    static MONITOR_STARTED: OnceLock<()> = OnceLock::new();
    MONITOR_STARTED.get_or_init(|| {
        let owner = Arc::clone(controller);
        let result = std::thread::Builder::new()
            .name("no-focus-capture-monitor".into())
            .spawn(move || loop {
                if owner.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                owner.monitor_tick();
                owner.send_heartbeat_probe();
                std::thread::sleep(MONITOR_INTERVAL);
            });
        controller
            .monitor_ready
            .store(result.is_ok(), Ordering::Release);
        if let Err(error) = result {
            warn!(%error, "No-focus watchdog unavailable; capture disabled");
        }
    });
}

pub fn shutdown() {
    let controller = controller();
    controller.shutdown.store(true, Ordering::SeqCst);
    controller.finish_session(None, AbortReason::Shutdown);
}

pub fn is_active() -> bool {
    controller().inner.lock().session.is_some()
}

/// Whether the registered OS shortcut may cancel the active session right
/// now: only a genuine re-press of the saved combo qualifies. The automatic
/// repeats of a chord the player still holds have seen no release since
/// arming and must neither cancel nor restart the session.
pub fn hotkey_cancel_allowed() -> bool {
    let inner = controller().inner.lock();
    inner
        .session
        .as_ref()
        .is_some_and(|session| session.hotkey_retrigger_allowed())
}

pub fn state() -> CaptureStateDto {
    let inner = controller().inner.lock();
    match inner.session.as_ref() {
        Some(session) => CaptureStateDto {
            active: true,
            session_id: Some(session.id),
            phase: Some(session.phase_name().to_string()),
            target_hwnd: Some(session.target_hwnd as i64),
            layout_name: Some(session.layout_name.clone()),
            last_reason: inner.last_reason.clone(),
        },
        None => CaptureStateDto {
            active: false,
            session_id: None,
            phase: None,
            target_hwnd: None,
            layout_name: None,
            last_reason: inner.last_reason.clone(),
        },
    }
}

/// Arm a capture session for an explicit external target. `start` records how
/// the session was triggered (registered OS shortcut, intercept binding, or
/// the explicit start button) and decides which pre-held keys the app itself
/// consumed. Used by the explicit start button after it has restored focus to
/// the known previous window.
pub fn arm_for_target(
    app_handle: &AppHandle,
    target_hwnd: isize,
    start: CaptureStart,
) -> Result<u64, String> {
    if !platform::is_external_target(target_hwnd) {
        return Err("no_focus_capture_target_invalid".to_string());
    }

    let controller = controller();
    if !controller.monitor_ready.load(Ordering::Acquire)
        || controller.shutdown.load(Ordering::Acquire)
    {
        return Err("no_focus_capture_state_unavailable".into());
    }
    let _transition = controller.transition.lock();
    // ROADMAP-154: a recording session and a no-focus capture session never
    // own the keyboard at the same time — starting one while the other runs
    // is rejected, in both directions. The check runs under the transition
    // lock, the same lock the recording's prepare publishes its session
    // under, so a prepare cannot slip a session past this arm and this arm
    // cannot slip a session past a prepare's final check.
    if crate::hotkey_sessions::recording_active() {
        return Err("hotkey_recording_active".to_string());
    }
    let app_state = app_handle.state::<crate::state::AppState>();
    *app_state.previous_foreground_hwnd.lock() = Some(target_hwnd);
    let cancel_binding = app_state
        .settings_cache
        .read()
        .hotkeys
        .no_focus_capture
        .clone();
    let mut cancel_keys = HashSet::new();
    if let Some(panel) = app_handle.try_state::<crate::soundpanel::SoundPanelState>() {
        let intercept = panel.get_intercept();
        if intercept.enabled {
            for vk in 8..=254 {
                if let Some(name) =
                    crate::soundpanel::intercept::vk_to_name_for_mode(vk, intercept.allow_any_key)
                {
                    if intercept
                        .bindings
                        .iter()
                        .any(|b| b.key == name && b.action == "no_focus_capture")
                    {
                        cancel_keys.insert(vk);
                    }
                }
            }
        }
    }
    let mut inner = controller.inner.lock();
    if inner.session.is_some() {
        return Err("no_focus_capture_already_active".to_string());
    }

    inner.next_id = inner.next_id.wrapping_add(1).max(1);
    let session_id = inner.next_id;
    let layout_hkl = platform::foreground_layout(target_hwnd);
    let layout_id = platform::layout_id(layout_hkl);
    let layout_name = platform::layout_name(layout_hkl);
    let caps_lock = platform::caps_lock();
    let preheld = platform::preheld_keys();
    let mut pairing = KeyPairing::new(preheld);
    // Only keys whose press the app itself consumed keep their repeats and
    // release inside the session; keys the game already received — pre-held
    // movement keys — keep their release.
    let activation_keys = activation_keys_for_start(start, &cancel_binding, &cancel_keys);
    pairing.inherit_activation(&activation_keys);

    let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
    let now = Instant::now();
    inner.session = Some(Session {
        id: session_id,
        target_hwnd,
        layout_hkl,
        layout_id,
        layout_name: layout_name.clone(),
        phase: Phase::Armed,
        queue: KeyQueue { sender },
        pairing,
        caps_lock,
        seq: 0,
        armed_at: now,
        last_heartbeat: now,
        last_probe: now,
        draining_since: None,
        abort_reason: None,
        activation_vk: hotkey_vk(&cancel_binding.key),
        activation_released: false,
        cancel_binding,
        cancel_keys,
    });
    drop(inner);

    // Native calls can send synchronous window messages. Never execute them
    // while holding the mutex used by LowLevelKeyboardProc.
    let Some(window_state) = controller.passive_show_locked() else {
        controller.inner.lock().session = None;
        return Err("no_focus_capture_state_unavailable".into());
    };
    let editor_visible = window_state.was_visible;
    controller.inner.lock().window = Some(window_state);

    let dispatcher_controller = Arc::clone(controller);
    let dispatcher_app = app_handle.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("no-focus-capture-{}", session_id))
        .spawn(move || {
            dispatcher_controller.run_dispatcher(session_id, dispatcher_app, receiver);
        });
    if let Err(error) = spawned {
        drop(_transition);
        controller.finish_session(Some(session_id), AbortReason::DispatcherFailed);
        return Err(format!("no_focus_capture_dispatcher_failed: {error}"));
    }

    if let Some(app) = controller.app.get() {
        let payload = CaptureRequestPayload {
            session_id,
            target_hwnd: target_hwnd as i64,
            layout_id,
            layout_name,
        };
        if app.emit(CAPTURE_REQUEST_EVENT, payload).is_err() {
            drop(_transition);
            controller.finish_session(Some(session_id), AbortReason::DispatcherFailed);
            return Err("no_focus_capture_dispatcher_failed".into());
        }
    }

    info!(
        session_id,
        editor_visible,
        target_active = platform::is_foreground(target_hwnd),
        layout_id,
        "No-focus capture armed (waiting for frontend ACK)"
    );
    Ok(session_id)
}

/// Arm against the current external foreground window (global hotkey or
/// intercept action). The caller passes the actual trigger so the session
/// inherits only the keys the app itself consumed.
pub fn arm_from_foreground(app_handle: &AppHandle, start: CaptureStart) -> Result<u64, String> {
    if let Some(id) = state().session_id {
        stop(id, AbortReason::Cancelled)?;
        return Ok(id);
    }
    let target = platform::foreground_external()
        .ok_or_else(|| "no_focus_capture_no_foreground".to_string())?;
    arm_for_target(app_handle, target, start)
}

/// Arm from the explicit button: use the last known external window and return
/// foreground to it before capture starts. This is the supported path because
/// clicking the main window moves foreground away from the game.
pub fn arm_from_previous_window(app_handle: &AppHandle) -> Result<u64, String> {
    let state = app_handle
        .try_state::<crate::state::AppState>()
        .ok_or_else(|| "no_focus_capture_state_unavailable".to_string())?;
    let target = *state.previous_foreground_hwnd.lock();
    let target = target.ok_or_else(|| "no_focus_capture_no_previous_window".to_string())?;
    if !platform::is_external_target(target) {
        return Err("no_focus_capture_no_previous_window".to_string());
    }
    if !platform::restore_foreground(target) {
        return Err("no_focus_capture_restore_failed".to_string());
    }
    arm_for_target(app_handle, target, CaptureStart::Button)
}

pub fn acknowledge(session_id: u64) -> Result<(), String> {
    let controller = controller();
    let mut inner = controller.inner.lock();
    let Some(session) = inner.session.as_mut() else {
        return Err("no_focus_capture_stale".to_string());
    };
    if session.id != session_id {
        return Err("no_focus_capture_stale".to_string());
    }
    if session.phase != Phase::Armed {
        return Err("no_focus_capture_already_active".to_string());
    }
    if !platform::is_foreground(session.target_hwnd) || session.abort_reason.is_some() {
        return Err("no_focus_capture_target_invalid".into());
    }
    // The ready cue decision belongs to this exact transition; playback is
    // spawned only after the lock is released.
    let cue = cues::SessionCue::for_ack(session.phase);
    session.phase = Phase::Swallowing;
    session.last_heartbeat = Instant::now();
    let ack_ms = session.armed_at.elapsed().as_millis() as u64;
    drop(inner);
    if let Some(app) = controller.app.get() {
        cues::fire_session_cue(app, session_id, cue);
    }
    info!(
        session_id,
        ack_ms, "No-focus capture ACK received; swallowing enabled"
    );
    Ok(())
}

pub fn heartbeat(session_id: u64) -> Result<(), String> {
    let controller = controller();
    let mut inner = controller.inner.lock();
    let Some(session) = inner.session.as_mut() else {
        return Err("no_focus_capture_stale".to_string());
    };
    if session.id != session_id {
        return Err("no_focus_capture_stale".to_string());
    }
    session.last_heartbeat = Instant::now();
    Ok(())
}

pub fn stop(session_id: u64, reason: AbortReason) -> Result<(), String> {
    let controller = controller();
    let mut inner = controller.inner.lock();
    let Some(session) = inner.session.as_mut() else {
        return Err("no_focus_capture_stale".to_string());
    };
    if session.id != session_id {
        return Err("no_focus_capture_stale".to_string());
    }
    match session.phase {
        Phase::Armed => {
            drop(inner);
            controller.finish_session(Some(session_id), reason);
        }
        Phase::Swallowing => {
            session.phase = Phase::Draining;
            session.draining_since = Some(Instant::now());
            session.abort_reason = Some(reason);
        }
        Phase::Draining => {
            if reason == AbortReason::Cancelled
                && session.abort_reason == Some(AbortReason::ForegroundLost)
            {
                session.abort_reason = Some(reason);
            }
        }
    }
    Ok(())
}

impl CaptureController {
    fn send_heartbeat_probe(&self) {
        let id = {
            let mut inner = self.inner.lock();
            let Some(session) = inner.session.as_mut() else {
                return;
            };
            if session.phase != Phase::Swallowing
                || session.last_probe.elapsed() < HEARTBEAT_INTERVAL
            {
                return;
            }
            session.last_probe = Instant::now();
            session.id
        };
        // Native pacing keeps the fail-safe independent of background JS timer
        // throttling. Only a renderer reply renews the three-second lease.
        if let Some(app) = self.app.get() {
            if app.emit(CAPTURE_PING_EVENT, id).is_err() {
                let _ = stop(id, AbortReason::DispatcherFailed);
            }
        }
    }

    fn monitor_tick(&self) {
        let decision = {
            let mut inner = self.inner.lock();
            let now = Instant::now();
            let Some(session) = inner.session.as_mut() else {
                return;
            };

            match session.phase {
                Phase::Armed => session.abort_reason.or_else(|| session.expiry_reason(now)),
                Phase::Swallowing => {
                    let reason = session
                        .abort_reason
                        .or_else(|| session.expiry_reason(now))
                        .or_else(|| {
                            if !platform::is_window_valid(session.target_hwnd) {
                                Some(AbortReason::TargetClosed)
                            } else if !platform::is_foreground(session.target_hwnd) {
                                Some(AbortReason::ForegroundLost)
                            } else {
                                None
                            }
                        });
                    if let Some(reason) = reason {
                        session.phase = Phase::Draining;
                        session.draining_since = Some(now);
                        session.abort_reason = Some(reason);
                        session.pairing.drain_complete().then_some(reason)
                    } else {
                        None
                    }
                }
                Phase::Draining => {
                    let drained = session.pairing.drain_complete();
                    let expired = session
                        .draining_since
                        .map(|started| now.duration_since(started) >= DRAIN_TIMEOUT)
                        .unwrap_or(true);
                    if drained || expired {
                        session.abort_reason.or(Some(AbortReason::Cancelled))
                    } else {
                        None
                    }
                }
            }
            .map(|reason| (session.id, reason))
        };

        if let Some((id, reason)) = decision {
            self.finish_session(Some(id), reason);
        }
    }

    fn finish_session(&self, expected: Option<u64>, reason: AbortReason) {
        let _transition = self.transition.lock();
        let (ended, window, duration_ms, heartbeat_age_ms, emitted_events, target, cue) = {
            let mut inner = self.inner.lock();
            if expected.is_some() && inner.session.as_ref().map(|s| s.id) != expected {
                return;
            }
            let Some(session) = inner.session.take() else {
                return;
            };
            // Decided at the removal point: only a session that had been
            // activated may sound the done cue (TASK-130).
            let cue = cues::SessionCue::for_finish(session.phase, reason);
            let payload = CaptureEndedPayload {
                session_id: session.id,
                reason: reason.as_str().to_string(),
                recoverable: !matches!(reason, AbortReason::Cancelled | AbortReason::Submitted),
            };
            inner.last_reason = Some(reason.as_str().to_string());
            (
                payload,
                inner.window.take(),
                session.armed_at.elapsed().as_millis() as u64,
                session.last_heartbeat.elapsed().as_millis() as u64,
                session.seq,
                session.target_hwnd,
                cue,
            )
        };

        if let Some(window) = window {
            platform::restore_window(window);
        }

        if let Some(app) = self.app.get() {
            let _ = app.emit(CAPTURE_ENDED_EVENT, &ended);
        }
        info!(
            session_id = ended.session_id,
            reason = %ended.reason,
            duration_ms,
            heartbeat_age_ms,
            emitted_events,
            target_active = platform::is_foreground(target),
            "No-focus capture ended"
        );
        // Playback runs outside both locks: the keyboard was released above
        // (the session no longer swallows) and the window was restored.
        drop(_transition);
        if let Some(app) = self.app.get() {
            cues::fire_session_cue(app, ended.session_id, cue);
        }
    }

    fn passive_show_locked(&self) -> Option<PassiveWindowState> {
        let app = self.app.get()?;
        let window = app.get_webview_window("main")?;
        platform::passive_show(&window)
    }

    fn run_dispatcher(
        self: Arc<Self>,
        session_id: u64,
        app_handle: AppHandle,
        receiver: mpsc::Receiver<RawKeyEvent>,
    ) {
        let (initial_layout, initial_caps, initial_keys, cancel_binding, cancel_keys) = {
            let inner = self.inner.lock();
            match inner.session.as_ref() {
                Some(session) if session.id == session_id => (
                    session.layout_hkl,
                    session.caps_lock,
                    session.pairing.down_keys(),
                    session.cancel_binding.clone(),
                    session.cancel_keys.clone(),
                ),
                _ => return,
            }
        };

        let mut translator = Translator::new(initial_layout, initial_caps);
        for vk in initial_keys {
            translator.update_modifiers(vk, true);
        }
        while let Ok(event) = receiver.recv() {
            let translated = translator.translate(&event);
            let cancel = cancel_decision(&cancel_binding, &cancel_keys, &event, &translator);
            let Some(payload) = resolve_payload(translated, cancel, &translator) else {
                continue;
            };
            let (layout_hkl, layout_id, layout_name, seq) = {
                let mut inner = self.inner.lock();
                let Some(session) = inner.session.as_mut() else {
                    return;
                };
                if session.id != session_id || session.phase != Phase::Swallowing {
                    return;
                }
                if translator.layout_changed {
                    translator.layout_changed = false;
                    session.layout_hkl = translator.layout_hkl;
                    session.layout_id = translator.layout_id;
                    session.layout_name = translator.layout_name.clone();
                    debug!(
                        session_id,
                        layout_id = session.layout_id,
                        "No-focus session layout switched"
                    );
                }
                if translator.caps_changed {
                    translator.caps_changed = false;
                    session.caps_lock = translator.caps_lock;
                }
                session.seq = session.seq.wrapping_add(1);
                (
                    session.layout_hkl,
                    session.layout_id,
                    session.layout_name.clone(),
                    session.seq,
                )
            };
            let _ = layout_hkl;
            let payload = CaptureKeyPayload {
                session_id,
                seq,
                repeat: payload.repeat,
                shift: payload.shift,
                ctrl: payload.ctrl,
                alt: payload.alt,
                kind: payload.kind,
                text: payload.text,
                command: payload.command,
                layout_id,
                layout_name,
            };
            if app_handle.emit(CAPTURE_KEY_EVENT, payload).is_err() {
                let _ = stop(session_id, AbortReason::DispatcherFailed);
                return;
            }
        }
    }
}

/// Called from the existing low-level keyboard hook before intercept handling.
/// Returns `true` when the key was swallowed. This function never emits Tauri
/// events or translation. Its mutex is held only for bounded in-memory work;
/// native window show/restore and IPC never run under that mutex.
pub fn handle_keyboard_hook(vk: u32, scan: u32, flags: u32, message: u32) -> bool {
    use platform::{WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP};

    let down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
    if !down && message != WM_KEYUP && message != WM_SYSKEYUP {
        return false;
    }

    let controller = controller();
    let mut inner = controller.inner.lock();
    let Some(session) = inner.session.as_mut() else {
        return false;
    };
    if !down {
        // Every keyup passes through this hook, in every phase: an observed
        // release of the combo key re-arms the OS-shortcut cancel gesture.
        session.note_release(vk);
    }

    match session.phase {
        Phase::Armed => {
            session.pairing.observe_armed(vk, down);
            if !session.queue.push(RawKeyEvent {
                vk,
                scan,
                flags,
                down,
                repeat: false,
                forward: false,
            }) {
                session.abort_reason = Some(AbortReason::QueueOverflow);
            }
            false
        }
        Phase::Draining => {
            // Consume only the tail of keys whose down we swallowed. New
            // presses already belong to the game and must keep their releases.
            session.pairing.drain(vk, down)
        }
        Phase::Swallowing => {
            if !platform::is_foreground(session.target_hwnd) {
                session.abort_reason = Some(AbortReason::ForegroundLost);
                session.phase = Phase::Draining;
                session.draining_since = Some(Instant::now());
                return session.pairing.drain(vk, down);
            }

            if down {
                let already_down = session.pairing.swallowed.contains(&vk)
                    || session.pairing.preheld.contains(&vk);
                let (swallow, newly) = session.pairing.on_down(vk);
                {
                    let repeat = already_down;
                    if !session.queue.push(RawKeyEvent {
                        vk,
                        scan,
                        flags,
                        down,
                        repeat,
                        forward: swallow,
                    }) {
                        session.abort_reason = Some(AbortReason::QueueOverflow);
                        session.phase = Phase::Draining;
                        session.draining_since = Some(Instant::now());
                    }
                    let _ = newly;
                }
                swallow
            } else {
                let swallow = session.pairing.on_up(vk);
                {
                    if !session.queue.push(RawKeyEvent {
                        vk,
                        scan,
                        flags,
                        down,
                        repeat: false,
                        forward: false,
                    }) {
                        session.abort_reason = Some(AbortReason::QueueOverflow);
                        session.phase = Phase::Draining;
                        session.draining_since = Some(Instant::now());
                    }
                }
                swallow
            }
        }
    }
}

struct Translated {
    kind: String,
    text: Option<String>,
    command: Option<String>,
    repeat: bool,
    shift: bool,
    ctrl: bool,
    alt: bool,
}

struct Translator {
    layout_hkl: isize,
    layout_id: u32,
    layout_name: String,
    caps_lock: bool,
    shift: bool,
    ctrl: bool,
    alt: bool,
    win: bool,
    right_alt: bool,
    layout_combo_fired: bool,
    layout_changed: bool,
    caps_changed: bool,
    layouts: Vec<isize>,
    held_modifiers: HashSet<u32>,
}

impl Translator {
    fn new(layout_hkl: isize, caps_lock: bool) -> Self {
        let layouts = platform::installed_layouts();
        Self {
            layout_hkl,
            layout_id: platform::layout_id(layout_hkl),
            layout_name: platform::layout_name(layout_hkl),
            caps_lock,
            shift: false,
            ctrl: false,
            alt: false,
            win: false,
            right_alt: false,
            layout_combo_fired: false,
            layout_changed: false,
            caps_changed: false,
            layouts,
            held_modifiers: HashSet::new(),
        }
    }

    fn translate(&mut self, event: &RawKeyEvent) -> Option<Translated> {
        let vk = event.vk;
        let was_shift = self.shift;
        let was_ctrl = self.ctrl;
        let was_alt = self.alt;
        let was_win = self.win;

        self.update_modifiers(vk, event.down);

        if event.down && !event.repeat && vk == platform::VK_CAPITAL {
            self.caps_lock = !self.caps_lock;
            self.caps_changed = true;
            return None;
        }
        if !event.forward && event.down {
            return None;
        }

        if event.down && !event.repeat {
            let layout_combo = (((matches!(
                vk,
                platform::VK_SHIFT | platform::VK_LSHIFT | platform::VK_RSHIFT
            ) && was_alt)
                || (matches!(vk, platform::VK_MENU | platform::VK_LMENU) && was_shift))
                && !self.ctrl
                && !self.right_alt)
                || (((matches!(
                    vk,
                    platform::VK_SHIFT | platform::VK_LSHIFT | platform::VK_RSHIFT
                ) && was_ctrl)
                    || (matches!(
                        vk,
                        platform::VK_CONTROL | platform::VK_LCONTROL | platform::VK_RCONTROL
                    ) && was_shift))
                    && !self.alt
                    && !self.win)
                || (vk == platform::VK_SPACE && was_win && !self.ctrl && !self.alt);
            if layout_combo && !self.layout_combo_fired {
                self.layout_combo_fired = true;
                if self.cycle_layout() {
                    return Some(self.layout_payload());
                }
                return None;
            }
        }

        if !event.down {
            // Releasing either member rearms the chord: holding Alt/Ctrl/Win
            // and tapping Shift/Space repeatedly must cycle each time.
            if matches!(vk, 0x10..=0x12 | 0xA0..=0xA5 | 0x5B..=0x5C | platform::VK_SPACE) {
                self.layout_combo_fired = false;
            }
            return None;
        }

        let ctrl = self.ctrl;
        let alt = self.alt && !self.right_alt;
        let altgr = self.ctrl && self.right_alt;

        // Unsupported Ctrl/Alt combinations stay swallowed (the hook already
        // returned true); they simply do not reach the editor or the game.
        if ctrl && !altgr {
            let command = match vk {
                platform::VK_A if !self.shift => Some("select_all"),
                platform::VK_Z if self.shift => Some("redo"),
                platform::VK_Z => Some("undo"),
                platform::VK_Y => Some("redo"),
                platform::VK_RETURN => Some("submit_continue"),
                0x24 => Some("docstart"),
                0x23 => Some("docend"),
                0x25 => Some("wordleft"),
                0x27 => Some("wordright"),
                0x08 => Some("delete_word_back"),
                0x2E => Some("delete_word_forward"),
                _ => None,
            };
            return command.map(|command| self.command_payload(command, event.repeat));
        }
        if alt && !altgr {
            return None;
        }

        if let Some(command) = plain_command(vk) {
            let command = if vk == platform::VK_RETURN && self.shift {
                "newline"
            } else {
                command
            };
            return Some(self.command_payload(command, event.repeat));
        }

        if self.win {
            return None;
        }

        let state = self.key_state(altgr);
        let scan = if event.flags & 1 != 0 {
            event.scan | 0xE000
        } else {
            event.scan
        };
        let text = platform::to_unicode(vk, scan, self.layout_hkl, &state);
        let text = text?;
        if text.is_empty() {
            return None;
        }
        Some(Translated {
            kind: "text".to_string(),
            text: Some(text),
            command: None,
            repeat: event.repeat,
            shift: was_shift || self.shift,
            ctrl: was_ctrl || self.ctrl,
            alt: was_alt || self.alt,
        })
    }

    fn command_payload(&self, command: &str, repeat: bool) -> Translated {
        Translated {
            kind: "command".to_string(),
            text: None,
            command: Some(command.to_string()),
            repeat,
            shift: self.shift,
            ctrl: self.ctrl,
            alt: self.alt,
        }
    }

    fn layout_payload(&self) -> Translated {
        Translated {
            kind: "layout".to_string(),
            text: None,
            command: None,
            repeat: false,
            shift: self.shift,
            ctrl: self.ctrl,
            alt: self.alt,
        }
    }

    fn update_modifiers(&mut self, vk: u32, down: bool) {
        if !(matches!(vk, 0x10..=0x12 | 0xA0..=0xA5 | 0x5B..=0x5C)) {
            return;
        }
        if down {
            self.held_modifiers.insert(vk);
        } else {
            self.held_modifiers.remove(&vk);
        }
        self.shift = [platform::VK_SHIFT, platform::VK_LSHIFT, platform::VK_RSHIFT]
            .iter()
            .any(|v| self.held_modifiers.contains(v));
        self.ctrl = [
            platform::VK_CONTROL,
            platform::VK_LCONTROL,
            platform::VK_RCONTROL,
        ]
        .iter()
        .any(|v| self.held_modifiers.contains(v));
        self.alt = [platform::VK_MENU, platform::VK_LMENU, platform::VK_RMENU]
            .iter()
            .any(|v| self.held_modifiers.contains(v));
        self.win = [platform::VK_LWIN, platform::VK_RWIN]
            .iter()
            .any(|v| self.held_modifiers.contains(v));
        self.right_alt = self.held_modifiers.contains(&platform::VK_RMENU);
    }

    fn cycle_layout(&mut self) -> bool {
        if self.layouts.len() < 2 {
            return false;
        }
        let index = self
            .layouts
            .iter()
            .position(|layout| *layout == self.layout_hkl)
            .unwrap_or(0);
        let next = self.layouts[(index + 1) % self.layouts.len()];
        self.layout_hkl = next;
        self.layout_id = platform::layout_id(next);
        self.layout_name = platform::layout_name(next);
        self.layout_changed = true;
        true
    }

    fn key_state(&self, altgr: bool) -> [u8; 256] {
        let mut state = [0u8; 256];
        if self.shift {
            state[platform::VK_SHIFT as usize] = 0x80;
        }
        if self.ctrl {
            state[platform::VK_CONTROL as usize] = 0x80;
        }
        if self.alt {
            state[platform::VK_MENU as usize] = 0x80;
        }
        if altgr {
            state[platform::VK_CONTROL as usize] = 0x80;
            state[platform::VK_MENU as usize] = 0x80;
        }
        if self.caps_lock {
            state[platform::VK_CAPITAL as usize] = 0x01;
        }
        state
    }
}

/// Which pre-held keys the session takes over at arming: those whose press the
/// app itself consumed, so the game never saw them go down and their repeats
/// and release must stay inside the session. [`KeyPairing::inherit_activation`]
/// intersects this with the keys actually held at arming; everything else the
/// player holds was delivered to the game and keeps its release.
fn activation_keys_for_start(
    start: CaptureStart,
    cancel_binding: &crate::config::Hotkey,
    cancel_keys: &HashSet<u32>,
) -> HashSet<u32> {
    match start {
        // RegisterHotKey removes only the chord press that completes the
        // combination (plus its auto-repeats): the combo's own key belongs to
        // the session, while the modifier presses before it were delivered to
        // the game. A switched-off binding has no OS registration, so it
        // never starts a session this way and takes nothing.
        CaptureStart::GlobalHotkey => {
            if cancel_binding.enabled {
                hotkey_vk(&cancel_binding.key).into_iter().collect()
            } else {
                HashSet::new()
            }
        }
        // The intercept hook swallowed the bound key it dispatched. The held
        // bound keys at arming are exactly that pressed key: any other held
        // key bound to the action would have armed the session itself.
        CaptureStart::Intercept => cancel_keys.clone(),
        // The button path consumes no keystroke.
        CaptureStart::Button => HashSet::new(),
    }
}

/// The per-event cancel decision of a swallowing session. A cancel gesture is
/// a fresh, forwarded press of an intercept key bound to the action, or of the
/// saved global combo — the latter only while that binding is enabled, so a
/// switched-off combination neither cancels nor shadows editor commands like
/// Ctrl+A (select all).
fn cancel_decision(
    cancel_binding: &crate::config::Hotkey,
    cancel_keys: &HashSet<u32>,
    event: &RawKeyEvent,
    translator: &Translator,
) -> bool {
    event.forward
        && event.down
        && !event.repeat
        && (cancel_keys.contains(&event.vk) || hotkey_matches(cancel_binding, event.vk, translator))
}

/// One event dispatches at most one payload: a cancel gesture replaces the
/// translated payload with the single cancel command.
fn resolve_payload(
    translated: Option<Translated>,
    cancel: bool,
    translator: &Translator,
) -> Option<Translated> {
    let mut payload = translated
        .or_else(|| cancel.then(|| translator.command_payload("cancel_capture", false)))?;
    if cancel {
        payload = translator.command_payload("cancel_capture", false);
    }
    Some(payload)
}

fn hotkey_vk(key: &str) -> Option<u32> {
    let key = key.trim().to_ascii_uppercase();
    if key.len() == 1 {
        let value = key.as_bytes()[0];
        if value.is_ascii_alphanumeric() {
            return Some(value as u32);
        }
    }
    if let Some(number) = key.strip_prefix('F').and_then(|v| v.parse::<u32>().ok()) {
        if (1..=12).contains(&number) {
            return Some(0x6F + number);
        }
    }
    // NumPad canonical names, reused from the intercept rules: the same set
    // `config::Hotkey::to_shortcut` can register (`parse_key_code`), with the
    // top digit row kept a distinct key.
    if let Some(vk) = crate::soundpanel::intercept::numpad_vk_code(&key) {
        return Some(vk);
    }
    match key.as_str() {
        "SPACE" => Some(0x20),
        "ENTER" => Some(0x0D),
        "TAB" => Some(0x09),
        _ => None,
    }
}

fn hotkey_matches(binding: &crate::config::Hotkey, vk: u32, translator: &Translator) -> bool {
    use crate::config::HotkeyModifier;
    // A switched-off binding is not registered as an OS shortcut and must not
    // cancel sessions either: its combination stays free for editor commands
    // (Ctrl+A selects text instead of cancelling the capture).
    binding.enabled
        && hotkey_vk(&binding.key) == Some(vk)
        && binding.modifiers.contains(&HotkeyModifier::Ctrl) == translator.ctrl
        && binding.modifiers.contains(&HotkeyModifier::Shift) == translator.shift
        && binding.modifiers.contains(&HotkeyModifier::Alt) == translator.alt
        && binding.modifiers.contains(&HotkeyModifier::Super) == translator.win
}

fn plain_command(vk: u32) -> Option<&'static str> {
    match vk {
        0x08 => Some("backspace"),
        0x09 => Some("tab"),
        0x0D => Some("enter"),
        0x1B => Some("escape"),
        0x21 => Some("pageup"),
        0x22 => Some("pagedown"),
        0x23 => Some("end"),
        0x24 => Some("home"),
        0x25 => Some("left"),
        0x26 => Some("up"),
        0x27 => Some("right"),
        0x28 => Some("down"),
        0x2E => Some("delete"),
        _ => None,
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::PassiveWindowState;
    use std::collections::HashSet;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Globalization::{GetLocaleInfoW, LOCALE_SISO639LANGNAME};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetKeyState, GetKeyboardLayout, GetKeyboardLayoutList, ToUnicodeEx, HKL,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindow,
        IsWindowVisible, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
        SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, WS_EX_NOACTIVATE, WS_EX_TOPMOST,
    };

    pub const WM_KEYDOWN: u32 = 0x0100;
    pub const WM_KEYUP: u32 = 0x0101;
    pub const WM_SYSKEYDOWN: u32 = 0x0104;
    pub const WM_SYSKEYUP: u32 = 0x0105;

    pub const VK_SHIFT: u32 = 0x10;
    pub const VK_CONTROL: u32 = 0x11;
    pub const VK_MENU: u32 = 0x12;
    pub const VK_CAPITAL: u32 = 0x14;
    pub const VK_LSHIFT: u32 = 0xA0;
    pub const VK_RSHIFT: u32 = 0xA1;
    pub const VK_LCONTROL: u32 = 0xA2;
    pub const VK_RCONTROL: u32 = 0xA3;
    pub const VK_LMENU: u32 = 0xA4;
    pub const VK_RMENU: u32 = 0xA5;
    pub const VK_LWIN: u32 = 0x5B;
    pub const VK_RWIN: u32 = 0x5C;
    pub const VK_SPACE: u32 = 0x20;
    pub const VK_RETURN: u32 = 0x0D;
    pub const VK_A: u32 = 0x41;
    pub const VK_Z: u32 = 0x5A;
    pub const VK_Y: u32 = 0x59;

    pub fn foreground_external() -> Option<isize> {
        unsafe {
            let hwnd = GetForegroundWindow();
            let raw = hwnd.0 as isize;
            (raw != 0 && is_external_target(raw)).then_some(raw)
        }
    }

    pub fn is_external_target(hwnd: isize) -> bool {
        if hwnd == 0 || !is_window_valid(hwnd) {
            return false;
        }
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
            pid != 0 && pid != GetCurrentProcessId()
        }
    }

    pub fn is_window_valid(hwnd: isize) -> bool {
        unsafe { IsWindow(HWND(hwnd as *mut _)).as_bool() }
    }

    pub fn is_foreground(hwnd: isize) -> bool {
        unsafe { GetForegroundWindow().0 as isize == hwnd }
    }

    pub fn restore_foreground(hwnd: isize) -> bool {
        unsafe { SetForegroundWindow(HWND(hwnd as *mut _)).as_bool() }
    }

    pub fn foreground_layout(hwnd: isize) -> isize {
        unsafe {
            let thread = GetWindowThreadProcessId(HWND(hwnd as *mut _), None);
            GetKeyboardLayout(thread).0 as isize
        }
    }

    pub fn installed_layouts() -> Vec<isize> {
        unsafe {
            let count = GetKeyboardLayoutList(None);
            if count <= 0 {
                return Vec::new();
            }
            let mut buffer = vec![HKL::default(); count as usize];
            let written = GetKeyboardLayoutList(Some(&mut buffer));
            buffer
                .into_iter()
                .take(written.max(0) as usize)
                .map(|layout| layout.0 as isize)
                .filter(|layout| *layout != 0)
                .collect()
        }
    }

    pub fn layout_id(hkl: isize) -> u32 {
        ((hkl as usize) & 0xFFFF) as u32
    }

    pub fn layout_name(hkl: isize) -> String {
        let langid = layout_id(hkl);
        let mut buffer = [0u16; 16];
        let written = unsafe { GetLocaleInfoW(langid, LOCALE_SISO639LANGNAME, Some(&mut buffer)) };
        if written > 0 {
            let len = (written as usize - 1).min(buffer.len());
            return String::from_utf16_lossy(&buffer[..len]);
        }
        format!("0x{:04X}", langid)
    }

    pub fn caps_lock() -> bool {
        unsafe { (GetKeyState(VK_CAPITAL as i32) & 1) != 0 }
    }

    pub fn preheld_keys() -> HashSet<u32> {
        let mut preheld = HashSet::new();
        for vk in 0x08u32..=0xFE {
            if (0x10..=0x12).contains(&vk) {
                continue;
            }
            if unsafe { GetAsyncKeyState(vk as i32) } < 0 {
                preheld.insert(vk);
            }
        }
        preheld
    }

    pub fn to_unicode(vk: u32, scan: u32, hkl: isize, state: &[u8; 256]) -> Option<String> {
        let mut buffer = [0u16; 16];
        let written = unsafe {
            ToUnicodeEx(
                vk,
                scan,
                state,
                &mut buffer,
                4, // Translate without mutating the thread's dead-key buffer.
                HKL(hkl as *mut _),
            )
        };
        if written > 0 {
            let len = (written as usize).min(buffer.len());
            Some(String::from_utf16_lossy(&buffer[..len]))
        } else {
            None
        }
    }

    pub fn passive_show(window: &tauri::WebviewWindow) -> Option<PassiveWindowState> {
        let hwnd = window.hwnd().ok()?;
        crate::setup::set_startup_cloak(window, false);
        show_for_capture(HWND(hwnd.0 as _))
    }

    fn show_for_capture(hwnd: HWND) -> Option<PassiveWindowState> {
        unsafe {
            let saved = PassiveWindowState {
                hwnd: hwnd.0 as isize,
                was_visible: IsWindowVisible(hwnd).as_bool(),
                ex_style: GetWindowLongPtrW(hwnd, GWL_EXSTYLE),
            };
            // Never raise an already visible editor over a windowed game.
            if saved.was_visible {
                return Some(saved);
            }
            SetWindowLongPtrW(
                hwnd,
                GWL_EXSTYLE,
                saved.ex_style | WS_EX_NOACTIVATE.0 as isize,
            );
            let result = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            );
            if result.is_err() || !IsWindowVisible(hwnd).as_bool() {
                tracing::warn!(?result, "Failed to show the background input editor");
                restore_window(saved);
                return None;
            }
            Some(saved)
        }
    }

    pub fn restore_window(state: PassiveWindowState) {
        if state.was_visible {
            return;
        }
        unsafe {
            let hwnd = HWND(state.hwnd as *mut _);
            let _ = ShowWindow(hwnd, SW_HIDE);
            // WS_EX_TOPMOST must be undone through SetWindowPos.
            if state.ex_style & WS_EX_TOPMOST.0 as isize == 0 {
                if let Err(error) = SetWindowPos(
                    hwnd,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                ) {
                    tracing::warn!(%error, "Failed to restore editor stacking order");
                }
            }
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, state.ex_style);
        }
    }

    #[test]
    fn tray_capture_temporarily_raises_only_hidden_windows() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_SHOWNOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };

        unsafe {
            // An off-screen tool window exercises native stacking without covering the desktop.
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                -32000,
                -32000,
                1,
                1,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let original = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let saved = show_for_capture(hwnd).unwrap();
            let temporary = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            assert!(IsWindowVisible(hwnd).as_bool());
            assert_ne!(temporary & WS_EX_TOPMOST.0 as isize, 0);
            assert_ne!(temporary & WS_EX_NOACTIVATE.0 as isize, 0);
            assert_ne!(GetForegroundWindow(), hwnd);
            restore_window(saved);
            assert!(!IsWindowVisible(hwnd).as_bool());
            assert_eq!(GetWindowLongPtrW(hwnd, GWL_EXSTYLE), original);

            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let visible = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let saved = show_for_capture(hwnd).unwrap();
            assert_eq!(GetWindowLongPtrW(hwnd, GWL_EXSTYLE), visible);
            restore_window(saved);
            assert!(IsWindowVisible(hwnd).as_bool());
            DestroyWindow(hwnd).unwrap();
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod platform {
    use super::PassiveWindowState;
    use std::collections::HashSet;

    pub const WM_KEYDOWN: u32 = 0x0100;
    pub const WM_KEYUP: u32 = 0x0101;
    pub const WM_SYSKEYDOWN: u32 = 0x0104;
    pub const WM_SYSKEYUP: u32 = 0x0105;
    pub const VK_SHIFT: u32 = 0x10;
    pub const VK_CONTROL: u32 = 0x11;
    pub const VK_MENU: u32 = 0x12;
    pub const VK_CAPITAL: u32 = 0x14;
    pub const VK_LSHIFT: u32 = 0xA0;
    pub const VK_RSHIFT: u32 = 0xA1;
    pub const VK_LCONTROL: u32 = 0xA2;
    pub const VK_RCONTROL: u32 = 0xA3;
    pub const VK_LMENU: u32 = 0xA4;
    pub const VK_RMENU: u32 = 0xA5;
    pub const VK_LWIN: u32 = 0x5B;
    pub const VK_RWIN: u32 = 0x5C;
    pub const VK_SPACE: u32 = 0x20;
    pub const VK_RETURN: u32 = 0x0D;
    pub const VK_A: u32 = 0x41;
    pub const VK_Z: u32 = 0x5A;
    pub const VK_Y: u32 = 0x59;

    pub fn foreground_external() -> Option<isize> {
        None
    }
    pub fn is_external_target(_hwnd: isize) -> bool {
        false
    }
    pub fn is_window_valid(_hwnd: isize) -> bool {
        false
    }
    pub fn is_foreground(_hwnd: isize) -> bool {
        false
    }
    pub fn restore_foreground(_hwnd: isize) -> bool {
        false
    }
    pub fn foreground_layout(_hwnd: isize) -> isize {
        0
    }
    pub fn installed_layouts() -> Vec<isize> {
        Vec::new()
    }
    pub fn layout_id(_hkl: isize) -> u32 {
        0
    }
    pub fn layout_name(_hkl: isize) -> String {
        String::new()
    }
    pub fn caps_lock() -> bool {
        false
    }
    pub fn preheld_keys() -> HashSet<u32> {
        HashSet::new()
    }
    pub fn to_unicode(_vk: u32, _scan: u32, _hkl: isize, _state: &[u8; 256]) -> Option<String> {
        None
    }
    pub fn passive_show(_window: &tauri::WebviewWindow) -> Option<PassiveWindowState> {
        None
    }
    pub fn restore_window(_state: PassiveWindowState) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preheld_key_release_and_repeat_are_not_swallowed() {
        let mut pairing = KeyPairing::new(HashSet::from([0x41]));
        assert_eq!(pairing.on_down(0x41), (false, false));
        assert!(!pairing.on_up(0x41));
        assert!(pairing.drain_complete());
        assert_eq!(pairing.on_down(0x41), (true, true));
    }

    #[test]
    fn newly_swallowed_key_is_paired_until_release() {
        let mut pairing = KeyPairing::new(HashSet::new());
        assert_eq!(pairing.on_down(0x42), (true, true));
        assert_eq!(pairing.on_down(0x42), (true, false));
        assert!(!pairing.drain_complete());
        assert!(pairing.on_up(0x42));
        assert!(pairing.drain_complete());
    }

    #[test]
    fn queue_overflow_is_reported_without_blocking() {
        let (sender, _receiver) = mpsc::sync_channel(1);
        let queue = KeyQueue { sender };
        assert!(queue.push(raw(0x41)));
        assert!(!queue.push(raw(0x42)));
    }

    #[test]
    fn session_ack_and_heartbeat_deadlines_use_actual_runtime_policy() {
        let mut session = session_for(crate::config::Hotkey::default_no_focus_capture());
        let now = Instant::now();
        assert_eq!(
            session.expiry_reason(now + ACK_TIMEOUT),
            Some(AbortReason::AckTimeout)
        );
        session.phase = Phase::Swallowing;
        assert_eq!(
            session.expiry_reason(now + Duration::from_millis(100)),
            None
        );
        assert_eq!(
            session.expiry_reason(now + HEARTBEAT_TIMEOUT),
            Some(AbortReason::HeartbeatExpired)
        );
    }

    #[test]
    fn arming_observes_release_before_ack_and_new_game_owned_presses() {
        let mut pairing = KeyPairing::new(HashSet::from([0xA2]));
        pairing.observe_armed(0xA2, false);
        assert_eq!(pairing.on_down(0xA2), (true, true));
        pairing.observe_armed(0x57, true);
        assert_eq!(pairing.on_down(0x57), (false, false));
        assert!(!pairing.on_up(0x57));
        assert_eq!(pairing.on_down(0x57), (true, true));
    }

    #[test]
    fn drain_preserves_old_pairs_without_swallowing_new_game_presses() {
        let mut pairing = KeyPairing::new(HashSet::from([0x57]));
        pairing.on_down(0x41);
        assert!(pairing.drain(0x41, true));
        assert!(!pairing.drain(0x42, true));
        assert!(!pairing.drain(0x42, false));
        assert!(!pairing.drain(0x57, false));
        assert!(pairing.drain(0x41, false));
        assert!(pairing.drain_complete());
    }

    #[test]
    fn both_shift_keys_are_tracked_independently() {
        let mut translator = Translator::new(0, false);
        translator.update_modifiers(platform::VK_LSHIFT, true);
        translator.update_modifiers(platform::VK_RSHIFT, true);
        translator.update_modifiers(platform::VK_LSHIFT, false);
        assert!(translator.shift);
        translator.update_modifiers(platform::VK_RSHIFT, false);
        assert!(!translator.shift);
    }

    #[test]
    fn side_specific_alt_shift_cycles_layout_once_until_release() {
        let mut translator = Translator::new(0, false);
        translator.layouts = vec![0, 1];
        assert!(translator.translate(&raw(platform::VK_LMENU)).is_none());
        assert_eq!(
            translator
                .translate(&raw(platform::VK_LSHIFT))
                .unwrap()
                .kind,
            "layout"
        );
        assert_eq!(translator.layout_hkl, 1);
        let mut repeated = raw(platform::VK_LSHIFT);
        repeated.repeat = true;
        assert!(translator.translate(&repeated).is_none());
        assert_eq!(translator.layout_hkl, 1);
    }

    #[test]
    fn altgr_shift_does_not_cycle_the_session_layout() {
        let mut translator = Translator::new(0, false);
        translator.layouts = vec![0, 1];
        translator.update_modifiers(platform::VK_LCONTROL, true);
        translator.update_modifiers(platform::VK_RMENU, true);
        let _ = translator.translate(&raw(platform::VK_LSHIFT));
        assert_eq!(translator.layout_hkl, 0);
    }

    #[test]
    fn language_chords_rearm_when_tapped_member_is_released() {
        for (held, tapped) in [
            (platform::VK_LMENU, platform::VK_LSHIFT),
            (platform::VK_LCONTROL, platform::VK_RSHIFT),
            (platform::VK_LWIN, platform::VK_SPACE),
        ] {
            let mut translator = Translator::new(0, false);
            translator.layouts = vec![0, 1, 2];
            translator.translate(&raw(held));
            for expected in [1, 2, 0] {
                assert_eq!(translator.translate(&raw(tapped)).unwrap().kind, "layout");
                assert_eq!(translator.layout_hkl, expected);
                let mut repeat = raw(tapped);
                repeat.repeat = true;
                assert!(translator.translate(&repeat).is_none());
                let mut release = raw(tapped);
                release.down = false;
                assert!(translator.translate(&release).is_none());
            }
        }
    }

    #[test]
    fn ctrl_shift_also_works_when_shift_is_pressed_first() {
        let mut translator = Translator::new(0, false);
        translator.layouts = vec![0, 1];
        translator.translate(&raw(platform::VK_LSHIFT));
        assert_eq!(
            translator
                .translate(&raw(platform::VK_RCONTROL))
                .unwrap()
                .kind,
            "layout"
        );
        assert_eq!(translator.layout_hkl, 1);
    }

    #[test]
    fn activation_chord_is_matched_without_typing_and_preheld_input_is_observation_only() {
        let mut translator = Translator::new(0, false);
        translator.update_modifiers(platform::VK_LCONTROL, true);
        translator.update_modifiers(platform::VK_LSHIFT, true);
        assert!(hotkey_matches(
            &crate::config::Hotkey::default_no_focus_capture(),
            0x77,
            &translator
        ));
        let mut observed = raw(0x41);
        observed.forward = false;
        assert!(translator.translate(&observed).is_none());
        translator.update_modifiers(platform::VK_LSHIFT, false);
        assert!(!hotkey_matches(
            &crate::config::Hotkey::default_no_focus_capture(),
            0x77,
            &translator
        ));
    }

    // ── Key ownership and cancellation (ROADMAP-148 stage 1) ────────────

    fn binding(
        modifiers: Vec<crate::config::HotkeyModifier>,
        key: &str,
        enabled: bool,
    ) -> crate::config::Hotkey {
        crate::config::Hotkey {
            modifiers,
            key: key.to_string(),
            enabled,
        }
    }

    fn session_for(cancel_binding: crate::config::Hotkey) -> Session {
        let now = Instant::now();
        let (sender, _receiver) = mpsc::sync_channel(1);
        Session {
            id: 1,
            target_hwnd: 0,
            layout_hkl: 0,
            layout_id: 0,
            layout_name: String::new(),
            phase: Phase::Armed,
            queue: KeyQueue { sender },
            pairing: KeyPairing::default(),
            caps_lock: false,
            seq: 0,
            armed_at: now,
            last_heartbeat: now,
            last_probe: now,
            draining_since: None,
            abort_reason: None,
            activation_vk: hotkey_vk(&cancel_binding.key),
            activation_released: false,
            cancel_binding,
            cancel_keys: HashSet::new(),
        }
    }

    /// `hotkey_vk` mirrors the keys `config::Hotkey::to_shortcut` can register
    /// (`parse_key_code`): F1-F12, letters, the top digit row, the NumPad
    /// canonical names and SPACE/ENTER/TAB. Everything else matches nothing.
    #[test]
    fn hotkey_vk_mirrors_the_registered_shortcut_keys() {
        for number in 1u32..=12 {
            assert_eq!(hotkey_vk(&format!("F{number}")), Some(0x6F + number));
        }
        assert_eq!(hotkey_vk("w"), Some(0x57));
        assert_eq!(hotkey_vk("A"), Some(0x41));
        assert_eq!(hotkey_vk("0"), Some(0x30));
        assert_eq!(hotkey_vk("9"), Some(0x39));
        for digit in 0u32..=9 {
            assert_eq!(hotkey_vk(&format!("NUMPAD{digit}")), Some(0x60 + digit));
        }
        assert_eq!(hotkey_vk("NUMPAD_MULTIPLY"), Some(0x6A));
        assert_eq!(hotkey_vk("NUMPAD_ADD"), Some(0x6B));
        assert_eq!(hotkey_vk("NUMPAD_SUBTRACT"), Some(0x6D));
        assert_eq!(hotkey_vk("NUMPAD_DECIMAL"), Some(0x6E));
        assert_eq!(hotkey_vk("NUMPAD_DIVIDE"), Some(0x6F));
        assert_eq!(hotkey_vk("SPACE"), Some(0x20));
        assert_eq!(hotkey_vk("ENTER"), Some(0x0D));
        assert_eq!(hotkey_vk("TAB"), Some(0x09));
        // Keys `parse_key_code` rejects must not match either.
        assert_eq!(hotkey_vk(""), None);
        assert_eq!(hotkey_vk("F13"), None);
        assert_eq!(hotkey_vk("HOME"), None);
        assert_eq!(hotkey_vk("END"), None);
        assert_eq!(hotkey_vk("VK_41"), None);
    }

    /// Scenario 1: the player holds W (the game already saw its press) while
    /// the saved combo is Ctrl+W and an intercept key starts the session.
    /// Only the intercepted key is taken over: W's release reaches the game
    /// exactly once, the intercepted key's release belongs to the session,
    /// its held repeats cannot re-cancel, and a fresh re-press still cancels.
    #[test]
    fn intercept_start_keeps_game_held_keys_with_the_game() {
        let cancel_binding = binding(vec![crate::config::HotkeyModifier::Ctrl], "W", true);
        let cancel_keys: HashSet<u32> = HashSet::from([0x60]); // NUMPAD0 bound to the action

        // At arm time W (movement) and NUMPAD0 (just pressed) are held.
        let mut pairing = KeyPairing::new(HashSet::from([0x57, 0x60]));
        pairing.inherit_activation(&activation_keys_for_start(
            CaptureStart::Intercept,
            &cancel_binding,
            &cancel_keys,
        ));
        assert_eq!(pairing.preheld, HashSet::from([0x57]));
        assert_eq!(pairing.swallowed, HashSet::from([0x60]));

        // W's release passes to the game, exactly once.
        assert!(!pairing.on_up(0x57));
        assert!(!pairing.on_up(0x57));

        let translator = Translator::new(0, false);
        // Holding the intercepted key cannot re-cancel: its auto-repeat is
        // already swallowed and marked as a repeat, never a fresh gesture.
        assert_eq!(pairing.on_down(0x60), (true, false));
        let mut repeat = raw(0x60);
        repeat.repeat = true;
        assert!(!cancel_decision(
            &cancel_binding,
            &cancel_keys,
            &repeat,
            &translator
        ));

        // The intercepted key's release belongs to the session...
        assert!(pairing.on_up(0x60));
        assert!(pairing.drain_complete());
        // ...and a fresh re-press of the same key cancels.
        assert_eq!(pairing.on_down(0x60), (true, true));
        assert!(cancel_decision(
            &cancel_binding,
            &cancel_keys,
            &raw(0x60),
            &translator
        ));
    }

    /// Scenario 2: the saved global combo is switched off; a session started
    /// by the button or by an intercept key must not take the combo's key
    /// from the game and must not cancel on it — Ctrl+A keeps selecting text.
    #[test]
    fn disabled_global_binding_neither_takes_keys_nor_cancels() {
        let disabled = binding(vec![crate::config::HotkeyModifier::Ctrl], "A", false);
        let intercept_keys: HashSet<u32> = HashSet::from([0x70]); // F8 bound to the action

        // Button start: the held A stays game-owned.
        let mut pairing = KeyPairing::new(HashSet::from([0x41]));
        pairing.inherit_activation(&activation_keys_for_start(
            CaptureStart::Button,
            &disabled,
            &intercept_keys,
        ));
        assert_eq!(pairing.preheld, HashSet::from([0x41]));
        assert!(!pairing.on_up(0x41));

        // Intercept start: only the bound intercept key is taken over.
        let mut pairing = KeyPairing::new(HashSet::from([0x41, 0x70]));
        pairing.inherit_activation(&activation_keys_for_start(
            CaptureStart::Intercept,
            &disabled,
            &intercept_keys,
        ));
        assert_eq!(pairing.preheld, HashSet::from([0x41]));
        assert_eq!(pairing.swallowed, HashSet::from([0x70]));

        // The disabled combo matches nothing...
        let mut translator = Translator::new(0, false);
        translator.update_modifiers(platform::VK_LCONTROL, true);
        assert!(!hotkey_matches(&disabled, 0x41, &translator));
        assert!(!cancel_decision(
            &disabled,
            &intercept_keys,
            &raw(0x41),
            &translator
        ));
        // ...so Ctrl+A still produces the editor's select-all command.
        let translated = translator.translate(&raw(platform::VK_A));
        assert_eq!(translated.unwrap().command.as_deref(), Some("select_all"));
        // The same combination, once enabled, cancels again.
        let enabled = binding(vec![crate::config::HotkeyModifier::Ctrl], "A", true);
        assert!(hotkey_matches(&enabled, 0x41, &translator));
    }

    /// Scenario 3: a global NumPad combination with NumLock on (the hook
    /// reports VK 0x65) cancels on a fresh re-press, while the top digit row
    /// stays a different key and the held chord cannot cancel by itself.
    #[test]
    fn numpad_combo_repeat_cancels_and_differs_from_the_digit_row() {
        assert_eq!(hotkey_vk("NUMPAD5"), Some(0x65));
        assert_eq!(hotkey_vk("5"), Some(0x35));

        let combo = binding(vec![crate::config::HotkeyModifier::Ctrl], "NUMPAD5", true);
        // Global-hotkey start: Ctrl was delivered to the game, NUMPAD5 was
        // consumed by the registered shortcut.
        let mut pairing = KeyPairing::new(HashSet::from([0xA2, 0x65]));
        pairing.inherit_activation(&activation_keys_for_start(
            CaptureStart::GlobalHotkey,
            &combo,
            &HashSet::new(),
        ));
        assert_eq!(pairing.swallowed, HashSet::from([0x65]));
        assert_eq!(pairing.preheld, HashSet::from([0xA2]));
        assert!(!pairing.on_up(0xA2), "the game keeps Ctrl's release");

        let mut translator = Translator::new(0, false);
        translator.update_modifiers(platform::VK_LCONTROL, true);
        // Repeating the same combination cancels...
        assert!(cancel_decision(
            &combo,
            &HashSet::new(),
            &raw(0x65),
            &translator
        ));
        // ...the top digit row does not...
        assert!(!cancel_decision(
            &combo,
            &HashSet::new(),
            &raw(0x35),
            &translator
        ));
        // ...and an auto-repeat of the held chord cannot cancel either.
        let mut repeat = raw(0x65);
        repeat.repeat = true;
        assert!(!cancel_decision(
            &combo,
            &HashSet::new(),
            &repeat,
            &translator
        ));
    }

    /// Scenario 4 (start side): the stock Ctrl+Shift+F8 takes over only F8;
    /// Shift and Ctrl releases reach the game, a switched-off binding and the
    /// button take over nothing.
    #[test]
    fn global_hotkey_start_takes_over_only_the_combo_key() {
        let combo = crate::config::Hotkey::default_no_focus_capture();
        assert_eq!(
            activation_keys_for_start(CaptureStart::GlobalHotkey, &combo, &HashSet::new()),
            HashSet::from([0x77])
        );
        let off = binding(combo.modifiers.clone(), "F8", false);
        assert!(
            activation_keys_for_start(CaptureStart::GlobalHotkey, &off, &HashSet::new()).is_empty()
        );
        assert!(
            activation_keys_for_start(CaptureStart::Button, &combo, &HashSet::from([0x77]),)
                .is_empty()
        );

        let mut pairing = KeyPairing::new(HashSet::from([0xA0, 0xA2, 0x77]));
        pairing.inherit_activation(&activation_keys_for_start(
            CaptureStart::GlobalHotkey,
            &combo,
            &HashSet::new(),
        ));
        // F8 repeats stay swallowed while the chord is held...
        assert_eq!(pairing.on_down(0x77), (true, false), "F8 repeats stay ours");
        // ...Shift and Ctrl releases reach the game, F8's release is ours.
        assert!(!pairing.on_up(0xA0));
        assert!(!pairing.on_up(0xA2));
        assert!(pairing.on_up(0x77), "F8 was never delivered to the game");
    }

    /// Scenario 4 (hold safety): the OS shortcut handler may only cancel on a
    /// genuine re-press — the combo key must have been seen released since
    /// arming, so holding the chord can neither cancel nor restart.
    #[test]
    fn held_activation_chord_cannot_retrigger_or_restart() {
        let mut session = session_for(crate::config::Hotkey::default_no_focus_capture());
        assert!(!session.hotkey_retrigger_allowed());
        // An unrelated release does not re-arm the gesture.
        session.note_release(0x60);
        assert!(!session.hotkey_retrigger_allowed());
        // The player releases F8, then presses it again: that re-press may
        // cancel, and the flag survives phase changes in the same session.
        session.phase = Phase::Swallowing;
        session.note_release(0x77);
        assert!(session.hotkey_retrigger_allowed());
    }

    /// Scenario 4 (stroke dispatch): Escape and Enter produce exactly one
    /// command per press (repeats carry the repeat flag instead), a fresh
    /// combo press replaces the payload with a single cancel command, and the
    /// intercept key cancels exactly the same way — nothing dispatches twice.
    #[test]
    fn session_strokes_dispatch_once_without_double_send() {
        let combo = crate::config::Hotkey::default_no_focus_capture();
        let cancel_keys: HashSet<u32> = HashSet::from([0x21]); // PAGEUP bound to the action
        let mut translator = Translator::new(0, false);

        // Escape: exactly one cancel-free command.
        assert!(!cancel_decision(
            &combo,
            &cancel_keys,
            &raw(0x1B),
            &translator
        ));
        let translated = translator.translate(&raw(0x1B));
        assert_eq!(
            resolve_payload(translated, false, &translator)
                .unwrap()
                .command
                .as_deref(),
            Some("escape")
        );
        // Its auto-repeat carries the repeat flag instead of a second fresh
        // command.
        let mut repeat = raw(0x1B);
        repeat.repeat = true;
        let translated = translator.translate(&repeat);
        assert!(translated.unwrap().repeat);

        // Enter with Shift: one newline per press.
        translator.update_modifiers(platform::VK_LSHIFT, true);
        let translated = translator.translate(&raw(platform::VK_RETURN));
        assert_eq!(
            resolve_payload(translated, false, &translator)
                .unwrap()
                .command
                .as_deref(),
            Some("newline")
        );
        translator.update_modifiers(platform::VK_LSHIFT, false);

        // A fresh combo press with the chord held: one cancel command
        // replaces the (absent) typed payload...
        translator.update_modifiers(platform::VK_LCONTROL, true);
        translator.update_modifiers(platform::VK_LSHIFT, true);
        let translated = translator.translate(&raw(0x77));
        assert!(translated.is_none());
        assert!(cancel_decision(
            &combo,
            &cancel_keys,
            &raw(0x77),
            &translator
        ));
        assert_eq!(
            resolve_payload(translated, true, &translator)
                .unwrap()
                .command
                .as_deref(),
            Some("cancel_capture")
        );
        // ...and the intercept key cancels through the same single-payload
        // decision.
        assert!(cancel_decision(
            &combo,
            &cancel_keys,
            &raw(0x21),
            &translator
        ));
        let payload = resolve_payload(None, true, &translator).unwrap();
        assert_eq!(payload.command.as_deref(), Some("cancel_capture"));
        // An unforwarded Armed-phase observation can never dispatch.
        let mut observed = raw(0x21);
        observed.forward = false;
        assert!(!cancel_decision(
            &combo,
            &cancel_keys,
            &observed,
            &translator
        ));
    }

    fn raw(vk: u32) -> RawKeyEvent {
        RawKeyEvent {
            vk,
            scan: 0,
            flags: 0,
            down: true,
            repeat: false,
            forward: true,
        }
    }
}

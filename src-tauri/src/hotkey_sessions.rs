//! The lifecycle of hotkey recording: what Rust suspends around the
//! window-side recording and restores after it (ROADMAP-154; contract
//! «Подготовка» §3.1 and «Возврат к работе» §3.4).
//!
//! The recording itself lives in the focused window: DOM key events fix the
//! combination. Rust owns everything around it. [`prepare`] suspends, in one
//! serialized pass, every own registration that could intercept the keys the
//! user is about to press — this module's global shortcuts and, through its
//! separate owner ([`crate::ocr::OcrService`]), the OCR capture shortcut —
//! and returns the id of the prepared session. [`restore`] brings the
//! registrations back: the module's per the current settings, the OCR
//! shortcut exactly as the session saved it.
//!
//! The guarantees the contract asks for:
//!
//! * **Serialization.** Both commands run under
//!   [`crate::hotkeys::lock_hotkey_operations`], so a restore cannot interleave
//!   with a prepare (and, once the save commands take the same lock, neither
//!   can a settings save — the registration/save/rollback sequence of
//!   contract §4).
//! * **Mutual exclusion with capture.** A no-focus capture session and a
//!   recording never own the keyboard together. `prepare` rejects while a
//!   capture runs and re-checks — under the capture transition lock — that no
//!   capture armed while the suspension was in flight; a capture in turn
//!   cannot arm over a prepared recording ([`crate::capture::arm_for_target`]).
//!   The transition lock is never held across an `await`: the decision runs
//!   under it, the rollback runs after it is released.
//! * **Late and repeated restores.** The session id decides. A restore of the
//!   current session restores; a restore of the session restored just before
//!   is a safe no-op; a foreign, replaced or stale id ends nothing and is
//!   reported stale — a late answer never changes the new session's state.
//!   The UI stays in sync with an abandoned session the same way: once the
//!   monitor restored it, the book is clean, and whatever the window asks
//!   later converges to a no-op (`Ok` for the restored id, stale for anything
//!   else) without touching the field.
//! * **WebView destruction.** The restoration is Rust's job even when the
//!   window that drives the recording is destroyed without an explicit
//!   command ([`restore_for_webview_destroyed`]); a prepare whose window
//!   disappeared mid-flight restores itself instead of publishing
//!   ([`prepare`]), and a session abandoned for [`SESSION_TIMEOUT`] is
//!   restored by the monitor thread.
//! * **Synthetic PTT.** The virtual PTT output is withheld for the whole
//!   session (the contract's «Выход PTT и собственный вход», «собственный
//!   синтетический ввод не должен… попадать в запись»): `prepare` arms the
//!   controller's press gate and rejects while an active hold exists
//!   ([`crate::virtual_ptt::PttController::begin_recording_suppression`] —
//!   the busy check and the arm are one critical section, so a hold racing
//!   the preparation either presses before it or is withheld by the gate),
//!   a holder arriving mid-recording keeps counting without injecting, and
//!   every session-end path (explicit restore, the monitor, a destroyed
//!   window, a rolled-back prepare) lifts the gate through
//!   [`restore_suspended`] so the holders re-press — the lease state is never
//!   lost across a session.
//! * **Failures.** `prepare` restores whatever it already suspended before
//!   reporting an error, and a failed OCR release propagates while the owner
//!   state still knows the binding. `restore` brings back every unrelated
//!   binding even when an individual registration is refused, and reports the
//!   combined failure instead of inventing success.
//! * **Suppression of own commands — only while prepared.** While a session
//!   is prepared the app's own dispatch paths stay quiet via
//!   [`own_commands_blocked`]: the intercept bindings, the registered
//!   shortcuts, the OCR key, the sound panel and main window handlers.
//!   Foreign programs receive every key untouched. After the restore there is
//!   deliberately **no** global hold-down block: the original press cannot
//!   fire a command (the combination was not registered while it went down,
//!   and every shortcut is registered with `MOD_NOREPEAT`, so its repeats
//!   fire no `WM_HOTKEY` either), the focused window drains its own keys, and
//!   the hook gates its bindings while the session runs. A block that
//!   outlived the restore by the hold of the keys would break the contract's
//!   «После восстановления новые нажатия обрабатываются штатно, даже если
//!   модификаторы ещё удерживаются» — Ctrl+D after a recorded Ctrl+K — and a
//!   fresh press of the same key after its release.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_global_shortcut::Shortcut;
use tracing::{debug, info, warn};

use crate::config::Hotkey;
use crate::state::AppState;

/// Tauri event emitted when the emergency timeout restores an abandoned
/// recording session (the monitor thread). The window that drove the session
/// may still show the recording as live — this event is the signal to reset
/// that state: the session with this id is over, Rust is restoring its
/// registrations, and a later `restore_hotkey_recording` of the id converges
/// to a safe no-op. Payload: [`HotkeyRecordingForceRestoredDto`].
pub const HOTKEY_RECORDING_FORCE_RESTORED_EVENT: &str = "hotkey-recording://force-restored";

/// Payload of [`HOTKEY_RECORDING_FORCE_RESTORED_EVENT`].
#[derive(Debug, Clone, Serialize)]
pub struct HotkeyRecordingForceRestoredDto {
    /// The id of the abandoned session the monitor is restoring.
    pub session_id: u64,
}

/// The emergency timeout: a session restored by nobody for this long is
/// abandoned — the window that drives the recording is gone or hung without
/// an explicit restore. The monitor thread restores its registrations and
/// reports the abandonment to the window through
/// [`HOTKEY_RECORDING_FORCE_RESTORED_EVENT`]. The window deliberately exceeds
/// any human stay in a recording field: the timer may only cancel a truly
/// abandoned recording, never an active one (the contract's «Аварийный таймер
/// может только отменить заброшенную запись»).
const SESSION_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// How often the monitor thread looks for a session past its timeout.
const MONITOR_INTERVAL: Duration = Duration::from_secs(1);

/// A prepared recording session: what was suspended on its behalf.
struct SuspendedSession {
    id: u64,
    /// When the suspension completed, for the emergency timeout.
    prepared_at: Instant,
    /// The module-owned shortcuts that were registered when the session was
    /// prepared — the owners a conflict check compares against while the
    /// registrations are suspended (ROADMAP-154, «сохранить владельцев для
    /// поиска дублей»).
    module_owners: Vec<Shortcut>,
    /// The OCR capture binding that was registered, carried so only this
    /// session's restore may register it again — through its owner, the
    /// [`crate::ocr::OcrService`].
    ocr_binding: Option<Hotkey>,
}

/// The lookup of a restore command: what the id asks for.
enum RestoreLookup {
    /// The session was restored just before: a safe no-op.
    AlreadyRestored,
    /// A foreign, replaced or stale id: restore nothing, report stale.
    Stale,
    /// The session that runs: take it and restore.
    Taken(SuspendedSession),
}

/// The book of recording sessions: at most one prepared session and the id of
/// the session restored last. The orchestration (the seams that unregister
/// and register) lives in [`prepare`]/[`restore`]; the book owns the
/// decisions and the state, so the tests can run them in isolation.
struct Book {
    inner: Mutex<BookInner>,
    /// The app handle the monitor thread needs for an emergency restore.
    app: OnceLock<AppHandle>,
}

struct BookInner {
    /// The session that runs, if any.
    active: Option<SuspendedSession>,
    /// The id of the session restored last: a repeated restore of it is safe
    /// and changes nothing (the contract's «Повторное восстановление
    /// безопасно»).
    last_restored: u64,
    /// The id the next session gets; sessions are numbered from 1.
    next_id: u64,
}

impl Book {
    fn new() -> Self {
        Self {
            inner: Mutex::new(BookInner {
                active: None,
                last_restored: 0,
                next_id: 1,
            }),
            app: OnceLock::new(),
        }
    }

    /// Publishes the prepared session and returns its id. Whatever ran before
    /// was taken and restored by the orchestration before this is called.
    fn publish_session(&self, module_owners: Vec<Shortcut>, ocr_binding: Option<Hotkey>) -> u64 {
        let mut inner = self.inner.lock();
        let id = inner.next_id;
        inner.next_id += 1;
        inner.active = Some(SuspendedSession {
            id,
            prepared_at: Instant::now(),
            module_owners,
            ocr_binding,
        });
        id
    }

    /// Takes the session that runs: the orchestration restores what it
    /// suspended. `None` when nothing is prepared.
    fn take_active(&self) -> Option<SuspendedSession> {
        self.inner.lock().active.take()
    }

    /// The id of the session that runs, if there is one.
    fn active_session_id(&self) -> Option<u64> {
        self.inner.lock().active.as_ref().map(|session| session.id)
    }

    /// Remembers the session as restored, so a repeated restore of it is a
    /// safe no-op.
    fn mark_restored(&self, session_id: u64) {
        self.inner.lock().last_restored = session_id;
    }

    /// What the restore command with this id asks for.
    ///
    /// The current session is taken — its restore starts here, so a second
    /// concurrent restore cannot take it twice. A foreign id, the id of a
    /// session replaced before its restore, or an id whose restore already
    /// ran ends nothing.
    fn take_for_restore(&self, session_id: u64) -> RestoreLookup {
        let mut inner = self.inner.lock();
        match inner.active.as_ref().map(|session| session.id) {
            Some(active) if active == session_id => {
                RestoreLookup::Taken(inner.active.take().expect("the active session is present"))
            }
            Some(_) => RestoreLookup::Stale,
            None if inner.last_restored == session_id => RestoreLookup::AlreadyRestored,
            None => RestoreLookup::Stale,
        }
    }

    /// Whether a prepared session runs.
    fn recording_active(&self) -> bool {
        self.inner.lock().active.is_some()
    }

    /// The id of the session that runs and began more than [`SESSION_TIMEOUT`]
    /// ago — one the window abandoned. The monitor thread acts on it.
    fn timeout_expired(&self, now: Instant) -> Option<u64> {
        let inner = self.inner.lock();
        let session = inner.active.as_ref()?;
        (now.duration_since(session.prepared_at) >= SESSION_TIMEOUT).then_some(session.id)
    }
}

/// The book of the process, set up once during app setup. Before it exists
/// nothing is prepared and nothing blocks.
static BOOK: OnceLock<Arc<Book>> = OnceLock::new();

fn book() -> Option<&'static Arc<Book>> {
    BOOK.get()
}

/// Whether a recording session is prepared right now. The mutual exclusion of
/// the contract reads this: a no-focus capture session and a recording never
/// own the keyboard at the same time, in both directions.
pub fn recording_active() -> bool {
    book().is_some_and(|book| book.recording_active())
}

/// Whether the app's own commands must stay quiet right now: a recording
/// session is prepared. There is no hold-down tail after the restore — see
/// the module documentation for why the original press and its repeats are
/// quiet without one, and why a global block would break Ctrl+D after a
/// recorded Ctrl+K. Foreign programs are never blocked by this — it gates
/// only the app's own dispatch paths (intercept bindings, registered
/// shortcuts, the OCR key, the sound panel and main window handlers).
pub fn own_commands_blocked() -> bool {
    recording_active()
}

/// Initializes the lifecycle: the book and the monitor thread that restores
/// an abandoned session. Called once during app setup, next to the hook and
/// the capture controller.
pub fn initialize(app_handle: AppHandle) {
    let book = BOOK.get_or_init(|| Arc::new(Book::new()));
    let _ = book.app.set(app_handle);

    static MONITOR_STARTED: OnceLock<()> = OnceLock::new();
    MONITOR_STARTED.get_or_init(|| {
        let owner = Arc::clone(book);
        let spawned = std::thread::Builder::new()
            .name("hotkey-recording-monitor".into())
            .spawn(move || loop {
                std::thread::sleep(MONITOR_INTERVAL);
                if let Some(id) = owner.timeout_expired(Instant::now()) {
                    warn!(
                        session = id,
                        "Hotkey recording session abandoned; restoring registrations"
                    );
                    if let Some(app) = owner.app.get() {
                        // The window may still show the recording as live:
                        // announce the abandonment before the restore runs, so
                        // the UI resets instead of waiting for a restore
                        // answer that converges to a no-op.
                        let _ = app.emit(
                            HOTKEY_RECORDING_FORCE_RESTORED_EVENT,
                            HotkeyRecordingForceRestoredDto { session_id: id },
                        );
                        tauri::async_runtime::spawn(restore(app.clone(), id));
                    }
                }
            });
        if let Err(error) = spawned {
            warn!(error = %error, "Hotkey recording monitor unavailable; an abandoned session keeps the registrations suspended until the window is destroyed");
        }
    });
    info!("Hotkey recording lifecycle initialized");
}

/// Prepares a recording session (the contract's «Подготовка»): finishes the
/// previous recording, checks that no capture session owns the keyboard,
/// suspends the OCR capture shortcut through its owner and the module's
/// global shortcuts, and returns the id of the session. The caller passes the
/// id back to [`restore`].
///
/// On any failure everything already suspended is restored before the error
/// is reported — a failed preparation leaves the registrations exactly as
/// they were. The OCR release failure propagates before anything else is
/// suspended, and the OCR owner keeps its truth about the binding, so the
/// retry releases it again.
pub async fn prepare(app: AppHandle) -> Result<u64, String> {
    let Some(book) = book() else {
        return Err("hotkey_recording_unavailable".to_string());
    };
    let _operations = crate::hotkeys::lock_hotkey_operations().await;

    // Activating the field finishes the previous recording: its
    // registrations come back before the new suspension starts. A restore
    // that failed leaves the registrations uncertain, so no new session is
    // prepared over it — the caller reports the problem.
    if let Some(replaced) = book.take_active() {
        let replaced_id = replaced.id;
        info!(
            session = replaced_id,
            "Hotkey recording replaced by a new preparation"
        );
        let outcome = restore_suspended(app.clone(), replaced.ocr_binding).await;
        book.mark_restored(replaced_id);
        outcome?;
    }

    // A capture session and a recording never own the keyboard together. The
    // check runs under the capture transition lock, the same lock the capture
    // arms its sessions under, so a capture that starts concurrently is
    // either seen here or catches the prepared session below.
    {
        let _transition = crate::capture::recording_exclusion_lock();
        if crate::capture::is_active() {
            return Err("no_focus_capture_active".to_string());
        }
    }

    // The virtual PTT output is withheld for the whole session: the recording
    // window cannot tell synthesized input from a real key, so a hold that
    // starts around the preparation must not inject anything. The busy check
    // and the arm are one critical section on the controller's inner mutex —
    // the same flag the press gate reads — so a racing hold either presses
    // before the check (busy) or is withheld until the restore. A busy return
    // lifts the arm before the error so a press withheld in the meantime is
    // not lost (the contract's «Выход PTT и собственный вход»).
    let ptt = crate::virtual_ptt::controller();
    if ptt.begin_recording_suppression() {
        ptt.end_recording_suppression();
        warn!("Hotkey recording rejected: the virtual PTT hold is active");
        return Err("virtual_ptt_held".to_string());
    }

    let Some(app_state) = app.try_state::<AppState>() else {
        ptt.end_recording_suppression();
        return Err("app_state_unavailable".to_string());
    };

    // Suspend the OCR capture shortcut through its owner first: a failure
    // here suspends nothing and reports before any registration was touched.
    let ocr_binding = match crate::commands::ocr::suspend_ocr_capture_for_recording(
        app.clone(),
        app_state.inner(),
    )
    .await
    {
        Ok(binding) => binding,
        Err(error) => {
            ptt.end_recording_suppression();
            return Err(error);
        }
    };

    // Suspend the module's own registrations, keeping the owners that were
    // registered for the conflict checks of the validation pass.
    let module_owners = crate::hotkeys::tracked_shortcuts_snapshot();
    // The Box<dyn StdError> is converted before the branch: the non-Send
    // error must never be a live generator state across the await below, or
    // the whole command future stops being Send.
    let unregister_result = crate::hotkeys::unregister_all_hotkeys(&app).map_err(|e| e.to_string());
    if let Err(error) = unregister_result {
        // Nothing was published yet: bring the OCR shortcut back and report.
        if let Err(rollback_error) = restore_suspended(app.clone(), ocr_binding.clone()).await {
            warn!(error = %rollback_error, "Failed to roll the OCR suspension back");
        }
        return Err(format!("hotkey_recording_suspend_failed: {error}"));
    }

    // Publish under the capture transition lock, or detect a capture that
    // armed while the suspension was in flight. The whole decision runs under
    // the lock — never across an await — and the rollback of the armed case
    // runs after it is released, so the capture never waits on a suspension
    // that is already being undone.
    let published = {
        let _transition = crate::capture::recording_exclusion_lock();
        if crate::capture::is_active() {
            None
        } else {
            Some(book.publish_session(module_owners.clone(), ocr_binding.clone()))
        }
    };
    let Some(id) = published else {
        warn!("No-focus capture armed during the hotkey recording preparation; rolling back");
        if let Err(error) = restore_suspended(app.clone(), ocr_binding.clone()).await {
            warn!(error = %error, "Failed to roll back the hotkey recording preparation");
        }
        return Err("no_focus_capture_active".to_string());
    };

    // The window that drives the recording may have been destroyed while the
    // suspension was in flight: restore immediately instead of leaving the
    // session to the emergency timeout. The restore runs inline — the async
    // [`restore`] would wait on the operations lock this function already
    // holds — and stays stale-safe: the operations lock keeps every other
    // restore away while this runs.
    if app.get_webview_window("main").is_none() {
        warn!(
            session = id,
            "Main window is gone; the prepared recording is restored at once"
        );
        if book.take_active().is_some() {
            let outcome = restore_suspended(app.clone(), ocr_binding).await;
            book.mark_restored(id);
            if let Err(error) = outcome {
                warn!(
                    session = id,
                    error = %error,
                    "Failed to restore the session of a destroyed window"
                );
            }
        }
        return Err("hotkey_recording_window_destroyed".to_string());
    }

    info!(
        session = id,
        module_shortcuts = module_owners.len(),
        ocr = ocr_binding.is_some(),
        "Hotkey recording prepared; own registrations suspended"
    );
    Ok(id)
}

/// Restores the registrations the session with this id suspended (the
/// contract's «Возврат к работе»): the module's per the current settings, the
/// OCR capture shortcut exactly as the session saved it.
///
/// A restore of the session that was restored just before is a safe no-op —
/// including the restore the monitor or the destroyed-window path already
/// ran, so the window never desyncs from the book: whatever it asks after an
/// automatic restoration converges to this no-op. A foreign, replaced or
/// stale id restores nothing and is reported stale, so a late answer never
/// changes the state of the session that runs now.
pub async fn restore(app: AppHandle, session_id: u64) -> Result<(), String> {
    let Some(book) = book() else {
        return Err("hotkey_recording_unavailable".to_string());
    };
    let _operations = crate::hotkeys::lock_hotkey_operations().await;

    let session = match book.take_for_restore(session_id) {
        RestoreLookup::AlreadyRestored => {
            debug!(
                session = session_id,
                "Hotkey recording session was already restored"
            );
            return Ok(());
        }
        RestoreLookup::Stale => {
            debug!(
                session = session_id,
                "Hotkey recording session restore is stale; changing nothing"
            );
            return Err("hotkey_recording_session_stale".to_string());
        }
        RestoreLookup::Taken(session) => session,
    };

    let outcome = restore_suspended(app, session.ocr_binding).await;
    book.mark_restored(session_id);
    match &outcome {
        Ok(()) => info!(
            session = session_id,
            module_shortcuts = session.module_owners.len(),
            "Hotkey recording session restored; registrations are back"
        ),
        Err(error) => warn!(
            session = session_id,
            module_shortcuts = session.module_owners.len(),
            error = %error,
            "Hotkey recording session restored with failures"
        ),
    }
    outcome
}

/// Restores a suspension: the module's global shortcuts per the current
/// settings and the OCR capture shortcut through its owner, with exactly the
/// binding the session saved (`None` — OCR held no shortcut). Every unrelated
/// binding comes back even when an individual registration is refused; the
/// combined failure is reported so the caller never invents success.
async fn restore_suspended(app: AppHandle, ocr_binding: Option<Hotkey>) -> Result<(), String> {
    // The module's registrations come back per the current settings:
    // `reregister_hotkeys` continues past individual failures and reports the
    // combined error.
    let module_outcome =
        crate::hotkeys::reregister_hotkeys(&app).map_err(|error| error.to_string());

    // The OCR capture shortcut returns through its owner, with exactly the
    // binding this session saved.
    let ocr_outcome = match app.try_state::<AppState>() {
        Some(app_state) => {
            crate::commands::ocr::resume_ocr_capture_after_recording(
                app.clone(),
                app_state.inner(),
                ocr_binding,
            )
            .await
        }
        None => Err("app_state_unavailable".to_string()),
    };

    // The recording is over: lift the PTT press gate and re-press the
    // combination for the holders that survived the session (the contract's
    // «не потерять состояния leases»). Runs whatever the registration outcome
    // was — the key state must not depend on a failed re-registration. Every
    // session-end path funnels through here, including a rolled-back prepare.
    crate::virtual_ptt::controller().end_recording_suppression();

    match (module_outcome, ocr_outcome) {
        (Ok(()), Ok(())) => Ok(()),
        (module_outcome, ocr_outcome) => {
            let mut failures: Vec<String> = Vec::new();
            if let Err(error) = module_outcome {
                failures.push(format!("hotkeys: {error}"));
            }
            if let Err(error) = ocr_outcome {
                failures.push(format!("ocr: {error}"));
            }
            Err(failures.join("; "))
        }
    }
}

/// Restores the prepared session's registrations when the main window — the
/// WebView that drives the recording — is destroyed: the restoration is
/// Rust's job even without an explicit restore command. A safe no-op when
/// nothing is prepared; the restore of the session that runs at this moment
/// cannot be clobbered by a later command, its id decides. A destruction that
/// races an in-flight prepare is covered too: [`prepare`] checks the window
/// before it hands the id out and restores itself.
pub fn restore_for_webview_destroyed(app: AppHandle) {
    let Some(book) = book() else {
        return;
    };
    let Some(id) = book.active_session_id() else {
        return;
    };
    info!(
        session = id,
        "Main window destroyed; restoring hotkey registrations"
    );
    tauri::async_runtime::spawn(restore(app, id));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared_book() -> (Arc<Book>, u64) {
        let book = Arc::new(Book::new());
        let id = book.publish_session(Vec::new(), None);
        (book, id)
    }

    fn chord_hotkey(key: &str) -> Hotkey {
        Hotkey {
            modifiers: vec![crate::config::HotkeyModifier::Ctrl],
            key: key.to_string(),
            enabled: true,
        }
    }

    #[test]
    fn sessions_are_numbered_and_the_last_one_replaces_the_running() {
        let book = Arc::new(Book::new());

        let first = book.publish_session(Vec::new(), None);
        let second = book.publish_session(Vec::new(), None);
        assert_eq!(first, 1);
        assert_eq!(second, 2);
        assert_eq!(book.active_session_id(), Some(second));

        // The orchestration restores the taken session before publishing the
        // next one; the book hands out exactly what ran.
        let taken = book.take_active().expect("the session runs");
        assert_eq!(taken.id, second);
        assert_eq!(book.active_session_id(), None);
    }

    #[test]
    fn a_prepared_session_keeps_the_owners_it_suspended() {
        let book = Arc::new(Book::new());

        let owners = vec![Shortcut::new(None, tauri_plugin_global_shortcut::Code::F24)];
        let binding = chord_hotkey("F5");
        let id = book.publish_session(owners.clone(), Some(binding.clone()));

        let taken = book.take_active().expect("the session runs");
        assert_eq!(taken.id, id);
        assert_eq!(taken.module_owners, owners);
        assert_eq!(taken.ocr_binding, Some(binding));
    }

    #[test]
    fn restore_decisions_distinguish_current_repeated_and_foreign_ids() {
        let (book, id) = prepared_book();

        // A foreign id is stale while another session runs.
        assert!(matches!(
            book.take_for_restore(id + 100),
            RestoreLookup::Stale
        ));

        // The current session is taken exactly once.
        assert!(matches!(book.take_for_restore(id), RestoreLookup::Taken(_)));
        // Between the take and the mark the id is not yet "restored": a
        // second restore in that window is stale, and the orchestration
        // serializes restores so the window is never observed.
        assert!(matches!(book.take_for_restore(id), RestoreLookup::Stale));

        // After the mark the same id restores nothing — the safe repeat the
        // window runs into after an automatic restoration.
        book.mark_restored(id);
        assert!(matches!(
            book.take_for_restore(id),
            RestoreLookup::AlreadyRestored
        ));
        // A foreign id stays stale.
        assert!(matches!(
            book.take_for_restore(id + 100),
            RestoreLookup::Stale
        ));
    }

    /// No hold-down tail: a session blocks the own commands only while it is
    /// prepared (the free `own_commands_blocked` delegates to exactly this).
    /// After the restore a new press works even with the modifiers still
    /// held — Ctrl+D after a recorded Ctrl+K — and a fresh press of the same
    /// key works after its release. The original press and its repeats are
    /// quiet without any tail: the session covers them, and the registration
    /// itself is `MOD_NOREPEAT`.
    #[test]
    fn recording_is_active_only_while_a_session_is_prepared() {
        let book = Arc::new(Book::new());
        assert!(!book.recording_active());

        book.publish_session(Vec::new(), None);
        assert!(book.recording_active());

        // The session is restored: nothing stays blocked, whatever the OS
        // still reports as held.
        let taken = book.take_active().expect("the session runs");
        book.mark_restored(taken.id);
        assert!(!book.recording_active());
    }

    #[test]
    fn the_emergency_timeout_only_fires_for_a_running_session() {
        let (book, id) = prepared_book();
        let now = Instant::now();

        assert_eq!(book.timeout_expired(now), None, "fresh session");
        assert_eq!(
            book.timeout_expired(now + SESSION_TIMEOUT - Duration::from_secs(1)),
            None,
            "not yet abandoned"
        );
        assert_eq!(
            book.timeout_expired(now + SESSION_TIMEOUT),
            Some(id),
            "abandoned"
        );

        // Over: nothing is abandoned anymore.
        let taken = book.take_active().expect("the session runs");
        book.mark_restored(taken.id);
        assert_eq!(book.timeout_expired(now + SESSION_TIMEOUT), None);
    }
}

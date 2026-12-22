//! Sound Panel Keyboard Hook
//!
//! Low-level keyboard hook для звуковой панели и Intercept-режима.
//! A-Z/Escape обрабатываются самим окном через DOM keydown.
//! Intercept (NumPad/F-keys) обрабатывается здесь.

use crate::soundpanel::intercept::InterceptSettings;
use crate::soundpanel::state::SoundPanelState;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::Arc;
use tauri::AppHandle;
use tracing::{debug, error, info, warn};

#[cfg(target_os = "windows")]
use windows::{
    core::*, Win32::Foundation::*, Win32::System::LibraryLoader::*,
    Win32::System::Threading::GetCurrentThreadId, Win32::UI::WindowsAndMessaging::*,
};

/// Safe storage for soundpanel hook state using OnceLock
#[cfg(target_os = "windows")]
static SP_HOOK_STATE: std::sync::OnceLock<Arc<SoundPanelState>> = std::sync::OnceLock::new();

/// Bounded dispatcher sender used by the hook callback. The callback only
/// snapshots an action and performs non-blocking `try_send`.
///
/// Stored as `Mutex<Option<..>>` instead of a bare `OnceLock` because the
/// dispatcher channel is torn down by `HookManager::stop()` (a Stop command is
/// sent and the dispatcher thread is joined). On a hypothetical re-init the
/// channel must be recreated, which a OnceLock cannot express.
#[cfg(target_os = "windows")]
static ACTION_DISPATCHER: std::sync::OnceLock<
    std::sync::Mutex<Option<SyncSender<DispatchCommand>>>,
> = std::sync::OnceLock::new();

#[cfg(target_os = "windows")]
fn action_dispatcher() -> &'static std::sync::Mutex<Option<SyncSender<DispatchCommand>>> {
    ACTION_DISPATCHER.get_or_init(|| std::sync::Mutex::new(None))
}

#[cfg(target_os = "windows")]
const ACTION_DISPATCH_CAPACITY: usize = 32;

#[cfg(target_os = "windows")]
enum DispatchCommand {
    Action(String),
    Stop,
}

fn should_bypass_intercept_for_soundpanel(window_focused: bool, vk_code: u32) -> bool {
    window_focused && (0x70..=0x7B).contains(&vk_code)
}

fn should_bypass_intercept(recording: bool, window_focused: bool, vk_code: u32) -> bool {
    recording || should_bypass_intercept_for_soundpanel(window_focused, vk_code)
}

/// Resolve the intercept binding for `vk_code` when intercept mode is enabled.
///
/// Returns `Some((key, action))` for a recognized, bound key and `None`
/// otherwise. Kept out of the `#[cfg(target_os = "windows")]` hook proc so the
/// swallow decision can be unit-tested on any host.
fn intercept_binding_for_key(intercept: &InterceptSettings, vk_code: u32) -> Option<(&str, &str)> {
    if !intercept.enabled {
        return None;
    }
    let key_name =
        crate::soundpanel::intercept::vk_to_name_for_mode(vk_code, intercept.allow_any_key)?;
    intercept
        .bindings
        .iter()
        .find(|b| b.key == key_name)
        .map(|b| (b.key.as_str(), b.action.as_str()))
}

#[cfg(target_os = "windows")]
fn enqueue_intercept_action(action: String) -> bool {
    // A poisoned lock only means a panic while holding it; treating that as
    // "no dispatcher" (key swallowed with a warn log) is safe here.
    let Ok(guard) = action_dispatcher().lock() else {
        return false;
    };
    let Some(sender) = guard.as_ref() else {
        return false;
    };
    match sender.try_send(DispatchCommand::Action(action)) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => false,
        Err(TrySendError::Disconnected(_)) => false,
    }
}

/// Low-level keyboard hook procedure: pass-through + Intercept mode
#[cfg(target_os = "windows")]
unsafe extern "system" fn soundpanel_keyboard_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code >= 0 {
        let kb_struct = *(l_param.0 as *const KBDLLHOOKSTRUCT);
        let vk_code = kb_struct.vkCode;
        let message = w_param.0 as u32;

        // ROADMAP-153: синтезированный PTT-ввод проходит насквозь (он должен
        // дойти до игры/войс-чата), но не обрабатывается самим приложением.
        // Проверка — самое первое действие, чтобы маркер не попал в
        // bookkeeping turn-taking, hotkey_recorder, capture и intercept.
        if crate::virtual_ptt::is_ptt_synthesized(kb_struct.dwExtraInfo) {
            return CallNextHookEx(HHOOK::default(), n_code, w_param, l_param);
        }

        // TASK-131: release bookkeeping for the turn-taking one-press latch.
        // Cheap in-memory work with no dispatch — and it must run even while a
        // capture session swallows the key below, so the next press after the
        // session ends fires again.
        if message == WM_KEYUP || message == WM_SYSKEYUP {
            crate::hotkeys::turn_taking::release_key(vk_code);
        }

        // ROADMAP-151: the native hotkey recording session observes every key
        // the already-installed hook reports. The feed runs after the
        // turn-taking release bookkeeping (its ordering rule) and never
        // swallows anything: a recording and a capture session never own the
        // keyboard at the same time, so the capture path below is untouched —
        // the recorder only observes.
        let recorder_down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
        if recorder_down || message == WM_KEYUP || message == WM_SYSKEYUP {
            crate::hotkey_recorder::runtime::feed_from_hook(
                vk_code,
                kb_struct.scanCode,
                (kb_struct.flags.0 & LLKHF_EXTENDED.0 as u32) != 0,
                recorder_down,
            );
        }

        // Experimental no-focus capture owns the keyboard while a session is
        // swallowing. This check stays ahead of intercept dispatch so bound
        // actions cannot fire from captured text.
        if crate::capture::handle_keyboard_hook(
            vk_code,
            kb_struct.scanCode,
            kb_struct.flags.0,
            message,
        ) {
            return LRESULT(1);
        }
        // Arming and preheld releases may intentionally pass through; they
        // must not also dispatch a discrete action or restart the capture.
        if crate::capture::is_active() {
            return CallNextHookEx(HHOOK::default(), n_code, w_param, l_param);
        }

        match message {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if let Some(state) = SP_HOOK_STATE.get() {
                    if should_bypass_intercept(
                        state.is_recording(),
                        state.is_window_focused(),
                        vk_code,
                    ) {
                        return CallNextHookEx(HHOOK::default(), n_code, w_param, l_param);
                    }

                    // ROADMAP-151: while a recording session runs (and until
                    // its keys are released), none of the app's own commands
                    // fire — intercept bindings included. The keys themselves
                    // pass through untouched: foreign programs keep working,
                    // the recorder observes them through the feed above.
                    if crate::hotkey_recorder::runtime::own_commands_blocked() {
                        return CallNextHookEx(HHOOK::default(), n_code, w_param, l_param);
                    }

                    let intercept = state.get_intercept();
                    if !intercept.enabled {
                        return CallNextHookEx(HHOOK::default(), n_code, w_param, l_param);
                    }

                    if let Some((key_name, action)) = intercept_binding_for_key(&intercept, vk_code)
                    {
                        // TASK-131: a held turn-taking key repeats WM_KEYDOWN;
                        // only the first keydown dispatches the action, the key
                        // is still swallowed either way.
                        if action == "turn_taking"
                            && !crate::hotkeys::turn_taking::acquire_key(vk_code)
                        {
                            debug!(
                                vk_code,
                                key = key_name,
                                "Intercept: turn-taking repeat swallowed"
                            );
                            return LRESULT(1);
                        }
                        let action = action.to_string();
                        if enqueue_intercept_action(action.clone()) {
                            debug!(vk_code, key = key_name, action, "Intercept: queued action");
                        } else {
                            // The key is still swallowed even when the action
                            // cannot be dispatched: letting it through would
                            // leak the intercepted keystroke to the app under
                            // focus (dispatcher full/dead/not initialized).
                            warn!(
                                vk_code,
                                key = key_name,
                                action,
                                "Intercept: action dropped, key swallowed anyway"
                            );
                        }
                        return LRESULT(1);
                    }
                } else {
                    error!("SP_HOOK_STATE not initialized");
                }
            }
            _ => {}
        }
    }

    CallNextHookEx(HHOOK::default(), n_code, w_param, l_param)
}

#[cfg(target_os = "windows")]
struct HookManagerInner {
    thread_id: u32,
    join_handle: std::thread::JoinHandle<()>,
    dispatcher_join_handle: std::thread::JoinHandle<()>,
}

/// Manager for the soundpanel keyboard hook lifecycle.
///
/// Stores the hook thread's join handle and thread ID so that `stop()` can
/// post `WM_QUIT`, wait for the thread to exit (which calls `UnhookWindowsHookEx`),
/// and guarantee cleanup.
pub struct HookManager {
    #[cfg(target_os = "windows")]
    inner: Option<HookManagerInner>,
}

impl Drop for HookManager {
    fn drop(&mut self) {
        self.stop();
    }
}

impl HookManager {
    /// Stop the keyboard hook thread.
    ///
    /// On Windows: posts `WM_QUIT` to the hook thread's message queue,
    /// joins the thread, and logs the result.
    /// The thread itself calls `UnhookWindowsHookEx` after the pump exits.
    #[cfg(target_os = "windows")]
    pub fn stop(&mut self) {
        if let Some(inner) = self.inner.take() {
            let tid = inner.thread_id;
            info!(thread_id = tid, "Stopping keyboard hook thread");

            if tid != 0 {
                let current_tid = unsafe { GetCurrentThreadId() };
                if tid == current_tid {
                    // stop() called from the hook thread itself.
                    // Post WM_QUIT but do NOT join the current thread.
                    info!("stop() called from hook thread; posting WM_QUIT without join");
                    unsafe {
                        PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)).ok();
                    }
                    return;
                }

                unsafe {
                    if PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)).is_err() {
                        error!(thread_id = tid, "Failed to post WM_QUIT to hook thread");
                    } else {
                        debug!(thread_id = tid, "WM_QUIT posted to hook thread");
                    }
                }
            } else {
                info!("Hook thread_id is 0; thread may have already exited");
            }

            match inner.join_handle.join() {
                Ok(_) => info!("Keyboard hook thread joined successfully"),
                Err(e) => error!("Hook thread panicked: {:?}", e),
            }

            // Take the sender out of shared state so a subsequent re-init can
            // install a fresh dispatcher channel.
            if let Ok(mut guard) = action_dispatcher().lock() {
                if let Some(sender) = guard.take() {
                    let _ = sender.send(DispatchCommand::Stop);
                }
            }
            match inner.dispatcher_join_handle.join() {
                Ok(_) => info!("Intercept action dispatcher joined successfully"),
                Err(e) => error!("Intercept action dispatcher panicked: {:?}", e),
            }
        }
    }

    /// No-op on non-Windows.
    #[cfg(not(target_os = "windows"))]
    pub fn stop(&mut self) {
        info!("Keyboard hook stop: no-op on non-Windows");
    }
}

/// Инициализировать keyboard hook для звуковой панели.
///
/// Returns a `HookManager` that can be used to stop the hook and join the thread.
pub fn initialize_soundpanel_hook(state: SoundPanelState, app_handle: AppHandle) -> HookManager {
    info!("initialize_soundpanel_hook called");

    #[cfg(target_os = "windows")]
    {
        // Ревью 002: предыдущий хук мог быть остановлен, пока клавиша
        // turn-taking была зажата — её WM_KEYUP тогда никто не увидел.
        // Чистый старт хука не наследует залипшие VK, первое нажатие после
        // перезапуска срабатывает.
        crate::hotkeys::turn_taking::reset_keys();
        let (dispatch_tx, dispatch_rx) = mpsc::sync_channel(ACTION_DISPATCH_CAPACITY);
        if let Ok(mut guard) = action_dispatcher().lock() {
            *guard = Some(dispatch_tx);
        }
        let dispatcher_join_handle = std::thread::spawn(move || {
            while let Ok(command) = dispatch_rx.recv() {
                match command {
                    DispatchCommand::Action(action) => {
                        crate::hotkeys::run_action(&app_handle, &action)
                    }
                    DispatchCommand::Stop => break,
                }
            }
        });

        let (tx, rx) = mpsc::channel::<u32>();

        let join_handle = std::thread::spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            debug!(thread_id = tid, "Hook thread started");

            // Create message queue BEFORE publishing readiness for stop().
            // Without a queue, PostThreadMessageW(WM_QUIT) would fail and
            // join() could hang indefinitely.
            let mut dummy: MSG = std::mem::zeroed();
            let _ = PeekMessageW(&mut dummy, HWND::default(), 0, 0, PM_NOREMOVE);
            debug!(thread_id = tid, "Message queue created via PeekMessageW");

            // Signal readiness: thread_id is now safe for PostThreadMessageW.
            // If the receiver is dropped (e.g. panic), sender returns Err –
            // we ignore that and proceed so the thread can exit cleanly.
            let _ = tx.send(tid);

            let state_arc = Arc::new(state);
            if SP_HOOK_STATE.set(state_arc.clone()).is_err() {
                error!("SP_HOOK_STATE already initialized");
                return;
            }
            debug!("SP_HOOK_STATE set safely");

            let module_handle = match GetModuleHandleW(PCWSTR::null()) {
                Ok(h) => h,
                Err(e) => {
                    error!(error = %e, "GetModuleHandleW failed, cannot set keyboard hook");
                    return;
                }
            };
            debug!("Got module handle");

            let hook_result = SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(soundpanel_keyboard_proc),
                module_handle,
                0,
            );

            let hook = match hook_result {
                Ok(h) => {
                    info!("SetWindowsHookExW SUCCESS");
                    // ROADMAP-151: the recorder starts sessions only when the
                    // hook is really installed — published here by the thread
                    // that owns it, and withdrawn when the hook is removed.
                    crate::hotkey_recorder::runtime::HOOK_INSTALLED
                        .store(true, std::sync::atomic::Ordering::Release);
                    h
                }
                Err(e) => {
                    error!(error = %e, "Failed to set keyboard hook");
                    return;
                }
            };

            info!("Keyboard hook initialized successfully, starting message pump");

            let mut msg: MSG = std::mem::zeroed();
            let mut msg_count = 0u32;
            loop {
                let ret = GetMessageW(&mut msg, HWND::default(), 0, 0);
                if ret.0 == 0 {
                    debug!(msg_count, "WM_QUIT received, exiting message pump");
                    break;
                }
                if ret.0 == -1 {
                    error!("GetMessageW failed, exiting message pump");
                    break;
                }
                msg_count += 1;
                DispatchMessageW(&msg);
                if msg_count.is_multiple_of(100) {
                    debug!(msg_count, "Message pump running");
                }
            }

            match UnhookWindowsHookEx(hook) {
                Ok(_) => info!("Keyboard hook uninstalled"),
                Err(e) => error!(error = %e, "Failed to unhook keyboard hook"),
            }
            // The hook is gone either way: an open recording session learns
            // this from its worker tick and cancels itself.
            crate::hotkey_recorder::runtime::HOOK_INSTALLED
                .store(false, std::sync::atomic::Ordering::Release);
        });

        // Block until the hook thread creates its message queue and sends
        // its thread_id. If the thread exits early (init failure, panic),
        // tx is dropped and recv() returns Err – we fall back to 0, which
        // stop() handles gracefully (skip PostThreadMessageW, join returns
        // immediately because the thread is already done).
        let thread_id = rx.recv().unwrap_or(0);

        HookManager {
            inner: Some(HookManagerInner {
                thread_id,
                join_handle,
                dispatcher_join_handle,
            }),
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        error!("Keyboard hook is only supported on Windows");
        HookManager {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::soundpanel::intercept::{InterceptBinding, InterceptSettings};

    #[test]
    fn recording_passes_bound_keys_through_before_dispatch() {
        for vk in [0x61, 0x70, 0x41, 0x1B] {
            assert!(should_bypass_intercept(true, false, vk));
            assert!(!should_bypass_intercept(false, false, vk));
        }
        assert!(should_bypass_intercept(false, true, 0x70));
        assert!(!should_bypass_intercept(false, true, 0x61));
    }

    /// ROADMAP-153: маркер синтезированного PTT-ввода распознаётся до любого
    /// dispatch — тот же предикат, что в начале `soundpanel_keyboard_proc`.
    #[test]
    fn ptt_synthesized_marker_is_filtered_before_any_dispatch() {
        assert!(crate::virtual_ptt::is_ptt_synthesized(
            crate::virtual_ptt::PTT_EXTRA_INFO
        ));
        // Обычный ввод (dwExtraInfo = 0 или постороннее значение) не фильтруется.
        assert!(!crate::virtual_ptt::is_ptt_synthesized(0));
        assert!(!crate::virtual_ptt::is_ptt_synthesized(0x1234));
    }

    #[test]
    fn recording_state_is_shared_and_does_not_change_persisted_intercept() {
        let state = SoundPanelState::new(String::new());
        let settings_before = serde_json::to_value(state.get_intercept()).unwrap();
        let clone = state.clone();
        assert!(!clone.is_recording());
        state.set_recording(true);
        assert!(clone.is_recording());
        clone.set_recording(false);
        assert!(!state.is_recording());
        assert_eq!(
            serde_json::to_value(state.get_intercept()).unwrap(),
            settings_before
        );
    }

    #[test]
    fn active_soundpanel_bypasses_intercept_only_for_f1_through_f12() {
        assert!(should_bypass_intercept_for_soundpanel(true, 0x70));
        assert!(should_bypass_intercept_for_soundpanel(true, 0x7B));
        assert!(!should_bypass_intercept_for_soundpanel(true, 0x6F));
        assert!(!should_bypass_intercept_for_soundpanel(true, 0x7C));
        assert!(!should_bypass_intercept_for_soundpanel(false, 0x70));
    }

    #[test]
    fn intercept_binding_resolved_when_enabled_and_bound() {
        let intercept = InterceptSettings {
            enabled: true,
            bindings: vec![InterceptBinding {
                key: "NUMPAD1".into(),
                action: "play_sound".into(),
            }],
            allow_any_key: false,
        };
        assert_eq!(
            intercept_binding_for_key(&intercept, 0x61),
            Some(("NUMPAD1", "play_sound"))
        );
    }

    #[test]
    fn intercept_binding_none_when_disabled() {
        let intercept = InterceptSettings {
            enabled: false,
            bindings: vec![InterceptBinding {
                key: "NUMPAD1".into(),
                action: "play_sound".into(),
            }],
            allow_any_key: false,
        };
        assert_eq!(intercept_binding_for_key(&intercept, 0x61), None);
    }

    #[test]
    fn intercept_binding_none_for_unbound_or_unrecognized_key() {
        let intercept = InterceptSettings {
            enabled: true,
            bindings: vec![InterceptBinding {
                key: "F5".into(),
                action: "mute_mic".into(),
            }],
            allow_any_key: false,
        };
        // NUMPAD1 not bound
        assert_eq!(intercept_binding_for_key(&intercept, 0x61), None);
        // 'A' is outside the interceptable key range
        assert_eq!(intercept_binding_for_key(&intercept, 0x41), None);
    }

    #[test]
    fn vk_to_name_maps_navigation_keys() {
        assert_eq!(
            crate::soundpanel::intercept::vk_to_name(0x21),
            Some("PAGEUP".into())
        );
        assert_eq!(
            crate::soundpanel::intercept::vk_to_name(0x22),
            Some("PAGEDOWN".into())
        );
        assert_eq!(
            crate::soundpanel::intercept::vk_to_name(0x23),
            Some("END".into())
        );
    }

    #[test]
    fn intercept_binding_navigation_keys_resolved_when_enabled_and_bound() {
        let intercept = InterceptSettings {
            enabled: true,
            bindings: vec![
                InterceptBinding {
                    key: "PAGEUP".into(),
                    action: "playback_pause".into(),
                },
                InterceptBinding {
                    key: "PAGEDOWN".into(),
                    action: "playback_stop".into(),
                },
                InterceptBinding {
                    key: "END".into(),
                    action: "playback_repeat".into(),
                },
            ],
            allow_any_key: false,
        };
        assert_eq!(
            intercept_binding_for_key(&intercept, 0x21),
            Some(("PAGEUP", "playback_pause"))
        );
        assert_eq!(
            intercept_binding_for_key(&intercept, 0x22),
            Some(("PAGEDOWN", "playback_stop"))
        );
        assert_eq!(
            intercept_binding_for_key(&intercept, 0x23),
            Some(("END", "playback_repeat"))
        );
        // 'A' is outside the interceptable key range
        assert_eq!(intercept_binding_for_key(&intercept, 0x41), None);
    }

    #[test]
    fn intercept_binding_navigation_key_none_when_unbound() {
        let intercept = InterceptSettings {
            enabled: true,
            bindings: vec![InterceptBinding {
                key: "PAGEUP".into(),
                action: "playback_pause".into(),
            }],
            allow_any_key: false,
        };
        // END is recognized but not bound
        assert_eq!(intercept_binding_for_key(&intercept, 0x23), None);
        // PAGEDOWN is recognized but not bound
        assert_eq!(intercept_binding_for_key(&intercept, 0x22), None);
    }

    #[test]
    fn intercept_binding_navigation_key_none_when_disabled() {
        let intercept = InterceptSettings {
            enabled: false,
            bindings: vec![InterceptBinding {
                key: "PAGEUP".into(),
                action: "playback_pause".into(),
            }],
            allow_any_key: false,
        };
        assert_eq!(intercept_binding_for_key(&intercept, 0x21), None);
    }

    #[test]
    fn unrestricted_resolves_and_binds_home_and_insert() {
        let intercept = InterceptSettings {
            enabled: true,
            bindings: vec![
                InterceptBinding {
                    key: "HOME".into(),
                    action: "playback_stop".into(),
                },
                InterceptBinding {
                    key: "INSERT".into(),
                    action: "playback_pause".into(),
                },
            ],
            allow_any_key: true,
        };
        assert_eq!(
            intercept_binding_for_key(&intercept, 0x24),
            Some(("HOME", "playback_stop"))
        );
        assert_eq!(
            intercept_binding_for_key(&intercept, 0x2D),
            Some(("INSERT", "playback_pause"))
        );
    }

    #[test]
    fn restricted_mode_makes_letter_binding_inactive_without_deleting_it() {
        // A letter is not canonical, so restricted mode (allow_any_key=false)
        // resolves it to None even though a binding named VK_41 exists.
        let intercept = InterceptSettings {
            enabled: true,
            bindings: vec![InterceptBinding {
                key: "VK_41".into(),
                action: "play_sound".into(),
            }],
            allow_any_key: false,
        };
        assert_eq!(intercept_binding_for_key(&intercept, 0x41), None);
    }

    #[test]
    fn unrestricted_resolves_non_canonical_vk_binding() {
        let intercept = InterceptSettings {
            enabled: true,
            bindings: vec![InterceptBinding {
                key: "VK_41".into(),
                action: "play_sound".into(),
            }],
            allow_any_key: true,
        };
        assert_eq!(
            intercept_binding_for_key(&intercept, 0x41),
            Some(("VK_41", "play_sound"))
        );
    }

    #[test]
    fn unrestricted_but_unbound_key_returns_none() {
        let intercept = InterceptSettings {
            enabled: true,
            bindings: vec![InterceptBinding {
                key: "VK_41".into(),
                action: "play_sound".into(),
            }],
            allow_any_key: true,
        };
        // 'B' resolves to VK_42 in unrestricted mode but is not bound.
        assert_eq!(intercept_binding_for_key(&intercept, 0x42), None);
    }

    #[test]
    fn unrestricted_disabled_keeps_pass_through() {
        let intercept = InterceptSettings {
            enabled: false,
            bindings: vec![InterceptBinding {
                key: "VK_41".into(),
                action: "play_sound".into(),
            }],
            allow_any_key: true,
        };
        assert_eq!(intercept_binding_for_key(&intercept, 0x41), None);
    }
}

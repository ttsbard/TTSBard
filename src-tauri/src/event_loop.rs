// Event loop module - Event handling
//
// This module handles application events and routes them to appropriate handlers.
// Refactored from lib.rs handle_event() function (2026-03-11)

use crate::commands::speech_queue::SpeechQueueState;
use crate::events::{AppEvent, InputLayout, RoutedText, TwitchEvent};
use crate::soundpanel_window::update_soundpanel_appearance;
use crate::speech_queue::JobStatus;
use crate::state::AppState;
use tauri::{AppHandle, Emitter, Manager};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// Update tray icon based on interception state
fn update_tray_icon(_app_handle: &AppHandle, is_intercepting: bool) {
    debug!(
        is_intercepting,
        "[TRAY] Interception mode: tray icon update skipped (not implemented)"
    );
    // TODO: Implement tray icon update with proper resource paths
}

/// Event handler for application events
pub struct EventHandler {
    state: AppState,
    app_handle: AppHandle,
}

impl EventHandler {
    /// Create a new event handler
    pub fn new(state: AppState, app_handle: AppHandle) -> Self {
        Self { state, app_handle }
    }

    /// Handle an application event
    pub fn handle(&self, event: AppEvent) {
        debug!(event = ?std::mem::discriminant(&event), "[HANDLE_EVENT] Received event");
        match event {
            AppEvent::InterceptionChanged(enabled) => {
                self.process_interception_changed(enabled);
            }
            AppEvent::LayoutChanged(layout) => {
                self.process_layout_changed(layout);
            }
            AppEvent::TextSentToTts(text) => {
                self.process_text_sent_to_tts(text);
            }
            AppEvent::TtsStatusChanged(status) => {
                debug!(?status, "TTS status changed");
            }
            AppEvent::TtsError(err) => {
                error!(error = %err, "TTS error");
            }
            AppEvent::ShowMainWindow => {
                self.process_show_main_window();
            }
            AppEvent::UpdateTrayIcon(is_intercepting) => {
                self.process_update_tray_icon(is_intercepting);
            }
            AppEvent::ClickthroughChanged(enabled) => {
                self.process_clickthrough_changed(enabled);
            }
            AppEvent::ShowSoundPanelWindow => {
                debug!("[EVENT] ShowSoundPanelWindow event received");
                // Handled by SoundPanel event system
            }
            AppEvent::HideSoundPanelWindow => {
                debug!("[EVENT] HideSoundPanelWindow event received");
                // Handled by SoundPanel event system
            }
            AppEvent::SoundPanelNoBinding(key) => {
                debug!(key = %key, "[EVENT] SoundPanelNoBinding");
                // Handled by SoundPanel event system
            }
            AppEvent::SoundPanelAppearanceChanged => {
                debug!("[EVENT MAIN] === SoundPanelAppearanceChanged event received ===");
                let _ = update_soundpanel_appearance(&self.app_handle);
            }
            AppEvent::TtsProviderChanged(provider) => {
                debug!(?provider, "[EVENT] TTS provider changed");
            }
            AppEvent::WebViewServerError(error) => {
                error!(error = %error, "[EVENT] WebView server error");
            }
            AppEvent::RestartWebViewServer => {
                debug!("[EVENT] Restart WebView server requested");
            }
            AppEvent::ReloadWebViewTemplates => {
                debug!("[EVENT] Reload WebView templates requested");
            }
            AppEvent::WebViewTypingChanged(typing) => {
                debug!(
                    typing,
                    "[EVENT] WebView typing changed (service-owned, forwarded to WebView loop)"
                );
            }
            AppEvent::TwitchStatusChanged(status) => {
                debug!(?status, "[EVENT] Twitch status changed");
            }
            AppEvent::PlaybackStarted {
                ref text_id,
                ref text,
            } => {
                debug!(text_id = %text_id, "[EVENT] Playback started");
                self.process_playback_started(text_id, text);
            }
            AppEvent::PlaybackFinished { ref text_id } => {
                debug!(text_id = %text_id, "[EVENT] Playback finished");
                self.process_playback_finished(text_id);
            }
            AppEvent::PlaybackFailed {
                ref text_id,
                ref error,
            } => {
                debug!(text_id = %text_id, error = %error, "[EVENT] Playback failed");
                self.process_playback_failed(text_id, error);
            }
            AppEvent::PlaybackRepeated { ref text_id } => {
                debug!(text_id = %text_id, "[EVENT] Playback repeated");
                self.process_playback_repeated(text_id);
            }
            AppEvent::PlaybackPaused => {
                debug!("[EVENT] Playback paused");
            }
            AppEvent::PlaybackResumed => {
                debug!("[EVENT] Playback resumed");
            }
            AppEvent::PlaybackStopped => {
                debug!("[EVENT] Playback stopped");
                self.release_marker_for_current_phrase();
            }
            AppEvent::ShowPlaybackControlWindow => {
                debug!("[EVENT] ShowPlaybackControlWindow event received");
            }
            AppEvent::HidePlaybackControlWindow => {
                debug!("[EVENT] HidePlaybackControlWindow event received");
            }
            AppEvent::QueueChanged => {
                debug!("[EVENT] Queue changed");
            }
            AppEvent::Quit => {
                info!("[EVENT] Quit event received - WebView server should handle cleanup");
            }
        }
    }

    /// Process PlaybackStarted — if text_id is a queue job, transition Ready→Playing.
    fn process_playback_started(&self, text_id: &str, _text: &str) {
        if let Ok(job_id) = Uuid::parse_str(text_id) {
            if let Some(sq) = self.app_handle.try_state::<SpeechQueueState>() {
                let mut q = sq.lock();
                if q.has_job(job_id) {
                    // ROADMAP-147 stage-1 review fix: the one-shot start
                    // signal is fired here — directly from the branch that
                    // applies the real start, before and independently of any
                    // status transition — so the milestone survives an
                    // immediate Playing→Failed flip, Skip/Retry, and a
                    // retention-evicted Completed.
                    let fired = q.fire_start_signal(job_id);
                    // ROADMAP-147 stage-2 review fix: the active-fallback
                    // marker is armed HERE, in event order, bound to the
                    // attempt token — so a marker can never appear after its
                    // phrase already finished (no stale marker) and a late
                    // finish of an older attempt never unmarks a newer one.
                    let mut marker_changed = false;
                    let mut consumed = false;
                    if let Some((token, fallback_id)) = q.fallback_serving_attempt(job_id) {
                        if let Some(fb) = self
                            .app_handle
                            .try_state::<crate::commands::tts_fallback::TtsFallbackServiceState>(
                        ) {
                            marker_changed = fb.0.service.note_fallback_active(token, fallback_id);
                            // ROADMAP-147 stage 4: hand the preparation
                            // marker over to this attempt in event order —
                            // the playing marker above is armed before the
                            // preparing one is released, so the published
                            // `active_provider_id` never blinks. The clear is
                            // scoped to this job, so a late start event of
                            // another phrase can never release a newer
                            // preparation.
                            let preparing_released =
                                fb.0.service.clear_fallback_preparing_if(job_id);
                            marker_changed = marker_changed || preparing_released;
                            // ROADMAP-147 review (off-by-one fix): only the
                            // phrases FOLLOWING the engaging one consume a
                            // countdown unit. The per-attempt flag is set at
                            // handoff — `true` only for a bypass cache-miss
                            // phrase; the engaging phrase, a text-specific
                            // fallback phrase and a primary cache hit never
                            // consume through the first start. A confirmed
                            // replay/restart of the same attempt (the fire is
                            // already spent) counts as a separate consumption
                            // instead, exactly once per start event.
                            let consumes = if fired {
                                q.job_consumes_countdown(job_id) == Some(true)
                            } else {
                                true
                            };
                            if consumes {
                                if let Some(plan) = q.job_fallback_plan(job_id) {
                                    consumed = fb.0.consume_fallback_start(&plan).is_some();
                                }
                            }
                        }
                    }
                    match q.mark_playing(job_id) {
                        Ok(()) => {
                            let dto = q.state();
                            drop(q);
                            let _ = self.app_handle.emit("speech-queue-changed", dto);
                            if marker_changed || consumed {
                                if let Some(fb) = self.app_handle.try_state::<
                                    crate::commands::tts_fallback::TtsFallbackServiceState,
                                >() {
                                    let dto = fb.0.build_state_dto();
                                    let _ = self.app_handle.emit(
                                        crate::ipc::tts_fallback::STATE_CHANGED_EVENT,
                                        dto,
                                    );
                                }
                            }
                            sq.notify_one();
                        }
                        Err(e) => {
                            debug!(error = %e, job_id = %job_id, fired, "PlaybackStarted: invalid transition for queue job");
                            if marker_changed || consumed {
                                if let Some(fb) = self.app_handle.try_state::<
                                    crate::commands::tts_fallback::TtsFallbackServiceState,
                                >() {
                                    let dto = fb.0.build_state_dto();
                                    let _ = self.app_handle.emit(
                                        crate::ipc::tts_fallback::STATE_CHANGED_EVENT,
                                        dto,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Process PlaybackFinished — if queue job, transition Playing→Completed, then always advance.
    fn process_playback_finished(&self, text_id: &str) {
        let mut attempt_token = None;
        if let Ok(job_id) = Uuid::parse_str(text_id) {
            if let Some(sq) = self.app_handle.try_state::<SpeechQueueState>() {
                let mut q = sq.lock();
                if q.has_job(job_id) {
                    // Capture the attempt identity before the transition: the
                    // retention inside mark_completed could evict the job.
                    attempt_token = q.current_start_attempt(job_id);
                    match q.mark_completed(job_id) {
                        Ok(()) => {
                            let dto = q.state();
                            drop(q);
                            let _ = self.app_handle.emit("speech-queue-changed", dto);
                        }
                        Err(e) => {
                            debug!(error = %e, job_id = %job_id, "PlaybackFinished: invalid transition for queue job");
                        }
                    }
                }
            }
        }
        // ROADMAP-147 stage-2 review fix: release the active-fallback marker
        // only for the finished attempt's own token (a previous attempt's
        // late finish never unmarks a newer generation's marker), and emit
        // only when the marker actually changed.
        self.release_fallback_active_marker(attempt_token);
        // Always advance playback (legacy behavior)
        if let Some(pb) = self.state.playback_manager.lock().as_ref() {
            pb.on_playback_finished();
        }
    }

    /// Process PlaybackFailed — if queue job, transition Ready/Playing→Failed, fail-closed.
    fn process_playback_failed(&self, text_id: &str, error_msg: &str) {
        let mut notify_worker = false;
        let mut attempt_token = None;
        if let Ok(job_id) = Uuid::parse_str(text_id) {
            if let Some(sq) = self.app_handle.try_state::<SpeechQueueState>() {
                let mut q = sq.lock();
                if q.has_job(job_id) {
                    // Capture the attempt identity before the transition:
                    // mark_completed-style retention could evict the job.
                    attempt_token = q.current_start_attempt(job_id);
                    match q.fail_playback(job_id, error_msg.to_string()) {
                        Ok(()) => {
                            let dto = q.state();
                            drop(q);
                            let _ = self.app_handle.emit("speech-queue-changed", dto);
                            notify_worker = true;
                        }
                        Err(e) => {
                            // A replay of an already-completed UUID job is expected
                            // to reject the transition; leave it completed silently.
                            let suppress = q.get_status(job_id) == Some(JobStatus::Completed);
                            drop(q);
                            if !suppress {
                                debug!(error = %e, job_id = %job_id, "PlaybackFailed: invalid transition for queue job");
                            }
                        }
                    }
                }
            }
        }
        // ROADMAP-147 stage-2 review fix: a started fallback phrase that
        // failed during playback is no longer active either; only the
        // matching attempt token releases the marker.
        self.release_fallback_active_marker(attempt_token);
        // Always advance playback (fail-closed, matches successful completion).
        if let Some(pb) = self.state.playback_manager.lock().as_ref() {
            pb.on_playback_finished();
        }
        // Defer waking the queue worker until the playback current item has been
        // advanced/cleared, so the failed item does not race a queue continuation.
        if notify_worker {
            if let Some(sq) = self.app_handle.try_state::<SpeechQueueState>() {
                sq.notify_one();
            }
        }
    }

    /// ROADMAP-147: release the "fallback audio is playing" marker when it
    /// belongs to `attempt_token`, and publish the fallback state only when
    /// something actually changed (never for every phrase while the mode is
    /// off).
    fn release_fallback_active_marker(&self, attempt_token: Option<u64>) {
        let Some(token) = attempt_token else {
            return;
        };
        if let Some(fb) = self
            .app_handle
            .try_state::<crate::commands::tts_fallback::TtsFallbackServiceState>()
        {
            if fb.0.service.clear_fallback_active_if(token) {
                let dto = fb.0.build_state_dto();
                let _ = self
                    .app_handle
                    .emit(crate::ipc::tts_fallback::STATE_CHANGED_EVENT, dto);
            }
        }
    }

    /// PlaybackStopped: the user interrupted the CURRENT phrase, so its
    /// active-fallback marker is released by the current phrase's own
    /// attempt token — a newer attempt's marker is never touched.
    fn release_marker_for_current_phrase(&self) {
        let Some(id_str) = self
            .state
            .playback_manager
            .lock()
            .as_ref()
            .and_then(|pb| pb.current_id())
        else {
            return;
        };
        let Ok(job_id) = Uuid::parse_str(&id_str) else {
            return;
        };
        if let Some(sq) = self.app_handle.try_state::<SpeechQueueState>() {
            let token = {
                let q = sq.lock();
                q.current_start_attempt(job_id)
            };
            self.release_fallback_active_marker(token);
        }
    }

    /// Process PlaybackRepeated — a confirmed local restart of the currently
    /// playing phrase. ROADMAP-147: «Повтор» counts when the repeated audio
    /// is the fallback audio of the CURRENT configuration while its countdown
    /// is still running. Everything else (primary repeats, history `hist_`
    /// ids, previews, restored phrases outside a live countdown) is a no-op,
    /// and no external text delivery ever runs for a repeat.
    fn process_playback_repeated(&self, text_id: &str) {
        let Ok(job_id) = Uuid::parse_str(text_id) else {
            // History/previews carry non-UUID ids; they never count.
            return;
        };
        if let Some(sq) = self.app_handle.try_state::<SpeechQueueState>() {
            let plan = {
                let q = sq.lock();
                if !q.has_job(job_id) {
                    return;
                }
                // ROADMAP-147 review: the repeated audio must actually BE the
                // fallback audio (`actual_provider_id` provenance); a primary
                // phrase whose snapshot merely carries an armed plan never
                // consumes the countdown on a repeat.
                let served = q.fallback_serving_attempt(job_id).is_some();
                let plan = q.job_fallback_plan(job_id);
                if served {
                    plan
                } else {
                    None
                }
            };
            let Some(plan) = plan else {
                // Primary-served phrase: its repeat does not touch the
                // countdown.
                return;
            };
            if let Some(fb) = self
                .app_handle
                .try_state::<crate::commands::tts_fallback::TtsFallbackServiceState>()
            {
                // consume_fallback_start is generation-gated inside: a repeat
                // of a stale-generation phrase never consumes the live
                // countdown, and an exhausted/probing countdown consumes
                // nothing.
                if fb.0.consume_fallback_start(&plan).is_some() {
                    info!(job_id = %job_id, "TTS fallback repeat started; countdown consumed");
                    let dto = fb.0.build_state_dto();
                    let _ = self
                        .app_handle
                        .emit(crate::ipc::tts_fallback::STATE_CHANGED_EVENT, dto);
                }
            }
        }
    }

    /// Process interception changed event
    fn process_interception_changed(&self, enabled: bool) {
        info!(enabled, "Interception changed");
        if enabled {
            info!("Text interception mode enabled - type to capture text");
            info!("Press F8 to switch layout (EN/RU)");
            info!("Press Enter to send text to TTS");
            info!("Press Escape to cancel");
        }
        update_tray_icon(&self.app_handle, enabled);
    }

    /// Process layout changed event
    fn process_layout_changed(&self, layout: InputLayout) {
        debug!(?layout, "Layout changed");
        match layout {
            InputLayout::English => debug!("Current layout: English (EN)"),
            InputLayout::Russian => debug!("Current layout: Russian (RU)"),
        }
    }

    /// Process text sent to TTS event
    fn process_text_sent_to_tts(&self, routed: RoutedText) {
        process_text_sent_to_tts_core(&self.state, routed);
    }

    /// Process show main window event
    fn process_show_main_window(&self) {
        debug!("Show main window");
        if let Some(window) = self.app_handle.get_webview_window("main") {
            #[cfg(windows)]
            crate::setup::set_startup_cloak(&window, false);
            let _ = window.show();
            let _ = window.set_focus();
        }
    }

    /// Process update tray icon event
    fn process_update_tray_icon(&self, is_intercepting: bool) {
        debug!(is_intercepting, "Update tray icon");
        update_tray_icon(&self.app_handle, is_intercepting);
    }

    /// Process clickthrough changed event
    fn process_clickthrough_changed(&self, enabled: bool) {
        debug!(enabled, "Clickthrough changed");
        if let Some(window) = self.app_handle.get_webview_window("floating") {
            let _ = window.set_ignore_cursor_events(enabled);
        }
    }
}

pub(crate) fn process_text_sent_to_tts_core(state: &AppState, routed: RoutedText) {
    debug!(
        text_len = routed.text.chars().count(),
        "[EVENT] Text sent to TTS"
    );

    // === WebView broadcast (check flag) ===
    if !routed.skip_webview {
        state
            .webview
            .send_event(AppEvent::TextSentToTts(routed.clone()));
    } else {
        debug!("[EVENT] WebView skipped (prefix)");
    }

    // === VRChat send (check flag) ===
    if !routed.skip_vrchat() {
        if state.vrchat.is_enabled() {
            let vrchat = state.vrchat.clone();
            let text = routed.text.clone();
            state.runtime.spawn(async move {
                if let Err(e) = vrchat.send_text(&text).await {
                    warn!(error = %e, "[EVENT] Failed to deliver text to VRChat chatbox");
                }
            });
        }
    } else {
        debug!("[EVENT] VRChat skipped (prefix)");
    }

    // === Twitch send (check flag) ===
    if !routed.skip_twitch {
        let settings = state.twitch.settings.blocking_read();
        if settings.enabled {
            drop(settings);
            state.send_twitch_event(TwitchEvent::SendMessage(routed.text));
        }
    } else {
        debug!("[EVENT] Twitch skipped (prefix)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::VrchatSettings;
    use crate::events::RoutedText;
    use rosc::decoder::decode_udp;
    use rosc::{OscPacket, OscType};
    use std::net::UdpSocket;
    use std::time::Duration;

    #[test]
    fn process_text_sent_to_tts_delivers_to_vrchat_when_enabled() {
        let socket = UdpSocket::bind("127.0.0.1:0").expect("bind socket");
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set timeout");
        let port = socket.local_addr().expect("addr").port();

        let state = AppState::new();
        state.vrchat.update_settings_internal(VrchatSettings {
            enabled: true,
            start_on_boot: false,
            host: "127.0.0.1".into(),
            port,
        });

        let routed = RoutedText::new("Hello VRChat".to_string(), true, false);
        assert!(!routed.skip_vrchat());

        process_text_sent_to_tts_core(&state, routed);

        let mut buf = [0u8; 1024];
        let (len, _) = socket.recv_from(&mut buf).expect("recv_from ok");

        let (_, packet) = decode_udp(&buf[..len]).expect("valid osc packet");
        match packet {
            OscPacket::Message(msg) => {
                assert_eq!(msg.addr, "/chatbox/input");
                assert_eq!(msg.args.len(), 3);
                assert_eq!(msg.args[0], OscType::String("Hello VRChat".into()));
                assert_eq!(msg.args[1], OscType::Bool(true));
                assert_eq!(msg.args[2], OscType::Bool(true));
            }
            _ => panic!("expected OscMessage"),
        }
    }

    #[test]
    fn process_text_sent_to_tts_skips_vrchat_when_flag_set() {
        let socket = UdpSocket::bind("127.0.0.1:0").expect("bind socket");
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .expect("set timeout");
        let port = socket.local_addr().expect("addr").port();

        let state = AppState::new();
        state.vrchat.update_settings_internal(VrchatSettings {
            enabled: true,
            start_on_boot: false,
            host: "127.0.0.1".into(),
            port,
        });

        // voice_only / skip_webview = true -> skip_vrchat = true
        let routed = RoutedText::new("Voice only".to_string(), true, true);
        assert!(routed.skip_vrchat());

        process_text_sent_to_tts_core(&state, routed);

        let mut buf = [0u8; 1024];
        let res = socket.recv_from(&mut buf);
        assert!(res.is_err(), "must not receive when skip_vrchat is true");
    }

    #[test]
    fn process_text_sent_to_tts_skips_vrchat_when_disabled() {
        let socket = UdpSocket::bind("127.0.0.1:0").expect("bind socket");
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .expect("set timeout");
        let port = socket.local_addr().expect("addr").port();

        let state = AppState::new();
        state.vrchat.update_settings_internal(VrchatSettings {
            enabled: false,
            start_on_boot: false,
            host: "127.0.0.1".into(),
            port,
        });

        let routed = RoutedText::new("Everywhere".to_string(), false, false);
        assert!(!routed.skip_vrchat());

        process_text_sent_to_tts_core(&state, routed);

        let mut buf = [0u8; 1024];
        let res = socket.recv_from(&mut buf);
        assert!(res.is_err(), "must not receive when vrchat is disabled");
    }
}

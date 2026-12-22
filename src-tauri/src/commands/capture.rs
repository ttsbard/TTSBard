//! IPC surface for the experimental no-focus editor capture session.

use crate::capture::{AbortReason, CaptureStateDto};
use tauri::AppHandle;

#[tauri::command]
pub fn arm_no_focus_capture(app_handle: AppHandle) -> Result<u64, String> {
    crate::capture::arm_from_previous_window(&app_handle)
}

#[tauri::command]
pub fn ack_no_focus_capture(session_id: u64) -> Result<(), String> {
    crate::capture::acknowledge(session_id)
}

#[tauri::command]
pub fn heartbeat_no_focus_capture(session_id: u64) -> Result<(), String> {
    crate::capture::heartbeat(session_id)
}

#[tauri::command]
pub fn stop_no_focus_capture(session_id: u64, reason: String) -> Result<(), String> {
    crate::capture::stop(session_id, AbortReason::from_wire(&reason))
}

#[tauri::command]
pub fn get_no_focus_capture_state() -> CaptureStateDto {
    crate::capture::state()
}

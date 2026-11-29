//! Typed diagnostics payload for frontend editor submissions.
//!
//! Metadata only: no user text, no error messages, no arbitrary JSON or
//! string identifiers. Recorded under `frontend::editor_submit` tracing.

use serde::{Deserialize, Serialize};
use tauri::State;
use tracing::Level;

/// Tracing target for editor submit diagnostics.
pub const LOG_TARGET: &str = "frontend::editor_submit";

/// Immutable snapshot of the startup logging configuration.
///
/// The logging file gate is fixed at startup (`settings.logging.enabled`);
/// runtime logging config changes require a restart, exactly like the
/// logger itself. The live filter half of the gate is evaluated per call
/// via `tracing::enabled!` against this target.
pub struct EditorSubmitDiagnosticsState {
    pub logging_file_enabled: bool,
}

impl EditorSubmitDiagnosticsState {
    /// Effective gate: startup logging enabled AND the live subscriber
    /// accepts TRACE for `frontend::editor_submit`.
    pub fn is_enabled(&self) -> bool {
        self.logging_file_enabled && tracing::enabled!(target: LOG_TARGET, Level::TRACE)
    }
}

/// True only for the mismatch shape that deserves a WARN: the sync phase
/// reports a sender that no longer matches its own editor (the editor the
/// sender owns differs from the editor the submit acted on).
pub fn is_sync_mismatch(event: &EditorSubmitDiagnostic) -> bool {
    event.phase == SubmitPhase::SyncResult
        && event.editor_is_sender == Some(true)
        && event.editor_matches == Some(false)
}

/// Gate-checked recording core shared by the command and tests.
/// Drops silently (including WARN) when the gate is false.
pub fn record_with_gate(event: EditorSubmitDiagnostic, gate_enabled: bool) -> Result<(), String> {
    if !gate_enabled {
        return Ok(());
    }
    event.validate().map_err(|e| e.to_string())?;
    if is_sync_mismatch(&event) {
        tracing::warn!(target: LOG_TARGET, diagnostic = ?event, "Editor submit sync mismatch");
    }
    tracing::trace!(target: LOG_TARGET, diagnostic = ?event, "Editor submit diagnostic");
    Ok(())
}

/// Whether the frontend should bother collecting diagnostics at all.
#[tauri::command]
pub fn get_editor_submit_diagnostics_enabled(
    state: State<'_, EditorSubmitDiagnosticsState>,
) -> bool {
    state.is_enabled()
}

/// Record one typed diagnostics event under `frontend::editor_submit`.
/// Dropped (Ok) when the gate is false; schema bounds are validated
/// before anything is logged. Metadata only, no user content.
#[tauri::command]
pub fn record_editor_submit_diagnostic(
    event: EditorSubmitDiagnostic,
    state: State<'_, EditorSubmitDiagnosticsState>,
) -> Result<(), String> {
    record_with_gate(event, state.is_enabled())
}

/// Upper bound for a single submission lifecycle (1 hour).
pub const MAX_ELAPSED_MS: u32 = 3_600_000;

/// Correlation id of one submission run. Numeric, non-text, JS safe integer.
pub type SubmissionId = u64;

/// Largest JS safe integer; submission ids must stay within 1..=this.
pub const MAX_SUBMISSION_ID: u64 = 9_007_199_254_740_991;

/// Lifecycle phase of a submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SubmitPhase {
    Start,
    SubmitResult,
    ClearResult,
    SyncResult,
    HandoffResult,
    Finish,
    HistoryResult,
}

/// What triggered the submission (actual resolveKeepText intents).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SubmitIntent {
    Quick,
    Continue,
    KeepText,
    KeepFocus,
}

/// Quick mode setting as a closed enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum QuickMode {
    Disabled,
    Collapse,
    ReturnFocus,
}

/// What triggered the submit (trigger source, not content source).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum InputSource {
    Enter,
    Button,
    Hotkey,
}

/// Outcome of a phase (incl. clear reasons).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum StepOutcome {
    Ok,
    Rejected,
    Skipped,
    Error,
    Cleared,
    Kept,
    Changed,
    Missing,
}

/// One typed diagnostics event. All descriptive fields are optional so a
/// phase only carries what it knows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditorSubmitDiagnostic {
    pub submission_id: SubmissionId,
    pub phase: SubmitPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<SubmitIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick_mode: Option<QuickMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_source: Option<InputSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<StepOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_text: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_text_setting: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_locked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_exists: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_unchanged: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_empty: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_matches: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_is_sender: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u32>,
}

impl EditorSubmitDiagnostic {
    /// Validate field bounds (serde already closed enums and shape).
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.submission_id == 0 || self.submission_id > MAX_SUBMISSION_ID {
            return Err("submission_id must be within 1..=MAX_SUBMISSION_ID");
        }
        if let Some(ms) = self.elapsed_ms {
            if ms > MAX_ELAPSED_MS {
                return Err("elapsed_ms exceeds the allowed upper bound");
            }
        }
        Ok(())
    }

    /// Parse and validate from JSON, rejecting bounds violations.
    #[cfg(test)]
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let diag: Self = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        diag.validate().map_err(|e| e.to_string())?;
        Ok(diag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn base() -> EditorSubmitDiagnostic {
        EditorSubmitDiagnostic {
            submission_id: 1,
            phase: SubmitPhase::Start,
            intent: Some(SubmitIntent::Quick),
            quick_mode: Some(QuickMode::Disabled),
            input_source: Some(InputSource::Enter),
            outcome: None,
            keep_text: None,
            keep_text_setting: None,
            editor_locked: None,
            sender_exists: Some(true),
            text_unchanged: None,
            model_empty: Some(false),
            editor_matches: None,
            editor_is_sender: Some(true),
            elapsed_ms: Some(250),
        }
    }

    #[test]
    fn roundtrips_snake_case() {
        let diag = base();
        let raw = serde_json::to_string(&diag).unwrap();
        assert!(raw.contains("\"quick_mode\":\"disabled\""));
        let back: EditorSubmitDiagnostic = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, diag);
    }

    #[test]
    fn roundtrips_optional_bool_flags_true_and_false() {
        // Absent flags stay absent: None must not serialize, so a roundtrip
        // of base() does not invent values for the new fields.
        let raw = serde_json::to_string(&base()).unwrap();
        assert!(!raw.contains("keep_text_setting"));
        assert!(!raw.contains("editor_locked"));

        for value in [true, false] {
            let mut diag = base();
            diag.keep_text_setting = Some(value);
            diag.editor_locked = Some(!value);
            let raw = serde_json::to_string(&diag).unwrap();
            assert!(raw.contains(&format!("\"keep_text_setting\":{value}")));
            assert!(raw.contains(&format!("\"editor_locked\":{}", !value)));
            let back: EditorSubmitDiagnostic = serde_json::from_str(&raw).unwrap();
            assert_eq!(back, diag);
        }

        // Bare-JSON parse path accepts the snake_case names.
        let parsed = EditorSubmitDiagnostic::from_json(
            r#"{"submission_id":1,"phase":"finish","keep_text_setting":false,"editor_locked":true}"#,
        )
        .unwrap();
        assert_eq!(parsed.keep_text_setting, Some(false));
        assert_eq!(parsed.editor_locked, Some(true));
    }

    #[test]
    fn rejects_unknown_field_no_text_channel() {
        for field in ["message", "text", "tab_id", "error"] {
            let raw = format!(r#"{{"submission_id":1,"phase":"start","{field}":"junk"}}"#);
            assert!(
                serde_json::from_str::<EditorSubmitDiagnostic>(&raw).is_err(),
                "field {field} must be denied"
            );
        }
    }

    #[test]
    fn rejects_invalid_enum_variants() {
        let raw = r#"{"submission_id":1,"phase":"explode"}"#;
        assert!(serde_json::from_str::<EditorSubmitDiagnostic>(raw).is_err());
        let raw = r#"{"submission_id":1,"phase":"start","outcome":"crash_dump"}"#;
        assert!(serde_json::from_str::<EditorSubmitDiagnostic>(raw).is_err());
        let raw = r#"{"submission_id":1,"phase":"start","intent":"manual"}"#;
        assert!(serde_json::from_str::<EditorSubmitDiagnostic>(raw).is_err());
        let raw = r#"{"submission_id":1,"phase":"start","quick_mode":"regular"}"#;
        assert!(serde_json::from_str::<EditorSubmitDiagnostic>(raw).is_err());
        let raw = r#"{"submission_id":1,"phase":"start","input_source":"editor"}"#;
        assert!(serde_json::from_str::<EditorSubmitDiagnostic>(raw).is_err());
    }

    #[test]
    fn accepts_all_actual_variants() {
        for intent in ["quick", "continue", "keep_text", "keep_focus"] {
            let raw = format!(r#"{{"submission_id":1,"phase":"start","intent":"{intent}"}}"#);
            assert!(EditorSubmitDiagnostic::from_json(&raw).is_ok(), "{intent}");
        }
        for mode in ["disabled", "collapse", "return_focus"] {
            let raw = format!(r#"{{"submission_id":1,"phase":"start","quick_mode":"{mode}"}}"#);
            assert!(EditorSubmitDiagnostic::from_json(&raw).is_ok(), "{mode}");
        }
        for source in ["enter", "button", "hotkey"] {
            let raw = format!(r#"{{"submission_id":1,"phase":"start","input_source":"{source}"}}"#);
            assert!(EditorSubmitDiagnostic::from_json(&raw).is_ok(), "{source}");
        }
        for outcome in [
            "ok", "rejected", "skipped", "error", "cleared", "kept", "changed", "missing",
        ] {
            let raw = format!(r#"{{"submission_id":1,"phase":"finish","outcome":"{outcome}"}}"#);
            assert!(EditorSubmitDiagnostic::from_json(&raw).is_ok(), "{outcome}");
        }
    }

    #[test]
    fn rejects_submission_id_outside_safe_range() {
        let mut diag = base();
        diag.submission_id = 0;
        assert!(diag.validate().is_err());
        diag.submission_id = MAX_SUBMISSION_ID + 1;
        assert!(diag.validate().is_err());
        diag.submission_id = MAX_SUBMISSION_ID;
        assert!(diag.validate().is_ok());
        diag.submission_id = 1;
        assert!(diag.validate().is_ok());

        let raw = format!(
            r#"{{"submission_id":{},"phase":"start"}}"#,
            MAX_SUBMISSION_ID + 1
        );
        assert!(EditorSubmitDiagnostic::from_json(&raw).is_err());
        let raw = r#"{"submission_id":0,"phase":"start"}"#;
        assert!(EditorSubmitDiagnostic::from_json(raw).is_err());
        // Non-integer / float ids are rejected by the u64 shape itself.
        let raw = r#"{"submission_id":1.5,"phase":"start"}"#;
        assert!(serde_json::from_str::<EditorSubmitDiagnostic>(raw).is_err());
    }

    #[test]
    fn rejects_elapsed_ms_above_bound() {
        let mut diag = base();
        diag.elapsed_ms = Some(MAX_ELAPSED_MS + 1);
        assert!(diag.validate().is_err());
        diag.elapsed_ms = Some(MAX_ELAPSED_MS);
        assert!(diag.validate().is_ok());

        let raw = format!(
            r#"{{"submission_id":1,"phase":"finish","elapsed_ms":{}}}"#,
            MAX_ELAPSED_MS as u64 + 1
        );
        assert!(EditorSubmitDiagnostic::from_json(&raw).is_err());
    }

    #[test]
    fn accepts_minimal_event() {
        let diag = EditorSubmitDiagnostic::from_json(
            r#"{"submission_id":42,"phase":"history_result","outcome":"ok"}"#,
        )
        .unwrap();
        assert_eq!(diag.phase, SubmitPhase::HistoryResult);
        assert_eq!(diag.outcome, Some(StepOutcome::Ok));
    }

    #[test]
    fn sync_mismatch_requires_all_three_conditions() {
        let mut diag = base();
        diag.phase = SubmitPhase::SyncResult;
        diag.editor_is_sender = Some(true);
        diag.editor_matches = Some(false);
        assert!(is_sync_mismatch(&diag));

        // editor_is_sender false or absent: not a WARN.
        diag.editor_is_sender = Some(false);
        assert!(!is_sync_mismatch(&diag));
        diag.editor_is_sender = None;
        assert!(!is_sync_mismatch(&diag));

        // editor_matches true or absent: not a WARN.
        diag.editor_is_sender = Some(true);
        diag.editor_matches = Some(true);
        assert!(!is_sync_mismatch(&diag));
        diag.editor_matches = None;
        assert!(!is_sync_mismatch(&diag));

        // Different phase: not a WARN even with the same flags.
        diag.editor_matches = Some(false);
        diag.phase = SubmitPhase::Finish;
        assert!(!is_sync_mismatch(&diag));
    }

    #[test]
    fn gate_false_drops_event_even_when_invalid_or_warnworthy() {
        let mut diag = base();
        diag.phase = SubmitPhase::SyncResult;
        diag.editor_is_sender = Some(true);
        diag.editor_matches = Some(false);
        assert!(record_with_gate(diag, false).is_ok());

        let mut invalid = base();
        invalid.submission_id = 0;
        // Gate drop happens before validation surfaces an error.
        assert!(record_with_gate(invalid, false).is_ok());
    }

    #[test]
    fn gate_true_validates_bounds_before_logging() {
        let mut invalid = base();
        invalid.submission_id = 0;
        assert!(record_with_gate(invalid, true)
            .err()
            .is_some_and(|e| e.contains("submission_id")));

        let mut too_long = base();
        too_long.elapsed_ms = Some(MAX_ELAPSED_MS + 1);
        assert!(record_with_gate(too_long, true).is_err());

        assert!(record_with_gate(base(), true).is_ok());
    }

    #[test]
    fn logging_disabled_gate_is_false_regardless_of_filter() {
        // Startup half of the gate is closed: is_enabled() must stay false
        // even if the live subscriber accepted the target.
        let state = EditorSubmitDiagnosticsState {
            logging_file_enabled: false,
        };
        assert!(!state.is_enabled());
    }

    /// Shared captured buffer acting as a `MakeWriter` for the scoped test
    /// subscriber.
    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SharedBuf {
        type Writer = SharedBufWriter;

        fn make_writer(&'a self) -> Self::Writer {
            SharedBufWriter(self.0.clone())
        }
    }

    struct SharedBufWriter(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for SharedBufWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Install a scoped subscriber with the given EnvFilter writing into a
    /// captured buffer; returns the guard (must live for the assertions) and
    /// the buffer.
    fn scoped_subscriber(filter: &str) -> (tracing::Dispatch, SharedBuf) {
        let buf = SharedBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_ansi(false)
            .with_writer(buf.clone())
            .finish();
        let dispatch = tracing::Dispatch::new(subscriber);
        (dispatch, buf)
    }

    fn mismatch_event() -> EditorSubmitDiagnostic {
        let mut diag = base();
        diag.phase = SubmitPhase::SyncResult;
        diag.editor_is_sender = Some(true);
        diag.editor_matches = Some(false);
        diag
    }

    fn output_contains(buf: &SharedBuf, needle: &str) -> bool {
        String::from_utf8_lossy(&buf.0.lock().unwrap()).contains(needle)
    }

    #[test]
    fn logging_enabled_default_info_filter_no_trace_diagnostics() {
        let (dispatch, buf) = scoped_subscriber("info");
        let _guard = tracing::dispatcher::set_default(&dispatch);
        let state = EditorSubmitDiagnosticsState {
            logging_file_enabled: true,
        };
        assert!(!state.is_enabled(), "default info filter rejects TRACE");
        // Gate closed: every event is dropped, including the WARN-worthy
        // mismatch — the captured buffer stays entirely empty.
        assert!(record_with_gate(base(), state.is_enabled()).is_ok());
        assert!(record_with_gate(mismatch_event(), state.is_enabled()).is_ok());
        assert!(buf.0.lock().unwrap().is_empty());
    }

    #[test]
    fn trace_filter_for_target_records_diagnostics() {
        let (dispatch, buf) = scoped_subscriber("info,frontend::editor_submit=trace");
        let _guard = tracing::dispatcher::set_default(&dispatch);
        let state = EditorSubmitDiagnosticsState {
            logging_file_enabled: true,
        };
        assert!(
            state.is_enabled(),
            "trace filter for the target opens the gate"
        );
        assert!(record_with_gate(base(), state.is_enabled()).is_ok());
        assert!(output_contains(&buf, "Editor submit diagnostic"));
    }

    #[test]
    fn mismatch_warn_requires_sender_true_matches_false_sync_result() {
        let (dispatch, buf) = scoped_subscriber("info,frontend::editor_submit=trace");
        let _guard = tracing::dispatcher::set_default(&dispatch);
        let gate = true;

        // Full mismatch shape: TRACE recorded and the WARN fires.
        assert!(record_with_gate(mismatch_event(), gate).is_ok());
        assert!(output_contains(&buf, "Editor submit sync mismatch"));
        assert!(output_contains(&buf, "Editor submit diagnostic"));

        // Any missing condition: only the TRACE line, no WARN.
        buf.0.lock().unwrap().clear();
        let mut not_sender = mismatch_event();
        not_sender.editor_is_sender = Some(false);
        assert!(record_with_gate(not_sender, gate).is_ok());
        assert!(!output_contains(&buf, "Editor submit sync mismatch"));
        assert!(output_contains(&buf, "Editor submit diagnostic"));

        buf.0.lock().unwrap().clear();
        let mut matches = mismatch_event();
        matches.editor_matches = Some(true);
        assert!(record_with_gate(matches, gate).is_ok());
        assert!(!output_contains(&buf, "Editor submit sync mismatch"));

        buf.0.lock().unwrap().clear();
        let mut other_phase = mismatch_event();
        other_phase.phase = SubmitPhase::Finish;
        assert!(record_with_gate(other_phase, gate).is_ok());
        assert!(!output_contains(&buf, "Editor submit sync mismatch"));
    }

    #[test]
    fn startup_disabled_no_records_even_with_trace_filter() {
        let (dispatch, buf) = scoped_subscriber("info,frontend::editor_submit=trace");
        let _guard = tracing::dispatcher::set_default(&dispatch);
        let state = EditorSubmitDiagnosticsState {
            logging_file_enabled: false,
        };
        // The subscriber would accept TRACE, but the startup half of the
        // gate stays closed: nothing reaches the writer.
        assert!(!state.is_enabled());
        assert!(record_with_gate(base(), state.is_enabled()).is_ok());
        assert!(record_with_gate(mismatch_event(), state.is_enabled()).is_ok());
        assert!(buf.0.lock().unwrap().is_empty());
    }
}

use crate::config::{
    AiSettings, AudioEffectsSettings, AudioSettings, DspSettings, NetworkSettings,
};
use crate::preprocessor::TextPreprocessor;
use crate::stress::runtime::RuAccentRuntimeSlot;
use crate::tts::TtsProvider;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use tauri::{AppHandle, Emitter};
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn, Instrument};
use uuid::Uuid;

pub const MAX_ACTIVE_CAPACITY: usize = 50;

/// Terminal jobs (`Completed`/`Cancelled`) kept for replay and restore.
///
/// Non-terminal jobs are bounded separately by [`MAX_ACTIVE_CAPACITY`], so the
/// queue holds at most `MAX_ACTIVE_CAPACITY + MAX_TERMINAL_RETENTION` jobs and
/// `state()` stays bounded for long sessions.
pub const MAX_TERMINAL_RETENTION: usize = 50;

// ── AcceptedJob: returned by submit ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptedJob {
    pub job_id: Uuid,
}

// ── Submission source metadata ──

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubmissionSource {
    #[default]
    Editor,
    Server,
    Ocr,
}

// ── Delivery policy ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryPolicy {
    Editor {
        skip_twitch: bool,
        skip_webview: bool,
    },
    /// Source-neutral incoming delivery: audio is inherent and the flags
    /// control WebView/Twitch. Unlike [`DeliveryPolicy::Editor`], the text is
    /// never parsed for route prefixes — the complete submitted string is the
    /// content.
    Incoming {
        skip_twitch: bool,
        skip_webview: bool,
    },
    AudioOnly,
}

impl DeliveryPolicy {
    pub fn editor(skip_twitch: bool, skip_webview: bool) -> Self {
        DeliveryPolicy::Editor {
            skip_twitch,
            skip_webview,
        }
    }

    pub fn incoming(skip_twitch: bool, skip_webview: bool) -> Self {
        DeliveryPolicy::Incoming {
            skip_twitch,
            skip_webview,
        }
    }

    pub fn audio_only() -> Self {
        DeliveryPolicy::AudioOnly
    }

    pub fn skip_twitch(&self) -> bool {
        match self {
            DeliveryPolicy::Editor { skip_twitch, .. } => *skip_twitch,
            DeliveryPolicy::Incoming { skip_twitch, .. } => *skip_twitch,
            DeliveryPolicy::AudioOnly => true,
        }
    }

    pub fn skip_webview(&self) -> bool {
        match self {
            DeliveryPolicy::Editor { skip_webview, .. } => *skip_webview,
            DeliveryPolicy::Incoming { skip_webview, .. } => *skip_webview,
            DeliveryPolicy::AudioOnly => true,
        }
    }

    pub fn skip_vrchat(&self) -> bool {
        self.skip_webview()
    }
}

// ── WorkItem: returned by claim_next_generation ──

#[derive(Clone)]
pub(crate) struct WorkItem {
    pub job_id: Uuid,
    pub original_text: String,
    pub snapshot: Snapshot,
    /// Cancelled when the claimed job is cancelled while its preparation is in
    /// flight. A fresh token is installed for every attempt (retry/restore), so
    /// an obsolete token can never affect a newer attempt.
    pub cancel_token: CancellationToken,
}

impl std::fmt::Debug for WorkItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkItem")
            .field("job_id", &self.job_id)
            .field("original_text", &self.original_text)
            .field("snapshot", &"<opaque>")
            .finish()
    }
}

// ── Worker preparation boundary ──

/// Result of waiting for a claimed job's preparation.
#[derive(Debug)]
pub(crate) enum PreparationWait<T> {
    /// Preparation finished; the output may still need a queue-status gate.
    Completed(T),
    /// The current job was cancelled by the user; the preparation future was
    /// dropped and its output must not be used.
    Cancelled,
    /// Global shutdown fired; existing shutdown handling applies.
    Shutdown,
}

/// Await preparation while observing per-job cancellation and global shutdown.
///
/// On either cancellation branch the preparation future is dropped, so the
/// provider future stops at its next await instead of running to its own
/// timeout. `biased` keeps shutdown ahead of cancellation so shutdown semantics
/// are unchanged when both signals fire together.
pub(crate) async fn await_preparation<F, T>(
    preparation: F,
    cancellation: &CancellationToken,
    shutdown: &CancellationToken,
) -> PreparationWait<T>
where
    F: Future<Output = T>,
{
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => PreparationWait::Shutdown,
        _ = cancellation.cancelled() => PreparationWait::Cancelled,
        output = preparation => PreparationWait::Completed(output),
    }
}

// ── Snapshot: settings frozen at submit time ──

#[derive(Clone)]
pub struct Snapshot {
    pub provider: String,
    pub voice: String,
    pub source: SubmissionSource,
    pub delivery: DeliveryPolicy,
    pub ai_enabled: bool,
    pub number_conversion_enabled: bool,
    /// UI language captured at submit time. Selects the number conversion
    /// language (`ru`/`en` primaries; anything else keeps digits unchanged)
    /// and stays stable for a queued job if the setting changes later.
    pub ui_language: String,
    pub audio_effects: AudioEffectsSettings,
    pub dsp: DspSettings,
    pub audio: AudioSettings,
    pub ai: AiSettings,
    pub tts_provider: TtsProvider,
    /// ROADMAP-147: the primary/fallback provider pair frozen at submit time
    /// (`None` whenever the mode is not armed for this primary). Old jobs
    /// execute against their own pair and never drive the countdown of a
    /// newer primary.
    pub fallback: Option<crate::tts_fallback::FallbackPlan>,
    pub preprocessor: Option<TextPreprocessor>,
    pub network_settings: NetworkSettings,
    pub accentor_runtime: Option<RuAccentRuntimeSlot>,
}

// ── Job status ──

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Generating,
    Ready,
    Playing,
    Completed,
    Failed,
    Cancelled,
}

// ── Playback-start signal (ROADMAP-147 stage-1 review fix) ──

/// One-shot per-attempt proof that this attempt's audio actually started
/// playing. A fresh signal is installed at every successful playback handoff
/// (bound to the current handoff) and fired by the event loop directly from
/// the branch that applies the real `PlaybackStarted` — before and
/// independently of any queue status transition.
///
/// The signal deliberately outlives status churn: a `Playing→Failed` flip, a
/// user Skip/Retry between the event and the worker poll, or a
/// retention-evicted `Completed` can never revoke a fired signal, and no
/// status alone can fabricate one. Duplicate start events and resume cycles
/// are absorbed (first fire wins).
#[derive(Clone, Debug)]
pub(crate) struct StartSignal {
    tx: tokio::sync::watch::Sender<bool>,
}

impl StartSignal {
    pub(crate) fn new() -> Self {
        let (tx, _rx) = tokio::sync::watch::channel(false);
        Self { tx }
    }

    /// Record the actual start. Returns `true` when this call was the first
    /// one for the attempt.
    pub(crate) fn fire(&self) -> bool {
        let already = *self.tx.borrow();
        self.tx.send_replace(true);
        !already
    }

    pub(crate) fn started(&self) -> bool {
        *self.tx.borrow()
    }

    /// Resolves once the attempt started; an already-fired signal resolves
    /// immediately, even if the job has since been evicted (the watch keeps
    /// the last value). A sender dropped without a fire (evicted job that
    /// never started) resolves as "not started".
    pub(crate) async fn wait(&self) {
        let mut rx = self.tx.subscribe();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                return;
            }
        }
    }
}

// ── SpeechJob ──

#[derive(Clone)]
pub struct SpeechJob {
    pub job_id: Uuid,
    pub original_text: String,
    pub spoken_text: Option<String>,
    pub status: JobStatus,
    pub error: Option<String>,
    pub attempt: u32,
    pub created_at_ms: i64,
    pub last_activity_at_ms: i64,
    pub source: SubmissionSource,
    pub snapshot: Snapshot,
    pub handoff_guard: Arc<parking_lot::Mutex<()>>,
    /// One-shot playback-start proof of the current attempt (see
    /// [`StartSignal`]); refreshed at every successful handoff.
    pub(crate) start_signal: Arc<StartSignal>,
    /// Identity of the current attempt: the token allocated at the last
    /// handoff. The fallback active marker binds to it, so a late
    /// `PlaybackFinished` of an old attempt never unmarks a newer one.
    pub(crate) start_attempt: Option<u64>,
    /// ROADMAP-147: the provider id whose audio was actually served/handed
    /// off for this job (`Some` only when the fallback served the phrase).
    pub actual_provider_id: Option<String>,
    /// ROADMAP-147: whether the fallback path was engaged for this job.
    pub fallback_used: Option<bool>,
    /// ROADMAP-147 review (off-by-one fix): whether the FIRST start of this
    /// attempt consumes a countdown unit. `Some(true)` only for a bypass
    /// cache-miss phrase (the phrases FOLLOWING the engaging one); `Some
    /// (false)` for the engaging/text-specific fallback phrase; `None` when
    /// the fallback did not serve this attempt.
    pub consumes_on_start: Option<bool>,
    /// Handoff-race fix: the fallback serving metadata
    /// (`actual_provider_id`/`fallback_used`) was recorded before the enqueue
    /// outcome is known; the public DTO hides it until the handoff is
    /// confirmed or the start signal fires.
    fallback_provisional: bool,
    cancel_token: CancellationToken,
}

impl SpeechJob {
    fn new(original_text: String, snapshot: Snapshot) -> Self {
        let now_ms = Utc::now().timestamp_millis();
        let source = snapshot.source;
        Self {
            job_id: Uuid::new_v4(),
            original_text,
            spoken_text: None,
            status: JobStatus::Queued,
            error: None,
            attempt: 1,
            created_at_ms: now_ms,
            last_activity_at_ms: now_ms,
            source,
            snapshot,
            handoff_guard: Arc::new(parking_lot::Mutex::new(())),
            start_signal: Arc::new(StartSignal::new()),
            start_attempt: None,
            consumes_on_start: None,
            actual_provider_id: None,
            fallback_used: None,
            fallback_provisional: false,
            cancel_token: CancellationToken::new(),
        }
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn test_job(
        job_id: Uuid,
        original_text: String,
        spoken_text: Option<String>,
        status: JobStatus,
        error: Option<String>,
        attempt: u32,
        created_at_ms: i64,
        last_activity_at_ms: i64,
        snapshot: Snapshot,
    ) -> Self {
        let source = snapshot.source;
        Self {
            job_id,
            original_text,
            spoken_text,
            status,
            error,
            attempt,
            created_at_ms,
            last_activity_at_ms,
            source,
            snapshot,
            handoff_guard: Arc::new(parking_lot::Mutex::new(())),
            start_signal: Arc::new(StartSignal::new()),
            start_attempt: None,
            consumes_on_start: None,
            actual_provider_id: None,
            fallback_used: None,
            fallback_provisional: false,
            cancel_token: CancellationToken::new(),
        }
    }
}

// ── Errors ──

#[derive(Debug, Clone, Error)]
pub enum QueueError {
    #[error("empty or whitespace-only text")]
    EmptyText,
    #[error("queue full: maximum {0} active jobs")]
    QueueFull(usize),
    #[error("job not found: {0}")]
    JobNotFound(Uuid),
    #[error("invalid transition: cannot move from {from:?} to {to}")]
    InvalidTransition { from: JobStatus, to: &'static str },
    #[error("job {0} is not the next actionable job")]
    NotNextActionable(Uuid),
}

// ── DTOs ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobDto {
    pub job_id: Uuid,
    pub original_text: String,
    pub spoken_text: Option<String>,
    pub status: JobStatus,
    pub error: Option<String>,
    pub attempt: u32,
    pub created_at_ms: i64,
    pub last_activity_at_ms: i64,
    pub source: SubmissionSource,
    /// ROADMAP-147: the provider id whose audio was actually handed off for
    /// this job (`null` when the primary served it or nothing was served).
    #[serde(default)]
    pub actual_provider_id: Option<String>,
    /// ROADMAP-147: whether the fallback path was engaged for this job.
    #[serde(default)]
    pub fallback_used: Option<bool>,
}

impl From<&SpeechJob> for JobDto {
    fn from(job: &SpeechJob) -> Self {
        Self {
            job_id: job.job_id,
            original_text: job.original_text.clone(),
            spoken_text: job.spoken_text.clone(),
            status: job.status,
            error: job.error.clone(),
            attempt: job.attempt,
            created_at_ms: job.created_at_ms,
            last_activity_at_ms: job.last_activity_at_ms,
            source: job.source,
            // Handoff-race fix: provisional serving metadata (recorded
            // before the enqueue outcome is known) is not published until
            // the handoff is confirmed or the start signal fires — a
            // concurrent `state()` read during the enqueue call must never
            // see a fallback label for a possibly rejected handoff.
            actual_provider_id: if job.fallback_provisional {
                None
            } else {
                job.actual_provider_id.clone()
            },
            fallback_used: if job.fallback_provisional {
                None
            } else {
                job.fallback_used
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeechQueueStateDto {
    pub jobs: Vec<JobDto>,
}

// ── SpeechQueue ──

pub struct SpeechQueue {
    jobs: VecDeque<SpeechJob>,
    /// Monotone allocator of per-attempt tokens (handoff identity).
    next_attempt: u64,
}

impl Default for SpeechQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeechQueue {
    pub fn new() -> Self {
        Self {
            jobs: VecDeque::new(),
            next_attempt: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn push_job(&mut self, job: SpeechJob) {
        self.jobs.push_back(job);
    }

    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    pub fn submit(&mut self, text: &str, snapshot: Snapshot) -> Result<Uuid, QueueError> {
        if text.trim().is_empty() {
            return Err(QueueError::EmptyText);
        }
        if self.active_count() >= MAX_ACTIVE_CAPACITY {
            return Err(QueueError::QueueFull(MAX_ACTIVE_CAPACITY));
        }
        let job = SpeechJob::new(text.to_string(), snapshot);
        let id = job.job_id;
        self.jobs.push_back(job);
        Ok(id)
    }

    pub fn active_count(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| j.status != JobStatus::Completed && j.status != JobStatus::Cancelled)
            .count()
    }

    pub fn state(&self) -> SpeechQueueStateDto {
        SpeechQueueStateDto {
            jobs: self.jobs.iter().map(JobDto::from).collect(),
        }
    }

    /// Drop the oldest retained terminal jobs.
    ///
    /// Called after every transition into a terminal state. Active jobs
    /// (`Queued`/`Generating`/`Ready`/`Playing`) and `Failed` jobs are never
    /// evicted: a failed job still requires an explicit retry/skip and is
    /// already bounded by [`MAX_ACTIVE_CAPACITY`].
    fn enforce_terminal_retention(&mut self) {
        let mut terminal = self
            .jobs
            .iter()
            .filter(|job| is_terminal(job.status))
            .count();
        while terminal > MAX_TERMINAL_RETENTION {
            let Some(index) = self.jobs.iter().position(|job| is_terminal(job.status)) else {
                break;
            };
            self.jobs.remove(index);
            terminal -= 1;
        }
    }

    pub fn next_actionable(&self) -> Option<Uuid> {
        for job in &self.jobs {
            match job.status {
                JobStatus::Generating => return None,
                JobStatus::Queued => return Some(job.job_id),
                JobStatus::Failed
                | JobStatus::Completed
                | JobStatus::Cancelled
                | JobStatus::Ready
                | JobStatus::Playing => continue,
            }
        }
        None
    }

    fn get_mut(&mut self, job_id: Uuid) -> Result<&mut SpeechJob, QueueError> {
        self.jobs
            .iter_mut()
            .find(|j| j.job_id == job_id)
            .ok_or(QueueError::JobNotFound(job_id))
    }

    pub fn start_generation(&mut self, job_id: Uuid) -> Result<(), QueueError> {
        if !self.jobs.iter().any(|j| j.job_id == job_id) {
            return Err(QueueError::JobNotFound(job_id));
        }
        let actionable = self.next_actionable();
        if actionable != Some(job_id) {
            return Err(QueueError::NotNextActionable(job_id));
        }
        let job = self.get_mut(job_id)?;
        job.status = JobStatus::Generating;
        Ok(())
    }

    pub(crate) fn claim_next_generation(&mut self) -> Result<Option<WorkItem>, QueueError> {
        let job_id = match self.next_actionable() {
            Some(id) => id,
            None => return Ok(None),
        };
        let job = self.get_mut(job_id)?;
        job.status = JobStatus::Generating;
        Ok(Some(WorkItem {
            job_id: job.job_id,
            original_text: job.original_text.clone(),
            snapshot: job.snapshot.clone(),
            cancel_token: job.cancel_token.clone(),
        }))
    }

    pub fn fail_playback(&mut self, job_id: Uuid, error_msg: String) -> Result<(), QueueError> {
        let job = self.get_mut(job_id)?;
        match job.status {
            JobStatus::Ready | JobStatus::Playing => {
                job.status = JobStatus::Failed;
                job.error = Some(error_msg);
                Ok(())
            }
            JobStatus::Cancelled if job.error.is_none() && job.spoken_text.is_some() => {
                job.status = JobStatus::Failed;
                job.error = Some(error_msg);
                Ok(())
            }
            _ => Err(QueueError::InvalidTransition {
                from: job.status,
                to: "Failed",
            }),
        }
    }

    pub fn mark_ready(&mut self, job_id: Uuid, spoken_text: String) -> Result<(), QueueError> {
        let job = self.get_mut(job_id)?;
        if job.status != JobStatus::Generating {
            return Err(QueueError::InvalidTransition {
                from: job.status,
                to: "Ready",
            });
        }
        job.status = JobStatus::Ready;
        job.spoken_text = Some(spoken_text);
        Ok(())
    }

    pub fn set_spoken_text(&mut self, job_id: Uuid, text: String) -> Result<(), QueueError> {
        let job = self.get_mut(job_id)?;
        if job.status != JobStatus::Generating {
            return Err(QueueError::InvalidTransition {
                from: job.status,
                to: "spoken text",
            });
        }
        job.spoken_text = Some(text);
        Ok(())
    }

    pub fn fail_generation(&mut self, job_id: Uuid, error_msg: String) -> Result<(), QueueError> {
        let job = self.get_mut(job_id)?;
        if job.status != JobStatus::Generating {
            return Err(QueueError::InvalidTransition {
                from: job.status,
                to: "Failed",
            });
        }
        job.status = JobStatus::Failed;
        job.error = Some(error_msg);
        Ok(())
    }

    pub fn mark_playing(&mut self, job_id: Uuid) -> Result<(), QueueError> {
        let job = self.get_mut(job_id)?;
        match job.status {
            JobStatus::Ready => {
                job.status = JobStatus::Playing;
                Ok(())
            }
            JobStatus::Cancelled if job.error.is_none() && job.spoken_text.is_some() => {
                job.status = JobStatus::Playing;
                Ok(())
            }
            _ => Err(QueueError::InvalidTransition {
                from: job.status,
                to: "Playing",
            }),
        }
    }

    pub fn mark_completed(&mut self, job_id: Uuid) -> Result<(), QueueError> {
        let job = self.get_mut(job_id)?;
        if job.status != JobStatus::Playing {
            return Err(QueueError::InvalidTransition {
                from: job.status,
                to: "Completed",
            });
        }
        job.status = JobStatus::Completed;
        self.enforce_terminal_retention();
        Ok(())
    }

    pub fn retry_job(&mut self, job_id: Uuid) -> Result<(), QueueError> {
        let job = self.get_mut(job_id)?;
        if job.status != JobStatus::Failed {
            return Err(QueueError::InvalidTransition {
                from: job.status,
                to: "Queued (retry)",
            });
        }
        job.status = JobStatus::Queued;
        job.error = None;
        job.spoken_text = None;
        job.actual_provider_id = None;
        job.fallback_used = None;
        job.consumes_on_start = None;
        job.fallback_provisional = false;
        job.attempt += 1;
        job.cancel_token = CancellationToken::new();
        bump_activity(job);
        Ok(())
    }

    pub fn cancel_job(&mut self, job_id: Uuid) -> Result<(), QueueError> {
        let job = self.get_mut(job_id)?;
        match job.status {
            JobStatus::Queued | JobStatus::Failed => {
                job.status = JobStatus::Cancelled;
            }
            _ => {
                return Err(QueueError::InvalidTransition {
                    from: job.status,
                    to: "Cancelled",
                })
            }
        }
        self.enforce_terminal_retention();
        Ok(())
    }

    pub fn cancel_ready_job(&mut self, job_id: Uuid) -> Result<(), QueueError> {
        let job = self.get_mut(job_id)?;
        if job.status != JobStatus::Ready {
            return Err(QueueError::InvalidTransition {
                from: job.status,
                to: "Cancelled",
            });
        }
        job.status = JobStatus::Cancelled;
        self.enforce_terminal_retention();
        Ok(())
    }

    pub fn cancel_generating_job(&mut self, job_id: Uuid) -> Result<(), QueueError> {
        let job = self.get_mut(job_id)?;
        if job.status != JobStatus::Generating {
            return Err(QueueError::InvalidTransition {
                from: job.status,
                to: "Cancelled",
            });
        }
        job.cancel_token.cancel();
        job.status = JobStatus::Cancelled;
        job.error = None;
        self.enforce_terminal_retention();
        Ok(())
    }

    pub fn get_handoff_guard(&self, job_id: Uuid) -> Option<Arc<parking_lot::Mutex<()>>> {
        self.jobs
            .iter()
            .find(|j| j.job_id == job_id)
            .map(|j| j.handoff_guard.clone())
    }

    /// ROADMAP-147 stage-1 review fix: install a fresh one-shot start signal
    /// bound to the handoff being made right now, stamped with a unique
    /// attempt token. Called under the handoff guard immediately before the
    /// audio is queued; the returned handle is what the worker waits on and
    /// the token is what the fallback marker binds to.
    pub(crate) fn install_start_signal(&mut self, job_id: Uuid) -> Option<(StartSignal, u64)> {
        let job = self.jobs.iter_mut().find(|j| j.job_id == job_id)?;
        let signal = StartSignal::new();
        job.start_signal = Arc::new(signal.clone());
        self.next_attempt += 1;
        job.start_attempt = Some(self.next_attempt);
        Some((signal, self.next_attempt))
    }

    /// Identity token of the job's current attempt (its last handoff).
    pub fn current_start_attempt(&self, job_id: Uuid) -> Option<u64> {
        self.jobs
            .iter()
            .find(|j| j.job_id == job_id)
            .and_then(|j| j.start_attempt)
    }

    /// `(attempt token, fallback provider id)` when this job's current
    /// attempt is served by the fallback provider. The event loop reads it
    /// at the real playback start to arm the active-fallback marker.
    pub fn fallback_serving_attempt(&self, job_id: Uuid) -> Option<(u64, String)> {
        let job = self.jobs.iter().find(|j| j.job_id == job_id)?;
        let token = job.start_attempt?;
        let fallback_id = job.actual_provider_id.clone()?;
        Some((token, fallback_id))
    }

    /// The job's frozen fallback plan (ROADMAP-147): the event loop uses it
    /// to gate a local repeat's countdown consumption on the frozen pair AND
    /// generation matching the live epoch.
    pub fn job_fallback_plan(&self, job_id: Uuid) -> Option<crate::tts_fallback::FallbackPlan> {
        self.jobs
            .iter()
            .find(|j| j.job_id == job_id)
            .and_then(|j| j.snapshot.fallback.clone())
    }

    /// Fire the current attempt's start signal (event loop, next to the
    /// `PlaybackStarted` processing). Returns `false` for unknown jobs or a
    /// duplicate fire. A successful fire confirms any provisional serving
    /// metadata: the start happened, so the handoff is real and the public
    /// DTO may show the fallback label even if the enqueue return is still
    /// in flight.
    pub(crate) fn fire_start_signal(&mut self, job_id: Uuid) -> bool {
        let Some(job) = self.jobs.iter_mut().find(|j| j.job_id == job_id) else {
            return false;
        };
        if !job.start_signal.fire() {
            return false;
        }
        job.fallback_provisional = false;
        true
    }

    /// Handoff-race fix: toggle the provisional flag on the serving
    /// metadata. While provisional, the public DTO hides the fallback label.
    pub(crate) fn set_fallback_provisional(&mut self, job_id: Uuid, provisional: bool) -> bool {
        let Some(job) = self.jobs.iter_mut().find(|j| j.job_id == job_id) else {
            return false;
        };
        job.fallback_provisional = provisional;
        true
    }

    /// Handoff-race fix: settle the provisional serving metadata once the
    /// enqueue outcome is known. A confirmation publishes the metadata
    /// as-is; a rejection rolls it back to the fresh-attempt state (no
    /// phantom fallback label, no consumption flag).
    pub(crate) fn settle_fallback_provisional(&mut self, job_id: Uuid, confirmed: bool) -> bool {
        let Some(job) = self.jobs.iter_mut().find(|j| j.job_id == job_id) else {
            return false;
        };
        if job.fallback_provisional && !confirmed {
            job.actual_provider_id = None;
            job.fallback_used = None;
            job.consumes_on_start = None;
        }
        job.fallback_provisional = false;
        true
    }

    /// ROADMAP-147: record which provider actually served this job, that the
    /// fallback path was used, and whether this attempt's first start
    /// consumes a countdown unit (bypass cache-miss phrases only). Called
    /// when fallback audio is handed off or when the fallback itself fails
    /// (double failure).
    pub fn set_fallback_outcome(
        &mut self,
        job_id: Uuid,
        actual_provider_id: Option<String>,
        fallback_used: Option<bool>,
        consumes_on_start: bool,
    ) -> bool {
        let Some(job) = self.jobs.iter_mut().find(|j| j.job_id == job_id) else {
            return false;
        };
        // Only a SERVED phrase can ever consume; a double failure (no actual
        // provider) never gets a consumption flag.
        job.consumes_on_start = if actual_provider_id.is_some() {
            Some(consumes_on_start)
        } else {
            None
        };
        job.actual_provider_id = actual_provider_id;
        job.fallback_used = fallback_used;
        true
    }

    /// ROADMAP-147 review: the per-attempt consumption flag for the event
    /// loop's first-start rule (`Some(true)` — bypass cache-miss phrase).
    pub fn job_consumes_countdown(&self, job_id: Uuid) -> Option<bool> {
        self.jobs
            .iter()
            .find(|j| j.job_id == job_id)
            .and_then(|j| j.consumes_on_start)
    }

    pub fn skip_job(&mut self, job_id: Uuid) -> Result<(), QueueError> {
        let job = self.get_mut(job_id)?;
        if job.status != JobStatus::Failed {
            return Err(QueueError::InvalidTransition {
                from: job.status,
                to: "Skipped (Cancelled)",
            });
        }
        job.status = JobStatus::Cancelled;
        bump_activity(job);
        self.enforce_terminal_retention();
        Ok(())
    }

    pub fn restore_cancelled_job(&mut self, job_id: Uuid) -> Result<(), QueueError> {
        let (status, error_is_some) = match self.jobs.iter().find(|j| j.job_id == job_id) {
            Some(job) => (job.status, job.error.is_some()),
            None => return Err(QueueError::JobNotFound(job_id)),
        };
        if status != JobStatus::Cancelled {
            return Err(QueueError::InvalidTransition {
                from: status,
                to: "Queued (restore)",
            });
        }
        if error_is_some {
            return Err(QueueError::InvalidTransition {
                from: status,
                to: "Queued (restore)",
            });
        }
        if self.active_count() >= MAX_ACTIVE_CAPACITY {
            return Err(QueueError::QueueFull(MAX_ACTIVE_CAPACITY));
        }
        let job = self.get_mut(job_id)?;
        job.status = JobStatus::Queued;
        job.spoken_text = None;
        job.actual_provider_id = None;
        job.fallback_used = None;
        job.consumes_on_start = None;
        job.fallback_provisional = false;
        job.handoff_guard = Arc::new(parking_lot::Mutex::new(()));
        job.cancel_token = CancellationToken::new();
        bump_activity(job);
        Ok(())
    }

    pub fn has_job(&self, job_id: Uuid) -> bool {
        self.jobs.iter().any(|j| j.job_id == job_id)
    }

    pub fn get_status(&self, job_id: Uuid) -> Option<JobStatus> {
        self.jobs
            .iter()
            .find(|j| j.job_id == job_id)
            .map(|j| j.status)
    }

    pub fn get_spoken_text(&self, job_id: Uuid) -> Option<String> {
        self.jobs
            .iter()
            .find(|j| j.job_id == job_id)
            .and_then(|j| j.spoken_text.clone())
    }

    pub fn get_error(&self, job_id: Uuid) -> Option<String> {
        self.jobs
            .iter()
            .find(|j| j.job_id == job_id)
            .and_then(|j| j.error.clone())
    }

    pub fn touch_activity(&mut self, job_id: Uuid) -> bool {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.job_id == job_id) {
            let now = Utc::now().timestamp_millis();
            if now > job.last_activity_at_ms {
                job.last_activity_at_ms = now;
            } else {
                job.last_activity_at_ms += 1;
            }
            true
        } else {
            false
        }
    }
}

fn bump_activity(job: &mut SpeechJob) {
    let now = Utc::now().timestamp_millis();
    if now > job.last_activity_at_ms {
        job.last_activity_at_ms = now;
    } else {
        job.last_activity_at_ms += 1;
    }
}

fn is_terminal(status: JobStatus) -> bool {
    matches!(status, JobStatus::Completed | JobStatus::Cancelled)
}

// ── Speech worker ──
//
// The worker owns the queue state machine: it claims the next generation, runs
// snapshot-driven preparation while observing per-job cancellation and global
// shutdown, hands the audio to playback and routes the delivered text to the
// external channels.

fn q_state_dto(queue: &Arc<parking_lot::Mutex<SpeechQueue>>) -> SpeechQueueStateDto {
    queue.lock().state()
}

#[allow(clippy::too_many_arguments)] // Worker dependencies are explicit ownership boundaries.
pub(crate) async fn speech_worker(
    queue: Arc<parking_lot::Mutex<SpeechQueue>>,
    notify: Arc<tokio::sync::Notify>,
    app_handle: AppHandle,
    shutdown: CancellationToken,
    editor: Arc<crate::editor::EditorService>,
    playback_manager: Arc<parking_lot::Mutex<Option<Arc<crate::playback::PlaybackManager>>>>,
    webview: Arc<crate::webview::service::WebViewService>,
    twitch: Arc<crate::twitch::TwitchService>,
    vrchat: Arc<crate::vrchat::VrchatService>,
    fallback: Arc<crate::tts_fallback::FallbackCoordinator>,
) {
    use crate::commands::tts_pipeline;

    loop {
        let work_item = {
            let mut q = queue.lock();
            match q.claim_next_generation() {
                Ok(Some(item)) => Some(item),
                Ok(None) => {
                    drop(q);
                    None
                }
                Err(e) => {
                    warn!(error = %e, "claim_next_generation error, worker continuing");
                    drop(q);
                    None
                }
            }
        };

        let work_item = match work_item {
            Some(item) => item,
            None => {
                tokio::select! {
                    _ = notify.notified() => {
                        continue;
                    }
                    _ = shutdown.cancelled() => {
                        info!("Speech worker exiting on shutdown (idle wait)");
                        return;
                    }
                }
            }
        };

        {
            let q = queue.lock();
            let dto = q.state();
            drop(q);
            let _ = app_handle.emit("speech-queue-changed", dto);
        }

        let job_id = work_item.job_id;
        let snapshot = work_item.snapshot;
        let original_text = work_item.original_text;
        let cancellation = work_item.cancel_token;

        // Task 005: one job-level diagnostic span per Piper submission. The
        // pipeline reuses it as the piper_request parent (prepare_speech does
        // not open a second span when one is already current), so every stage
        // event — and the playback handoff record below — carries job_id on
        // one correlated trace. The future is instrumented instead of using
        // enter(), so no guard is ever held across an await; non-Piper jobs
        // get a no-op span and emit nothing.
        let piper_settings = snapshot.tts_provider.piper_synthesis_settings();
        let job_span = if matches!(snapshot.tts_provider, TtsProvider::Piper(_)) {
            let settings = piper_settings.unwrap_or_default();
            tracing::debug_span!(
                target: crate::tts::piper::runtime::PIPER_DIAG_TARGET,
                "piper_request",
                job_id = %job_id,
                provider = %snapshot.provider,
                voice = %snapshot.voice,
                sentence_split = settings.sentence_split,
                pause_ms = settings.pause_ms,
            )
        } else {
            tracing::Span::none()
        };

        // ROADMAP-147 stage 2: derive the attempt plan for this job from its
        // frozen snapshot pair and the live fallback state before preparing.
        // `None` snapshot plan keeps the pre-feature behavior unchanged.
        let job_plan = fallback.plan_for_job(snapshot.fallback.as_ref());
        let attempt = job_plan.synthesis_attempt();
        let probing = job_plan.probing;

        // ROADMAP-147 review fix: the probe phase is armed by the pipeline
        // itself at the real synthesis boundary — after the primary cache
        // missed — so a primary cache hit neither reports «основной
        // проверяется» nor consumes the manual probe request. The worker only
        // disarms the flag once the preparation outcome is known. The probe
        // bookkeeping is gated by the job's frozen plan generation: a pair
        // change while an old attempt is still running must not mutate the
        // new pair's probe request/in-flight flags (review: the probe flags
        // are owned by the same lock that owns the generation).
        let probe_generation = if probing {
            job_plan.plan.as_ref().map(|plan| plan.generation)
        } else {
            None
        };
        let probe_signal = probe_generation.map(|generation| (&fallback.service, generation));
        // Task 004 (native pass fix): the pipeline arms the probe at the
        // synthesis boundary but cannot emit events; this callback publishes
        // the state DTO exactly when the primary probe actually starts after
        // a cache miss, so the UI shows «Проверяем основной» immediately
        // instead of only after `end_probe` below. A cache hit never calls it.
        let probe_notify = || emit_fallback_changed(&app_handle, &fallback);
        let preparation = tts_pipeline::prepare_speech_with_mode(
            &snapshot,
            &original_text,
            &cancellation,
            attempt,
            probe_signal,
            if probing {
                Some(&probe_notify as &(dyn Fn() + Send + Sync))
            } else {
                None
            },
        )
        .instrument(job_span.clone());
        let prepared = match await_preparation(preparation, &cancellation, &shutdown).await {
            PreparationWait::Completed(result) => {
                if let Some(generation) = probe_generation {
                    // A stale attempt's end_probe is refused; only an accepted
                    // generation republishes the state DTO.
                    if fallback.service.end_probe(generation) {
                        emit_fallback_changed(&app_handle, &fallback);
                    }
                }
                result
            }
            PreparationWait::Cancelled => {
                if let Some(generation) = probe_generation {
                    if fallback.service.end_probe(generation) {
                        emit_fallback_changed(&app_handle, &fallback);
                    }
                }
                info!(
                    job_id = %job_id,
                    "Speech preparation cancelled; dropping pending provider work"
                );
                continue;
            }
            PreparationWait::Shutdown => {
                if let Some(generation) = probe_generation {
                    fallback.service.end_probe(generation);
                }
                let mut q = queue.lock();
                let _ = q.fail_generation(
                    job_id,
                    "Speech preparation cancelled (shutdown)".to_string(),
                );
                let dto = q.state();
                drop(q);
                let _ = app_handle.emit("speech-queue-changed", dto);
                info!("Speech worker exiting on shutdown (during preparation)");
                return;
            }
        };

        match prepared {
            tts_pipeline::PrimaryAttempt::Ready(prepared) => {
                // ROADMAP-147: recovery is confirmed only by a real synthesis
                // success on a probe attempt of the current generation; a
                // primary cache hit during the bypass neither consumes the
                // countdown nor the probe request nor confirms recovery.
                if probing && !prepared.cache_hit {
                    if let Some(plan) = job_plan.plan.as_ref() {
                        let recovery = fallback.recover_if_probing(plan, probing);
                        if recovery.changed() {
                            info!(job_id = %job_id, "TTS fallback recovered: primary answered on probe");
                            emit_fallback_changed(&app_handle, &fallback);
                            if recovery.recovered() {
                                // A real probe synthesis cleared a running
                                // bypass: the probe-confirmed recovery is a
                                // semantic transition for the global
                                // notifications, never derived from an
                                // ordinary snapshot (ready) update.
                                info!(job_id = %job_id, "TTS fallback transition: primary recovery confirmed");
                                emit_fallback_transition(
                                    &app_handle,
                                    &fallback,
                                    crate::tts_fallback::TtsFallbackTransitionKind::Recovered,
                                    &plan.primary_id,
                                );
                            }
                        }
                    }
                }
                if deliver_prepared_phrase(
                    &queue,
                    &notify,
                    &app_handle,
                    &shutdown,
                    &playback_manager,
                    &webview,
                    &twitch,
                    &vrchat,
                    &editor,
                    &job_span,
                    job_id,
                    prepared,
                    &snapshot,
                    None,
                    false,
                )
                .await
                .is_none()
                {
                    return;
                }
            }
            tts_pipeline::PrimaryAttempt::Bypassed(stage) => {
                // Countdown running with units left and no probe: the primary
                // cache missed, so this phrase goes straight to the snapshot's
                // fallback provider. Its playback start consumes a unit; the
                // primary attempt was intentionally skipped, so a later
                // failure names the active bypass reason.
                let bypass_reason = fallback
                    .service
                    .bypass_epoch()
                    .filter(|epoch| {
                        job_plan
                            .plan
                            .as_ref()
                            .is_some_and(|plan| epoch.matches(plan))
                    })
                    .map(|epoch| epoch.reason.key());
                if attempt_fallback_phrase(
                    &queue,
                    &notify,
                    &app_handle,
                    &shutdown,
                    &playback_manager,
                    &webview,
                    &twitch,
                    &vrchat,
                    &editor,
                    &fallback,
                    &job_span,
                    job_id,
                    &snapshot,
                    stage,
                    &cancellation,
                    None,
                    bypass_reason,
                    true,
                )
                .await
                .is_none()
                {
                    return;
                }
            }
            tts_pipeline::PrimaryAttempt::SynthesisFailed(stage, failure) => {
                // A real synthesis attempt happened: the manual probe request
                // is consumed even though it failed — but only by an attempt
                // of the current generation (a stale attempt never spends the
                // new pair's request).
                if let Some(generation) = probe_generation {
                    fallback.service.consume_probe_request(generation);
                }
                // ROADMAP-147: a provider-level failure (timeout or provider
                // down) engages the countdown for the current configuration —
                // an explicit failure starts the fallback right away. A
                // text-specific error only sends this phrase to the fallback
                // and never starts the countdown.
                if !failure.is_text_specific() {
                    if let Some(plan) = job_plan.plan.as_ref() {
                        let reason = match &failure {
                            crate::tts_fallback::SynthesisFailure::Timeout { .. } => {
                                crate::tts_fallback::SwitchReason::Timeout
                            }
                            _ => crate::tts_fallback::SwitchReason::ProviderFailed,
                        };
                        let engage = fallback.engage_if_current(plan, reason);
                        if engage.changed() {
                            info!(job_id = %job_id, reason = reason.key(), "TTS fallback engaged");
                            emit_fallback_changed(&app_handle, &fallback);
                            if engage.first() {
                                // First creation of the bypass: the synthesis
                                // actually switched to the reserve. A counter
                                // restart over an already-active bypass (a
                                // failed probe extending it) republishes the
                                // DTO but is NOT a new transition.
                                info!(job_id = %job_id, "TTS fallback transition: synthesis switched to the reserve");
                                emit_fallback_transition(
                                    &app_handle,
                                    &fallback,
                                    crate::tts_fallback::TtsFallbackTransitionKind::Engaged,
                                    &plan.fallback_id,
                                );
                            }
                        }
                    }
                }
                // The engaging phrase does not consume the fresh countdown;
                // exactly the following fallback-started phrases do.
                if attempt_fallback_phrase(
                    &queue,
                    &notify,
                    &app_handle,
                    &shutdown,
                    &playback_manager,
                    &webview,
                    &twitch,
                    &vrchat,
                    &editor,
                    &fallback,
                    &job_span,
                    job_id,
                    &snapshot,
                    stage,
                    &cancellation,
                    Some(failure.message().to_string()),
                    None,
                    false,
                )
                .await
                .is_none()
                {
                    return;
                }
            }
            tts_pipeline::PrimaryAttempt::Aborted(
                crate::tts_fallback::SpeechPreparationFailure::PrePost(message),
            ) => {
                // Pre/postprocessing failure: switching providers cannot fix
                // a local stage, so the job fails plainly (no countdown).
                let mut q = queue.lock();
                let _ = q.fail_generation(job_id, message);
                let dto = q.state();
                drop(q);
                let _ = app_handle.emit("speech-queue-changed", dto);
                warn!(job_id = %job_id, "Speech preparation failed (pre/postprocessing), worker waiting for retry/skip");
            }
            tts_pipeline::PrimaryAttempt::Aborted(
                crate::tts_fallback::SpeechPreparationFailure::Synthesis(failure),
            ) => {
                // Unreachable through `prepare_speech_with_mode` (a typed
                // synthesis failure arrives as `SynthesisFailed`); kept for
                // exhaustiveness — fail plainly, no fallback engagement.
                let mut q = queue.lock();
                let _ = q.fail_generation(job_id, failure.message().to_string());
                let dto = q.state();
                drop(q);
                let _ = app_handle.emit("speech-queue-changed", dto);
                warn!(job_id = %job_id, "Speech preparation aborted unexpectedly; job failed without fallback");
            }
            tts_pipeline::PrimaryAttempt::Aborted(
                crate::tts_fallback::SpeechPreparationFailure::Cancelled,
            ) => {
                info!(
                    job_id = %job_id,
                    "Speech preparation cancelled; dropping pending provider work"
                );
            }
        }
    }
}

/// Compose the double-failure error message in the job's captured UI
/// language, keeping both diagnostics. When the primary attempt was
/// intentionally skipped by the bypass, the active bypass reason is named
/// instead of a primary error.
fn compose_double_failure_message(
    ui_language: &str,
    primary_cause: Option<&str>,
    bypass_reason: Option<&str>,
    fallback_kind: &str,
    fallback_error: &str,
) -> String {
    let russian = ui_language.to_lowercase().starts_with("ru");
    match (primary_cause, bypass_reason) {
        (Some(primary), _) if russian => format!(
            "Основной TTS: {primary}. Резерв ({fallback_kind}) тоже не удался: {fallback_error}."
        ),
        (Some(primary), _) => format!(
            "Primary TTS failed: {primary}. Fallback ({fallback_kind}) failed too: {fallback_error}."
        ),
        (None, Some(reason)) if russian => format!(
            "Обход активен ({reason}). Резерв ({fallback_kind}) тоже не удался: {fallback_error}."
        ),
        (None, Some(reason)) => format!(
            "Fallback bypass active ({reason}). Fallback ({fallback_kind}) failed too: {fallback_error}."
        ),
        (None, None) if russian => {
            format!("Резерв ({fallback_kind}) не удался: {fallback_error}.")
        }
        (None, None) => format!("Fallback ({fallback_kind}) failed: {fallback_error}."),
    }
}

/// ROADMAP-147 stage 2: publish the current fallback state to the frontend.
fn emit_fallback_changed(
    app_handle: &AppHandle,
    fallback: &crate::tts_fallback::FallbackCoordinator,
) {
    let dto = fallback.build_state_dto();
    let _ = app_handle.emit(crate::ipc::tts_fallback::STATE_CHANGED_EVENT, dto);
}

/// ROADMAP-147 follow-up: publish a semantic fallback transition for the
/// global notifications — the first engagement of a bypass or a
/// probe-confirmed recovery. The payload carries only the transition kind
/// and the friendly provider label resolved from the live registry; never
/// the phrase text, error messages or raw ids.
fn emit_fallback_transition(
    app_handle: &AppHandle,
    fallback: &crate::tts_fallback::FallbackCoordinator,
    kind: crate::tts_fallback::TtsFallbackTransitionKind,
    provider_id: &str,
) {
    let dto = fallback.build_transition_dto(kind, provider_id);
    let _ = app_handle.emit(crate::ipc::tts_fallback::TRANSITION_EVENT, dto);
}

/// `None` means the shutdown fired while waiting for the playback start: the
/// caller must exit the worker loop (pre-existing behavior).
type DeliverOutcome = Option<bool>;

/// Result of the playback-start wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitStart {
    /// The shutdown fired while still waiting.
    Shutdown,
    /// Whether this attempt's playback actually started.
    Started(bool),
}

/// ROADMAP-147 stage-1 review fix: wait for the current attempt's playback
/// start, bound to the one-shot start signal installed at the handoff.
///
/// The signal is the single source of truth for "the sound actually started":
/// statuses (Playing/Completed/Failed/Cancelled/evicted) only provide bounded
/// wakes and early exits. Because the event loop fires the signal from the
/// same pass that applies the status transition — always before marking
/// `Playing` and before any post-start `Failed` — a terminal status observed
/// here re-checks the signal once more, so a fire landing between the two
/// reads can never be lost (TOCTOU fix), while a genuine pre-start failure or
/// cancel still wakes the waiter immediately through the queue notify.
async fn wait_for_playback_start(
    queue: &Arc<parking_lot::Mutex<SpeechQueue>>,
    notify: &Arc<tokio::sync::Notify>,
    shutdown: &CancellationToken,
    job_id: Uuid,
    start_signal: &StartSignal,
) -> WaitStart {
    loop {
        if start_signal.started() {
            return WaitStart::Started(true);
        }

        let status = {
            let q = queue.lock();
            q.get_status(job_id)
        };

        match status {
            Some(JobStatus::Ready) => {
                tokio::select! {
                    _ = start_signal.wait() => {
                        // Re-check at the loop top.
                        continue;
                    }
                    _ = notify.notified() => {
                        continue;
                    }
                    _ = shutdown.cancelled() => {
                        return WaitStart::Shutdown;
                    }
                }
            }
            // Playing/Completed prove a start only through the signal, which
            // the event loop fired before applying either transition.
            Some(JobStatus::Failed)
            | Some(JobStatus::Cancelled)
            | Some(JobStatus::Playing)
            | Some(JobStatus::Completed)
            | Some(JobStatus::Queued)
            | Some(JobStatus::Generating)
            | None => {
                // Final signal re-check closes the fire-between-reads race.
                let started = start_signal.started();
                return WaitStart::Started(started);
            }
        }
    }
}

/// Playback-start handoff race fix: register a Ready job's handoff to the
/// playback queue. The fresh one-shot start signal is installed and the
/// fallback serving metadata is recorded BEFORE the enqueue closure runs:
/// the playback thread can start the audio and the event loop can process
/// `PlaybackStarted` while `enqueue` is still in flight, and that callback
/// reads the queue — it must already see the current attempt's serving
/// provider and countdown eligibility, or the active-fallback marker is
/// missed and a bypass cache-miss phrase loses a countdown unit.
///
/// The registration is provisional: a rejected handoff (playback queue full
/// or no manager) rolls the metadata back to the fresh-attempt state before
/// the caller fails the job. Nothing is published in between — while the
/// flag is provisional the public DTO hides the metadata (`state()` shows no
/// fallback label), so a concurrent `speech-queue-changed` for another
/// phrase can never surface a label for a possibly rejected attempt. The
/// flag is confirmed under the queue lock once the enqueue outcome is known,
/// or by the start signal firing (a real start proves the handoff).
///
/// The queue lock is released across `enqueue`, keeping the existing
/// discipline: no queue lock is held while the playback manager lock or the
/// playback state is taken, so the playback thread and the event loop can
/// lock the queue while the handoff is in flight.
fn register_playback_handoff(
    queue: &parking_lot::Mutex<SpeechQueue>,
    job_id: Uuid,
    fallback_served: Option<&crate::tts_fallback::FallbackPlan>,
    consume_on_start: bool,
    enqueue: impl FnOnce() -> bool,
) -> (bool, Option<(StartSignal, u64)>) {
    // Under the queue lock: the status gate, the fresh signal for THIS
    // handoff and the provisional serving metadata for fallback-served
    // attempts.
    let signal = {
        let mut q = queue.lock();
        let status = q.get_status(job_id);
        if status != Some(JobStatus::Ready) {
            drop(q);
            info!(job_id = %job_id, observed_status = ?status, "worker discard: cancelled after mark_ready");
            return (false, None);
        }
        let signal = q.install_start_signal(job_id);
        if let Some(plan) = fallback_served {
            let _ = q.set_fallback_outcome(
                job_id,
                Some(plan.fallback_id.clone()),
                Some(true),
                consume_on_start,
            );
            // Provisional until the handoff outcome is known: the public
            // DTO hides it so a concurrent `state()` read during enqueue
            // never sees a fallback label for a possibly rejected handoff.
            q.set_fallback_provisional(job_id, true);
        }
        signal
    };
    // No queue lock held: the handoff itself. A start callback racing
    // ahead of the enqueue return observes the metadata recorded above
    // (the internal event-loop reads), while the public DTO hides the
    // provisional label until the outcome settles below — or until the
    // start signal fires, which proves the handoff real.
    let accepted = enqueue();
    {
        let mut q = queue.lock();
        q.settle_fallback_provisional(job_id, accepted);
    }
    (accepted, signal)
}

/// ROADMAP-147 stage 2: the shared post-preparation sequence for one phrase —
/// output configs, playback handoff with a fresh one-shot start signal bound
/// to this handoff, history write with the actual provider/voice, external
/// routing on the confirmed start, and the fallback countdown consumption
/// when the fallback served the audio. Primary and fallback audio share this
/// path, so routing, history and start semantics stay identical.
///
/// The active-fallback PLAYING marker is NOT set here: the event loop owns
/// the whole playback marker lifecycle in event order (start arms it for the
/// attempt token, finish/failure releases it), so a marker can never outlive
/// or preempt its own phrase. ROADMAP-147 stage 4 adds the separate
/// PREPARATION marker (job-id bound): the caller arms it at the entry into
/// the fallback preparation and releases it on every outcome of this path
/// without a confirmed start — a confirmed start hands it to the playback
/// marker.
#[allow(clippy::too_many_arguments)]
async fn deliver_prepared_phrase(
    queue: &Arc<parking_lot::Mutex<SpeechQueue>>,
    notify: &Arc<tokio::sync::Notify>,
    app_handle: &AppHandle,
    shutdown: &CancellationToken,
    playback_manager: &Arc<parking_lot::Mutex<Option<Arc<crate::playback::PlaybackManager>>>>,
    webview: &Arc<crate::webview::service::WebViewService>,
    twitch: &Arc<crate::twitch::TwitchService>,
    vrchat: &Arc<crate::vrchat::VrchatService>,
    editor: &Arc<crate::editor::EditorService>,
    job_span: &tracing::Span,
    job_id: Uuid,
    prepared: crate::commands::tts_pipeline::PreparedSpeech,
    snapshot: &Snapshot,
    fallback_served: Option<&crate::tts_fallback::FallbackPlan>,
    consume_on_start: bool,
) -> DeliverOutcome {
    use crate::commands::tts_pipeline;

    let (speaker, mic_gated) =
        tts_pipeline::compute_output_configs(&snapshot.audio, &snapshot.audio_effects);
    // Capture speech gain even while VBAN is disabled so a queued
    // phrase can use the output if it is enabled before playback.
    let vban_gain = Some(tts_pipeline::speech_dsp_gain(&snapshot.audio_effects));
    // ROADMAP-142 review fix: микрофонный кандидат сохраняется и
    // при выключенном на момент постановки переключателе —
    // включение до фактического старта даёт фразу микрофон с
    // захваченным устройством и DSP-gain. Живой гейт
    // mic_start_allowed решает на старте в обе стороны; None
    // (нет устройства) остаётся запретом. Кандидат совпадает с
    // гейт-конфигурацией включённого пути, поэтому замена ничего
    // не меняет для фраз, поставленных при включённом выходе.
    let mic = tts_pipeline::candidate_mic_config(
        &snapshot.audio,
        tts_pipeline::speech_dsp_gain(&snapshot.audio_effects),
    );

    // Ранний отказ остаётся по снимку постановки: он не зависит
    // от позднего переключения и не резервирует playback-очередь.
    if speaker.is_none() && mic_gated.is_none() && !snapshot.audio.vban.enabled {
        let mut q = queue.lock();
        let _ = q.fail_generation(
            job_id,
            "All outputs disabled (speaker, virtual mic and VBAN are off)".to_string(),
        );
        let dto = q.state();
        drop(q);
        let _ = app_handle.emit("speech-queue-changed", dto);
        return Some(false);
    }

    let provider_text = prepared.provider_text.clone();
    let insert_text = prepared.insert_text.clone();

    let handoff_guard = {
        let mut q = queue.lock();
        let status = q.get_status(job_id);
        if status != Some(JobStatus::Generating) {
            drop(q);
            info!(job_id = %job_id, observed_status = ?status, "worker discard: not Generating after preparation");
            let _ = app_handle.emit("speech-queue-changed", q_state_dto(queue));
            return Some(false);
        }
        let _ = q.mark_ready(job_id, insert_text.clone());
        let guard = q
            .get_handoff_guard(job_id)
            .expect("handoff_guard missing after mark_ready");
        let dto = q.state();
        drop(q);
        let _ = app_handle.emit("speech-queue-changed", dto);
        guard
    };

    // Task 005: capture the finished PCM identity and the armed
    // output branches before the audio/configs are moved into the
    // playback queue, for the correlated handoff record below.
    let handoff_pcm = (
        prepared.audio.sample_rate,
        prepared.audio.channels,
        prepared.audio.frame_count(),
    );
    let handoff_speaker = speaker.is_some();
    let handoff_mic_candidate = mic.is_some();
    let (handoff_accepted, start_signal) = {
        let _g = handoff_guard.lock();

        // Handoff-race fix: the seam registers the fresh start signal and
        // the serving metadata BEFORE the enqueue closure runs, so the
        // event loop's start callback — which can observe the job while
        // the enqueue call is still in flight — always sees the current
        // attempt's provider and countdown eligibility. A rejected handoff
        // is rolled back inside the seam, and the DTO is published only
        // after the handoff is confirmed, so no intermediate state with a
        // phantom fallback label is ever surfaced.
        let (accepted, signal) =
            register_playback_handoff(queue, job_id, fallback_served, consume_on_start, || {
                let pb_guard = playback_manager.lock();
                pb_guard
                    .as_ref()
                    .map(|pb| {
                        pb.enqueue_with_outputs(
                            job_id.to_string(),
                            insert_text.clone(),
                            prepared.audio,
                            speaker,
                            mic,
                            vban_gain,
                        )
                    })
                    .unwrap_or(false)
            });
        if accepted && fallback_served.is_some() {
            let dto = q_state_dto(queue);
            let _ = app_handle.emit("speech-queue-changed", dto);
        }
        (accepted, signal)
    };

    if handoff_accepted
        && fallback_served.is_none()
        && matches!(snapshot.tts_provider, TtsProvider::Piper(_))
    {
        // Task 005: minimal piper_diag record of the actual
        // playback handoff — which output branches receive the
        // finished PCM. Explicit parent joins the job span opened
        // above, so job_id correlates with the whole request trace.
        use crate::tts::piper::runtime::PIPER_DIAG_TARGET;
        tracing::debug!(
            target: PIPER_DIAG_TARGET,
            parent: job_span.clone(),
            stage = "playback_handoff",
            provider = %snapshot.provider,
            voice = %snapshot.voice,
            sample_rate = handoff_pcm.0,
            channels = handoff_pcm.1,
            frames = handoff_pcm.2,
            speaker = handoff_speaker,
            mic_candidate = handoff_mic_candidate,
            vban = snapshot.audio.vban.enabled,
            cache_hit = prepared.cache_hit,
            cache_saved = prepared.cache_saved,
            "piper_diag playback handoff"
        );
    }

    if !handoff_accepted {
        let mut q = queue.lock();
        if q.get_status(job_id) == Some(JobStatus::Ready) {
            let _ = q.fail_playback(
                job_id,
                "Playback handoff rejected (queue full or no manager)".to_string(),
            );
            let dto = q.state();
            drop(q);
            let _ = app_handle.emit("speech-queue-changed", dto);
        }
        return Some(false);
    }

    // ROADMAP-147 stage 1: external text delivery moved after the
    // playback-start wait below; the handoff alone no longer
    // sends anything to Twitch/WebView/VRChat.

    {
        // Owned handle: the history slot guard must not be held
        // across blocking I/O or awaits. The write stays on the
        // blocking pool and is awaited before the phrase event is
        // published (persist-before-publish).
        if let Some(history) = editor.history_handle() {
            // ROADMAP-147 review: provenance always records the ACTUAL
            // provider/voice/cache key — including a fallback-served phrase
            // whose cache save failed — so history and cache provenance stay
            // truthful regardless of the cache outcome.
            let provider = prepared.provider_name.clone();
            let voice = prepared.voice_name.clone();
            let cache_key = prepared.cache_key.clone();
            let provider_text = provider_text.clone();
            let insert_text_for_history = insert_text.clone();
            let write = move || {
                history.record_phrase_with_meta(
                    &provider_text,
                    &insert_text_for_history,
                    &provider,
                    &voice,
                    &cache_key,
                )
            };
            if let Err(error) = crate::history::write_phrase_blocking(write).await {
                warn!(error = %error, "Failed to persist phrase history");
            }
        }
    }

    let history_event = crate::events::AppEvent::TextSentToTts(
        crate::events::RoutedText::broadcast(insert_text.clone()),
    );
    crate::setup::emit_app_event(app_handle, history_event);

    // ROADMAP-147 stage-1 review fix: the wait is bound to the one-shot start
    // signal fired by the event loop from the real start branch, so Twitch,
    // WebView and VRChat receive the phrase exactly once per started attempt
    // and never when the job is cancelled or fails before that start. The
    // signal is the single source of truth for the start; statuses only
    // provide bounded wakes, and a terminal status re-checks the signal once
    // more so a fire landing between the two reads can never be lost.
    let (start_signal, _attempt_token) =
        start_signal.expect("fresh signal installed for an accepted handoff");
    let playback_started =
        match wait_for_playback_start(queue, notify, shutdown, job_id, &start_signal).await {
            WaitStart::Shutdown => {
                info!("Speech worker exiting on shutdown (waiting for Playing)");
                return None;
            }
            WaitStart::Started(started) => started,
        };

    // ROADMAP-147 review: the countdown consumption lives in the event
    // loop's PlaybackStarted handler — the single source of truth for an
    // actual start — so worker handoffs, completed replays and restored
    // fallback phrases all consume exactly once through the same gate,
    // while the worker path cannot double-count.

    if playback_started {
        // Same route and text rules as before; only the timing
        // moved from the playback handoff to the confirmed start.
        let text = insert_text.clone();
        let delivery_text = prepared.delivery_text.clone();
        let webview_svc = webview.clone();
        let twitch_svc = twitch.clone();
        let vrchat_svc = vrchat.clone();
        let skip_twitch = snapshot.delivery.skip_twitch();
        let skip_webview = snapshot.delivery.skip_webview();
        let skip_vrchat = snapshot.delivery.skip_vrchat();
        let join_handle = tokio::task::spawn_blocking(move || {
            route_external_text_from_handles(
                &webview_svc,
                &twitch_svc,
                &vrchat_svc,
                &delivery_text,
                &text,
                skip_twitch,
                skip_webview,
                skip_vrchat,
            );
        });
        if let Err(e) = join_handle.await {
            warn!(error = %e, "route_external_text join failed");
        }
    }

    Some(playback_started)
}

/// `None` means the shutdown fired during the fallback preparation: the
/// caller must exit the worker loop.
type FallbackAttemptOutcome = Option<()>;

/// ROADMAP-147 stage 2: serve one phrase with the snapshot's fallback
/// provider after the primary attempt lost (failed, hit the mode timeout or
/// was bypassed by the running countdown). The shared text stage of the
/// primary attempt is reused, so AI correction and stress annotation run
/// exactly once per phrase. A fallback failure keeps the job `Failed` with
/// both causes (localized by the captured UI language) and the standard
/// Retry/Skip actions; the queue continues with the next job either way.
///
/// ROADMAP-147 stage 4: the fallback's `active_provider_id` is published
/// from the START of the preparation (`note_fallback_preparing`,
/// generation-gated — a stale snapshot job never touches the live mode
/// state) and is released on every outcome where the audio never reaches a
/// confirmed playback start — cancel, shutdown, double failure, handoff
/// rejection, pre-start failure. A confirmed start hands the marker to the
/// event loop's attempt-token-bound playback marker in event order.
#[allow(clippy::too_many_arguments)]
async fn attempt_fallback_phrase(
    queue: &Arc<parking_lot::Mutex<SpeechQueue>>,
    notify: &Arc<tokio::sync::Notify>,
    app_handle: &AppHandle,
    shutdown: &CancellationToken,
    playback_manager: &Arc<parking_lot::Mutex<Option<Arc<crate::playback::PlaybackManager>>>>,
    webview: &Arc<crate::webview::service::WebViewService>,
    twitch: &Arc<crate::twitch::TwitchService>,
    vrchat: &Arc<crate::vrchat::VrchatService>,
    editor: &Arc<crate::editor::EditorService>,
    fallback: &crate::tts_fallback::FallbackCoordinator,
    job_span: &tracing::Span,
    job_id: Uuid,
    snapshot: &Snapshot,
    stage: crate::commands::tts_pipeline::PreparedTextStage,
    cancellation: &CancellationToken,
    primary_cause: Option<String>,
    bypass_reason: Option<&'static str>,
    consume_on_start: bool,
) -> FallbackAttemptOutcome {
    use crate::commands::tts_pipeline;

    let Some(plan) = snapshot.fallback.as_ref() else {
        // The mode was disarmed between the plan and the failure (racing
        // settings change): keep the plain primary failure behavior.
        let message = primary_cause.unwrap_or_else(|| "TTS synthesis failed".to_string());
        let mut q = queue.lock();
        let _ = q.fail_generation(job_id, message);
        let dto = q.state();
        drop(q);
        let _ = app_handle.emit("speech-queue-changed", dto);
        warn!(job_id = %job_id, "Fallback plan missing; job failed without fallback");
        return Some(());
    };

    info!(
        job_id = %job_id,
        fallback_id = %plan.fallback_id,
        fallback_kind = plan.fallback_kind,
        "Primary TTS lost; serving this phrase with the fallback provider"
    );

    // ROADMAP-147 stage 4: publish the actual fallback id from the entry
    // into the fallback preparation. The marker is bound to this job and
    // generation inside the service (a stale snapshot plan is refused),
    // never consumes the countdown and never intercepts the primary
    // attempt.
    if fallback.service.note_fallback_preparing(job_id, plan) {
        emit_fallback_changed(app_handle, fallback);
    }

    let preparation = tts_pipeline::finish_fallback_from_stage(snapshot, plan, stage, cancellation);
    let prepared = match await_preparation(preparation, cancellation, shutdown).await {
        PreparationWait::Completed(result) => result,
        PreparationWait::Cancelled => {
            info!(
                job_id = %job_id,
                "Fallback preparation cancelled; dropping pending provider work"
            );
            // Stage 4: the cancelled attempt never plays — release its
            // preparation marker (only the owning job is cleared).
            if fallback.service.clear_fallback_preparing_if(job_id) {
                emit_fallback_changed(app_handle, fallback);
            }
            return Some(());
        }
        PreparationWait::Shutdown => {
            if fallback.service.clear_fallback_preparing_if(job_id) {
                emit_fallback_changed(app_handle, fallback);
            }
            let mut q = queue.lock();
            let _ = q.fail_generation(
                job_id,
                "Speech preparation cancelled (shutdown)".to_string(),
            );
            let dto = q.state();
            drop(q);
            let _ = app_handle.emit("speech-queue-changed", dto);
            info!("Speech worker exiting on shutdown (during fallback preparation)");
            return None;
        }
    };

    match prepared {
        Ok(fb_prepared) => {
            let outcome = deliver_prepared_phrase(
                queue,
                notify,
                app_handle,
                shutdown,
                playback_manager,
                webview,
                twitch,
                vrchat,
                editor,
                job_span,
                job_id,
                fb_prepared,
                snapshot,
                Some(plan),
                consume_on_start,
            )
            .await;
            // Stage 4 guard: the preparation marker for this job is released
            // idempotently at ANY outcome, a confirmed start included. The
            // event loop normally released it in event order, but a very
            // fast PlaybackStarted could clear it before the serving
            // metadata was recorded, leaving this guard armed forever; the
            // clear is keyed by this job only, so it is a no-op when the
            // event loop already handled it. The playback token/counter/
            // queue ownership is untouched. Every non-start outcome —
            // cancel, pre-start failure, handoff rejection, shutdown —
            // releases it here.
            if fallback.service.clear_fallback_preparing_if(job_id) {
                emit_fallback_changed(app_handle, fallback);
            }
            outcome?;
        }
        Err(fb_failure) => {
            // Double failure: both causes stay on the job with the standard
            // Failed actions; the queue proceeds with the next jobs. The job
            // never looks like a successful fallback playback. Stage 4: the
            // preparation marker is released with the failed attempt.
            if fallback.service.clear_fallback_preparing_if(job_id) {
                emit_fallback_changed(app_handle, fallback);
            }
            let message = compose_double_failure_message(
                &snapshot.ui_language,
                primary_cause.as_deref(),
                bypass_reason,
                plan.fallback_kind,
                &fb_failure.message(),
            );
            let mut q = queue.lock();
            let _ = q.set_fallback_outcome(job_id, None, Some(true), false);
            let _ = q.fail_generation(job_id, message);
            let dto = q.state();
            drop(q);
            let _ = app_handle.emit("speech-queue-changed", dto);
            warn!(job_id = %job_id, "Fallback also failed; job left Failed with both causes");
        }
    }

    Some(())
}

/// Deliver the routed text to the external channels according to the snapshot
/// delivery policy.
#[allow(clippy::too_many_arguments)]
pub(crate) fn route_external_text_from_handles(
    webview: &crate::webview::service::WebViewService,
    twitch: &crate::twitch::TwitchService,
    vrchat: &crate::vrchat::VrchatService,
    delivery_text: &str,
    insert_text: &str,
    skip_twitch: bool,
    skip_webview: bool,
    skip_vrchat: bool,
) {
    if !skip_webview {
        // ROADMAP-107: per-server choice between the user's original text and
        // the TTS-processed representation, read at delivery time.
        let send_original = webview.settings.blocking_read().send_original_text;
        let text = if send_original {
            delivery_text
        } else {
            insert_text
        };
        webview.send_event(crate::events::AppEvent::TextSentToTts(
            crate::events::RoutedText::broadcast(text.to_string()),
        ));
    }
    if !skip_twitch {
        let settings = twitch.settings.blocking_read();
        if settings.enabled {
            let send_original = settings.send_original_text;
            drop(settings);
            let text = if send_original {
                delivery_text
            } else {
                insert_text
            };
            twitch.send_event(crate::events::TwitchEvent::SendMessage(text.to_string()));
        }
    }
    if !skip_vrchat && vrchat.is_enabled() {
        let vrchat_svc = vrchat.clone();
        let text = delivery_text.to_string();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(e) = vrchat_svc.send_text(&text).await {
                    tracing::warn!(error = %e, "Failed to deliver text to VRChat chatbox");
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AiOpenAiSettings;

    fn snap() -> Snapshot {
        Snapshot {
            provider: "test-provider".into(),
            voice: "test-voice".into(),
            source: SubmissionSource::Editor,
            delivery: DeliveryPolicy::editor(false, false),
            ai_enabled: false,
            number_conversion_enabled: true,
            ui_language: "ru".into(),
            audio_effects: AudioEffectsSettings::default(),
            dsp: DspSettings::default(),
            audio: AudioSettings::default(),
            ai: AiSettings::default(),
            tts_provider: TtsProvider::Local(
                crate::tts::local_http_server::LocalHttpServerTts::new(),
            ),
            fallback: None,
            preprocessor: None,
            network_settings: NetworkSettings::default(),
            accentor_runtime: None,
        }
    }

    fn text_err(e: &QueueError) -> String {
        e.to_string()
    }

    /// Sets a flag when the future holding it is dropped, proving that an
    /// obsolete preparation future stopped instead of running to completion.
    struct DropSignal(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for DropSignal {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    // ── submission source / delivery policy ──

    #[test]
    fn submission_source_serializes_to_editor_server_and_ocr() {
        assert_eq!(
            serde_json::to_string(&SubmissionSource::Editor).unwrap(),
            "\"editor\""
        );
        assert_eq!(
            serde_json::to_string(&SubmissionSource::Server).unwrap(),
            "\"server\""
        );
        assert_eq!(
            serde_json::to_string(&SubmissionSource::Ocr).unwrap(),
            "\"ocr\""
        );
    }

    #[test]
    fn source_metadata_reaches_job_dto() {
        let mut editor_q = SpeechQueue::new();
        editor_q.submit("editor text", snap()).unwrap();
        assert_eq!(editor_q.state().jobs[0].source, SubmissionSource::Editor);

        let mut server_snapshot = snap();
        server_snapshot.source = SubmissionSource::Server;
        server_snapshot.delivery = DeliveryPolicy::AudioOnly;

        let mut server_q = SpeechQueue::new();
        server_q.submit("server text", server_snapshot).unwrap();
        assert_eq!(server_q.state().jobs[0].source, SubmissionSource::Server);

        let mut ocr_snapshot = snap();
        ocr_snapshot.source = SubmissionSource::Ocr;
        ocr_snapshot.delivery = DeliveryPolicy::AudioOnly;

        let mut ocr_q = SpeechQueue::new();
        ocr_q.submit("ocr text", ocr_snapshot).unwrap();
        assert_eq!(ocr_q.state().jobs[0].source, SubmissionSource::Ocr);
    }

    #[test]
    fn editor_delivery_reflects_prefix_skip_flags() {
        let both = DeliveryPolicy::editor(true, true);
        assert!(both.skip_twitch());
        assert!(both.skip_webview());
        assert!(both.skip_vrchat());

        let twitch_only = DeliveryPolicy::editor(true, false);
        assert!(twitch_only.skip_twitch());
        assert!(!twitch_only.skip_webview());
        assert!(!twitch_only.skip_vrchat());

        let everywhere = DeliveryPolicy::editor(false, false);
        assert!(!everywhere.skip_twitch());
        assert!(!everywhere.skip_webview());
        assert!(!everywhere.skip_vrchat());
    }

    #[test]
    fn audio_only_delivery_forces_skip_webview_and_twitch() {
        let policy = DeliveryPolicy::AudioOnly;
        assert!(policy.skip_twitch());
        assert!(policy.skip_webview());
        assert!(policy.skip_vrchat());
    }

    #[test]
    fn incoming_delivery_skip_vrchat_matrix() {
        // Everywhere: both Twitch & WebView enabled -> delivers to VRChat
        let everywhere = DeliveryPolicy::incoming(false, false);
        assert!(!everywhere.skip_vrchat());

        // AudioWebview (no_twitch): Twitch skipped, WebView enabled -> delivers to VRChat
        let no_twitch = DeliveryPolicy::incoming(true, false);
        assert!(!no_twitch.skip_vrchat());

        // AudioTwitch (twitch_only): Twitch enabled, WebView skipped -> skips VRChat
        let twitch_only = DeliveryPolicy::incoming(false, true);
        assert!(twitch_only.skip_vrchat());

        // AudioOnly (voice_only): both Twitch & WebView skipped -> skips VRChat
        let voice_only = DeliveryPolicy::incoming(true, true);
        assert!(voice_only.skip_vrchat());
    }

    // ── ROADMAP-147 stage-1 review fix: one-shot per-attempt start signal ──

    fn handed_off_queue() -> (SpeechQueue, Uuid) {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "hello".into()).unwrap();
        (q, id)
    }

    async fn wait_start(
        queue: &Arc<parking_lot::Mutex<SpeechQueue>>,
        notify: &Arc<tokio::sync::Notify>,
        signal: &StartSignal,
        job_id: Uuid,
    ) -> WaitStart {
        let shutdown = CancellationToken::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            wait_for_playback_start(queue, notify, &shutdown, job_id, signal),
        )
        .await
        .expect("wait resolves without shutdown")
    }

    /// The event loop fires the signal BEFORE applying the status
    /// transitions, so a start followed by an immediate `Playing→Failed` flip
    /// is still reported as started — the exact case the previous status
    /// polling lost.
    #[tokio::test]
    async fn wait_sees_fired_signal_despite_immediate_failure() {
        let (mut q, id) = handed_off_queue();
        let (signal, token) = q.install_start_signal(id).expect("signal installed");
        assert!(q.fire_start_signal(id), "first fire wins");
        assert!(!q.fire_start_signal(id), "duplicate fire is a no-op");
        q.mark_playing(id).unwrap();
        q.fail_playback(id, "device lost mid playback".into())
            .unwrap();
        assert_eq!(q.get_status(id), Some(JobStatus::Failed));

        let queue = Arc::new(parking_lot::Mutex::new(q));
        let notify = Arc::new(tokio::sync::Notify::new());
        assert_eq!(
            wait_start(&queue, &notify, &signal, id).await,
            WaitStart::Started(true),
            "a status flip must never revoke a fired start"
        );
        assert_eq!(queue.lock().current_start_attempt(id), Some(token));
    }

    /// A "no output" failure before the start must never prove a start: the
    /// signal never fires and the waiter wakes on the queue notify.
    #[tokio::test]
    async fn wait_reports_not_started_on_pre_start_failure() {
        let (mut q, id) = handed_off_queue();
        let (signal, _token) = q.install_start_signal(id).expect("signal installed");
        q.fail_playback(id, "No output could be started".into())
            .unwrap();

        let queue = Arc::new(parking_lot::Mutex::new(q));
        let notify = Arc::new(tokio::sync::Notify::new());
        assert_eq!(
            wait_start(&queue, &notify, &signal, id).await,
            WaitStart::Started(false),
            "no external send on failure before the start"
        );
    }

    /// A Ready-cancel before the start must never prove a start.
    #[tokio::test]
    async fn wait_reports_not_started_on_ready_cancel() {
        let (mut q, id) = handed_off_queue();
        let (signal, _token) = q.install_start_signal(id).expect("signal installed");
        q.cancel_ready_job(id).unwrap();

        let queue = Arc::new(parking_lot::Mutex::new(q));
        let notify = Arc::new(tokio::sync::Notify::new());
        assert_eq!(
            wait_start(&queue, &notify, &signal, id).await,
            WaitStart::Started(false),
            "no external send on cancel before the start"
        );
    }

    /// A phrase that starts and finishes before the worker finishes its
    /// history write is still proven started (the fired signal survives the
    /// Completed transition and the terminal re-check).
    #[tokio::test]
    async fn wait_sees_fired_signal_through_immediate_completion() {
        let (mut q, id) = handed_off_queue();
        let (signal, _token) = q.install_start_signal(id).expect("signal installed");
        q.fire_start_signal(id);
        q.mark_playing(id).unwrap();
        q.mark_completed(id).unwrap();

        let queue = Arc::new(parking_lot::Mutex::new(q));
        let notify = Arc::new(tokio::sync::Notify::new());
        assert_eq!(
            wait_start(&queue, &notify, &signal, id).await,
            WaitStart::Started(true)
        );
    }

    /// A waiter blocked on a Ready job wakes when the signal fires
    /// concurrently (the event-loop start arrives while the worker waits).
    #[tokio::test]
    async fn wait_wakes_on_concurrent_start() {
        let (mut q, id) = handed_off_queue();
        let (signal, _token) = q.install_start_signal(id).expect("signal installed");
        let queue = Arc::new(parking_lot::Mutex::new(q));
        let notify = Arc::new(tokio::sync::Notify::new());

        let waker_queue = queue.clone();
        tokio::task::spawn_blocking(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            waker_queue.lock().fire_start_signal(id);
        });

        assert_eq!(
            wait_start(&queue, &notify, &signal, id).await,
            WaitStart::Started(true)
        );
    }

    /// A new handoff installs a fresh, unfired signal with a new token: a
    /// stale attempt's start can never prove the next attempt.
    #[test]
    fn fresh_handoff_installs_an_unfired_signal() {
        let (mut q, id) = handed_off_queue();
        let (first, token1) = q.install_start_signal(id).expect("first signal");
        assert!(q.fire_start_signal(id));
        assert!(first.started());

        let (second, token2) = q.install_start_signal(id).expect("second signal");
        assert_ne!(token1, token2, "each handoff gets a unique attempt token");
        assert!(!second.started(), "the new attempt starts unproven");
        assert!(q.fire_start_signal(id), "the new signal fires once");
        assert!(second.started());
        assert_eq!(q.current_start_attempt(id), Some(token2));
    }

    /// The fallback-served marker lookup binds the attempt token to the
    /// actual provider so the event loop can arm and release the active
    /// marker for exactly the right attempt.
    #[test]
    fn fallback_serving_attempt_binds_marker_identity() {
        let (mut q, id) = handed_off_queue();
        let (_signal, token) = q.install_start_signal(id).expect("signal installed");
        assert_eq!(q.fallback_serving_attempt(id), None, "primary-served");

        assert!(q.set_fallback_outcome(id, Some("local-http".into()), Some(true), false));
        assert_eq!(
            q.fallback_serving_attempt(id),
            Some((token, "local-http".to_string()))
        );
    }

    // ── Playback-start handoff race: registration order regression ──

    fn fallback_plan(fallback_id: &str) -> crate::tts_fallback::FallbackPlan {
        crate::tts_fallback::FallbackPlan {
            primary_id: "silero".into(),
            primary_kind: "silero",
            fallback_id: fallback_id.into(),
            fallback_kind: "local",
            fallback_voice: fallback_id.into(),
            fallback_provider: TtsProvider::Local(
                crate::tts::local_http_server::LocalHttpServerTts::new(),
            ),
            timeout: std::time::Duration::from_secs(5),
            phrase_count: 2,
            generation: 7,
        }
    }

    /// Regression: the playback thread can start the audio and the event
    /// loop can process `PlaybackStarted` while the enqueue call is still
    /// in flight. The start callback runs the exact queue reads of
    /// `process_playback_started` between the serving-metadata registration
    /// and the enqueue return — deterministically, on one thread — and must
    /// already see the current attempt's provider and countdown eligibility,
    /// or the active-fallback marker is missed and a bypass cache-miss
    /// phrase loses a countdown unit.
    #[test]
    fn start_callback_before_enqueue_return_sees_serving_metadata() {
        let (q, id) = handed_off_queue();
        let queue = parking_lot::Mutex::new(q);
        let plan = fallback_plan("local-http");
        let mut callback_token: Option<u64> = None;

        let (accepted, signal) = register_playback_handoff(&queue, id, Some(&plan), true, || {
            // Event-loop start callback: the enqueue call has not
            // returned yet. Mirror `process_playback_started`'s reads.
            let mut q = queue.lock();
            assert!(
                q.fire_start_signal(id),
                "the fresh one-shot signal fires on the fast start"
            );
            let (token, fallback_id) = q
                .fallback_serving_attempt(id)
                .expect("serving metadata must be visible before the enqueue call returns");
            assert_eq!(fallback_id, "local-http");
            assert_eq!(
                q.job_consumes_countdown(id),
                Some(true),
                "countdown eligibility must be visible for the first-start rule"
            );
            // A fired start proves the handoff real: the public DTO may
            // already publish the serving label before enqueue returns.
            let dto = q.state();
            assert_eq!(
                dto.jobs[0].actual_provider_id.as_deref(),
                Some("local-http")
            );
            assert_eq!(dto.jobs[0].fallback_used, Some(true));
            callback_token = Some(token);
            true
        });

        assert!(accepted, "the handoff went through");
        let (signal, token) = signal.expect("the accepted handoff returns the signal handle");
        assert_eq!(
            callback_token,
            Some(token),
            "the start callback saw exactly the current attempt's token"
        );
        assert!(
            signal.started(),
            "the callback fired the very signal the worker waits on"
        );
        let q = queue.lock();
        assert_eq!(q.current_start_attempt(id), Some(token));
        assert_eq!(
            q.fallback_serving_attempt(id),
            Some((token, "local-http".to_string())),
            "the confirmed handoff keeps the serving metadata"
        );
    }

    /// Regression: a rejected handoff (playback queue full or no manager —
    /// both surface as `false` from the enqueue closure) rolls the
    /// provisional serving metadata back to the fresh-attempt state: no
    /// phantom fallback label, no consumption flag, and the installed
    /// signal stays unfired.
    #[test]
    fn rejected_handoff_rolls_back_provisional_serving_metadata() {
        let (q, id) = handed_off_queue();
        let queue = parking_lot::Mutex::new(q);
        let plan = fallback_plan("local-http");

        let (accepted, signal) = register_playback_handoff(&queue, id, Some(&plan), true, || {
            // A concurrent reader during the in-flight enqueue (e.g. a
            // `speech-queue-changed` for another phrase) reads the public
            // DTO: the provisional label must be hidden, not published.
            let dto = queue.lock().state();
            assert_eq!(
                dto.jobs[0].actual_provider_id, None,
                "no phantom fallback label in the public DTO while the enqueue is in flight"
            );
            assert_eq!(dto.jobs[0].fallback_used, None);
            false
        });

        assert!(!accepted);
        let q = queue.lock();
        assert_eq!(
            q.fallback_serving_attempt(id),
            None,
            "no phantom fallback label after a rejected handoff"
        );
        assert_eq!(
            q.job_consumes_countdown(id),
            None,
            "no countdown eligibility after a rejected handoff"
        );
        // After the rejected enqueue the public DTO stays clean too.
        let dto = q.state();
        assert_eq!(dto.jobs[0].actual_provider_id, None);
        assert_eq!(dto.jobs[0].fallback_used, None);
        let (signal, _token) = signal.expect("the signal was installed for the attempt");
        assert!(!signal.started(), "a rejected handoff never signals start");
    }

    /// The primary-served handoff records no fallback metadata at all: the
    /// event loop's provenance gate (marker and countdown) stays closed for
    /// primary audio, as before.
    #[test]
    fn primary_served_handoff_records_no_serving_metadata() {
        let (q, id) = handed_off_queue();
        let queue = parking_lot::Mutex::new(q);

        let (accepted, _signal) = register_playback_handoff(&queue, id, None, false, || true);

        assert!(accepted);
        let q = queue.lock();
        assert_eq!(q.fallback_serving_attempt(id), None);
        assert_eq!(q.job_consumes_countdown(id), None);
    }

    /// A job discarded between mark_ready and the handoff (cancel wins) gets
    /// no signal and no metadata — the attempt never happened.
    #[test]
    fn non_ready_job_gets_no_signal_and_no_metadata() {
        let (mut q, id) = handed_off_queue();
        q.cancel_ready_job(id).unwrap();
        let queue = parking_lot::Mutex::new(q);
        let plan = fallback_plan("local-http");

        let (accepted, signal) = register_playback_handoff(&queue, id, Some(&plan), true, || true);

        assert!(!accepted);
        assert!(signal.is_none(), "no attempt token for a discarded job");
        let q = queue.lock();
        assert_eq!(q.fallback_serving_attempt(id), None);
        assert_eq!(q.job_consumes_countdown(id), None);
    }

    /// ROADMAP-147 review: a local repeat consumes the countdown only for a
    /// fallback-served phrase of a matching frozen plan; the queue exposes
    /// the plan (pair + generation) the repeat gating needs, and plain
    /// primary jobs carry none.
    #[test]
    fn job_fallback_plan_carries_frozen_pair_for_repeat_gating() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hi", snap()).unwrap();
        assert!(
            q.job_fallback_plan(id).is_none(),
            "a primary-only job has no fallback plan to gate repeats"
        );

        let mut planned = snap();
        planned.fallback = Some(crate::tts_fallback::FallbackPlan {
            primary_id: "silero".into(),
            primary_kind: "silero",
            fallback_id: "local-http".into(),
            fallback_kind: "local",
            fallback_voice: "local-http".into(),
            fallback_provider: TtsProvider::Local(
                crate::tts::local_http_server::LocalHttpServerTts::new(),
            ),
            timeout: std::time::Duration::from_secs(5),
            phrase_count: 2,
            generation: 7,
        });
        let id2 = q.submit("re", planned).unwrap();
        let plan = q
            .job_fallback_plan(id2)
            .expect("the snapshot plan must be reachable for repeat gating");
        assert_eq!(plan.fallback_id, "local-http");
        assert_eq!(plan.generation, 7);
        assert_eq!(plan.phrase_count, 2);
    }

    /// ROADMAP-147: the fallback outcome fields reach the job DTO.
    #[test]
    fn fallback_outcome_reaches_job_dto() {
        let (mut q, id) = handed_off_queue();
        let dto = q.state();
        assert_eq!(dto.jobs[0].actual_provider_id, None);
        assert_eq!(dto.jobs[0].fallback_used, None);

        assert!(q.set_fallback_outcome(id, Some("local-http".to_string()), Some(true), false));
        let dto = q.state();
        assert_eq!(
            dto.jobs[0].actual_provider_id.as_deref(),
            Some("local-http")
        );
        assert_eq!(dto.jobs[0].fallback_used, Some(true));

        // Retry clears the per-attempt outcome.
        q.fail_playback(id, "err".into()).unwrap();
        q.retry_job(id).unwrap();
        let dto = q.state();
        assert_eq!(dto.jobs[0].actual_provider_id, None);
        assert_eq!(dto.jobs[0].fallback_used, None);
    }

    /// ROADMAP-147 acceptance (off-by-one): the engaging phrase leaves the
    /// countdown at 3; exactly the next three DISTINCT fallback starts run
    /// 3→2→1→0; primary repeats and cache hits never touch it. Mirrors the
    /// event-loop rules — a first start consumes only with the per-attempt
    /// flag, a confirmed replay/restart consumes separately, and both paths
    /// require the actual fallback provenance (`actual_provider_id`).
    #[test]
    fn countdown_engage_then_three_starts_with_provenance_gates() {
        use crate::config::{AppSettings, TtsFallbackSettings};
        use crate::state::AppState;
        use crate::tts::registry::TtsProviderEntry;

        // A shared coordinator like the real managed state.
        let state = AppState::new();
        let mut settings = AppSettings::default();
        settings.tts.fallback = TtsFallbackSettings {
            enabled: true,
            provider_id: Some("local-http".to_string()),
            timeout_secs: 20,
            phrase_count: 3,
        };
        *state.settings_cache.write() = settings;
        {
            let mut registry = state.tts_registry.lock();
            registry.add_or_replace(TtsProviderEntry {
                id: "silero".to_string(),
                display_name: "Silero".to_string(),
                provider: TtsProvider::Silero(crate::tts::silero::SileroTts::new()),
            });
            registry.add_or_replace(TtsProviderEntry {
                id: "local-http".to_string(),
                display_name: "Local".to_string(),
                provider: TtsProvider::Local(
                    crate::tts::local_http_server::LocalHttpServerTts::new(),
                ),
            });
            registry.select("silero").unwrap();
        }
        let coord = crate::tts_fallback::FallbackCoordinator::new(
            state.settings_cache.clone(),
            state.tts_registry.clone(),
        );
        coord.refresh_configuration();
        let plan = coord
            .snapshot_plan()
            .expect("the armed plan must be available for the acceptance flow");

        // Primary fails → the engaging phrase goes to the fallback and
        // STARTS the countdown without consuming it.
        assert!(
            coord
                .engage_if_current(&plan, crate::tts_fallback::SwitchReason::Timeout)
                .first(),
            "the first failure creates the bypass"
        );
        let mut q = SpeechQueue::new();
        let engaging = q.submit("engage", snap()).unwrap();
        let (_sig, _tok) = q.install_start_signal(engaging).unwrap();
        assert!(q.set_fallback_outcome(
            engaging,
            Some("local-http".to_string()),
            Some(true),
            false
        ));
        assert_eq!(q.job_consumes_countdown(engaging), Some(false));
        // Event-loop first-start rule: flag false → no consumption.
        assert_eq!(coord.build_state_dto().remaining, 3, "engaging phrase");

        // A primary cache hit / primary repeat: no fallback provenance →
        // the provenance gate skips both paths.
        let primary_hit = q.submit("cache-hit", snap()).unwrap();
        let (_s, _t) = q.install_start_signal(primary_hit).unwrap();
        assert!(q.fallback_serving_attempt(primary_hit).is_none());
        assert_eq!(coord.build_state_dto().remaining, 3, "primary cache hit");
        let primary_repeat = q.submit("primary-repeat", snap()).unwrap();
        assert!(q.fallback_serving_attempt(primary_repeat).is_none());
        assert_eq!(coord.build_state_dto().remaining, 3, "primary repeat");

        // Exactly the next three DISTINCT fallback starts: 3 → 2 → 1 → 0.
        for expected in [2u32, 1, 0] {
            let bypass = q.submit("bypass", snap()).unwrap();
            let (_s, _t) = q.install_start_signal(bypass).unwrap();
            assert!(q.set_fallback_outcome(
                bypass,
                Some("local-http".to_string()),
                Some(true),
                true
            ));
            assert_eq!(q.job_consumes_countdown(bypass), Some(true));
            // Event-loop rule: flag true → consume one unit.
            assert_eq!(
                coord.consume_fallback_start(&plan),
                Some(expected),
                "bypass start must consume"
            );
        }
        // Exhausted: a further fallback start (and any repeat of it)
        // consumes nothing — the next synthesis-needing phrase probes.
        assert_eq!(coord.consume_fallback_start(&plan), None);
        assert_eq!(
            coord.build_state_dto().phase,
            crate::tts_fallback::TtsFallbackPhase::Fallback
        );
        assert_eq!(coord.build_state_dto().remaining, 0);

        // A confirmed replay/restart of a served phrase consumes separately —
        // but only while the countdown is live (here it is exhausted).
        let replay = q.submit("replay", snap()).unwrap();
        let (_s, _t) = q.install_start_signal(replay).unwrap();
        assert!(q.set_fallback_outcome(replay, Some("local-http".to_string()), Some(true), false));
        assert!(
            q.fallback_serving_attempt(replay).is_some(),
            "the provenance gate must pass for a served phrase"
        );
        assert_eq!(coord.consume_fallback_start(&plan), None);
    }

    /// Double-failure messages keep both diagnostics in the captured UI
    /// language, naming the active bypass reason when the primary attempt
    /// was intentionally skipped.
    #[test]
    fn double_failure_message_localization() {
        let ru = compose_double_failure_message(
            "ru",
            Some("provider down"),
            None,
            "local",
            "fallback error",
        );
        assert!(ru.contains("Основной TTS: provider down"), "{ru}");
        assert!(ru.contains("Резерв (local)"), "{ru}");
        assert!(ru.contains("fallback error"), "{ru}");

        let ru_bypass = compose_double_failure_message(
            "ru",
            None,
            Some(crate::tts_fallback::reason::PRIMARY_TIMEOUT),
            "local",
            "fallback error",
        );
        assert!(
            ru_bypass.contains("Обход активен (primary_timeout)"),
            "{ru_bypass}"
        );

        let en = compose_double_failure_message(
            "en",
            Some("provider down"),
            None,
            "local",
            "fallback error",
        );
        assert!(en.contains("Primary TTS failed: provider down"), "{en}");

        let en_bypass = compose_double_failure_message(
            "en",
            None,
            Some(crate::tts_fallback::reason::PRIMARY_TIMEOUT),
            "local",
            "fallback error",
        );
        assert!(
            en_bypass.contains("Fallback bypass active (primary_timeout)"),
            "{en_bypass}"
        );
    }

    // ── submit ──

    #[test]
    fn submit_creates_job_with_uuid() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello world", snap()).unwrap();
        let state = q.state();
        assert_eq!(state.jobs.len(), 1);
        assert_eq!(state.jobs[0].job_id, id);
        assert_eq!(state.jobs[0].original_text, "hello world");
        assert_eq!(state.jobs[0].status, JobStatus::Queued);
        assert_eq!(state.jobs[0].attempt, 1);
    }

    #[test]
    fn submit_empty_text_rejected() {
        let mut q = SpeechQueue::new();
        let err = q.submit("", snap()).unwrap_err();
        assert!(text_err(&err).contains("empty"));
        assert!(q.is_empty());
    }

    #[test]
    fn submit_whitespace_only_rejected() {
        let mut q = SpeechQueue::new();
        let err = q.submit("   \t\n   ", snap()).unwrap_err();
        assert!(text_err(&err).contains("empty"));
        assert!(q.is_empty());
    }

    #[test]
    fn submit_preserves_original_text_with_whitespace() {
        let mut q = SpeechQueue::new();
        let id = q.submit("  hello world  ", snap()).unwrap();
        let state = q.state();
        assert_eq!(state.jobs[0].original_text, "  hello world  ");
        assert_eq!(state.jobs[0].job_id, id);
    }

    #[test]
    fn submit_preserves_leading_whitespace_text() {
        let mut q = SpeechQueue::new();
        let text = " !hello";
        let id = q.submit(text, snap()).unwrap();
        let state = q.state();
        assert_eq!(state.jobs[0].original_text, " !hello");
        assert_eq!(state.jobs[0].job_id, id);
    }

    #[test]
    fn duplicate_texts_get_distinct_ids() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("hello", snap()).unwrap();
        let id2 = q.submit("hello", snap()).unwrap();
        assert_ne!(id1, id2);
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn submission_fifo_order() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();
        let id3 = q.submit("third", snap()).unwrap();

        let state = q.state();
        assert_eq!(state.jobs.len(), 3);
        assert_eq!(state.jobs[0].job_id, id1);
        assert_eq!(state.jobs[1].job_id, id2);
        assert_eq!(state.jobs[2].job_id, id3);
    }

    // ── next_actionable ──

    #[test]
    fn next_actionable_first_queued() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let _id2 = q.submit("second", snap()).unwrap();
        assert_eq!(q.next_actionable(), Some(id1));
    }

    #[test]
    fn next_actionable_skips_terminal_states() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();
        let _id3 = q.submit("third", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.mark_ready(id1, "first".into()).unwrap();
        q.mark_playing(id1).unwrap();
        q.mark_completed(id1).unwrap();

        assert_eq!(q.next_actionable(), Some(id2));
    }

    #[test]
    fn next_actionable_skips_failed_and_selects_next_queued() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.fail_generation(id1, "provider error".into()).unwrap();

        assert_eq!(q.next_actionable(), Some(id2));
    }

    #[test]
    fn next_actionable_none_when_blocked_by_generating() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let _id2 = q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();

        assert_eq!(q.next_actionable(), None);
    }

    #[test]
    fn next_actionable_skips_ready_playing_completed_cancelled() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("job1", snap()).unwrap();
        q.start_generation(id1).unwrap();
        q.mark_ready(id1, "text".into()).unwrap();
        q.mark_playing(id1).unwrap();
        q.mark_completed(id1).unwrap();

        let id2 = q.submit("job2", snap()).unwrap();
        q.cancel_job(id2).unwrap();

        let id3 = q.submit("job3", snap()).unwrap();
        assert_eq!(q.next_actionable(), Some(id3));
    }

    // ── claim_next_generation ──

    #[test]
    fn claim_returns_first_queued_with_snapshot() {
        let mut q = SpeechQueue::new();
        let s = snap();
        q.submit("first", s.clone()).unwrap();
        q.submit("second", snap()).unwrap();

        let item = q.claim_next_generation().unwrap().expect("should claim");
        assert_eq!(item.original_text, "first");
        assert_eq!(item.job_id, q.state().jobs[0].job_id);
        assert_eq!(item.snapshot.voice, "test-voice");
    }

    #[test]
    fn claim_returns_none_when_idle() {
        let mut q = SpeechQueue::new();
        assert!(q.claim_next_generation().unwrap().is_none());
    }

    #[test]
    fn claim_prevents_duplicate_in_flight() {
        let mut q = SpeechQueue::new();
        q.submit("first", snap()).unwrap();

        q.claim_next_generation().unwrap().expect("first claim");
        assert!(q.claim_next_generation().unwrap().is_none());
    }

    #[test]
    fn claim_returns_next_queued_after_failed_head() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.fail_generation(id1, "err".into()).unwrap();

        let item = q
            .claim_next_generation()
            .unwrap()
            .expect("should claim second");
        assert_eq!(item.job_id, id2);
        assert_eq!(item.original_text, "second");
        assert_eq!(q.state().jobs[0].status, JobStatus::Failed);
    }

    #[test]
    fn claim_returns_none_when_blocked_by_generating() {
        let mut q = SpeechQueue::new();
        q.submit("first", snap()).unwrap();
        q.submit("second", snap()).unwrap();

        q.claim_next_generation().unwrap();
        assert!(q.claim_next_generation().unwrap().is_none());
    }

    #[test]
    fn claim_after_retry_of_failed_head() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.fail_generation(id1, "err".into()).unwrap();
        q.retry_job(id1).unwrap();

        let item = q.claim_next_generation().unwrap().expect("should claim");
        assert_eq!(item.original_text, "first");
    }

    #[test]
    fn claim_after_skip_of_failed_head_advances() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.fail_generation(id1, "err".into()).unwrap();
        q.skip_job(id1).unwrap();

        let item = q.claim_next_generation().unwrap().expect("should claim");
        assert_eq!(item.original_text, "second");
    }

    // ── fail_playback ──

    #[test]
    fn fail_playback_from_ready() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken".into()).unwrap();

        q.fail_playback(id, "playback error".into()).unwrap();
        let job = &q.state().jobs[0];
        assert_eq!(job.status, JobStatus::Failed);
        assert_eq!(job.error.as_deref(), Some("playback error"));
        assert_eq!(job.spoken_text.as_deref(), Some("spoken"));
        assert_eq!(job.attempt, 1);
    }

    #[test]
    fn fail_playback_from_playing() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken".into()).unwrap();
        q.mark_playing(id).unwrap();

        q.fail_playback(id, "device lost".into()).unwrap();
        let job = &q.state().jobs[0];
        assert_eq!(job.status, JobStatus::Failed);
        assert_eq!(job.error.as_deref(), Some("device lost"));
        assert_eq!(job.spoken_text.as_deref(), Some("spoken"));
        assert_eq!(job.attempt, 1);
    }

    #[test]
    fn fail_playback_rejects_queued() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let err = q.fail_playback(id, "err".into()).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);
    }

    #[test]
    fn fail_playback_rejects_generating() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        let err = q.fail_playback(id, "err".into()).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Generating);
    }

    #[test]
    fn fail_playback_rejects_completed() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        q.mark_playing(id).unwrap();
        q.mark_completed(id).unwrap();
        let err = q.fail_playback(id, "err".into()).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn fail_playback_rejects_cancelled() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.cancel_job(id).unwrap();
        let err = q.fail_playback(id, "err".into()).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn fail_playback_rejects_failed() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "prev".into()).unwrap();
        let err = q.fail_playback(id, "err".into()).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn fail_playback_unknown_id() {
        let mut q = SpeechQueue::new();
        let fake = Uuid::new_v4();
        let err = q.fail_playback(fake, "err".into()).unwrap_err();
        assert!(text_err(&err).contains("not found"));
    }

    #[test]
    fn fail_playback_preserves_spoken_text_and_attempt() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "preserve-me".into()).unwrap();
        q.fail_playback(id, "oops".into()).unwrap();
        let job = &q.state().jobs[0];
        assert_eq!(job.spoken_text.as_deref(), Some("preserve-me"));
        assert_eq!(job.attempt, 1);
    }

    // ── start_generation ──

    #[test]
    fn start_generation_on_actionable_queued() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        let state = q.state();
        assert_eq!(state.jobs[0].status, JobStatus::Generating);
    }

    #[test]
    fn start_generation_rejects_non_next_job() {
        let mut q = SpeechQueue::new();
        let _id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();
        let err = q.start_generation(id2).unwrap_err();
        assert!(text_err(&err).contains("not the next actionable job"));
    }

    #[test]
    fn start_generation_accepts_next_queued_after_failed_head() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();
        q.start_generation(id1).unwrap();
        q.fail_generation(id1, "error".into()).unwrap();
        q.start_generation(id2).unwrap();
        assert_eq!(q.state().jobs[1].status, JobStatus::Generating);
    }

    #[test]
    fn start_generation_rejects_unknown_id() {
        let mut q = SpeechQueue::new();
        let fake_id = Uuid::new_v4();
        let err = q.start_generation(fake_id).unwrap_err();
        assert!(text_err(&err).contains("not found"));
    }

    #[test]
    fn start_generation_rejects_when_prior_generating() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();
        q.start_generation(id1).unwrap();
        let err = q.start_generation(id2).unwrap_err();
        assert!(text_err(&err).contains("not the next actionable job"));
    }

    // ── mark_ready ──

    #[test]
    fn mark_ready_from_generating_records_spoken_text() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "hello world".into()).unwrap();
        let job = &q.state().jobs[0];
        assert_eq!(job.status, JobStatus::Ready);
        assert_eq!(job.spoken_text.as_deref(), Some("hello world"));
    }

    #[test]
    fn mark_ready_rejects_from_queued() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let err = q.mark_ready(id, "text".into()).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);
    }

    #[test]
    fn retry_clears_spoken_text_set_before_failure() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.set_spoken_text(id, "partial".into()).unwrap();
        q.fail_generation(id, "err".into()).unwrap();
        q.retry_job(id).unwrap();
        assert_eq!(q.state().jobs[0].spoken_text, None);
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);
    }

    #[test]
    fn retry_then_second_attempt_sets_new_spoken_text() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();

        q.start_generation(id).unwrap();
        q.set_spoken_text(id, "v1".into()).unwrap();
        q.fail_generation(id, "err".into()).unwrap();

        q.retry_job(id).unwrap();
        assert_eq!(q.state().jobs[0].spoken_text, None);
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);

        q.start_generation(id).unwrap();
        q.set_spoken_text(id, "v2".into()).unwrap();
        q.mark_ready(id, "v2".into()).unwrap();
        let job = &q.state().jobs[0];
        assert_eq!(job.status, JobStatus::Ready);
        assert_eq!(job.spoken_text.as_deref(), Some("v2"));
    }

    // ── fail_generation ──

    #[test]
    fn fail_generation_sets_failed_and_error() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "TTS timeout".into()).unwrap();
        let job = &q.state().jobs[0];
        assert_eq!(job.status, JobStatus::Failed);
        assert_eq!(job.error.as_deref(), Some("TTS timeout"));
    }

    #[test]
    fn fail_generation_preserves_failed_status_and_error() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.fail_generation(id1, "provider down".into()).unwrap();

        let state = q.state();
        assert_eq!(state.jobs[0].status, JobStatus::Failed);
        assert_eq!(state.jobs[0].error.as_deref(), Some("provider down"));
        assert_eq!(q.next_actionable(), Some(id2));
    }

    #[test]
    fn fail_generation_preserves_idempotent_state_on_error() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let err = q.fail_generation(id, "oops".into()).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);
        assert_eq!(q.state().jobs[0].error, None);
    }

    // ── mark_playing / mark_completed ──

    #[test]
    fn full_happy_path() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();

        q.start_generation(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Generating);

        q.mark_ready(id, "hello".into()).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Ready);

        q.mark_playing(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Playing);

        q.mark_completed(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Completed);
    }

    #[test]
    fn mark_playing_rejects_from_queued() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let err = q.mark_playing(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn mark_completed_rejects_from_queued() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let err = q.mark_completed(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn mark_playing_rejects_from_playing() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        q.mark_playing(id).unwrap();
        let err = q.mark_playing(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn mark_completed_rejects_from_completed() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        q.mark_playing(id).unwrap();
        q.mark_completed(id).unwrap();
        let err = q.mark_completed(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn mark_playing_accepts_cancelled_ready_origin() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken form".into()).unwrap();
        q.cancel_ready_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert!(q.state().jobs[0].spoken_text.is_some());
        assert!(q.state().jobs[0].error.is_none());

        q.mark_playing(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Playing);
    }

    #[test]
    fn mark_playing_rejects_cancelled_queued_origin() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.cancel_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert!(q.state().jobs[0].spoken_text.is_none());

        let err = q.mark_playing(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
    }

    #[test]
    fn mark_playing_rejects_cancelled_failed_origin() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "err".into()).unwrap();
        q.cancel_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert!(q.state().jobs[0].error.is_some());

        let err = q.mark_playing(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
    }

    #[test]
    fn fail_playback_accepts_cancelled_ready_origin() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken form".into()).unwrap();
        q.cancel_ready_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert!(q.state().jobs[0].spoken_text.is_some());
        assert!(q.state().jobs[0].error.is_none());

        q.fail_playback(id, "sink error".into()).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Failed);
        assert_eq!(q.state().jobs[0].error.as_deref(), Some("sink error"));
    }

    #[test]
    fn fail_playback_rejects_cancelled_queued_origin() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.cancel_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert!(q.state().jobs[0].spoken_text.is_none());

        let err = q.fail_playback(id, "err".into()).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
    }

    // ── retry ──

    #[test]
    fn retry_failed_job_resets_to_queued() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "timeout".into()).unwrap();

        q.retry_job(id).unwrap();
        let job = &q.state().jobs[0];
        assert_eq!(job.status, JobStatus::Queued);
        assert_eq!(job.error, None);
        assert_eq!(job.spoken_text, None);
        assert_eq!(job.attempt, 2);
    }

    #[test]
    fn retry_preserves_fifo_position() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.fail_generation(id1, "err".into()).unwrap();

        q.retry_job(id1).unwrap();

        let state = q.state();
        assert_eq!(state.jobs[0].job_id, id1);
        assert_eq!(state.jobs[1].job_id, id2);
        assert_eq!(q.next_actionable(), Some(id1));
    }

    #[test]
    fn retry_increments_attempt_multiple_times() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "err1".into()).unwrap();

        q.retry_job(id).unwrap();
        assert_eq!(q.state().jobs[0].attempt, 2);

        q.start_generation(id).unwrap();
        q.fail_generation(id, "err2".into()).unwrap();

        q.retry_job(id).unwrap();
        assert_eq!(q.state().jobs[0].attempt, 3);
    }

    #[test]
    fn retry_rejects_non_failed() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let err = q.retry_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn retry_rejects_completed() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        q.mark_playing(id).unwrap();
        q.mark_completed(id).unwrap();
        let err = q.retry_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn retry_rejects_cancelled() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.cancel_job(id).unwrap();
        let err = q.retry_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    // ── cancel ──

    #[test]
    fn cancel_queued_job() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.cancel_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
    }

    #[test]
    fn cancel_failed_job_then_next_queued_selected() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.fail_generation(id1, "error".into()).unwrap();

        q.cancel_job(id1).unwrap();
        let state = q.state();
        assert_eq!(state.jobs[0].status, JobStatus::Cancelled);
        assert_eq!(q.next_actionable(), Some(id2));
    }

    #[test]
    fn cancel_later_job_keeps_prior_failed_and_next_queued() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let _id2 = q.submit("second", snap()).unwrap();
        let id3 = q.submit("third", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.fail_generation(id1, "error".into()).unwrap();

        q.cancel_job(id3).unwrap();

        let state = q.state();
        assert_eq!(state.jobs[0].status, JobStatus::Failed);
        assert_eq!(state.jobs[2].status, JobStatus::Cancelled);
        assert_eq!(state.jobs[1].status, JobStatus::Queued);
        assert_eq!(q.next_actionable(), Some(state.jobs[1].job_id));
    }

    #[test]
    fn cancel_rejects_generating() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        let err = q.cancel_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Generating);
    }

    #[test]
    fn cancel_rejects_completed() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        q.mark_playing(id).unwrap();
        q.mark_completed(id).unwrap();
        let err = q.cancel_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn cancel_ready_job_preserves_spoken_text() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken form".into()).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Ready);
        assert_eq!(q.state().jobs[0].spoken_text, Some("spoken form".into()));

        q.cancel_ready_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert_eq!(q.state().jobs[0].spoken_text, Some("spoken form".into()));
    }

    #[test]
    fn cancel_ready_job_does_not_update_activity() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        let before = q.state().jobs[0].last_activity_at_ms;

        q.cancel_ready_job(id).unwrap();
        let after = q.state().jobs[0].last_activity_at_ms;
        assert_eq!(after, before);
    }

    #[test]
    fn cancel_queued_job_does_not_update_activity() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let before = q.state().jobs[0].last_activity_at_ms;

        q.cancel_job(id).unwrap();
        let after = q.state().jobs[0].last_activity_at_ms;
        assert_eq!(after, before);
    }

    #[test]
    fn cancel_ready_job_removes_from_active_count() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        assert_eq!(q.active_count(), 1);

        q.cancel_ready_job(id).unwrap();
        assert_eq!(q.active_count(), 0);
    }

    #[test]
    fn cancel_rejects_playing() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        q.mark_playing(id).unwrap();
        let err = q.cancel_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Playing);
    }

    #[test]
    fn cancel_ready_job_rejects_queued() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let err = q.cancel_ready_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);
    }

    #[test]
    fn cancel_ready_job_rejects_generating() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        let err = q.cancel_ready_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Generating);
    }

    #[test]
    fn cancel_ready_job_rejects_completed() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        q.mark_playing(id).unwrap();
        q.mark_completed(id).unwrap();
        let err = q.cancel_ready_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn cancel_ready_job_rejects_cancelled() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.cancel_job(id).unwrap();
        let err = q.cancel_ready_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
    }

    #[test]
    fn cancel_ready_job_rejects_failed() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "prev".into()).unwrap();
        let err = q.cancel_ready_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Failed);
    }

    #[test]
    fn cancel_ready_job_rejects_playing() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        q.mark_playing(id).unwrap();
        let err = q.cancel_ready_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Playing);
    }

    #[test]
    fn cancel_ready_job_unknown_id() {
        let mut q = SpeechQueue::new();
        let fake = Uuid::new_v4();
        let err = q.cancel_ready_job(fake).unwrap_err();
        assert!(text_err(&err).contains("not found"));
    }

    // ── skip ──

    #[test]
    fn skip_rejects_queued() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let err = q.skip_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);
    }

    #[test]
    fn skip_failed_job_cancels_and_selects_next() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.fail_generation(id1, "err".into()).unwrap();

        q.skip_job(id1).unwrap();
        let state = q.state();
        assert_eq!(state.jobs[0].status, JobStatus::Cancelled);
        assert_eq!(q.next_actionable(), Some(id2));
    }

    #[test]
    fn skip_rejects_generating() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        let err = q.skip_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Generating);
    }

    #[test]
    fn skip_rejects_completed() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        q.mark_playing(id).unwrap();
        q.mark_completed(id).unwrap();
        let err = q.skip_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn skip_rejects_ready() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        let err = q.skip_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Ready);
    }

    #[test]
    fn skip_rejects_playing() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        q.mark_playing(id).unwrap();
        let err = q.skip_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Playing);
    }

    #[test]
    fn skip_rejects_cancelled() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.cancel_job(id).unwrap();
        let err = q.skip_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
    }

    #[test]
    fn skip_unknown_id_errors() {
        let mut q = SpeechQueue::new();
        let fake = Uuid::new_v4();
        let err = q.skip_job(fake).unwrap_err();
        assert!(text_err(&err).contains("not found"));
    }

    // ── restore_cancelled_job ──

    #[test]
    fn restore_cancelled_queued_job_back_to_queued() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.cancel_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);

        q.restore_cancelled_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);
    }

    #[test]
    fn restore_preserves_job_id_text_snapshot_fifo_and_attempt() {
        let mut q = SpeechQueue::new();
        let id = q.submit("restore-me", snap()).unwrap();
        let _id2 = q.submit("second", snap()).unwrap();

        let snapshot_before = q.jobs[0].snapshot.provider.clone();
        let voice_before = q.jobs[0].snapshot.voice.clone();
        q.cancel_job(id).unwrap();

        q.restore_cancelled_job(id).unwrap();

        let state = q.state();
        assert_eq!(state.jobs[0].job_id, id);
        assert_eq!(state.jobs[0].original_text, "restore-me");
        assert_eq!(state.jobs[0].status, JobStatus::Queued);
        assert_eq!(state.jobs[0].attempt, 1);
        assert_eq!(state.jobs[0].spoken_text, None);
        assert_eq!(state.jobs[0].error, None);
        // Snapshot fields preserved
        assert_eq!(q.jobs[0].snapshot.provider, snapshot_before);
        assert_eq!(q.jobs[0].snapshot.voice, voice_before);
        // FIFO position preserved
        assert_eq!(state.jobs[1].job_id, _id2);
    }

    #[test]
    fn restore_updates_last_activity() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.cancel_job(id).unwrap();
        let before_ms = q.state().jobs[0].last_activity_at_ms;

        q.restore_cancelled_job(id).unwrap();

        let after_ms = q.state().jobs[0].last_activity_at_ms;
        assert!(after_ms > before_ms);
    }

    #[test]
    fn restore_rejects_non_cancelled_job() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let err = q.restore_cancelled_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);
    }

    #[test]
    fn restore_rejects_failed_origin_cancelled_with_error() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "err".into()).unwrap();
        q.cancel_job(id).unwrap();
        // job is Cancelled with Some(error)
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert!(q.state().jobs[0].error.is_some());

        let err = q.restore_cancelled_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
    }

    #[test]
    fn restore_rejects_skipped_origin_cancelled_with_error() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "err".into()).unwrap();
        q.skip_job(id).unwrap();
        // job is Cancelled with Some(error)
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert!(q.state().jobs[0].error.is_some());

        let err = q.restore_cancelled_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
    }

    #[test]
    fn restore_rejects_unknown_id() {
        let mut q = SpeechQueue::new();
        let fake = Uuid::new_v4();
        let err = q.restore_cancelled_job(fake).unwrap_err();
        assert!(text_err(&err).contains("not found"));
    }

    #[test]
    fn restore_capacity_full_rejection_is_atomic() {
        let mut q = SpeechQueue::new();
        for i in 0..MAX_ACTIVE_CAPACITY {
            let id = q.submit(&format!("job {}", i), snap()).unwrap();
            q.cancel_job(id).unwrap();
        }
        for i in 0..MAX_ACTIVE_CAPACITY {
            q.submit(&format!("active {}", i), snap()).unwrap();
        }
        // Now active_count == MAX_ACTIVE_CAPACITY
        assert_eq!(q.active_count(), MAX_ACTIVE_CAPACITY);

        let target_id = q.state().jobs[0].job_id;
        let state_before = serde_json::to_value(q.state()).unwrap();

        let err = q.restore_cancelled_job(target_id).unwrap_err();
        assert!(text_err(&err).contains("queue full"));

        let state_after = serde_json::to_value(q.state()).unwrap();
        assert_eq!(state_before, state_after);
    }

    #[test]
    fn restore_ready_cancelled_back_to_queued_clears_spoken_text() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken form".into()).unwrap();
        q.cancel_ready_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert!(q.state().jobs[0].spoken_text.is_some());

        q.restore_cancelled_job(id).unwrap();
        let job = &q.state().jobs[0];
        assert_eq!(job.status, JobStatus::Queued);
        assert_eq!(job.spoken_text, None);
        assert_eq!(job.error, None);
    }

    // ── capacity ──

    #[test]
    fn capacity_accepts_up_to_max() {
        let mut q = SpeechQueue::new();
        for i in 0..MAX_ACTIVE_CAPACITY {
            let text = format!("job {}", i);
            let id = q.submit(&text, snap()).unwrap();
            assert!(!id.is_nil());
        }
        assert_eq!(q.active_count(), MAX_ACTIVE_CAPACITY);
    }

    #[test]
    fn capacity_rejects_when_full() {
        let mut q = SpeechQueue::new();
        for i in 0..MAX_ACTIVE_CAPACITY {
            q.submit(&format!("job {}", i), snap()).unwrap();
        }
        let err = q.submit("overflow", snap()).unwrap_err();
        assert!(text_err(&err).contains("queue full"));
        assert_eq!(q.active_count(), MAX_ACTIVE_CAPACITY);
    }

    #[test]
    fn completed_jobs_do_not_consume_capacity() {
        let mut q = SpeechQueue::new();
        for i in 0..MAX_ACTIVE_CAPACITY {
            let id = q.submit(&format!("job {}", i), snap()).unwrap();
            q.start_generation(id).unwrap();
            q.mark_ready(id, format!("text {}", i)).unwrap();
            q.mark_playing(id).unwrap();
            q.mark_completed(id).unwrap();
        }
        assert_eq!(q.active_count(), 0);
        let id = q.submit("new after completed", snap()).unwrap();
        assert!(!id.is_nil());
    }

    #[test]
    fn cancelled_jobs_do_not_consume_capacity() {
        let mut q = SpeechQueue::new();
        for i in 0..MAX_ACTIVE_CAPACITY {
            let id = q.submit(&format!("job {}", i), snap()).unwrap();
            q.cancel_job(id).unwrap();
        }
        assert_eq!(q.active_count(), 0);
        let id = q.submit("new after cancelled", snap()).unwrap();
        assert!(!id.is_nil());
    }

    #[test]
    fn mixed_active_and_terminal_capacity() {
        let mut q = SpeechQueue::new();
        for i in 0..MAX_ACTIVE_CAPACITY {
            let id = q.submit(&format!("completed {}", i), snap()).unwrap();
            q.start_generation(id).unwrap();
            q.mark_ready(id, format!("text {}", i)).unwrap();
            q.mark_playing(id).unwrap();
            q.mark_completed(id).unwrap();
        }
        for i in 0..MAX_ACTIVE_CAPACITY {
            q.submit(&format!("queued {}", i), snap()).unwrap();
        }
        assert_eq!(q.active_count(), MAX_ACTIVE_CAPACITY);
        let err = q.submit("overflow", snap()).unwrap_err();
        assert!(text_err(&err).contains("queue full"));
    }

    #[test]
    fn capacity_queue_full_preserves_order() {
        let mut q = SpeechQueue::new();
        for i in 0..MAX_ACTIVE_CAPACITY {
            q.submit(&format!("job {}", i), snap()).unwrap();
        }
        let before = q.state();
        let _ = q.submit("should be rejected", snap());
        let after = q.state();
        assert_eq!(before.jobs.len(), after.jobs.len());
        for (a, b) in before.jobs.iter().zip(after.jobs.iter()) {
            assert_eq!(a.job_id, b.job_id);
            assert_eq!(a.status, b.status);
        }
    }

    // ── terminal retention ──

    fn complete_job(q: &mut SpeechQueue, id: Uuid) {
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken".to_string()).unwrap();
        q.mark_playing(id).unwrap();
        q.mark_completed(id).unwrap();
    }

    #[test]
    fn terminal_retention_bounds_completed_jobs() {
        let mut q = SpeechQueue::new();
        let mut ids = Vec::new();
        for i in 0..(MAX_TERMINAL_RETENTION + 5) {
            let id = q.submit(&format!("job {}", i), snap()).unwrap();
            complete_job(&mut q, id);
            ids.push(id);
        }

        assert_eq!(q.len(), MAX_TERMINAL_RETENTION);
        assert_eq!(q.state().jobs.len(), MAX_TERMINAL_RETENTION);
        assert!(q.len() <= MAX_ACTIVE_CAPACITY + MAX_TERMINAL_RETENTION);
        assert_eq!(q.active_count(), 0);

        for evicted in &ids[..5] {
            assert!(!q.has_job(*evicted), "oldest completed job must be evicted");
        }
        let retained: Vec<Uuid> = q.state().jobs.iter().map(|job| job.job_id).collect();
        assert_eq!(retained, ids[5..].to_vec());
    }

    #[test]
    fn terminal_retention_bounds_cancelled_jobs() {
        let mut q = SpeechQueue::new();
        let mut ids = Vec::new();
        for i in 0..(MAX_TERMINAL_RETENTION + 5) {
            let id = q.submit(&format!("job {}", i), snap()).unwrap();
            q.cancel_job(id).unwrap();
            ids.push(id);
        }

        assert_eq!(q.len(), MAX_TERMINAL_RETENTION);
        assert_eq!(q.state().jobs.len(), MAX_TERMINAL_RETENTION);
        assert_eq!(q.active_count(), 0);
        for evicted in &ids[..5] {
            assert!(!q.has_job(*evicted), "oldest cancelled job must be evicted");
        }
        assert!(q.has_job(ids[5]));
        assert!(q.has_job(*ids.last().unwrap()));
    }

    #[test]
    fn terminal_retention_evicts_oldest_terminal_across_kinds() {
        let mut q = SpeechQueue::new();
        let mut ids = Vec::new();
        for i in 0..(MAX_TERMINAL_RETENTION + 1) {
            let id = q.submit(&format!("job {}", i), snap()).unwrap();
            if i % 2 == 0 {
                complete_job(&mut q, id);
            } else {
                q.cancel_job(id).unwrap();
            }
            ids.push(id);
        }

        assert_eq!(q.len(), MAX_TERMINAL_RETENTION);
        assert!(!q.has_job(ids[0]), "oldest terminal job is evicted first");
        assert!(q.has_job(ids[1]));
        assert!(q.has_job(ids[MAX_TERMINAL_RETENTION]));
    }

    #[test]
    fn terminal_retention_never_evicts_active_jobs() {
        let mut q = SpeechQueue::new();
        let mut completed = Vec::new();
        for i in 0..(MAX_TERMINAL_RETENTION + 5) {
            let id = q.submit(&format!("completed {}", i), snap()).unwrap();
            complete_job(&mut q, id);
            completed.push(id);
        }

        let mut queued = Vec::new();
        for i in 0..5 {
            queued.push(q.submit(&format!("queued {}", i), snap()).unwrap());
        }

        // The next terminal transition evicts the oldest terminal job only.
        complete_job(&mut q, queued[0]);

        for id in &queued[1..] {
            assert!(q.has_job(*id), "queued job must survive terminal eviction");
        }
        assert_eq!(q.get_status(queued[0]), Some(JobStatus::Completed));
        assert!(!q.has_job(completed[5]));
        assert!(q.has_job(completed[6]));
        assert_eq!(q.active_count(), 4);
        assert_eq!(q.len(), MAX_TERMINAL_RETENTION + 4);
    }

    #[test]
    fn terminal_retention_never_evicts_failed_jobs() {
        let mut q = SpeechQueue::new();
        let mut failed = Vec::new();
        for i in 0..45 {
            let id = q.submit(&format!("failed {}", i), snap()).unwrap();
            q.start_generation(id).unwrap();
            q.fail_generation(id, "boom".to_string()).unwrap();
            failed.push(id);
        }

        let mut completed = Vec::new();
        for i in 0..(MAX_TERMINAL_RETENTION + 5) {
            let id = q.submit(&format!("completed {}", i), snap()).unwrap();
            complete_job(&mut q, id);
            completed.push(id);
        }

        for id in &failed {
            assert!(q.has_job(*id), "failed job must stay actionable");
        }
        assert!(!q.has_job(completed[4]));
        assert!(q.has_job(completed[5]));
        assert_eq!(q.active_count(), 45);
        assert_eq!(q.len(), 45 + MAX_TERMINAL_RETENTION);
    }

    #[test]
    fn terminal_retention_keeps_recent_job_restorable() {
        let mut q = SpeechQueue::new();
        let mut ids = Vec::new();
        for i in 0..(MAX_TERMINAL_RETENTION + 1) {
            let id = q.submit(&format!("job {}", i), snap()).unwrap();
            q.cancel_job(id).unwrap();
            ids.push(id);
        }

        let evicted = ids[0];
        let retained = ids[1];
        assert!(!q.has_job(evicted));
        assert_eq!(q.get_status(evicted), None);
        assert_eq!(q.get_spoken_text(evicted), None);
        assert!(matches!(
            q.restore_cancelled_job(evicted),
            Err(QueueError::JobNotFound(_))
        ));

        assert!(q.has_job(retained));
        q.restore_cancelled_job(retained).unwrap();
        assert_eq!(q.get_status(retained), Some(JobStatus::Queued));
        assert_eq!(q.active_count(), 1);
    }

    // ── unknown id ──

    #[test]
    fn unknown_id_errors_on_all_operations() {
        let mut q = SpeechQueue::new();
        let fake = Uuid::new_v4();

        for op_name in &[
            "start_generation",
            "set_spoken_text",
            "mark_ready",
            "fail_generation",
            "mark_playing",
            "mark_completed",
            "retry_job",
            "cancel_job",
            "cancel_ready_job",
            "skip_job",
        ] {
            let err = match *op_name {
                "start_generation" => q.start_generation(fake).unwrap_err(),
                "set_spoken_text" => q.set_spoken_text(fake, "err".into()).unwrap_err(),
                "mark_ready" => q.mark_ready(fake, "err".into()).unwrap_err(),
                "fail_generation" => q.fail_generation(fake, "err".into()).unwrap_err(),
                "mark_playing" => q.mark_playing(fake).unwrap_err(),
                "mark_completed" => q.mark_completed(fake).unwrap_err(),
                "retry_job" => q.retry_job(fake).unwrap_err(),
                "cancel_job" => q.cancel_job(fake).unwrap_err(),
                "cancel_ready_job" => q.cancel_ready_job(fake).unwrap_err(),
                "skip_job" => q.skip_job(fake).unwrap_err(),
                _ => unreachable!(),
            };
            assert!(
                text_err(&err).contains("not found"),
                "{op_name}: expected 'not found', got: {err}"
            );
        }
    }

    // ── state DTO ──

    #[test]
    fn state_dto_reflects_fifo_order() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();
        let id3 = q.submit("third", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.mark_ready(id1, "first".into()).unwrap();
        q.start_generation(id2).unwrap();
        q.fail_generation(id2, "err".into()).unwrap();

        let state = q.state();
        assert_eq!(state.jobs.len(), 3);
        assert_eq!(state.jobs[0].job_id, id1);
        assert_eq!(state.jobs[0].status, JobStatus::Ready);
        assert_eq!(state.jobs[1].job_id, id2);
        assert_eq!(state.jobs[1].status, JobStatus::Failed);
        assert_eq!(state.jobs[2].job_id, id3);
        assert_eq!(state.jobs[2].status, JobStatus::Queued);
    }

    #[test]
    fn state_dto_reflects_completed_statuses_after_all_completed() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.mark_ready(id1, "first".into()).unwrap();
        q.mark_playing(id1).unwrap();
        q.mark_completed(id1).unwrap();

        q.start_generation(id2).unwrap();
        q.mark_ready(id2, "second".into()).unwrap();
        q.mark_playing(id2).unwrap();
        q.mark_completed(id2).unwrap();

        let state = q.state();
        assert_eq!(state.jobs.len(), 2);
        assert_eq!(state.jobs[0].status, JobStatus::Completed);
        assert_eq!(state.jobs[1].status, JobStatus::Completed);
    }

    #[test]
    fn state_dto_empty_has_no_jobs() {
        let q = SpeechQueue::new();
        let state = q.state();
        assert!(state.jobs.is_empty());
    }

    #[test]
    fn state_dto_failed_job_preserves_error() {
        let mut q = SpeechQueue::new();
        let id = q.submit("only", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "err".into()).unwrap();
        let state = q.state();
        assert_eq!(state.jobs[0].status, JobStatus::Failed);
        assert_eq!(state.jobs[0].error.as_deref(), Some("err"));
    }

    // ── idempotent errors ──

    #[test]
    fn errors_do_not_mutate_state() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let before = serde_json::to_value(q.state()).unwrap();

        let _ = q.mark_ready(id, "text".into()); // expect error: not generating

        let after = serde_json::to_value(q.state()).unwrap();
        assert_eq!(before, after);
    }

    // ── timestamp type ──

    #[test]
    fn created_at_ms_is_i64_timestamp() {
        let before_ms = Utc::now().timestamp_millis();
        let mut q = SpeechQueue::new();
        q.submit("hello", snap()).unwrap();
        let after_ms = Utc::now().timestamp_millis();
        let ts = q.state().jobs[0].created_at_ms;
        assert!(ts >= before_ms);
        assert!(ts <= after_ms);
    }

    // ── failure paths followed by a queued job ──

    #[test]
    fn generation_failure_keeps_failed_status_error_and_claims_next_queued() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.fail_generation(id1, "provider error".into()).unwrap();

        let state = q.state();
        assert_eq!(state.jobs[0].job_id, id1);
        assert_eq!(state.jobs[0].status, JobStatus::Failed);
        assert_eq!(state.jobs[0].error.as_deref(), Some("provider error"));

        assert_eq!(q.next_actionable(), Some(id2));

        let item = q
            .claim_next_generation()
            .unwrap()
            .expect("should claim second");
        assert_eq!(item.job_id, id2);
        assert_eq!(item.original_text, "second");

        let state = q.state();
        assert_eq!(state.jobs[0].status, JobStatus::Failed);
        assert_eq!(state.jobs[0].error.as_deref(), Some("provider error"));
        assert_eq!(state.jobs[1].status, JobStatus::Generating);
    }

    #[test]
    fn playback_failure_keeps_failed_status_error_and_claims_next_queued() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        q.start_generation(id1).unwrap();
        q.mark_ready(id1, "spoken first".into()).unwrap();
        q.fail_playback(id1, "device lost".into()).unwrap();

        let state = q.state();
        assert_eq!(state.jobs[0].job_id, id1);
        assert_eq!(state.jobs[0].status, JobStatus::Failed);
        assert_eq!(state.jobs[0].error.as_deref(), Some("device lost"));

        assert_eq!(q.next_actionable(), Some(id2));

        let item = q
            .claim_next_generation()
            .unwrap()
            .expect("should claim second");
        assert_eq!(item.job_id, id2);

        let state = q.state();
        assert_eq!(state.jobs[0].status, JobStatus::Failed);
        assert_eq!(state.jobs[0].error.as_deref(), Some("device lost"));
    }

    #[test]
    fn retry_of_only_failed_returns_to_queued() {
        let mut q = SpeechQueue::new();
        let id = q.submit("only", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "err".into()).unwrap();
        q.retry_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);
        assert_eq!(q.next_actionable(), Some(id));
    }

    #[test]
    fn cancel_of_only_failed_leaves_no_actionable() {
        let mut q = SpeechQueue::new();
        let id = q.submit("only", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "err".into()).unwrap();
        q.cancel_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert_eq!(q.next_actionable(), None);
    }

    // ── serialization regression ──

    #[test]
    fn serialization_regression() {
        // WorkItem deliberately has no Serialize/Deserialize derive.
        // Verify that state DTO JSON never contains snapshot or work_item.
        let mut q = SpeechQueue::new();
        q.submit("hello", snap()).unwrap();
        let json = serde_json::to_string(&q.state()).unwrap();
        assert!(
            !json.contains("snapshot"),
            "state JSON must not contain 'snapshot'"
        );
        assert!(
            !json.contains("work_item"),
            "state JSON must not contain 'work_item'"
        );
        assert!(
            !json.contains("WorkItem"),
            "state JSON must not contain 'WorkItem'"
        );
    }

    // ── has_job / get_status ──

    #[test]
    fn has_job_returns_true_for_existing() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        assert!(q.has_job(id));
    }

    #[test]
    fn has_job_returns_false_for_unknown() {
        let q = SpeechQueue::new();
        assert!(!q.has_job(Uuid::new_v4()));
    }

    #[test]
    fn get_status_returns_correct_status() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        assert_eq!(q.get_status(id), Some(JobStatus::Queued));
    }

    #[test]
    fn get_status_returns_none_for_unknown() {
        let q = SpeechQueue::new();
        assert_eq!(q.get_status(Uuid::new_v4()), None);
    }

    #[test]
    fn get_status_tracks_transitions() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        assert_eq!(q.get_status(id), Some(JobStatus::Generating));
        q.mark_ready(id, "text".into()).unwrap();
        assert_eq!(q.get_status(id), Some(JobStatus::Ready));
        q.mark_playing(id).unwrap();
        assert_eq!(q.get_status(id), Some(JobStatus::Playing));
        q.mark_completed(id).unwrap();
        assert_eq!(q.get_status(id), Some(JobStatus::Completed));
    }

    #[test]
    fn state_json_excludes_snapshot_and_api_key() {
        let snapshot = Snapshot {
            provider: "test".into(),
            voice: "alloy".into(),
            source: SubmissionSource::Editor,
            delivery: DeliveryPolicy::editor(false, false),
            ai_enabled: true,
            number_conversion_enabled: true,
            ui_language: "ru".into(),
            audio_effects: AudioEffectsSettings::default(),
            dsp: DspSettings::default(),
            audio: AudioSettings::default(),
            ai: AiSettings {
                openai: AiOpenAiSettings {
                    api_key: Some("sk-test-sentinel-dont-expose".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            tts_provider: TtsProvider::Local(
                crate::tts::local_http_server::LocalHttpServerTts::new(),
            ),
            fallback: None,
            preprocessor: None,
            network_settings: NetworkSettings::default(),
            accentor_runtime: None,
        };
        let mut q = SpeechQueue::new();
        q.submit("hello", snapshot).unwrap();
        let json = serde_json::to_string(&q.state()).unwrap();
        assert!(
            !json.contains("snapshot"),
            "state JSON must not contain snapshot field"
        );
        assert!(
            !json.contains("sk-test-sentinel-dont-expose"),
            "state JSON must not contain AI API key"
        );
    }

    // ── last_activity_at_ms ──

    #[test]
    fn submit_sets_last_activity_to_created_at() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let state = q.state();
        assert_eq!(
            state.jobs[0].last_activity_at_ms,
            state.jobs[0].created_at_ms
        );
        assert!(q.has_job(id));
    }

    #[test]
    fn retry_updates_last_activity() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let before_ms = q.state().jobs[0].last_activity_at_ms;

        q.start_generation(id).unwrap();
        q.fail_generation(id, "err".into()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        q.retry_job(id).unwrap();

        let after_ms = q.state().jobs[0].last_activity_at_ms;
        assert!(after_ms > before_ms);
    }

    #[test]
    fn cancel_does_not_update_last_activity() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let before_ms = q.state().jobs[0].last_activity_at_ms;

        std::thread::sleep(std::time::Duration::from_millis(5));
        q.cancel_job(id).unwrap();

        let after_ms = q.state().jobs[0].last_activity_at_ms;
        assert_eq!(after_ms, before_ms);
    }

    #[test]
    fn skip_updates_last_activity() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.fail_generation(id, "err".into()).unwrap();
        let before_ms = q.state().jobs[0].last_activity_at_ms;

        std::thread::sleep(std::time::Duration::from_millis(5));
        q.skip_job(id).unwrap();

        let after_ms = q.state().jobs[0].last_activity_at_ms;
        assert!(after_ms > before_ms);
    }

    #[test]
    fn pipeline_transitions_do_not_update_last_activity() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let initial = q.state().jobs[0].last_activity_at_ms;

        q.start_generation(id).unwrap();
        assert_eq!(q.state().jobs[0].last_activity_at_ms, initial);

        q.mark_ready(id, "text".into()).unwrap();
        assert_eq!(q.state().jobs[0].last_activity_at_ms, initial);

        q.mark_playing(id).unwrap();
        assert_eq!(q.state().jobs[0].last_activity_at_ms, initial);

        q.mark_completed(id).unwrap();
        assert_eq!(q.state().jobs[0].last_activity_at_ms, initial);
    }

    #[test]
    fn fail_generation_does_not_update_last_activity() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        let initial = q.state().jobs[0].last_activity_at_ms;

        q.fail_generation(id, "err".into()).unwrap();
        assert_eq!(q.state().jobs[0].last_activity_at_ms, initial);
    }

    #[test]
    fn touch_activity_updates_timestamp() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let before_ms = q.state().jobs[0].last_activity_at_ms;

        std::thread::sleep(std::time::Duration::from_millis(5));
        let touched = q.touch_activity(id);
        assert!(touched);

        let after_ms = q.state().jobs[0].last_activity_at_ms;
        assert!(after_ms > before_ms);
    }

    #[test]
    fn touch_activity_unknown_id_returns_false() {
        let mut q = SpeechQueue::new();
        let fake = Uuid::new_v4();
        assert!(!q.touch_activity(fake));
        assert!(q.is_empty());
    }

    #[test]
    fn last_activity_preserves_fifo_order() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();
        let id3 = q.submit("third", snap()).unwrap();

        q.touch_activity(id3);

        let state = q.state();
        // FIFO order in jobs vector is unchanged
        assert_eq!(state.jobs[0].job_id, id1);
        assert_eq!(state.jobs[1].job_id, id2);
        assert_eq!(state.jobs[2].job_id, id3);
        // But last_activity of id3 is newer
        assert!(state.jobs[2].last_activity_at_ms > state.jobs[0].last_activity_at_ms);
    }

    #[test]
    fn touch_activity_is_strictly_monotonic() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();

        let first = q.state().jobs[0].last_activity_at_ms;

        q.touch_activity(id);
        let second = q.state().jobs[0].last_activity_at_ms;

        q.touch_activity(id);
        let third = q.state().jobs[0].last_activity_at_ms;

        assert!(second > first, "second bump must be > first");
        assert!(third > second, "third bump must be > second");
    }

    #[test]
    fn touch_activity_on_cancelled_with_spoken_text_preserves_status() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "cached audio".into()).unwrap();
        q.cancel_ready_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert_eq!(
            q.state().jobs[0].spoken_text.as_deref(),
            Some("cached audio")
        );

        let before_ms = q.state().jobs[0].last_activity_at_ms;
        std::thread::sleep(std::time::Duration::from_millis(5));

        q.touch_activity(id);

        let after_ms = q.state().jobs[0].last_activity_at_ms;
        assert!(
            after_ms > before_ms,
            "touch_activity must bump timestamp on cancelled job"
        );
        assert_eq!(
            q.state().jobs[0].status,
            JobStatus::Cancelled,
            "touch_activity must not change status"
        );
        assert_eq!(
            q.state().jobs[0].spoken_text.as_deref(),
            Some("cached audio")
        );
    }

    #[test]
    fn touch_activity_on_cancelled_queued_origin_preserves_status() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.cancel_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert!(q.state().jobs[0].spoken_text.is_none());

        let before_ms = q.state().jobs[0].last_activity_at_ms;
        std::thread::sleep(std::time::Duration::from_millis(5));

        q.touch_activity(id);

        let after_ms = q.state().jobs[0].last_activity_at_ms;
        assert!(after_ms > before_ms);
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
    }

    // ── cancel_generating_job ──

    #[test]
    fn cancel_generating_job_transitions_to_cancelled() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Generating);

        q.cancel_generating_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);
        assert_eq!(q.state().jobs[0].error, None);
    }

    #[test]
    fn cancel_generating_job_preserves_no_error_for_restore() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.cancel_generating_job(id).unwrap();
        assert!(q.state().jobs[0].error.is_none());
        q.restore_cancelled_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);
        assert_eq!(q.state().jobs[0].attempt, 1);
        assert_eq!(q.state().jobs[0].original_text, "hello");
    }

    #[test]
    fn cancel_generating_job_rejects_queued() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let err = q.cancel_generating_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Queued);
    }

    #[test]
    fn cancel_generating_job_rejects_ready() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken".into()).unwrap();
        let err = q.cancel_generating_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Ready);
    }

    #[test]
    fn cancel_generating_job_rejects_playing() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken".into()).unwrap();
        q.mark_playing(id).unwrap();
        let err = q.cancel_generating_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
        assert_eq!(q.state().jobs[0].status, JobStatus::Playing);
    }

    #[test]
    fn cancel_generating_job_rejects_completed() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "text".into()).unwrap();
        q.mark_playing(id).unwrap();
        q.mark_completed(id).unwrap();
        let err = q.cancel_generating_job(id).unwrap_err();
        assert!(text_err(&err).contains("invalid transition"));
    }

    #[test]
    fn cancel_generating_job_does_not_update_activity() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        let before = q.state().jobs[0].last_activity_at_ms;

        q.cancel_generating_job(id).unwrap();
        let after = q.state().jobs[0].last_activity_at_ms;
        assert_eq!(after, before);
    }

    #[test]
    fn cancel_generating_job_unknown_id_errors() {
        let mut q = SpeechQueue::new();
        let fake = Uuid::new_v4();
        let err = q.cancel_generating_job(fake).unwrap_err();
        assert!(text_err(&err).contains("not found"));
    }

    #[test]
    fn cancel_generating_job_signals_the_claimed_cancellation_token() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        let work = q.claim_next_generation().unwrap().expect("claim");
        assert!(!work.cancel_token.is_cancelled());

        q.cancel_generating_job(id).unwrap();

        assert!(work.cancel_token.is_cancelled());
        assert_eq!(q.get_status(id), Some(JobStatus::Cancelled));
    }

    #[tokio::test]
    async fn worker_boundary_cancellation_drops_in_flight_preparation_and_starts_next_job() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let shutdown = CancellationToken::new();
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        let work = q.claim_next_generation().unwrap().expect("first claim");
        assert_eq!(work.job_id, id1);
        let cancellation = work.cancel_token.clone();

        let dropped = Arc::new(AtomicBool::new(false));
        let drop_signal = DropSignal(dropped.clone());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();

        // Signals that it has been polled, then stays pending so the helper is
        // provably awaiting it before the cancellation arrives.
        let preparation = async move {
            let _drop_signal = drop_signal;
            let _ = started_tx.send(());
            std::future::pending::<Result<(), String>>().await
        };

        // Drive the production helper as a task, exactly as the worker does.
        let helper_cancellation = cancellation.clone();
        let helper_shutdown = shutdown.clone();
        let helper = tokio::spawn(async move {
            await_preparation(preparation, &helper_cancellation, &helper_shutdown).await
        });

        started_rx
            .await
            .expect("preparation must start before cancelling");

        // Cancel while the helper is parked on the pending preparation.
        q.cancel_generating_job(id1).unwrap();

        let outcome = tokio::time::timeout(std::time::Duration::from_millis(500), helper)
            .await
            .expect("cancellation must release the worker while preparation is in flight")
            .expect("helper task must not panic");
        assert!(matches!(outcome, PreparationWait::Cancelled));
        assert!(
            dropped.load(Ordering::SeqCst),
            "the in-flight preparation future must be dropped"
        );

        let state = q.state();
        let cancelled = &state.jobs[0];
        assert_eq!(cancelled.job_id, id1);
        assert_eq!(cancelled.status, JobStatus::Cancelled);
        assert_eq!(cancelled.error, None);
        assert_eq!(cancelled.spoken_text, None);

        let next = q
            .claim_next_generation()
            .unwrap()
            .expect("next queued job must start promptly");
        assert_eq!(next.job_id, id2);
        assert_eq!(next.original_text, "second");
        assert!(!next.cancel_token.is_cancelled());

        let next_prepared = Arc::new(AtomicBool::new(false));
        let next_flag = next_prepared.clone();
        let next_outcome = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            await_preparation(
                async move {
                    next_flag.store(true, Ordering::SeqCst);
                    Ok::<&str, String>("second-prepared")
                },
                &next.cancel_token,
                &shutdown,
            ),
        )
        .await
        .expect("next preparation must complete promptly");
        match next_outcome {
            PreparationWait::Completed(result) => {
                assert_eq!(
                    result.expect("next preparation succeeds"),
                    "second-prepared"
                );
            }
            other => panic!("unexpected next outcome: {other:?}"),
        }
        assert!(
            next_prepared.load(Ordering::SeqCst),
            "the next job's preparation must actually run"
        );
        assert_eq!(q.get_status(id2), Some(JobStatus::Generating));
    }

    /// Cancellation that arrives before the helper is ever polled must also
    /// produce the same bounded, side-effect-free outcome.
    #[tokio::test]
    async fn worker_boundary_pre_cancel_drops_preparation_and_starts_next_job() {
        let shutdown = CancellationToken::new();
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        let work = q.claim_next_generation().unwrap().expect("first claim");
        assert_eq!(work.job_id, id1);
        let cancellation = work.cancel_token.clone();

        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let drop_signal = DropSignal(dropped.clone());
        let pending = async move {
            let _drop_signal = drop_signal;
            std::future::pending::<Result<(), String>>().await
        };

        q.cancel_generating_job(id1).unwrap();

        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            await_preparation(pending, &cancellation, &shutdown),
        )
        .await
        .expect("cancellation must release the worker without waiting for provider work");

        assert!(matches!(outcome, PreparationWait::Cancelled));
        assert!(
            dropped.load(std::sync::atomic::Ordering::SeqCst),
            "the pending preparation future must be dropped"
        );

        let state = q.state();
        let cancelled = &state.jobs[0];
        assert_eq!(cancelled.job_id, id1);
        assert_eq!(cancelled.status, JobStatus::Cancelled);
        assert_eq!(cancelled.error, None);
        assert_eq!(cancelled.spoken_text, None);

        let next = q
            .claim_next_generation()
            .unwrap()
            .expect("next queued job must start promptly");
        assert_eq!(next.job_id, id2);
        assert_eq!(next.original_text, "second");
        assert_eq!(q.get_status(id2), Some(JobStatus::Generating));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "worker must not wait for the cancelled provider timeout"
        );
    }

    #[test]
    fn cancelled_before_selection_is_never_claimed() {
        let mut q = SpeechQueue::new();
        let id1 = q.submit("first", snap()).unwrap();
        let id2 = q.submit("second", snap()).unwrap();

        q.cancel_job(id1).unwrap();

        let next = q
            .claim_next_generation()
            .unwrap()
            .expect("next queued job must be claimed");
        assert_eq!(next.job_id, id2);
        assert_eq!(q.get_status(id1), Some(JobStatus::Cancelled));
    }

    #[tokio::test]
    async fn immediate_restore_cannot_resume_the_obsolete_preparation_attempt() {
        let shutdown = CancellationToken::new();
        let mut q = SpeechQueue::new();
        let id = q.submit("restore-me", snap()).unwrap();

        let work = q.claim_next_generation().unwrap().expect("claim");
        let obsolete = work.cancel_token.clone();
        q.cancel_generating_job(id).unwrap();
        q.restore_cancelled_job(id).unwrap();
        assert_eq!(q.get_status(id), Some(JobStatus::Queued));

        let outcome = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            await_preparation(
                std::future::pending::<Result<(), String>>(),
                &obsolete,
                &shutdown,
            ),
        )
        .await
        .expect("the obsolete token must still observe the cancellation");
        assert!(matches!(outcome, PreparationWait::Cancelled));
        assert_eq!(
            q.get_status(id),
            Some(JobStatus::Queued),
            "dropping the obsolete attempt must not mutate the restored job"
        );

        let restored = q
            .claim_next_generation()
            .unwrap()
            .expect("restored job must be claimable");
        assert_eq!(restored.job_id, id);
        assert!(
            !restored.cancel_token.is_cancelled(),
            "restored attempt must use a fresh cancellation token"
        );

        obsolete.cancel();
        assert!(!restored.cancel_token.is_cancelled());
    }

    #[tokio::test]
    async fn retry_uses_a_fresh_cancellation_token() {
        let mut q = SpeechQueue::new();
        let id = q.submit("retry-me", snap()).unwrap();

        let first = q.claim_next_generation().unwrap().expect("first claim");
        let first_token = first.cancel_token.clone();
        q.fail_generation(id, "provider error".into()).unwrap();
        q.retry_job(id).unwrap();

        let second = q.claim_next_generation().unwrap().expect("retry claim");
        assert_eq!(second.job_id, id);
        assert!(!second.cancel_token.is_cancelled());

        first_token.cancel();
        assert!(
            !second.cancel_token.is_cancelled(),
            "an obsolete token must not cancel the retried attempt"
        );
        assert_eq!(q.get_status(id), Some(JobStatus::Generating));
    }

    #[tokio::test]
    async fn cancellation_wins_when_preparation_and_cancel_are_simultaneous() {
        let shutdown = CancellationToken::new();
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(Ok::<&str, String>("ready")).unwrap();
        let outcome = await_preparation(
            async move { rx.await.expect("preparation result") },
            &cancellation,
            &shutdown,
        )
        .await;

        assert!(
            matches!(outcome, PreparationWait::Cancelled),
            "a completed result must be discarded when the job is already cancelled"
        );
    }

    #[tokio::test]
    async fn preparation_completes_normally_without_cancellation() {
        let shutdown = CancellationToken::new();
        let cancellation = CancellationToken::new();

        let outcome = await_preparation(
            async { Ok::<&str, String>("done") },
            &cancellation,
            &shutdown,
        )
        .await;

        match outcome {
            PreparationWait::Completed(result) => {
                assert_eq!(result.expect("preparation succeeds"), "done");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[tokio::test]
    async fn shutdown_takes_priority_over_job_cancellation() {
        let shutdown = CancellationToken::new();
        let cancellation = CancellationToken::new();
        shutdown.cancel();
        cancellation.cancel();

        let outcome =
            await_preparation(std::future::pending::<()>(), &cancellation, &shutdown).await;

        assert!(matches!(outcome, PreparationWait::Shutdown));
    }

    #[test]
    fn restore_generating_cancelled_preserves_snapshot_and_fifo() {
        let mut q = SpeechQueue::new();
        let id = q.submit("restore-me", snap()).unwrap();
        let _id2 = q.submit("second", snap()).unwrap();

        q.start_generation(id).unwrap();
        q.cancel_generating_job(id).unwrap();
        assert_eq!(q.state().jobs[0].status, JobStatus::Cancelled);

        q.restore_cancelled_job(id).unwrap();
        let state = q.state();
        assert_eq!(state.jobs[0].job_id, id);
        assert_eq!(state.jobs[0].original_text, "restore-me");
        assert_eq!(state.jobs[0].status, JobStatus::Queued);
        assert_eq!(state.jobs[0].attempt, 1);
        assert_eq!(state.jobs[0].spoken_text, None);
        assert_eq!(state.jobs[0].error, None);
        assert_eq!(state.jobs[1].job_id, _id2);
    }

    #[test]
    fn restore_generating_cancelled_updates_activity() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.cancel_generating_job(id).unwrap();
        let before = q.state().jobs[0].last_activity_at_ms;

        q.restore_cancelled_job(id).unwrap();
        let after = q.state().jobs[0].last_activity_at_ms;
        assert!(after > before);
    }

    // ── handoff guard for ready cancellation ──

    #[test]
    fn handoff_guard_absent_before_install_cancel_accepted() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken".into()).unwrap();

        let guard = {
            let idx = q.jobs.iter().position(|j| j.job_id == id).unwrap();
            q.jobs[idx].handoff_guard.clone()
        };

        let g = guard.lock();
        assert_eq!(q.get_status(id), Some(JobStatus::Ready));
        q.cancel_ready_job(id).unwrap();
        assert_eq!(q.get_status(id), Some(JobStatus::Cancelled));
        drop(g);
    }

    #[test]
    fn handoff_guard_worker_rechecks_status_and_discards_when_cancelled() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken".into()).unwrap();

        let guard = {
            let idx = q.jobs.iter().position(|j| j.job_id == id).unwrap();
            q.jobs[idx].handoff_guard.clone()
        };

        let g = guard.lock();
        q.cancel_ready_job(id).unwrap();
        assert_eq!(q.get_status(id), Some(JobStatus::Cancelled));
        drop(g);

        let g = guard.lock();
        let status = q.get_status(id);
        assert_eq!(status, Some(JobStatus::Cancelled));
        drop(g);
    }

    #[test]
    fn handoff_guard_cancel_sees_cancelled_no_double_mutation() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();
        q.mark_ready(id, "spoken".into()).unwrap();

        let guard = {
            let idx = q.jobs.iter().position(|j| j.job_id == id).unwrap();
            q.jobs[idx].handoff_guard.clone()
        };

        let g = guard.lock();
        q.cancel_ready_job(id).unwrap();
        assert_eq!(q.get_status(id), Some(JobStatus::Cancelled));
        assert!(q.cancel_ready_job(id).is_err());
        drop(g);
    }

    #[test]
    fn handoff_guard_reset_on_restore() {
        let mut q = SpeechQueue::new();
        let id = q.submit("hello", snap()).unwrap();
        q.start_generation(id).unwrap();

        let guard1 = {
            let idx = q.jobs.iter().position(|j| j.job_id == id).unwrap();
            q.jobs[idx].handoff_guard.clone()
        };

        q.cancel_generating_job(id).unwrap();

        q.restore_cancelled_job(id).unwrap();
        let guard2 = {
            let idx = q.jobs.iter().position(|j| j.job_id == id).unwrap();
            q.jobs[idx].handoff_guard.clone()
        };

        assert!(!Arc::ptr_eq(&guard1, &guard2));
    }

    // ── event DTO fixtures ──

    pub(crate) fn build_populated_speech_queue_state_dto() -> SpeechQueueStateDto {
        let snapshot = Snapshot {
            provider: "test-provider".into(),
            voice: "test-voice".into(),
            source: SubmissionSource::Editor,
            delivery: DeliveryPolicy::editor(true, false),
            ai_enabled: true,
            number_conversion_enabled: true,
            ui_language: "ru".into(),
            audio_effects: AudioEffectsSettings::default(),
            dsp: DspSettings::default(),
            audio: AudioSettings::default(),
            ai: AiSettings::default(),
            tts_provider: TtsProvider::Local(
                crate::tts::local_http_server::LocalHttpServerTts::new(),
            ),
            fallback: None,
            preprocessor: None,
            network_settings: NetworkSettings::default(),
            accentor_runtime: None,
        };

        let mut q = SpeechQueue::new();

        let job1 = SpeechJob::test_job(
            Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap(),
            "Hello world".into(),
            Some("Processed hello".into()),
            JobStatus::Completed,
            None,
            1,
            1000000000000i64,
            1000000000000i64,
            snapshot.clone(),
        );
        q.push_job(job1);

        let job2 = SpeechJob::test_job(
            Uuid::parse_str("00000000-0000-0000-0000-000000000002").unwrap(),
            "Goodbye".into(),
            None,
            JobStatus::Failed,
            Some("TTS provider timeout".into()),
            1,
            1000000000000i64,
            1000000000000i64,
            snapshot,
        );
        q.push_job(job2);

        q.state()
    }

    pub(crate) fn build_empty_speech_queue_state_dto() -> SpeechQueueStateDto {
        SpeechQueue::new().state()
    }

    #[test]
    fn speech_contract_event_fixture_populated_is_current() {
        let dto = build_populated_speech_queue_state_dto();
        let current = serde_json::to_value(&dto).expect("serialize");
        let fixture_path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scripts/contract-fixtures/speech/speech-queue-populated.json"
        );
        let on_disk = std::fs::read_to_string(fixture_path).unwrap_or_else(|_| {
            panic!(
                "Fixture 'speech-queue-populated.json' missing — regenerate with \
                 `cargo test speech_contract_fixtures_regenerate -- --ignored`"
            );
        });
        let fixture: serde_json::Value = serde_json::from_str(&on_disk).expect("parse fixture");
        assert_eq!(
            current, fixture,
            "Fixture 'speech-queue-populated.json' is stale — regenerate with \
             `cargo test speech_contract_fixtures_regenerate -- --ignored`",
        );
    }

    #[test]
    fn speech_contract_event_fixture_empty_is_current() {
        let dto = build_empty_speech_queue_state_dto();
        let current = serde_json::to_value(&dto).expect("serialize");
        let fixture_path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scripts/contract-fixtures/speech/speech-queue-empty.json"
        );
        let on_disk = std::fs::read_to_string(fixture_path).unwrap_or_else(|_| {
            panic!(
                "Fixture 'speech-queue-empty.json' missing — regenerate with \
                 `cargo test speech_contract_fixtures_regenerate -- --ignored`"
            )
        });
        let fixture: serde_json::Value = serde_json::from_str(&on_disk).expect("parse fixture");
        assert_eq!(
            current, fixture,
            "Fixture 'speech-queue-empty.json' is stale — regenerate with \
             `cargo test speech_contract_fixtures_regenerate -- --ignored`"
        );
    }

    /// Regenerates all speech queue event fixtures. Excluded from standard test runs.
    #[test]
    #[ignore]
    fn speech_contract_fixtures_regenerate() {
        let fixture_dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scripts/contract-fixtures/speech"
        );

        std::fs::create_dir_all(fixture_dir).expect("create fixture dir");

        let populated = build_populated_speech_queue_state_dto();
        let populated_json = serde_json::to_string_pretty(&populated).expect("serialize populated");
        let populated_path = format!("{}/speech-queue-populated.json", fixture_dir);
        std::fs::write(&populated_path, &populated_json).expect("write populated fixture");
        eprintln!("Fixture written: {}", populated_path);

        let empty = build_empty_speech_queue_state_dto();
        let empty_json = serde_json::to_string_pretty(&empty).expect("serialize empty");
        let empty_path = format!("{}/speech-queue-empty.json", fixture_dir);
        std::fs::write(&empty_path, &empty_json).expect("write empty fixture");
        eprintln!("Fixture written: {}", empty_path);
    }
}

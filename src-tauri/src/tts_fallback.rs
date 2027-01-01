//! Universal TTS fallback mode (ROADMAP-147).
//!
//! When the primary provider fails, the queue switches the current and the
//! following phrases to a configured fallback provider for a bounded countdown
//! of phrases, then retries the primary. This module owns everything that is
//! independent of the speech worker wiring:
//!
//! - [`TtsFallbackSettings`] lives in `config::settings` (persisted);
//! - the IPC DTOs ([`TtsFallbackStateDto`] and friends) shared with the
//!   frontend form;
//! - [`FallbackPlan`] — the provider pair frozen into a job snapshot at
//!   submit time, including the configuration generation it was built under;
//! - [`TtsFallbackService`] — the runtime countdown/probe/active state;
//! - [`FallbackCoordinator`] — the service plus the live settings/registry
//!   reads, shared between the commands, the worker and the event loop;
//! - [`SynthesisFailure`] — typed classification of provider synthesis errors
//!   (the legacy provider API returns plain strings).

use crate::config::TtsFallbackSettings;
use crate::tts::registry::TtsProviderRegistry;
use crate::tts::TtsProvider;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

// ── IPC DTOs ──
//
// Contract (ROADMAP-147 stage 2): every nested field is snake_case, the same
// shape is carried by the `tts-fallback-changed` event and by the fallback
// commands (`get_tts_fallback_state`, `set_tts_fallback_settings`,
// `request_tts_fallback_probe`).

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TtsFallbackPhase {
    Disabled,
    Unconfigured,
    Unavailable,
    SameKind,
    Ready,
    /// A fallback attempt is engaged: the countdown runs (or sits exhausted
    /// at `remaining = 0` waiting for the next probe), or a single
    /// fallback-served attempt is in flight.
    Fallback,
    /// A primary probe attempt is actually in flight («основной проверяется»).
    Probing,
}

/// Stable machine-readable reason keys for the `reason` DTO field. The
/// frontend maps them to localized strings; unknown keys must be surfaced
/// verbatim rather than dropped.
pub mod reason {
    /// The primary attempt exceeded the mode timeout.
    pub const PRIMARY_TIMEOUT: &str = "primary_timeout";
    /// The primary attempt failed explicitly (provider/network error).
    pub const PRIMARY_FAILED: &str = "primary_failed";
    /// The provider rejected this specific text; the fallback served only
    /// that one phrase and the countdown was not touched.
    pub const TEXT_ERROR: &str = "text_error";
    /// The selected fallback has the same provider kind as the primary.
    pub const SAME_KIND: &str = "same_kind";
    /// The selected fallback is missing from the runtime catalog.
    pub const UNAVAILABLE: &str = "unavailable";
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsFallbackSettingsDto {
    pub enabled: bool,
    pub provider_id: Option<String>,
    pub timeout_secs: u64,
    pub phrase_count: u32,
}

impl From<&TtsFallbackSettings> for TtsFallbackSettingsDto {
    fn from(settings: &TtsFallbackSettings) -> Self {
        Self {
            enabled: settings.enabled,
            provider_id: settings.provider_id.clone(),
            timeout_secs: settings.timeout_secs,
            phrase_count: settings.phrase_count,
        }
    }
}

impl From<TtsFallbackSettingsDto> for TtsFallbackSettings {
    fn from(dto: TtsFallbackSettingsDto) -> Self {
        Self {
            enabled: dto.enabled,
            provider_id: dto.provider_id,
            timeout_secs: dto.timeout_secs,
            phrase_count: dto.phrase_count,
        }
    }
}

/// One selectable fallback option in the catalog. IDs match the registry ids
/// of the existing provider cards; hidden (`⋯`) providers are included.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsFallbackCandidateDto {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub voice: String,
}

/// Full state handed to the fallback form, also carried by
/// `tts-fallback-changed`.
///
/// Refinement beyond the agreed base: `primary_kind`/`primary_label`/
/// `primary_voice` mirror the current primary's card metadata so the form can
/// render the saved primary radio and explain same-kind suspensions without a
/// second catalog request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsFallbackStateDto {
    pub settings: TtsFallbackSettingsDto,
    /// Registry id of the current primary (active) provider.
    pub primary_id: Option<String>,
    /// Kind (`provider_kind_str`) of the current primary.
    pub primary_kind: Option<String>,
    /// Display label of the current primary card.
    pub primary_label: Option<String>,
    /// Resolved voice identity of the current primary (as captured by the
    /// submit snapshot builder).
    pub primary_voice: Option<String>,
    /// All configured providers ready for selection, regardless of panel
    /// visibility. The primary itself is excluded.
    pub candidates: Vec<TtsFallbackCandidateDto>,
    pub phase: TtsFallbackPhase,
    /// Phrases whose playback must start through the fallback before the next
    /// synthesis-needing phrase retries the primary. Full (`phrase_count`)
    /// whenever the countdown is not running; `0` inside the `fallback` phase
    /// means the next synthesis-needing phrase probes the primary.
    pub remaining: u32,
    /// Machine-readable cause: switch reason while the countdown runs
    /// (`primary_timeout`/`primary_failed`), `text_error` while a single
    /// text-specific fallback attempt is active (from the start of its
    /// synthesis through its playback), suspension cause for
    /// `same_kind`/`unavailable`, otherwise `null`.
    pub reason: Option<String>,
    /// ROADMAP-147 stage 4: the fallback provider id from the START of its
    /// synthesis (preparation) through the playback of the audio it produced.
    /// A fallback whose audio is actually playing wins over one that is still
    /// preparing. Reset when the owning attempt finishes/fails/is cancelled,
    /// on a playback-handoff rejection, by a configuration switch, or by the
    /// next engagement.
    pub active_provider_id: Option<String>,
}

/// Which way a semantic fallback transition moved the synthesis flow. The
/// payload of [`TtsFallbackTransitionDto`]; never derived from ordinary
/// snapshot updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TtsFallbackTransitionKind {
    /// The countdown engaged for a pair that had no running bypass: the
    /// synthesis actually switched to the reserve after a primary
    /// failure/timeout.
    Engaged,
    /// A real probe synthesis of the current bypass succeeded: the primary
    /// is confirmed recovered and the countdown is dropped.
    Recovered,
}

/// Payload of the `tts-fallback-transition` event (ROADMAP-147 follow-up):
/// the global notifications contract. No phrase text, no error messages, no
/// raw provider ids — only the transition kind and the friendly provider
/// label when it is resolvable from the live registry without a new request
/// (`None` for a vanished provider; the texts must stay understandable
/// without the label).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsFallbackTransitionDto {
    pub kind: TtsFallbackTransitionKind,
    pub provider_label: Option<String>,
}

// ── Snapshot payload ──

/// The provider pair (primary + fallback) frozen into a job snapshot at
/// submit time. Old jobs keep executing against their own pair and never
/// mutate the bypass state of the new configuration.
#[derive(Clone, Debug)]
pub struct FallbackPlan {
    pub primary_id: String,
    pub primary_kind: &'static str,
    pub fallback_id: String,
    pub fallback_kind: &'static str,
    /// Voice identity used for the fallback cache key and history records.
    pub fallback_voice: String,
    /// Snapshot-local provider clone (Piper settings frozen like the primary).
    pub fallback_provider: TtsProvider,
    /// Mode timeout applied to the primary synthesis attempt.
    pub timeout: Duration,
    pub phrase_count: u32,
    /// Configuration generation the plan was built under. A → B → A keeps
    /// the same pair strings but yields a new generation, so an old job can
    /// never be mistaken for a member of the resurrected configuration.
    pub generation: u64,
}

impl FallbackPlan {
    pub fn pair(&self) -> (&str, &str) {
        (&self.primary_id, &self.fallback_id)
    }
}

/// Resolve the Silero speaker the same way the submit snapshot builder does:
/// the configured settings voice wins over the captured one; no voice at all
/// means the provider cannot synthesize and must not be armed as a fallback.
fn resolve_silero_speaker(provider: &TtsProvider, settings_voice: &str) -> Option<String> {
    let TtsProvider::Silero(silero) = provider else {
        return None;
    };
    let trimmed = settings_voice.trim();
    if !trimmed.is_empty() {
        return Some(trimmed.to_string());
    }
    silero
        .captured_speaker()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Whether one catalog entry can actually serve as a fallback right now.
///
/// - Silero: the saved Telegram voice must resolve (no code — no speech).
/// - Pocket: the saved voice selection must be `Ready` (a model without a
///   ready reference/voice cannot synthesize).
/// - Zonos3: the kit must be intact and a stored voice selected — the
///   readiness gate mirrors the primary synthesis gate, so an unarmed
///   provider (missing kit, no voice) is never reported as a usable
///   fallback.
/// - Piper: always selectable — the ONNX runtime loads lazily, so a valid
///   model without a warm session is NOT a catalog removal.
fn fallback_provider_ready(provider: &TtsProvider, silero_settings_voice: &str) -> bool {
    match provider {
        TtsProvider::Silero(_) => resolve_silero_speaker(provider, silero_settings_voice).is_some(),
        TtsProvider::Pocket(tts) => {
            matches!(tts.readiness(), crate::tts::pocket::PocketReadiness::Ready)
        }
        TtsProvider::Zonos3(tts) => {
            tts.readiness() == crate::tts::zonos3::provider::Zonos3Readiness::Ready
        }
        // Fish rejects an empty reference_id outright — no configured voice
        // model, no usable fallback.
        TtsProvider::Fish(tts) => !tts.reference_id().trim().is_empty(),
        // ElevenLabs applies the saved voice only through voice_id; an empty
        // id would synthesize with no user selection at all.
        TtsProvider::ElevenLabs(tts) => !tts.voice_id().trim().is_empty(),
        _ => true,
    }
}

/// Build the snapshot payload for one submission from the live settings and
/// registry. Returns `None` whenever the mode is not armed for the current
/// primary (disabled, no selection, missing/same-kind provider, Silero
/// without a resolvable speaker, a Pocket model without a ready saved
/// voice) — such jobs then behave exactly as before this feature.
///
/// The Silero fallback snapshot freezes BOTH the saved Telegram voice code
/// (via `with_captured_speaker` — the live `SileroTts` clone alone would
/// otherwise synthesize with whatever voice the Telegram state picks at
/// synthesis time, breaking the snapshot/cache identity) and the ordinary
/// Telegram timeout/retry settings. The registry itself is never mutated.
///
/// The caller stamps [`FallbackPlan::generation`] (the coordinator owns the
/// counter); see the snapshot builder in `commands/speech_queue.rs`.
pub fn build_fallback_plan(
    settings: &TtsFallbackSettings,
    registry: &TtsProviderRegistry,
    telegram: &crate::config::TelegramTtsSettings,
) -> Option<FallbackPlan> {
    if !settings.enabled {
        return None;
    }
    let fallback_id = settings.provider_id.as_deref()?.trim();
    if fallback_id.is_empty() {
        return None;
    }
    let active = registry.active()?;
    if active.id == fallback_id {
        return None;
    }
    let entry = registry.get(fallback_id)?;
    let primary_kind = active.provider.provider_kind_str();
    let fallback_kind = entry.provider.provider_kind_str();
    if primary_kind == fallback_kind {
        return None;
    }
    if !fallback_provider_ready(&entry.provider, &telegram.current_voice_id) {
        return None;
    }
    let fallback_voice = if matches!(entry.provider, TtsProvider::Silero(_)) {
        resolve_silero_speaker(&entry.provider, &telegram.current_voice_id)?
    } else {
        entry.provider.voice_identity_or_registry(&entry.id)
    };
    let fallback_provider = match &entry.provider {
        // Freeze the saved speaker code and the ordinary Telegram
        // timeout/retry delays into the snapshot-local clone; the registry
        // entry stays untouched.
        TtsProvider::Silero(silero) => {
            let captured = silero
                .clone()
                .with_captured_speaker(fallback_voice.clone())
                .with_runtime_settings(crate::telegram::SileroRuntimeSettings::new(
                    telegram.synthesis_response_timeout_ms,
                    telegram.download_retry_delay_ms,
                ));
            TtsProvider::Silero(captured)
        }
        // Freeze Piper synthesis settings at submit time, mirroring the
        // primary snapshot handling in `build_snapshot`.
        other => other.piper_with_frozen_synthesis_settings(),
    };
    Some(FallbackPlan {
        primary_id: active.id.clone(),
        primary_kind,
        fallback_id: entry.id.clone(),
        fallback_kind,
        fallback_voice,
        fallback_provider,
        timeout: Duration::from_secs(settings.timeout_secs),
        phrase_count: settings.phrase_count,
        generation: 0,
    })
}

// ── Typed synthesis failures ──
//
// The legacy `TtsEngine::synthesize` API returns plain strings. The fallback
// flow needs to distinguish three cases, so the worker classifies at the
// provider boundary with explicit, conservative rules below. Errors that do
// not come from the synthesis stage at all (text resolution, stress, local
// effects/DSP) never reach this classifier — the typed preparation pipeline
// maps them to `SpeechPreparationFailure::PrePost` at their own stages. The
// one exception is unusable provider audio (undecodable/empty payload): the
// pipeline validates the provider's bytes first, so that failure is
// attributed to the provider and stays fallback-eligible.

/// Classified synthesis-stage failure of one provider attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SynthesisFailure {
    /// No answer within the attempt limit (mode limit or provider timeout).
    Timeout { message: String },
    /// The provider rejected this specific text; other phrases may succeed.
    /// Fallback is tried only for this phrase and never starts the countdown.
    TextSpecific { message: String },
    /// Any other provider-side failure (connect, auth, credits, 5xx, config,
    /// unusable audio payload).
    ProviderDown { message: String },
}

impl SynthesisFailure {
    pub fn message(&self) -> &str {
        match self {
            SynthesisFailure::Timeout { message }
            | SynthesisFailure::TextSpecific { message }
            | SynthesisFailure::ProviderDown { message } => message,
        }
    }

    pub fn is_text_specific(&self) -> bool {
        matches!(self, SynthesisFailure::TextSpecific { .. })
    }
}

/// Stable user-facing markers of the Silero bot's correlated per-text
/// rejections (`telegram/bot.rs`). The generic rejection is the bot's only
/// signal for a refused request, so it stays text-specific; the voice-limit
/// rejection is deliberately NOT here — «Превышен лимит озвучки» may equally
/// mean an exhausted quota, which is a provider-level failure.
const SILERO_TEXT_REJECTION_MARKERS: [&str; 4] = [
    "Длина текста превышает допустимый лимит Silero.",
    "Silero отклонил запрос.",
    "Text too long (max 4000 characters)",
    "Text cannot be empty",
];

/// Content-bound HTTP statuses that may be classified as text-specific on
/// their own (payload too large / unprocessable content). 408 is NOT here: a
/// request timeout is a server-side availability failure, so it falls into
/// the provider-down category like any other transport timeout.
const TEXT_SPECIFIC_STATUSES: [u16; 2] = [413, 422];

/// Conservative body markers that upgrade a bare HTTP 400 to a text-specific
/// failure. A generic 400 alone is never text-specific: it may equally be an
/// auth/config/route problem.
const TEXT_SPECIFIC_400_MARKERS: [&str; 5] = ["too long", "maximum", "exceed", "превышен", "длина"];

/// Extract the HTTP status embedded by the providers' shared error format
/// `"...request failed ({status}): {body}"`.
fn embedded_http_status(message: &str) -> Option<u16> {
    let start = message.find("request failed (")?;
    let rest = &message[start + "request failed (".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u16>().ok()
}

/// Classify a raw synthesis-stage error string from one provider kind.
///
/// Rules (in order):
/// 1. an embedded HTTP status decides first, on the original code: 413/422 →
///    text-specific; 400 → text-specific only with an explicit content
///    marker (never from the bare status); everything else — 401/402/403/
///    408/429/5xx — is a provider-level failure. A 408 whose body mentions
///    "timeout" is a server-side availability failure and stays provider
///    down, so the status check runs before the keyword rules;
/// 2. any "timeout" marker (transport-level timeouts carry no status) —
///    the attempt hit a time limit;
/// 3. Silero bot per-text rejections — always text-specific;
/// 4. anything else → provider down (fail-safe: the fallback then tries and
///    the user still hears the phrase).
pub fn classify_synthesis_error(kind: &str, message: &str) -> SynthesisFailure {
    let lower = message.to_lowercase();
    if let Some(status) = embedded_http_status(message) {
        if TEXT_SPECIFIC_STATUSES.contains(&status) {
            return SynthesisFailure::TextSpecific {
                message: message.to_string(),
            };
        }
        if status == 400 && TEXT_SPECIFIC_400_MARKERS.iter().any(|m| lower.contains(m)) {
            return SynthesisFailure::TextSpecific {
                message: message.to_string(),
            };
        }
        return SynthesisFailure::ProviderDown {
            message: message.to_string(),
        };
    }
    if lower.contains("timeout") {
        return SynthesisFailure::Timeout {
            message: message.to_string(),
        };
    }
    if kind == "silero"
        && SILERO_TEXT_REJECTION_MARKERS
            .iter()
            .any(|m| message.contains(m))
    {
        return SynthesisFailure::TextSpecific {
            message: message.to_string(),
        };
    }
    SynthesisFailure::ProviderDown {
        message: message.to_string(),
    }
}

/// Failure of one typed preparation pipeline stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechPreparationFailure {
    /// The job was cancelled while the stage was in flight.
    Cancelled,
    /// The provider synthesis stage failed — fallback-eligible.
    Synthesis(SynthesisFailure),
    /// Local pre/postprocessing failed (text resolution, stress, effects,
    /// DSP). Switching providers cannot help: the same local pipeline would
    /// run on the fallback audio too, so such a failure never engages the
    /// fallback and never starts the countdown.
    PrePost(String),
}

impl SpeechPreparationFailure {
    pub fn message(&self) -> String {
        match self {
            SpeechPreparationFailure::Cancelled => "Speech preparation cancelled".to_string(),
            SpeechPreparationFailure::Synthesis(failure) => failure.message().to_string(),
            SpeechPreparationFailure::PrePost(message) => message.clone(),
        }
    }
}

// ── Runtime service state ──

/// Why the fallback engaged for the current countdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchReason {
    Timeout,
    ProviderFailed,
}

impl SwitchReason {
    pub fn key(self) -> &'static str {
        match self {
            SwitchReason::Timeout => reason::PRIMARY_TIMEOUT,
            SwitchReason::ProviderFailed => reason::PRIMARY_FAILED,
        }
    }
}

/// Outcome of an engagement attempt, determined atomically together with
/// the epoch mutation under the one state lock. The `bool` of the old
/// `engage_bypass` split into «the epoch changed» (the DTO is republished
/// exactly as before) and «this was the first creation of the bypass» (the
/// global transition notification fires).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngageOutcome {
    /// No countdown ran before this call: the synthesis actually switched
    /// to the reserve.
    First,
    /// An epoch already ran for the same pair and the countdown re-engaged
    /// (counter restart after a failed probe): the DTO is republished, but
    /// this is not a new fallback transition.
    Restarted,
    /// Nothing changed (an identical epoch re-armed) or the engagement was
    /// refused (stale generation, mode off, not the live pair): no DTO
    /// update, no transition.
    None,
}

impl EngageOutcome {
    /// Whether the countdown epoch actually changed and the DTO must be
    /// republished (the previous `engage_bypass` `bool`).
    pub fn changed(self) -> bool {
        !matches!(self, EngageOutcome::None)
    }

    /// Whether this was the first creation of the bypass: the global
    /// transition notification fires only for it.
    pub fn first(self) -> bool {
        matches!(self, EngageOutcome::First)
    }
}

/// Outcome of a probe-success recovery, determined atomically together with
/// the state mutation under the one state lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// A running countdown epoch was actually cleared: the primary is
    /// confirmed recovered and the global transition notification fires.
    Recovered,
    /// The probe succeeded on the current generation but no countdown ran
    /// (e.g. a manual probe requested during a single text-specific
    /// attempt): the DTO update semantics stay exactly as before, but there
    /// is no bypass to announce as recovered.
    NoBypass,
    /// Refused (stale generation) with nothing to clear: no DTO update, no
    /// transition.
    None,
}

impl RecoveryOutcome {
    /// Whether the runtime state actually changed and the DTO must be
    /// republished (the previous `recover` `bool`).
    pub fn changed(self) -> bool {
        !matches!(self, RecoveryOutcome::None)
    }

    /// Whether a running bypass was actually cleared: the global transition
    /// notification fires only for it.
    pub fn recovered(self) -> bool {
        matches!(self, RecoveryOutcome::Recovered)
    }
}

/// One running countdown. `remaining` counts the phrases whose playback still
/// has to start through the fallback before the next synthesis-needing phrase
/// retries the primary; `0` means the next one probes. The engaging phrase
/// itself never consumes a unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BypassEpoch {
    pub primary_id: String,
    pub fallback_id: String,
    pub generation: u64,
    pub remaining: u32,
    pub reason: SwitchReason,
}

impl BypassEpoch {
    pub(crate) fn matches(&self, plan: &FallbackPlan) -> bool {
        self.primary_id == plan.primary_id
            && self.fallback_id == plan.fallback_id
            && self.generation == plan.generation
    }
}

/// The fallback provider currently attempting/serving audio, bound to the
/// attempt token of the phrase that owns it (see the queue's start-signal
/// tokens). The event loop clears the marker only when the matching attempt
/// finishes, so a late `PlaybackFinished` of an old attempt can never unmark
/// a newer one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveFallback {
    pub attempt: u64,
    pub fallback_id: String,
}

/// ROADMAP-147 stage 4: the fallback provider whose synthesis is preparing
/// right now, so `active_provider_id` is published from the START of the
/// fallback attempt instead of only from its playback. Bound to the owning
/// job id and the frozen plan generation: only the owning job's terminal
/// paths release it (a foreign job's late event is a no-op), and a stale
/// snapshot plan never arms it. The playing marker ([`ActiveFallback`],
/// attempt-token bound) keeps priority when both exist — a previous fallback
/// still playing wins over the one currently preparing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparingFallback {
    pub job_id: Uuid,
    pub generation: u64,
    pub fallback_id: String,
    /// No countdown epoch is engaged for this phrase (a text-specific
    /// attempt): the UI shows `text_error` without the counter.
    pub single_attempt: bool,
}

#[derive(Debug, Default)]
struct ServiceInner {
    /// Manual "try the primary next phrase" request from the form.
    probe_requested: bool,
    /// A primary probe attempt is actually in flight.
    probe_in_flight: bool,
    /// The running countdown, if any.
    bypass: Option<BypassEpoch>,
    /// The fallback provider actually playing (or attempted) right now.
    active: Option<ActiveFallback>,
    /// The fallback provider whose synthesis is preparing right now.
    preparing: Option<PreparingFallback>,
    /// Configuration generation: bumped whenever the armed configuration
    /// fingerprint changes (enabled, primary id, fallback id).
    generation: u64,
    config_fingerprint: Option<(bool, String, String)>,
}

/// Runtime state of the fallback mode: probe request, countdown epoch, the
/// active fallback marker and the configuration generation. Cheap to clone;
/// all methods are `&self`-safe and mutate under one lock, so actuality
/// checks and countdown mutations are atomic relative to resets.
#[derive(Clone, Default)]
pub struct TtsFallbackService {
    inner: Arc<Mutex<ServiceInner>>,
}

/// One-lock snapshot of the runtime fields the state DTO derives its
/// phase/remaining/active-provider view from. Reading them together is
/// atomic relative to resets and handoffs: separate reads could observe a
/// handoff `playing` → `clear preparing` as «neither» and drop an engaged
/// fallback from the view for one publication.
#[derive(Debug, Clone)]
pub(crate) struct RuntimeSnapshot {
    pub epoch: Option<BypassEpoch>,
    pub active: Option<ActiveFallback>,
    pub preparing: Option<PreparingFallback>,
    pub probe_in_flight: bool,
    pub probe_requested: bool,
}

impl TtsFallbackService {
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot the runtime view fields under one lock; the lock is released
    /// before the caller builds and publishes the DTO.
    pub(crate) fn runtime_snapshot(&self) -> RuntimeSnapshot {
        let inner = self.inner.lock();
        RuntimeSnapshot {
            epoch: inner.bypass.clone(),
            active: inner.active.clone(),
            preparing: inner.preparing.clone(),
            probe_in_flight: inner.probe_in_flight,
            probe_requested: inner.probe_requested,
        }
    }

    /// «Попробовать основной следующей фразой»: the next synthesis-needing
    /// phrase of the current generation attempts the primary (under the mode
    /// timeout) even while the countdown is running. The request is consumed
    /// only by a real synthesis attempt — a primary cache hit keeps it
    /// pending, because cache use never proves recovery.
    pub fn request_probe(&self) {
        self.inner.lock().probe_requested = true;
    }

    pub fn probe_requested(&self) -> bool {
        self.inner.lock().probe_requested
    }

    /// The worker wraps a real probe attempt (primary synthesis under the
    /// mode timeout) with these two calls so the UI phase shows `probing`
    /// only while the probe is actually running. The request flag itself is
    /// consumed only by a synthesis outcome (see
    /// [`TtsFallbackService::consume_probe_request`] and
    /// [`TtsFallbackService::recover`]) — a primary cache hit keeps it
    /// pending, because cache use never proves recovery.
    /// `generation` comes from the probing job's frozen plan: a stale attempt
    /// (the pair changed while the probe was running) neither arms nor
    /// disarms the in-flight flag of the current configuration. The check and
    /// the write happen under one lock. Returns `true` when the generation
    /// was accepted, `false` for a stale attempt (the caller must not
    /// publish the probe start).
    pub fn begin_probe(&self, generation: u64) -> bool {
        let mut inner = self.inner.lock();
        if inner.generation == generation {
            inner.probe_in_flight = true;
            true
        } else {
            false
        }
    }

    /// Same generation gate as [`TtsFallbackService::begin_probe`]: an
    /// outdated probe finishing after a configuration change must not clear
    /// the new pair's in-flight flag. Returns `true` when the generation was
    /// accepted, `false` for a stale attempt (the caller must not republish
    /// the state DTO).
    pub fn end_probe(&self, generation: u64) -> bool {
        let mut inner = self.inner.lock();
        if inner.generation == generation {
            inner.probe_in_flight = false;
            true
        } else {
            false
        }
    }

    /// Test-only single-field view; production reads go through
    /// [`TtsFallbackService::runtime_snapshot`] (one lock for the DTO).
    #[cfg(test)]
    pub fn probe_in_flight(&self) -> bool {
        self.inner.lock().probe_in_flight
    }

    /// The manual probe request was spent on a real (failed) synthesis
    /// attempt: the countdown re-engages through the failure path instead.
    /// A stale generation (the pair changed while the attempt was running)
    /// must not consume the new pair's manual request.
    pub fn consume_probe_request(&self, generation: u64) {
        let mut inner = self.inner.lock();
        if inner.generation == generation {
            inner.probe_requested = false;
        }
    }

    /// Manual primary switch (or a mode/pair reset): the countdown is dropped
    /// and the active/preparing fallback markers cleared. Returns `true` when
    /// something actually changed.
    pub fn reset_bypass(&self) -> bool {
        let mut inner = self.inner.lock();
        let changed = inner.bypass.is_some()
            || inner.probe_requested
            || inner.probe_in_flight
            || inner.active.is_some()
            || inner.preparing.is_some();
        inner.bypass = None;
        inner.probe_requested = false;
        inner.probe_in_flight = false;
        inner.active = None;
        inner.preparing = None;
        changed
    }

    /// Record a configuration fingerprint; a change bumps the generation so
    /// stale snapshot plans (A → B → A included) stop matching the epoch.
    /// Returns `true` when the generation changed. A configuration change
    /// also invalidates a running countdown and a fallback preparation of
    /// the old configuration, and drops the old pair's probe request and
    /// in-flight probe (the new configuration starts from a clean slate).
    /// An unchanged fingerprint resets nothing.
    pub fn refresh_configuration(&self, fingerprint: Option<(bool, String, String)>) -> bool {
        let mut inner = self.inner.lock();
        if inner.config_fingerprint == fingerprint {
            return false;
        }
        inner.generation += 1;
        inner.config_fingerprint = fingerprint;
        inner.bypass = None;
        inner.preparing = None;
        inner.probe_requested = false;
        inner.probe_in_flight = false;
        true
    }

    pub fn config_generation(&self) -> u64 {
        self.inner.lock().generation
    }

    /// Start a fresh countdown for one engaged pair. Only a plan of the live
    /// generation may engage, so a stale job executing by its old snapshot
    /// can never hijack the new countdown. The first-vs-restart distinction
    /// is decided atomically under the same lock as the mutation: a
    /// configuration change always clears the epoch, so an existing epoch
    /// always belongs to the same live pair and only a `None` epoch marks a
    /// first engagement.
    pub fn engage_bypass(
        &self,
        plan: &FallbackPlan,
        reason: SwitchReason,
        phrase_count: u32,
    ) -> EngageOutcome {
        let mut inner = self.inner.lock();
        if plan.generation != inner.generation {
            return EngageOutcome::None;
        }
        let next = BypassEpoch {
            primary_id: plan.primary_id.clone(),
            fallback_id: plan.fallback_id.clone(),
            generation: plan.generation,
            remaining: phrase_count,
            reason,
        };
        if inner.bypass.as_ref() == Some(&next) {
            return EngageOutcome::None;
        }
        let first = inner.bypass.is_none();
        inner.bypass = Some(next);
        if first {
            EngageOutcome::First
        } else {
            EngageOutcome::Restarted
        }
    }

    /// The primary answered on a probe of the current generation: recovery
    /// confirmed, countdown dropped. The recovered-vs-no-bypass distinction
    /// is decided atomically under the same lock as the mutation: only a
    /// running epoch marks an actual recovery.
    pub fn recover(&self, plan: &FallbackPlan) -> RecoveryOutcome {
        let mut inner = self.inner.lock();
        if plan.generation != inner.generation {
            return RecoveryOutcome::None;
        }
        let had_epoch = inner.bypass.is_some();
        let had = had_epoch || inner.probe_requested || inner.probe_in_flight;
        inner.bypass = None;
        inner.probe_requested = false;
        if had_epoch {
            RecoveryOutcome::Recovered
        } else if had {
            RecoveryOutcome::NoBypass
        } else {
            RecoveryOutcome::None
        }
    }

    /// A phrase's playback actually started through the fallback. Consumes
    /// one countdown unit when the playing attempt belongs to the running
    /// epoch (same pair AND generation) and units are left. The engaging
    /// phrase itself never consumes — the caller simply does not call this
    /// for it. Returns the post-consumption remaining, when a unit was
    /// consumed.
    pub fn consume_fallback_start(&self, plan: &FallbackPlan) -> Option<u32> {
        let mut inner = self.inner.lock();
        let epoch = inner.bypass.as_mut()?;
        if !epoch.matches(plan) || epoch.remaining == 0 {
            return None;
        }
        epoch.remaining -= 1;
        Some(epoch.remaining)
    }

    /// Mark a fallback attempt as the actively playing one. The marker is
    /// bound to the attempt token; only the event loop clears it, on the
    /// matching attempt's finish. Returns `true` when the marker changed.
    pub fn note_fallback_active(&self, attempt: u64, fallback_id: String) -> bool {
        let mut inner = self.inner.lock();
        let next = Some(ActiveFallback {
            attempt,
            fallback_id,
        });
        if inner.active == next {
            return false;
        }
        inner.active = next;
        true
    }

    /// Clear the active marker only if it belongs to `attempt`. Returns
    /// `true` when the marker was actually removed.
    pub fn clear_fallback_active_if(&self, attempt: u64) -> bool {
        let mut inner = self.inner.lock();
        let matches = inner.active.as_ref().is_some_and(|a| a.attempt == attempt);
        if matches {
            inner.active = None;
        }
        matches
    }

    /// ROADMAP-147 stage 4: publish the fallback provider id from the START
    /// of the fallback synthesis. Only a plan of the live generation may arm
    /// it (a stale snapshot job keeps its own fallback behavior without
    /// touching the live mode state), and the marker is released only for its
    /// owning job, so a late event of another phrase can never unmark a newer
    /// preparation. Preparation never consumes the countdown and never
    /// intercepts the primary attempt — it is pure publication of the id. A
    /// countdown epoch running for the same plan at arm time marks the
    /// attempt as countdown-driven (the epoch's reason stays on the DTO);
    /// otherwise it is a single text-specific attempt (`text_error`, no
    /// counter). Returns `true` when the marker changed.
    pub fn note_fallback_preparing(&self, job_id: Uuid, plan: &FallbackPlan) -> bool {
        let mut inner = self.inner.lock();
        if plan.generation != inner.generation {
            return false;
        }
        let single_attempt = !inner
            .bypass
            .as_ref()
            .is_some_and(|epoch| epoch.matches(plan));
        let next = Some(PreparingFallback {
            job_id,
            generation: plan.generation,
            fallback_id: plan.fallback_id.clone(),
            single_attempt,
        });
        if inner.preparing == next {
            return false;
        }
        inner.preparing = next;
        true
    }

    /// Release the preparation marker only if it belongs to `job_id`.
    /// Returns `true` when a marker was actually removed.
    pub fn clear_fallback_preparing_if(&self, job_id: Uuid) -> bool {
        let mut inner = self.inner.lock();
        let matches = inner.preparing.as_ref().is_some_and(|p| p.job_id == job_id);
        if matches {
            inner.preparing = None;
        }
        matches
    }

    /// Test-only single-field view; production reads go through
    /// [`TtsFallbackService::runtime_snapshot`] (one lock for the DTO).
    #[cfg(test)]
    pub fn preparing_fallback(&self) -> Option<PreparingFallback> {
        self.inner.lock().preparing.clone()
    }

    pub fn bypass_epoch(&self) -> Option<BypassEpoch> {
        self.inner.lock().bypass.clone()
    }
}

// ── Worker-side decision ──

/// How the primary attempt runs for one job, derived from the job's snapshot
/// plan and the live service/settings state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptMode {
    /// No armed fallback for this job: ordinary provider limits, no typed
    /// fallback handling. Behavior identical to the pre-feature queue.
    NoMode,
    /// Synthesis bounded by the mode timeout (provider network limits raised
    /// inside the attempt copy). The job keeps its frozen timeout/pair even
    /// when the user has since changed or disabled the fallback.
    Timeout(Duration),
    /// Countdown running with units left and no manual probe: skip the
    /// primary synthesis entirely (the primary cache is still consulted; a
    /// cache hit neither consumes the countdown nor confirms recovery).
    SkipSynthesis,
}

#[derive(Debug, Clone)]
pub struct JobAttemptPlan {
    pub mode: AttemptMode,
    /// True when this primary attempt is a real probe of the current
    /// generation: a synthesis success confirms recovery, a provider-level
    /// failure (re)starts the countdown.
    pub probing: bool,
    /// The job's snapshot plan, when the mode is armed for it.
    pub plan: Option<FallbackPlan>,
}

impl JobAttemptPlan {
    /// True when this job goes to the fallback provider after a primary
    /// cache miss without attempting the primary synthesis.
    pub fn skips_primary_synthesis(&self) -> bool {
        self.mode == AttemptMode::SkipSynthesis
    }

    /// True when the primary synthesis attempt is bounded by the mode timeout.
    pub fn timeout(&self) -> Option<Duration> {
        match self.mode {
            AttemptMode::Timeout(timeout) => Some(timeout),
            _ => None,
        }
    }

    /// Pipeline knobs for the preparation of this job's primary attempt.
    pub fn synthesis_attempt(&self) -> SynthesisAttempt {
        SynthesisAttempt {
            timeout: self.timeout(),
            skip_synthesis: self.skips_primary_synthesis(),
        }
    }
}

/// Attempt knobs handed to the preparation pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SynthesisAttempt {
    /// Mode timeout for the primary synthesis stage (`None` = ordinary
    /// provider limits).
    pub timeout: Option<Duration>,
    /// Bypass mode: consult only the primary cache, never synthesize with the
    /// primary (the caller switches to the fallback on a miss).
    pub skip_synthesis: bool,
}

// ── Coordinator: service + live settings/registry ──

/// Shared handle binding the runtime service to the live settings cache and
/// provider registry. Held by the managed Tauri state, the speech worker and
/// the event loop, so every consumer sees one countdown.
pub struct FallbackCoordinator {
    pub service: TtsFallbackService,
    settings_cache: Arc<RwLock<crate::config::AppSettings>>,
    registry: Arc<Mutex<TtsProviderRegistry>>,
}

impl FallbackCoordinator {
    pub fn new(
        settings_cache: Arc<RwLock<crate::config::AppSettings>>,
        registry: Arc<Mutex<TtsProviderRegistry>>,
    ) -> Self {
        Self {
            service: TtsFallbackService::new(),
            settings_cache,
            registry,
        }
    }

    pub fn settings(&self) -> TtsFallbackSettings {
        self.settings_cache.read().tts.fallback.clone()
    }

    /// Read-locked registry view for command-layer lookups (catalog,
    /// prewarm). Short-lived guard: clone providers out, never hold across
    /// awaits or emits.
    pub(crate) fn registry(&self) -> parking_lot::MutexGuard<'_, TtsProviderRegistry> {
        self.registry.lock()
    }

    /// The live mode pair `(primary_id, fallback_id)` when the mode is armed
    /// (enabled + selected provider), regardless of catalog availability.
    pub fn live_pair(&self) -> Option<(String, String)> {
        let settings = self.settings();
        if !settings.enabled {
            return None;
        }
        let fallback_id = settings.provider_id.as_deref()?.trim().to_string();
        if fallback_id.is_empty() {
            return None;
        }
        let primary_id = self.registry.lock().active_id()?.to_string();
        Some((primary_id, fallback_id))
    }

    /// Recompute the configuration fingerprint (armed pair or the selected
    /// id while the mode is off) and bump the generation when it changed.
    /// Returns `true` when the generation changed and the DTO should be
    /// republished. Call after every confirmed command that changes the
    /// primary selection, the fallback selection/enabled flag, or the
    /// catalog readiness.
    pub fn refresh_configuration(&self) -> bool {
        let fingerprint = match self.live_pair() {
            Some((primary, fallback)) => Some((true, primary, fallback)),
            None => {
                let settings = self.settings();
                settings
                    .provider_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|id| (false, String::new(), id.to_string()))
            }
        };
        self.service.refresh_configuration(fingerprint)
    }

    /// Build the snapshot payload for one submission (see
    /// [`build_fallback_plan`]), stamped with the current generation and with
    /// the Silero speaker resolved the same way the submit snapshot builder
    /// resolves the primary voice.
    /// Test-only helper: production submits build the plan inside
    /// `build_snapshot` under the already captured registry guard (P0
    /// review fix - this method re-locks the same registry mutex).
    #[cfg(test)]
    pub fn snapshot_plan(&self) -> Option<FallbackPlan> {
        let mut plan = {
            let registry = self.registry.lock();
            let telegram = self.settings_cache.read().tts.telegram.clone();
            build_fallback_plan(&self.settings(), &registry, &telegram)?
        };
        plan.generation = self.service.config_generation();
        Some(plan)
    }

    /// Derive the attempt plan for one job from its snapshot plan.
    ///
    /// Pairs recorded under an older generation (manual primary switch, A →
    /// B → A, fallback change, mode disable) execute by their own snapshot:
    /// they keep the frozen timeout/pair, but they never read or drive the
    /// countdown/probe state of the current configuration.
    pub fn plan_for_job(&self, snapshot_plan: Option<&FallbackPlan>) -> JobAttemptPlan {
        let Some(plan) = snapshot_plan else {
            return JobAttemptPlan {
                mode: AttemptMode::NoMode,
                probing: false,
                plan: None,
            };
        };
        let settings = self.settings();
        let current_generation = self.service.config_generation();
        if !settings.enabled || plan.generation != current_generation {
            // Stale configuration (manual switch, A -> B -> A, fallback
            // change or the mode switched off after submission): the job
            // KEEPS its frozen mode timeout and its own fallback provider,
            // and never reads or drives the countdown/probe state of the
            // current configuration (`probing` stays false; engagement,
            // consumption and recovery refuse the stale generation).
            return JobAttemptPlan {
                mode: AttemptMode::Timeout(plan.timeout),
                probing: false,
                plan: Some(plan.clone()),
            };
        }
        let epoch = self.service.bypass_epoch();
        if let Some(epoch) = epoch.filter(|e| e.matches(plan)) {
            if !self.service.probe_requested() && epoch.remaining > 0 {
                return JobAttemptPlan {
                    mode: AttemptMode::SkipSynthesis,
                    probing: false,
                    plan: Some(plan.clone()),
                };
            }
            // Units exhausted or a manual probe: the next attempt checks the
            // primary under the mode timeout and decides recovery.
            return JobAttemptPlan {
                mode: AttemptMode::Timeout(plan.timeout),
                probing: true,
                plan: Some(plan.clone()),
            };
        }
        // No bypass for this job's plan. A manual probe applies only to the
        // live configuration; other jobs simply attempt with the mode timeout
        // and never decide recovery.
        let probing = self.service.probe_requested();
        JobAttemptPlan {
            mode: AttemptMode::Timeout(plan.timeout),
            probing,
            plan: Some(plan.clone()),
        }
    }

    /// Engage the countdown for a phrase that lost its primary attempt. Only
    /// the live configuration may engage; stale snapshot plans keep their
    /// phrase on their own fallback without touching the current countdown.
    /// The outcome distinguishes the first creation of the bypass from a
    /// counter restart over an already-active one, atomically with the
    /// epoch mutation.
    pub fn engage_if_current(&self, plan: &FallbackPlan, reason: SwitchReason) -> EngageOutcome {
        let settings = self.settings();
        if !settings.enabled || plan.generation != self.service.config_generation() {
            return EngageOutcome::None;
        }
        let Some(live) = self.live_pair() else {
            return EngageOutcome::None;
        };
        if live.0 != plan.primary_id || live.1 != plan.fallback_id {
            return EngageOutcome::None;
        }
        self.service
            .engage_bypass(plan, reason, settings.phrase_count)
    }

    /// A primary attempt succeeded on a probe: recovery confirmed. The probe
    /// must belong to the current generation. The outcome distinguishes an
    /// actual bypass recovery from a probe success without a running
    /// countdown, atomically with the state mutation.
    pub fn recover_if_probing(&self, plan: &FallbackPlan, probing: bool) -> RecoveryOutcome {
        if !probing {
            return RecoveryOutcome::None;
        }
        self.service.recover(plan)
    }

    /// Build the semantic transition payload for the global notifications.
    /// The friendly provider label is resolved from the live registry under
    /// a short lock (no new requests, never held across emits); a provider
    /// that has vanished keeps the label `None` and the frontend texts stay
    /// understandable without it.
    pub fn build_transition_dto(
        &self,
        kind: TtsFallbackTransitionKind,
        provider_id: &str,
    ) -> TtsFallbackTransitionDto {
        let label = self
            .registry
            .lock()
            .get(provider_id)
            .map(|entry| entry.display_name.clone());
        TtsFallbackTransitionDto {
            kind,
            provider_label: label,
        }
    }

    /// Consume one countdown unit for a phrase whose playback actually
    /// started through the fallback (the stage-1 start signal), never for the
    /// engaging phrase (the caller skips the call for it).
    pub fn consume_fallback_start(&self, plan: &FallbackPlan) -> Option<u32> {
        self.service.consume_fallback_start(plan)
    }

    /// Build the current DTO for the frontend (commands and event payload).
    /// Takes the settings/registry locks briefly; never hold them across
    /// awaits or emits.
    pub fn build_state_dto(&self) -> TtsFallbackStateDto {
        let settings = self.settings();
        let settings_voice = {
            let cache = self.settings_cache.read();
            cache.tts.telegram.current_voice_id.clone()
        };
        // One short registry scope for everything catalog-derived.
        let (primary_id, primary_kind, primary_label, primary_voice, candidates, fallback_entry) = {
            let registry = self.registry.lock();
            let active = registry.active();
            let primary_id = active.map(|e| e.id.clone());
            let primary_kind = active.map(|e| e.provider.provider_kind_str());
            let primary_label = active.map(|e| e.display_name.clone());
            let primary_voice = active.map(|e| match &e.provider {
                TtsProvider::Silero(_) => {
                    resolve_silero_speaker(&e.provider, &settings_voice).unwrap_or_default()
                }
                _ => e.provider.voice_identity_or_registry(&e.id),
            });
            // Only providers READY to serve as a fallback are selectable
            // candidates (ROADMAP-147 review): a Pocket model without a ready
            // saved voice or a Silero entry without a resolvable speaker code
            // cannot synthesize. Piper stays selectable — its ONNX runtime
            // loads lazily, so a valid model without a warm session is not a
            // catalog removal.
            let candidates: Vec<TtsFallbackCandidateDto> = registry
                .iter()
                .filter(|entry| Some(entry.id.as_str()) != primary_id.as_deref())
                .filter(|entry| {
                    matches!(entry.provider, TtsProvider::Piper(_))
                        || fallback_provider_ready(&entry.provider, &settings_voice)
                })
                .map(|entry| TtsFallbackCandidateDto {
                    id: entry.id.clone(),
                    kind: entry.provider.provider_kind_str().to_string(),
                    label: entry.display_name.clone(),
                    voice: match &entry.provider {
                        TtsProvider::Silero(_) => {
                            resolve_silero_speaker(&entry.provider, &settings_voice)
                                .unwrap_or_default()
                        }
                        _ => entry.provider.voice_identity_or_registry(&entry.id),
                    },
                })
                .collect();
            let fallback_entry = settings
                .provider_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|id| registry.get(id))
                .map(|e| {
                    (
                        e.provider.provider_kind_str(),
                        e.id.clone(),
                        fallback_provider_ready(&e.provider, &settings_voice),
                    )
                });
            (
                primary_id,
                primary_kind,
                primary_label,
                primary_voice,
                candidates,
                fallback_entry,
            )
        };

        // One lock for the whole runtime view (see [`RuntimeSnapshot`]):
        // released before the DTO is published, never held across emits.
        let snap = self.service.runtime_snapshot();
        let epoch = snap.epoch;
        let active = snap.active;
        let preparing = snap.preparing;
        let probing_now = snap.probe_in_flight;
        let fallback_selected = settings
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (phase, remaining, reason) = if !settings.enabled {
            (TtsFallbackPhase::Disabled, settings.phrase_count, None)
        } else if fallback_selected.is_none() {
            (TtsFallbackPhase::Unconfigured, settings.phrase_count, None)
        } else if primary_id.is_none() {
            // No primary configured at all: the pair cannot be compared.
            (
                TtsFallbackPhase::Unavailable,
                settings.phrase_count,
                Some(reason::UNAVAILABLE.to_string()),
            )
        } else if fallback_selected == primary_id.as_deref() {
            // The configured variant is not missing — it is the primary
            // itself: same kind by definition.
            (
                TtsFallbackPhase::SameKind,
                settings.phrase_count,
                Some(reason::SAME_KIND.to_string()),
            )
        } else if fallback_entry.is_none() {
            (
                TtsFallbackPhase::Unavailable,
                settings.phrase_count,
                Some(reason::UNAVAILABLE.to_string()),
            )
        } else if fallback_entry.as_ref().map(|(kind, _, _)| *kind) == primary_kind {
            (
                TtsFallbackPhase::SameKind,
                settings.phrase_count,
                Some(reason::SAME_KIND.to_string()),
            )
        } else if fallback_entry.as_ref().is_some_and(|(_, _, ready)| !*ready) {
            // A persisted selection that exists but cannot synthesize right
            // now (Pocket without a ready voice, Silero without a code) is
            // reported unavailable; the choice itself stays persisted.
            (
                TtsFallbackPhase::Unavailable,
                settings.phrase_count,
                Some(reason::UNAVAILABLE.to_string()),
            )
        } else if probing_now {
            // An actual probe attempt is running («основной проверяется»).
            // A pending probe request with a live epoch publishes remaining
            // = 0: after the early request there are no fallback phrases
            // left before the check, so the UI hides the button and points
            // at the next synthesis.
            let remaining = epoch
                .as_ref()
                .map(|e| if snap.probe_requested { 0 } else { e.remaining })
                .unwrap_or(settings.phrase_count);
            (TtsFallbackPhase::Probing, remaining, None)
        } else if let Some(epoch) = epoch {
            // An engaged countdown (including exhausted waiting-for-probe at
            // remaining = 0) shows the fallback phase with the switch reason.
            // A pending manual probe request with a live epoch publishes
            // remaining = 0 (presentation only — the stored epoch is kept
            // intact) until the probe actually starts, so the button
            // disappears right after the request; the phase stays
            // `fallback` until the probe start.
            let remaining = if snap.probe_requested {
                0
            } else {
                epoch.remaining
            };
            (
                TtsFallbackPhase::Fallback,
                remaining,
                Some(epoch.reason.key().to_string()),
            )
        } else if let Some(preparing) = preparing.as_ref() {
            // ROADMAP-147 stage 4: a fallback synthesis is preparing right
            // now. A countdown-driven preparation keeps the epoch branch
            // above; this branch publishes the single text-specific attempt
            // (`text_error`, full remaining — no counter) from the start of
            // its synthesis. A marker of an old configuration cannot survive
            // here: `refresh_configuration` clears it together with the
            // epoch. (A stale attempt playing through an OLD fallback never
            // reaches the text_error branch below — see its comment — so the
            // current preparation decides the phase here.)
            let reason = preparing
                .single_attempt
                .then(|| reason::TEXT_ERROR.to_string());
            (TtsFallbackPhase::Fallback, settings.phrase_count, reason)
        } else if active
            .as_ref()
            .is_some_and(|a| fallback_selected == Some(a.fallback_id.as_str()))
        {
            // A single text-specific fallback attempt is in flight (no
            // countdown was started for it), playing through the CURRENTLY
            // selected fallback. Both remaining branch shapes are single
            // attempts (a countdown-driven one is handled by the epoch
            // branch above), so the preparing-first order changes nothing
            // for a current attempt.
            (
                TtsFallbackPhase::Fallback,
                settings.phrase_count,
                Some(reason::TEXT_ERROR.to_string()),
            )
        } else if active.is_some() {
            // A STALE attempt still playing through an OLD fallback (the
            // selection has moved to another provider meanwhile) must not
            // fake a text_error for the current pair: the phase and the
            // reason follow the current configuration (no engagement →
            // ready), while `active_provider_id` keeps the actual playing
            // id. The single-attempt text_error (same id) and the epoch
            // counter are unchanged.
            (TtsFallbackPhase::Ready, settings.phrase_count, None)
        } else {
            (TtsFallbackPhase::Ready, settings.phrase_count, None)
        };

        TtsFallbackStateDto {
            settings: TtsFallbackSettingsDto::from(&settings),
            primary_id,
            primary_kind: primary_kind.map(str::to_string),
            primary_label,
            primary_voice,
            candidates,
            phase,
            remaining,
            reason,
            // ROADMAP-147 stage 4: a fallback whose audio is actually
            // playing wins over one that is still preparing (the previous
            // fallback may still play while the next one synthesizes).
            active_provider_id: active
                .map(|a| a.fallback_id)
                .or_else(|| preparing.as_ref().map(|p| p.fallback_id.clone())),
        }
    }
}

// ── Tests ──

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppSettings, TelegramTtsSettings as TelegramSettings};
    use crate::tts::registry::TtsProviderEntry;

    fn registry_with(entries: &[(&str, &str, TtsProvider)]) -> TtsProviderRegistry {
        let mut registry = TtsProviderRegistry::new();
        for (id, label, provider) in entries {
            registry.add_or_replace(TtsProviderEntry {
                id: id.to_string(),
                display_name: label.to_string(),
                provider: provider.clone(),
            });
        }
        registry
    }

    fn silero() -> TtsProvider {
        TtsProvider::Silero(crate::tts::silero::SileroTts::new())
    }

    fn local() -> TtsProvider {
        TtsProvider::Local(crate::tts::local_http_server::LocalHttpServerTts::new())
    }

    fn settings_for(provider_id: Option<&str>) -> TtsFallbackSettings {
        TtsFallbackSettings {
            enabled: true,
            provider_id: provider_id.map(str::to_string),
            timeout_secs: 20,
            phrase_count: 3,
        }
    }

    fn coordinator(
        entries: &[(&str, &str, TtsProvider)],
        active: &str,
        settings: TtsFallbackSettings,
    ) -> FallbackCoordinator {
        let mut registry = registry_with(entries);
        registry.select(active).expect("select active");
        let mut app = AppSettings::default();
        app.tts.fallback = settings;
        let cache = Arc::new(RwLock::new(app));
        let registry = Arc::new(Mutex::new(registry));
        let coord = FallbackCoordinator::new(cache, registry);
        coord.refresh_configuration();
        coord
    }

    fn default_entries() -> Vec<(&'static str, &'static str, TtsProvider)> {
        vec![
            ("silero", "Silero", silero()),
            ("local-http", "Local", local()),
        ]
    }

    fn default_coordinator(settings: TtsFallbackSettings) -> FallbackCoordinator {
        let entries = default_entries();
        coordinator(&entries, "silero", settings)
    }

    fn current_plan(coord: &FallbackCoordinator) -> FallbackPlan {
        coord.snapshot_plan().expect("armed plan")
    }

    #[test]
    fn plan_requires_enabled_unique_kind_and_existing_entry() {
        let mut r = registry_with(&default_entries());
        r.select("silero").unwrap();

        // Disabled → no plan.
        assert!(build_fallback_plan(
            &TtsFallbackSettings::default(),
            &r,
            &TelegramSettings::default()
        )
        .is_none());

        // No selection → no plan.
        assert!(
            build_fallback_plan(&settings_for(None), &r, &TelegramSettings::default()).is_none()
        );

        // Missing entry → no plan (kept as `unavailable` by the DTO builder).
        assert!(build_fallback_plan(
            &settings_for(Some("local-piper:ghost")),
            &r,
            &TelegramSettings::default()
        )
        .is_none());

        // Primary itself → no plan (reported as same_kind).
        assert!(build_fallback_plan(
            &settings_for(Some("silero")),
            &r,
            &TelegramSettings::default()
        )
        .is_none());

        // Valid different kind → plan.
        let plan = build_fallback_plan(
            &settings_for(Some("local-http")),
            &r,
            &TelegramSettings::default(),
        )
        .expect("plan");
        assert_eq!(plan.primary_id, "silero");
        assert_eq!(plan.fallback_id, "local-http");
        assert_eq!(plan.fallback_kind, "local");
        assert_eq!(plan.timeout, Duration::from_secs(20));
        assert_eq!(plan.phrase_count, 3);
    }

    #[test]
    fn countdown_flow_engage_consume_probe_recover() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);

        // Ready until a provider-level failure engages the countdown.
        assert_eq!(coord.build_state_dto().phase, TtsFallbackPhase::Ready);

        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::Timeout),
            EngageOutcome::First
        );
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Fallback);
        assert_eq!(dto.remaining, 3);
        assert_eq!(dto.reason.as_deref(), Some(reason::PRIMARY_TIMEOUT));

        // The engaging phrase does not consume; exactly the next three
        // fallback-started phrases run 3 → 2 → 1 → 0.
        assert_eq!(coord.consume_fallback_start(&plan), Some(2));
        assert_eq!(coord.consume_fallback_start(&plan), Some(1));
        assert_eq!(coord.consume_fallback_start(&plan), Some(0));
        let dto = coord.build_state_dto();
        assert_eq!(
            dto.phase,
            TtsFallbackPhase::Fallback,
            "exhausted countdown keeps the fallback phase"
        );
        assert_eq!(dto.remaining, 0);

        // The next phrase is a real probe: while it runs the phase is
        // `probing`; a synthesis success recovers.
        coord.service.begin_probe(plan.generation);
        assert_eq!(coord.build_state_dto().phase, TtsFallbackPhase::Probing);
        assert!(
            coord.recover_if_probing(&plan, true).recovered(),
            "the probe success clears a running bypass"
        );
        coord.service.end_probe(plan.generation);
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Ready);
        assert_eq!(dto.remaining, 3);
    }

    /// The transition semantics for the global notifications: only the FIRST
    /// creation of the bypass and a probe-confirmed recovery of a running
    /// bypass announce a transition. Repeated phrases, a failed probe
    /// extending the same bypass and ordinary snapshot updates do not.
    #[test]
    fn transition_outcomes_first_restart_and_recovery() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);

        // The very first failure creates the bypass: the transition.
        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::Timeout),
            EngageOutcome::First
        );
        // A re-arming engage over the identical epoch changes nothing
        // (cannot happen in the worker loop, but must stay a non-event).
        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::Timeout),
            EngageOutcome::None,
            "an identical epoch changes nothing"
        );

        // Exhaust the countdown, request the probe and fail it: the SAME
        // bypass re-engages with a fresh counter — a restart, not a new
        // transition (the DTO update semantics are preserved).
        assert_eq!(coord.consume_fallback_start(&plan), Some(2));
        assert_eq!(coord.consume_fallback_start(&plan), Some(1));
        assert_eq!(coord.consume_fallback_start(&plan), Some(0));
        coord.service.request_probe();
        coord.service.consume_probe_request(plan.generation);
        let restart = coord.engage_if_current(&plan, SwitchReason::Timeout);
        assert_eq!(restart, EngageOutcome::Restarted);
        assert!(restart.changed(), "the counter restart republishes the DTO");
        assert!(!restart.first(), "the restart is not a new transition");

        // The probe attempt runs, succeeds and the worker end_probe's before
        // recovering: the running bypass is cleared — a real recovery.
        coord.service.begin_probe(plan.generation);
        coord.service.end_probe(plan.generation);
        let recovery = coord.recover_if_probing(&plan, true);
        assert_eq!(recovery, RecoveryOutcome::Recovered);
        assert!(recovery.changed());
        assert!(recovery.recovered());

        // Nothing is left to recover: an ordinary (repeated) probe success
        // on the already-ready state changes nothing at all.
        assert_eq!(
            coord.recover_if_probing(&plan, true),
            RecoveryOutcome::None,
            "no false recovery on an ordinary ready snapshot"
        );
    }

    /// A manual probe success without a running countdown (e.g. requested
    /// during a single text-specific attempt) keeps the DTO update path but
    /// never announces a recovery, and a stale generation is refused
    /// outright.
    #[test]
    fn recovery_without_a_bypass_and_stale_generation_stay_silent() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);

        // No bypass ran; the pending manual probe request is still cleared
        // (the previous DTO `had` semantics), but no recovery is announced.
        coord.service.request_probe();
        let outcome = coord.recover_if_probing(&plan, true);
        assert!(outcome.changed(), "the DTO update semantics are preserved");
        assert!(
            !outcome.recovered(),
            "no countdown ran — nothing to recover"
        );

        // Stale generation: refused outright, nothing changes.
        coord
            .service
            .refresh_configuration(Some((true, plan.primary_id.clone(), "other".into())));
        coord.service.refresh_configuration(Some((
            true,
            plan.primary_id.clone(),
            plan.fallback_id.clone(),
        )));
        assert_eq!(coord.recover_if_probing(&plan, true), RecoveryOutcome::None);
        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::Timeout),
            EngageOutcome::None
        );
    }

    /// Review regression: an old pair's probe attempt running across a
    /// configuration change must not touch the new pair's probe flags. The
    /// generation change itself drops the old request/in-flight immediately,
    /// and the stale attempt's begin/end/consume/recover are all no-ops —
    /// the manual probe request of the new pair survives.
    #[test]
    fn stale_probe_attempt_does_not_mutate_the_new_generation() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan_a = current_plan(&coord);

        // A: the probe request is pending and the attempt is in flight.
        coord.service.request_probe();
        coord.service.begin_probe(plan_a.generation);
        let snap = coord.service.runtime_snapshot();
        assert!(snap.probe_requested && snap.probe_in_flight);

        // The user changes the pair: the old request/in-flight are dropped
        // immediately and the generation moves on.
        assert!(coord.service.refresh_configuration(Some((
            true,
            plan_a.primary_id.clone(),
            "other".into()
        ))));
        let generation_b = coord.service.config_generation();
        assert_ne!(generation_b, plan_a.generation);
        let snap = coord.service.runtime_snapshot();
        assert!(!snap.probe_requested, "the old pair's request is dropped");
        assert!(!snap.probe_in_flight, "the old pair's in-flight is dropped");

        // A stale begin arrives first, while B has nothing in flight: it must
        // be refused and must not arm the flag.
        assert!(
            !coord.service.begin_probe(plan_a.generation),
            "a stale begin_probe must be refused"
        );
        let snap = coord.service.runtime_snapshot();
        assert!(
            !snap.probe_in_flight,
            "a refused begin must not arm the in-flight flag"
        );

        // B: a new manual probe request and its running attempt.
        coord.service.request_probe();
        assert!(coord.service.begin_probe(generation_b));

        // The stale attempt of A finishes: end, consume and recovery must all
        // refuse — B's flags stay intact.
        assert!(
            !coord.service.end_probe(plan_a.generation),
            "a stale end_probe must be refused"
        );
        coord.service.consume_probe_request(plan_a.generation);
        assert_eq!(
            coord.recover_if_probing(&plan_a, true),
            RecoveryOutcome::None,
            "the stale plan never decides recovery"
        );
        assert_eq!(
            coord.engage_if_current(&plan_a, SwitchReason::Timeout),
            EngageOutcome::None,
            "the stale plan never engages the countdown"
        );
        let snap = coord.service.runtime_snapshot();
        assert!(snap.probe_requested, "B's manual request survives");
        assert!(snap.probe_in_flight, "B's running attempt survives");

        // The same fingerprint resets nothing (no generation bump, no flag
        // reset).
        assert!(!coord.service.refresh_configuration(Some((
            true,
            plan_a.primary_id.clone(),
            "other".into()
        ))));
        let snap = coord.service.runtime_snapshot();
        assert!(snap.probe_requested && snap.probe_in_flight);
        assert_eq!(coord.service.config_generation(), generation_b);
    }

    /// The transition payload carries only the kind and the friendly
    /// registry label; a vanished provider keeps the label `None` and the
    /// wire shape is snake_case.
    #[test]
    fn transition_dto_carries_friendly_label_snake_case() {
        let coord = default_coordinator(settings_for(Some("local-http")));

        let dto = coord.build_transition_dto(TtsFallbackTransitionKind::Engaged, "local-http");
        assert_eq!(dto.kind, TtsFallbackTransitionKind::Engaged);
        assert_eq!(dto.provider_label.as_deref(), Some("Local"));

        let dto = coord.build_transition_dto(TtsFallbackTransitionKind::Recovered, "local-http");
        assert_eq!(dto.kind, TtsFallbackTransitionKind::Recovered);
        assert_eq!(dto.provider_label.as_deref(), Some("Local"));

        let dto = coord.build_transition_dto(TtsFallbackTransitionKind::Engaged, "ghost");
        assert_eq!(dto.provider_label, None, "a vanished provider keeps None");

        let json = serde_json::to_value(&TtsFallbackTransitionDto {
            kind: TtsFallbackTransitionKind::Recovered,
            provider_label: Some("Silero Bot".to_string()),
        })
        .expect("serialize");
        assert_eq!(json["kind"], "recovered");
        assert_eq!(json["provider_label"], "Silero Bot");
    }

    #[test]
    fn skip_synthesis_only_while_units_left_and_no_probe() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);
        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::ProviderFailed),
            EngageOutcome::First
        );

        let job_plan = coord.plan_for_job(Some(&plan));
        assert!(job_plan.skips_primary_synthesis());
        assert!(!job_plan.probing);

        coord.service.request_probe();
        let job_plan = coord.plan_for_job(Some(&plan));
        assert_eq!(
            job_plan.mode,
            AttemptMode::Timeout(plan.timeout),
            "manual probe overrides the running countdown"
        );
        assert!(job_plan.probing, "the probe attempt decides recovery");
        // Task 004: with a pending probe request and a live epoch the DTO
        // publishes remaining = 0 (no fallback phrases before the check),
        // while the stored epoch keeps its count and the phase stays
        // `fallback` until the probe actually starts.
        let dto = coord.build_state_dto();
        assert_eq!(
            dto.remaining, 0,
            "the button must disappear right after the request"
        );
        assert_eq!(dto.phase, TtsFallbackPhase::Fallback);
        assert_eq!(coord.service.bypass_epoch().unwrap().remaining, 3);
        // An actual probe start switches the phase to `probing` (remaining
        // stays 0 while the request is pending with a live epoch).
        coord.service.begin_probe(plan.generation);
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Probing);
        assert_eq!(dto.remaining, 0);
        coord.service.end_probe(plan.generation);
    }

    #[test]
    fn stale_generation_never_touches_the_current_countdown() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);
        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::Timeout),
            EngageOutcome::First
        );

        // A → B → A: the same pair strings, a new generation.
        coord
            .service
            .refresh_configuration(Some((true, plan.primary_id.clone(), "other".into())));
        coord.service.refresh_configuration(Some((
            true,
            plan.primary_id.clone(),
            plan.fallback_id.clone(),
        )));
        assert_ne!(
            plan.generation,
            coord.service.config_generation(),
            "A → B → A must yield a new generation"
        );

        let job_plan = coord.plan_for_job(Some(&plan));
        assert_eq!(
            job_plan.mode,
            AttemptMode::Timeout(plan.timeout),
            "an old-generation job keeps its frozen timeout"
        );
        assert!(!job_plan.probing, "a stale plan never probes the new state");
        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::Timeout),
            EngageOutcome::None
        );
        assert_eq!(coord.consume_fallback_start(&plan), None);
        assert_eq!(coord.recover_if_probing(&plan, true), RecoveryOutcome::None);
        assert_eq!(
            coord.build_state_dto().remaining,
            3,
            "stale plans must not consume the live countdown"
        );
    }

    #[test]
    fn primary_switch_resets_the_countdown() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);
        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::Timeout),
            EngageOutcome::First
        );
        assert_eq!(coord.consume_fallback_start(&plan), Some(2));

        // Manual primary selection resets the countdown (rule from the
        // roadmap): the command layer refreshes the configuration, which
        // itself clears the running epoch, and then resets the remaining
        // runtime flags (probe request, active marker) — idempotent.
        coord.service.refresh_configuration(Some((
            true,
            "openai".into(),
            plan.fallback_id.clone(),
        )));
        assert!(
            coord.service.bypass_epoch().is_none(),
            "a configuration change clears the running countdown"
        );
        let _ = coord.service.reset_bypass();
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Ready);
        assert_eq!(dto.remaining, 3);
        assert_eq!(dto.active_provider_id, None);
    }

    #[test]
    fn silero_fallback_freezes_saved_voice_and_runtime_settings() {
        let mut registry = registry_with(&default_entries());
        registry.select("local-http").unwrap();
        let telegram = TelegramSettings {
            current_voice_id: "baya_16".into(),
            synthesis_response_timeout_ms: 7_000,
            download_retry_delay_ms: 900,
            ..TelegramSettings::default()
        };

        let plan = build_fallback_plan(&settings_for(Some("silero")), &registry, &telegram)
            .expect("armed plan");
        assert_eq!(plan.fallback_id, "silero");
        assert_eq!(plan.fallback_voice, "baya_16");
        match &plan.fallback_provider {
            TtsProvider::Silero(tts) => {
                assert_eq!(
                    tts.captured_speaker(),
                    Some("baya_16"),
                    "the saved Telegram voice must be frozen into the snapshot clone"
                );
                assert_eq!(
                    tts.runtime_settings()
                        .synthesis_response_timeout
                        .as_millis(),
                    7_000,
                    "the ordinary Telegram timeout must be frozen in"
                );
                assert_eq!(tts.runtime_settings().download_retry_delay.as_millis(), 900);
            }
            other => panic!("expected a Silero fallback provider, got {other:?}"),
        }

        // The registry entry itself is never mutated.
        let entry = registry.get("silero").expect("registry entry");
        if let TtsProvider::Silero(live) = &entry.provider {
            assert_eq!(live.captured_speaker(), None);
            assert_eq!(
                live.runtime_settings()
                    .synthesis_response_timeout
                    .as_millis(),
                60_000
            );
        } else {
            panic!("expected a live Silero registry entry");
        }

        // A Silero entry without a resolvable saved voice is not an available
        // reserve.
        let voiceless = TelegramSettings {
            current_voice_id: String::new(),
            ..TelegramSettings::default()
        };
        assert!(
            build_fallback_plan(&settings_for(Some("silero")), &registry, &voiceless).is_none()
        );
    }

    #[test]
    fn dto_excludes_not_ready_candidates_and_reports_unavailable_selection() {
        // The coordinator carries no Telegram voice, so the Silero entry
        // cannot serve as a fallback right now: with local-http as the
        // primary, a persisted Silero selection is not a selectable candidate
        // and is reported unavailable while the choice itself stays
        // persisted.
        let coord = coordinator(
            &default_entries(),
            "local-http",
            settings_for(Some("silero")),
        );
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Unavailable);
        assert_eq!(dto.reason.as_deref(), Some(reason::UNAVAILABLE));
        assert!(
            dto.candidates.iter().all(|c| c.id != "silero"),
            "a voiceless Silero must not be a selectable candidate"
        );
        assert_eq!(
            dto.settings.provider_id.as_deref(),
            Some("silero"),
            "the not-ready choice stays persisted"
        );
    }

    #[test]
    fn fish_and_elevenlabs_without_a_configured_voice_are_not_ready() {
        // Fish: synthesis rejects an empty reference_id outright.
        let fish_voiceless = TtsProvider::Fish(crate::tts::fish::FishTts::new("key".into()));
        assert!(!fallback_provider_ready(&fish_voiceless, ""));
        let mut fish_ok = crate::tts::fish::FishTts::new("key".into());
        fish_ok.set_reference_id("ref-123".into());
        assert!(fallback_provider_ready(&TtsProvider::Fish(fish_ok), ""));

        // ElevenLabs: a fresh provider carries an empty voice_id (the saved
        // voice is applied separately) — not a usable fallback until set.
        let el_voiceless =
            TtsProvider::ElevenLabs(crate::tts::elevenlabs::ElevenLabsTts::new("key".into()));
        assert!(!fallback_provider_ready(&el_voiceless, ""));
        let mut el_ok = crate::tts::elevenlabs::ElevenLabsTts::new("key".into());
        el_ok.set_voice_id("21m00Tcm4TlvDq8ikWAM".into());
        assert!(fallback_provider_ready(&TtsProvider::ElevenLabs(el_ok), ""));
    }

    #[test]
    fn mode_disabled_after_submit_keeps_the_frozen_timeout() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);

        // The mode is switched off after submission: the job keeps its
        // frozen timeout and its own fallback provider, and never drives the
        // (cleared) countdown state.
        coord.settings_cache.write().tts.fallback.enabled = false;
        let job_plan = coord.plan_for_job(Some(&plan));
        assert_eq!(job_plan.mode, AttemptMode::Timeout(plan.timeout));
        assert!(!job_plan.probing);
        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::Timeout),
            EngageOutcome::None
        );
        assert_eq!(coord.consume_fallback_start(&plan), None);
        assert_eq!(coord.recover_if_probing(&plan, true), RecoveryOutcome::None);
    }

    #[test]
    fn dto_phases_disabled_unconfigured_unavailable_same_kind() {
        // Disabled.
        let coord = default_coordinator(TtsFallbackSettings::default());
        assert_eq!(coord.build_state_dto().phase, TtsFallbackPhase::Disabled);

        // Unconfigured.
        let coord = default_coordinator(settings_for(None));
        assert_eq!(
            coord.build_state_dto().phase,
            TtsFallbackPhase::Unconfigured
        );

        // Unavailable: the vanished selection stays persisted.
        let coord = default_coordinator(settings_for(Some("local-pocket:ghost")));
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Unavailable);
        assert_eq!(dto.reason.as_deref(), Some(reason::UNAVAILABLE));
        assert_eq!(
            dto.settings.provider_id.as_deref(),
            Some("local-pocket:ghost"),
            "the missing choice must stay persisted"
        );

        // Same kind as the primary.
        let entries = vec![
            ("silero", "Silero", silero()),
            ("silero-2", "Silero 2", silero()),
        ];
        let coord = coordinator(&entries, "silero", settings_for(Some("silero-2")));
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::SameKind);
        assert_eq!(dto.reason.as_deref(), Some(reason::SAME_KIND));

        // Selecting the primary itself is same kind, not unavailable.
        let coord = default_coordinator(settings_for(Some("silero")));
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::SameKind);
        assert_eq!(dto.reason.as_deref(), Some(reason::SAME_KIND));
    }

    #[test]
    fn dto_carries_primary_metadata_and_candidates() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let dto = coord.build_state_dto();
        assert_eq!(dto.primary_id.as_deref(), Some("silero"));
        assert_eq!(dto.primary_kind.as_deref(), Some("silero"));
        assert_eq!(dto.primary_label.as_deref(), Some("Silero"));
        assert_eq!(dto.candidates.len(), 1);
        assert_eq!(dto.candidates[0].id, "local-http");
        assert_eq!(dto.candidates[0].kind, "local");
        assert_eq!(dto.candidates[0].label, "Local");
        assert_eq!(dto.candidates[0].voice, "local-http");
    }

    #[test]
    fn single_text_error_shows_fallback_attempt_without_countdown() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);

        // A text-specific failure serves one phrase through the fallback
        // without starting the countdown; the UI sees the active attempt via
        // the marker and keeps the full remaining.
        assert!(coord
            .service
            .note_fallback_active(1, plan.fallback_id.clone()));
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Fallback);
        assert_eq!(dto.remaining, 3);
        assert_eq!(dto.reason.as_deref(), Some(reason::TEXT_ERROR));
        assert_eq!(dto.active_provider_id.as_deref(), Some("local-http"));

        // The matching attempt finishes → the marker is released and the
        // phase returns to ready; a different attempt token never unmarks.
        assert!(!coord.service.clear_fallback_active_if(2), "wrong token");
        assert_eq!(coord.build_state_dto().phase, TtsFallbackPhase::Fallback);
        assert!(coord.service.clear_fallback_active_if(1), "matching token");
        assert_eq!(coord.build_state_dto().phase, TtsFallbackPhase::Ready);
        assert_eq!(coord.build_state_dto().active_provider_id, None);
    }

    #[test]
    fn stale_active_fallback_never_fakes_text_error() {
        let coord = default_coordinator(settings_for(Some("local-http")));

        // An OLD job still playing through an OLD fallback provider while the
        // current selection is `local-http`: no epoch, stale active marker.
        // The phase follows the current pair (ready — no engagement) without
        // a false `text_error`, but `active_provider_id` keeps the actual id.
        assert!(coord
            .service
            .note_fallback_active(1, "old-piper".to_string()));
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Ready);
        assert_eq!(dto.reason, None);
        assert_eq!(dto.remaining, 3);
        assert_eq!(dto.active_provider_id.as_deref(), Some("old-piper"));

        // A single-attempt text_error for the CURRENT selection survives.
        assert!(coord.service.clear_fallback_active_if(1));
        let plan = current_plan(&coord);
        assert!(coord
            .service
            .note_fallback_active(2, plan.fallback_id.clone()));
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Fallback);
        assert_eq!(dto.reason.as_deref(), Some(reason::TEXT_ERROR));
        assert_eq!(dto.remaining, 3, "no counter for a single attempt");
    }

    /// ROADMAP-147 stage 4 lifecycle across two attempts: the preparation
    /// publishes the fallback id from the START of the fallback synthesis
    /// (no countdown consumption, no primary interception), is released on
    /// the attempt's terminal outcomes and is handed to the existing
    /// playback marker at the confirmed start with playing-wins priority;
    /// the stage-2 token guarantees survive unchanged.
    #[test]
    fn preparing_marker_lifecycle_across_two_attempts() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);
        let job1 = Uuid::new_v4();
        let job2 = Uuid::new_v4();

        // Attempt 1 — a text-specific failure serves one phrase: the id is
        // published from the start of preparation with the `text_error`
        // reason and no counter, and the countdown stays untouched.
        assert!(coord.service.note_fallback_preparing(job1, &plan));
        assert!(
            !coord.service.note_fallback_preparing(job1, &plan),
            "re-arming the identical preparation is a no-op"
        );
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Fallback);
        assert_eq!(dto.reason.as_deref(), Some(reason::TEXT_ERROR));
        assert_eq!(dto.remaining, 3, "preparation never consumes the countdown");
        assert_eq!(dto.active_provider_id.as_deref(), Some("local-http"));

        // Double failure: only the owning job releases the marker.
        assert!(
            !coord.service.clear_fallback_preparing_if(job2),
            "foreign job"
        );
        assert!(coord.service.clear_fallback_preparing_if(job1));
        assert!(
            !coord.service.clear_fallback_preparing_if(job1),
            "already gone"
        );
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Ready);
        assert_eq!(dto.active_provider_id, None);

        // Attempt 2 — a provider-level failure engages the countdown; the
        // preparation keeps the countdown view (the epoch's reason, the
        // running remaining) and publishes the id.
        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::ProviderFailed),
            EngageOutcome::First
        );
        assert!(coord.service.note_fallback_preparing(job2, &plan));
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Fallback);
        assert_eq!(dto.reason.as_deref(), Some(reason::PRIMARY_FAILED));
        assert_eq!(dto.remaining, 3);
        assert_eq!(dto.active_provider_id.as_deref(), Some("local-http"));

        // A previous fallback still playing wins the single
        // active_provider_id; its finish (token-scoped) hands the visible id
        // back to the preparation.
        assert!(coord
            .service
            .note_fallback_active(99, "other-fallback".into()));
        assert_eq!(
            coord.build_state_dto().active_provider_id.as_deref(),
            Some("other-fallback"),
            "the playing fallback wins over the preparing one"
        );
        assert!(coord.service.clear_fallback_active_if(99));
        assert_eq!(
            coord.build_state_dto().active_provider_id.as_deref(),
            Some("local-http"),
            "the preparation is visible again once the playing phrase finished"
        );

        // The confirmed start hands the marker to the existing playback
        // attempt in event order: the playing marker is armed and the
        // preparation released for its own job.
        assert!(coord
            .service
            .note_fallback_active(7, plan.fallback_id.clone()));
        assert!(coord.service.clear_fallback_preparing_if(job2));
        let dto = coord.build_state_dto();
        assert_eq!(dto.active_provider_id.as_deref(), Some("local-http"));
        assert_eq!(dto.reason.as_deref(), Some(reason::PRIMARY_FAILED));

        // Stage-2 guarantees survive: the countdown is consumed only by an
        // actual playback start (the preparation consumed nothing), the
        // finish releases only the matching token, and the phase returns to
        // the countdown view.
        assert_eq!(coord.consume_fallback_start(&plan), Some(2));
        assert!(!coord.service.clear_fallback_active_if(8), "wrong token");
        assert!(coord.service.clear_fallback_active_if(7), "matching token");
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Fallback);
        assert_eq!(dto.remaining, 2);
        assert_eq!(dto.active_provider_id, None);
    }

    /// The preparation marker is generation-bound: a stale snapshot plan can
    /// never arm it, a configuration change clears it together with the
    /// countdown, and the manual-reset path releases it too.
    #[test]
    fn preparing_marker_refuses_stale_generation_and_resets_with_configuration() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);
        let job = Uuid::new_v4();

        assert!(coord.service.note_fallback_preparing(job, &plan));
        assert_eq!(
            coord.build_state_dto().active_provider_id.as_deref(),
            Some("local-http")
        );

        // A → B → A: the same pair strings, a new generation — the armed
        // preparation of the old configuration is dropped, and the in-flight
        // job's later clear is a scoped no-op.
        coord
            .service
            .refresh_configuration(Some((true, plan.primary_id.clone(), "other".into())));
        coord.service.refresh_configuration(Some((
            true,
            plan.primary_id.clone(),
            plan.fallback_id.clone(),
        )));
        assert_ne!(plan.generation, coord.service.config_generation());
        assert_eq!(
            coord.build_state_dto().active_provider_id,
            None,
            "a configuration change clears the preparation of the old one"
        );
        assert!(!coord.service.clear_fallback_preparing_if(job));
        assert!(
            !coord.service.note_fallback_preparing(job, &plan),
            "a stale snapshot plan never arms the live marker"
        );
        assert_eq!(coord.build_state_dto().phase, TtsFallbackPhase::Ready);

        // The manual primary switch path (refresh + reset) releases it too.
        assert!(coord.service.note_fallback_preparing(
            job,
            &coord.snapshot_plan().expect("armed plan after A → B → A")
        ));
        assert!(coord.service.reset_bypass());
        assert_eq!(coord.build_state_dto().active_provider_id, None);
    }

    /// A countdown-driven (bypass) preparation keeps the countdown view —
    /// the epoch's reason and the running remaining, never `text_error` —
    /// while still publishing the id, and consumes nothing.
    #[test]
    fn preparing_during_countdown_keeps_epoch_view_without_text_error() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);
        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::Timeout),
            EngageOutcome::First
        );
        assert_eq!(coord.consume_fallback_start(&plan), Some(2));
        assert_eq!(coord.consume_fallback_start(&plan), Some(1));

        let job = Uuid::new_v4();
        assert!(coord.service.note_fallback_preparing(job, &plan));
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Fallback);
        assert_eq!(dto.reason.as_deref(), Some(reason::PRIMARY_TIMEOUT));
        assert_eq!(dto.remaining, 1);
        assert_eq!(dto.active_provider_id.as_deref(), Some("local-http"));
        assert_eq!(
            coord.service.preparing_fallback().map(|p| p.single_attempt),
            Some(false),
            "a matching countdown epoch marks the preparation countdown-driven"
        );

        // Release with the owning job; the countdown state is untouched.
        assert!(coord.service.clear_fallback_preparing_if(job));
        let dto = coord.build_state_dto();
        assert_eq!(dto.phase, TtsFallbackPhase::Fallback);
        assert_eq!(dto.remaining, 1);
        assert_eq!(dto.active_provider_id, None);
    }

    #[test]
    fn classification_timeouts_and_provider_down() {
        for message in [
            "OpenAI timeout (30s): request took too long",
            "Fish Audio timeout (30s)",
            "ElevenLabs timeout (30s)",
            "Local HTTP TTS timeout after 30s",
            "Timeout waiting for voice message",
        ] {
            let failure = classify_synthesis_error("openai", message);
            assert!(
                matches!(failure, SynthesisFailure::Timeout { .. }),
                "{message} must classify as timeout"
            );
        }
        for message in [
            "TTS request failed (502): bad gateway",
            "TTS request failed (401): unauthorized",
            "TTS request failed (429): slow down",
            // A 408 is a server-side availability failure, not text-specific.
            "TTS request failed (408): request timeout",
            "Silero TTS is not configured",
            // The voice-limit rejection may mean an exhausted quota.
            "Превышен лимит озвучки Silero.",
            "error sending request",
        ] {
            let failure = classify_synthesis_error("openai", message);
            assert!(
                matches!(failure, SynthesisFailure::ProviderDown { .. }),
                "{message} must classify as provider down"
            );
        }
    }

    #[test]
    fn classification_text_specific_requires_content_evidence() {
        // Silero bot per-text rejections are text-specific; the quota-style
        // voice-limit rejection is not (covered above).
        for message in [
            "Длина текста превышает допустимый лимит Silero.",
            "Silero отклонил запрос.",
            "Text too long (max 4000 characters)",
            "Text cannot be empty",
        ] {
            assert!(
                classify_synthesis_error("silero", message).is_text_specific(),
                "{message} must classify as text-specific"
            );
        }
        // Content-bound statuses.
        for message in [
            "TTS request failed (413): payload too large",
            "TTS request failed (422): unprocessable text",
        ] {
            assert!(
                classify_synthesis_error("fish", message).is_text_specific(),
                "{message} must classify as text-specific"
            );
        }
        // A bare 400 alone is never text-specific…
        assert!(
            !classify_synthesis_error("openai", "TTS request failed (400): bad request")
                .is_text_specific()
        );
        // …but an explicit content marker in the body upgrades it.
        assert!(classify_synthesis_error(
            "openai",
            "TTS request failed (400): text is too long: 5000 characters maximum"
        )
        .is_text_specific());
    }

    #[test]
    fn consume_requires_positive_remaining_and_matching_epoch() {
        let coord = default_coordinator(settings_for(Some("local-http")));
        let plan = current_plan(&coord);
        assert_eq!(coord.consume_fallback_start(&plan), None);
        assert_eq!(
            coord.engage_if_current(&plan, SwitchReason::Timeout),
            EngageOutcome::First
        );
        assert_eq!(coord.consume_fallback_start(&plan), Some(2));
        assert_eq!(coord.consume_fallback_start(&plan), Some(1));
        assert_eq!(coord.consume_fallback_start(&plan), Some(0));
        // Exhausted: further fallback starts consume nothing.
        assert_eq!(coord.consume_fallback_start(&plan), None);
    }

    #[test]
    fn refresh_configuration_ignores_the_same_fingerprint() {
        let service = TtsFallbackService::new();
        assert!(service.refresh_configuration(Some((true, "a".into(), "b".into()))));
        assert!(!service.refresh_configuration(Some((true, "a".into(), "b".into()))));
        assert!(service.refresh_configuration(Some((true, "a".into(), "c".into()))));
        assert!(service.refresh_configuration(None));
    }
}

//! Engine lifecycle and the synthesis request slot (contract §2.2, §7.3, §8.5).
//!
//! The runtime keeps at most one native engine inside a slot — a shared tokio
//! mutex guard — which is the single serialization point of the provider:
//!
//! * [`Zonos3Runtime::synthesize`] claims the slot with `try_lock`: the first
//!   request wins and the second is rejected with `zonos3.busy` without
//!   waiting, so the queue and the UI never block on the engine (§2.2). The
//!   finished request hands back a [`SynthesisOutcome`] — the §6 DTO plus its
//!   own PCM, in-process only and never serialized, so a request can deliver
//!   nothing but the audio of its own generation.
//! * A request over an empty slot lazily builds the engine through the
//!   [`EngineFactory`] seam on the blocking pool («загружать модель по
//!   требованию», roadmap). A load failure leaves the rest of the app
//!   untouched and the next request simply retries (§2.2 `load_failed`).
//! * [`Zonos3Runtime::unload`] claims the slot with `lock().await`: it waits
//!   for the active blocking call (and any in-progress load) to return, then
//!   drops the engine on the blocking pool and reports back only after the
//!   native threads joined («дождаться завершения вызовов FFI», roadmap).
//!   A fresh engine may be loaded in parallel with that drop (§7.3.5).
//! * [`Zonos3Runtime::cancel`] is the discard level of §7.3: it only raises a
//!   flag. The blocking computation runs to completion and the late PCM is
//!   dropped instead of delivered — nothing here promises to stop the native
//!   computation early (that needs the ABI cancel of task 003).
//!
//! [`SynthEngine`]/[`EngineFactory`] (in [`engine`]) are the seams task 006
//! implements for the real `zonos3` crate. [`SynthesisJob`] and
//! [`VoiceSamples`] are the local input shape until tasks 014/012 land
//! `text::PreparedText` and the voice handle; the provider layer (016)
//! converts between them. The scripted test engine used by [`lifecycle_tests`]
//! lives behind `cfg(test)` only (task 013: «Тестовый движок включать только
//! в тестах»).

mod engine;

#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod test_engine;

pub use engine::{
    map_engine_error, EngineError, EngineFactory, EnginePcm, EngineSynthRequest, ErrorSite,
    SynthEngine,
};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tracing::{debug, error, info, warn};

use super::types::{LoadState, RequestState, Zonos3RequestResultDto, Zonos3RuntimeDto};
use super::{Zonos3Error, Zonos3ErrorCode};

/// Speaker sample rates accepted by `zonos3_speaker_set_pcm` (contract §2.4).
const SPEAKER_SAMPLE_RATES: [u32; 2] = [44_100, 16_000];

/// One synthesis request handed to the runtime by the provider layer (016).
#[derive(Debug, Clone)]
pub struct SynthesisJob {
    /// Prepared text; normalization and LACI markup are task 014's job.
    pub text: String,
    /// Language tag; empty falls back to `"ru"` (contract §6, v1 scope).
    pub language: String,
    /// Decoded speaker PCM of the selected voice.
    pub voice: VoiceSamples,
    /// Pinned seed for reproducible checks. `None` lets the engine pick a
    /// random seed and nothing is reported (§6).
    pub seed: Option<u32>,
}

/// Decoded speaker PCM of one stored voice (contract §2.4).
#[derive(Debug, Clone)]
pub struct VoiceSamples {
    pub voice_id: String,
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

/// The §6 result DTO of one request plus its audio, returned by
/// [`Zonos3Runtime::synthesize`].
///
/// The PCM travels in-process only — the outcome is never serialized, the DTO
/// stays the wire shape. `pcm` is `Some` exactly when `result.state` is
/// `Completed` and the audio passed the sanity gate; a cancelled, stale or
/// failed request drops its audio right here (§7.3.3), so a caller can never
/// receive sound from another request or from a discarded generation.
///
/// `Deref` to the DTO keeps callers that only read the request status (the
/// warm-up of the load command) working unchanged.
#[derive(Debug)]
pub struct SynthesisOutcome {
    pub result: Zonos3RequestResultDto,
    /// Audio of this exact request; `None` unless the request completed.
    pub pcm: Option<EnginePcm>,
}

impl std::ops::Deref for SynthesisOutcome {
    type Target = Zonos3RequestResultDto;

    fn deref(&self) -> &Zonos3RequestResultDto {
        &self.result
    }
}

/// Load/release counters of the engine slot (task 013 acceptance checks).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LifecycleCounters {
    /// Engines successfully built by the factory.
    pub loads: u64,
    /// Factory calls, including failed loads (`loads <= load_attempts`).
    pub load_attempts: u64,
    /// Engines fully dropped, native threads joined.
    pub releases: u64,
}

/// Mutable state of the slot. Guarded by a plain mutex and only touched in
/// short critical sections — the blocking engine work happens outside it.
struct StateCore {
    load_state: LoadState,
    /// Stable code of the last failed load, cleared by a successful one.
    error_code: Option<Zonos3ErrorCode>,
    /// The request currently occupying the slot, if any.
    active: Option<ActiveRequest>,
    /// Bumped by `unload`/`replace_model`; a request finishing under another
    /// generation finalizes as `stale` (§7.3.3).
    generation: u64,
    next_request_id: u64,
    /// Speaker the current engine was last fed; reset when the engine leaves.
    speaker_key: Option<String>,
    counters: LifecycleCounters,
}

struct ActiveRequest {
    request_id: u64,
    cancel: Arc<AtomicBool>,
}

/// The ZONOS3 engine slot: lazy load, one active synthesis, voice changes,
/// close/restart and discard-level cancellation (contract §2.2, §7.3).
///
/// All blocking work runs on the tokio blocking pool; async calls only await
/// slot ownership, so nothing here blocks the UI thread. The type is
/// `Send + Sync` and meant to live behind an `Arc` in the provider (016).
pub struct Zonos3Runtime {
    state: Arc<Mutex<StateCore>>,
    engine_slot: Arc<AsyncMutex<Option<Box<dyn SynthEngine>>>>,
    factory: RwLock<Arc<dyn EngineFactory>>,
}

impl Zonos3Runtime {
    pub fn new(factory: Arc<dyn EngineFactory>) -> Self {
        Self {
            state: Arc::new(Mutex::new(StateCore {
                load_state: LoadState::Unloaded,
                error_code: None,
                active: None,
                generation: 0,
                next_request_id: 0,
                speaker_key: None,
                counters: LifecycleCounters::default(),
            })),
            engine_slot: Arc::new(AsyncMutex::new(None)),
            factory: RwLock::new(factory),
        }
    }

    /// Current load state for cheap polls (§5.2 event payloads).
    pub fn load_state(&self) -> LoadState {
        self.state.lock().unwrap().load_state
    }

    /// Runtime snapshot behind the status command (§6).
    pub fn snapshot(&self) -> Zonos3RuntimeDto {
        let core = self.state.lock().unwrap();
        Zonos3RuntimeDto {
            load_state: core.load_state,
            active_request_id: core.active.as_ref().map(|active| active.request_id),
            error_code: core.error_code.map(|code| code.as_str().to_string()),
        }
    }

    /// Load/release counters for diagnostics and the lifecycle tests.
    pub fn lifecycle_counters(&self) -> LifecycleCounters {
        self.state.lock().unwrap().counters
    }

    /// Run one synthesis (§2.3). Never blocks the caller on engine work:
    /// validation, busy rejection and slot bookkeeping are quick, and the
    /// blocking load/synthesis happens on the tokio blocking pool. The
    /// returned [`SynthesisOutcome`] carries the §6 DTO plus the audio of
    /// this exact request; every non-completed state drops the audio.
    pub async fn synthesize(&self, job: SynthesisJob) -> SynthesisOutcome {
        // A request that fails validation never occupies the slot and never
        // triggers the lazy load (§2.3).
        if let Some(code) = validate_job(&job) {
            let request_id = self.allocate_request_id();
            debug!(
                request_id,
                code = code.as_str(),
                "zonos3 request rejected before the slot"
            );
            return SynthesisOutcome {
                result: terminal_dto(
                    request_id,
                    &job.voice.voice_id,
                    RequestState::Failed,
                    None,
                    Some(code),
                ),
                pcm: None,
            };
        }

        // §2.2: the queue serializes per engine; the slot is the defensive
        // guard, so a second request is rejected instead of queued.
        let permit = match self.engine_slot.clone().try_lock_owned() {
            Ok(permit) => permit,
            Err(_) => {
                let request_id = self.allocate_request_id();
                warn!(request_id, "zonos3 slot busy; request rejected");
                return SynthesisOutcome {
                    result: terminal_dto(
                        request_id,
                        &job.voice.voice_id,
                        RequestState::Failed,
                        None,
                        Some(Zonos3ErrorCode::Busy),
                    ),
                    pcm: None,
                };
            }
        };

        let request_id = self.allocate_request_id();
        let factory = Arc::clone(&*self.factory.read().unwrap());
        let state = Arc::clone(&self.state);
        let cancel = Arc::new(AtomicBool::new(false));
        let voice_id = job.voice.voice_id.clone();
        let spawned = tokio::task::spawn_blocking(move || {
            run_slot_job(state, permit, factory, job, request_id, cancel)
        });
        match spawned.await {
            Ok(outcome) => outcome,
            Err(join_error) => {
                // The closure is panic-free by construction, but a backend
                // panic must still leave the slot consistent (§2.2: a failed
                // engine must not break the runtime).
                error!(
                    request_id,
                    error = %join_error,
                    "zonos3 slot job panicked"
                );
                let engine_present = self
                    .engine_slot
                    .try_lock()
                    .map(|guard| guard.is_some())
                    .unwrap_or(true);
                settle(&self.state, engine_present);
                SynthesisOutcome {
                    result: terminal_dto(
                        request_id,
                        &voice_id,
                        RequestState::Failed,
                        None,
                        Some(Zonos3ErrorCode::RuntimeFailed),
                    ),
                    pcm: None,
                }
            }
        }
    }

    /// Discard-level cancellation (§7.3 level 2). Returns `true` when the
    /// active request was flagged; its late PCM will be dropped. The native
    /// computation is not stopped — the caller must not claim otherwise.
    pub fn cancel(&self, request_id: u64) -> bool {
        let core = self.state.lock().unwrap();
        match &core.active {
            Some(active) if active.request_id == request_id => {
                active.cancel.store(true, Ordering::Relaxed);
                true
            }
            _ => false,
        }
    }

    /// Unload the engine (§2.2). Waits for the active call (and an in-progress
    /// load) to return, drops the engine on the blocking pool and returns only
    /// after the real release. A request finishing meanwhile reports `stale`.
    pub async fn unload(&self) -> Result<(), Zonos3Error> {
        // Bump the generation first so an in-flight call finalizes as stale;
        // §7.3.5 keeps its engine alive until the call returns, which the
        // permit acquisition below waits for.
        {
            let mut core = self.state.lock().unwrap();
            core.generation += 1;
            match core.load_state {
                LoadState::Loading | LoadState::Loaded | LoadState::Busy => {
                    core.load_state = LoadState::Unloading;
                }
                LoadState::LoadFailed => {
                    // §2.2: load_failed + unload -> unloaded, code cleared.
                    core.load_state = LoadState::Unloaded;
                    core.error_code = None;
                }
                LoadState::Unloaded | LoadState::Unloading => {}
            }
        }
        let mut guard = self.engine_slot.clone().lock_owned().await;
        let engine = guard.take();
        drop(guard);
        if engine.is_some() {
            self.state.lock().unwrap().speaker_key = None;
            // The slot is already free here: a parallel synthesize may build a
            // fresh engine while this one joins its native threads (§7.3.5).
            // `drop` cannot fail; a JoinError would mean a panicking `Drop`,
            // which has nothing to report to.
            let _ = tokio::task::spawn_blocking(move || drop(engine)).await;
            self.state.lock().unwrap().counters.releases += 1;
            info!("zonos3 engine released");
        }
        let mut core = self.state.lock().unwrap();
        // Only settle the states this unload owns; a parallel reload that
        // already took the slot must not be clobbered.
        if core.load_state == LoadState::Unloading {
            core.load_state = LoadState::Unloaded;
        }
        core.active = None;
        Ok(())
    }

    /// Replace the model kit: wait for the current engine to leave, then swap
    /// the factory. The next synthesize lazily loads the new model («смена
    /// модели» of the acceptance scenarios).
    pub async fn replace_model(&self, factory: Arc<dyn EngineFactory>) -> Result<(), Zonos3Error> {
        self.unload().await?;
        *self.factory.write().unwrap() = factory;
        info!("zonos3 model factory replaced");
        Ok(())
    }

    fn allocate_request_id(&self) -> u64 {
        let mut core = self.state.lock().unwrap();
        core.next_request_id += 1;
        core.next_request_id
    }
}

/// The blocking half of [`Zonos3Runtime::synthesize`], run on the blocking
/// pool while it owns the slot permit.
fn run_slot_job(
    state: Arc<Mutex<StateCore>>,
    mut permit: OwnedMutexGuard<Option<Box<dyn SynthEngine>>>,
    factory: Arc<dyn EngineFactory>,
    job: SynthesisJob,
    request_id: u64,
    cancel: Arc<AtomicBool>,
) -> SynthesisOutcome {
    let voice_id = job.voice.voice_id.clone();

    // Register the request and capture the generation it runs in (§1.4: the
    // id goes live when the slot actually takes the request).
    let captured_generation = {
        let mut core = state.lock().unwrap();
        let generation = core.generation;
        core.active = Some(ActiveRequest {
            request_id,
            cancel: Arc::clone(&cancel),
        });
        core.load_state = if permit.is_some() {
            LoadState::Busy
        } else {
            LoadState::Loading
        };
        generation
    };

    // Local §7.3.3 checkpoint between the blocking steps of the job.
    let aborted = || discard_state(&state, &cancel, captured_generation).is_some();

    // Lazy load (§2.2: unloaded + synthesize -> loading -> busy). A cancel
    // that arrived before the load starts avoids it entirely; a load that
    // already began is not aborted — the ABI has no cancel for it (§7.3).
    if permit.is_none() && !aborted() {
        match factory.load() {
            Ok(engine) => {
                *permit = Some(engine);
                let mut core = state.lock().unwrap();
                core.counters.load_attempts += 1;
                core.counters.loads += 1;
                core.load_state = LoadState::Busy;
                core.error_code = None;
                info!(request_id, "zonos3 engine loaded into the slot");
            }
            Err(loading_error) => {
                let mapped = map_engine_error(&loading_error, ErrorSite::Load);
                let code = mapped.code();
                {
                    let mut core = state.lock().unwrap();
                    core.counters.load_attempts += 1;
                    core.load_state = LoadState::LoadFailed;
                    core.error_code = Some(code);
                }
                warn!(
                    request_id,
                    code = code.as_str(),
                    detail = mapped.detail(),
                    "zonos3 engine load failed"
                );
                let discard = finalize(&state, permit.is_some(), &cancel, captured_generation);
                return match discard {
                    Some(state) => SynthesisOutcome {
                        result: terminal_dto(
                            request_id,
                            &voice_id,
                            state,
                            None,
                            Some(discard_code(state)),
                        ),
                        pcm: None,
                    },
                    // The generation was never reached: no seed is reported.
                    None => SynthesisOutcome {
                        result: terminal_dto(
                            request_id,
                            &voice_id,
                            RequestState::Failed,
                            None,
                            Some(code),
                        ),
                        pcm: None,
                    },
                };
            }
        }
    }

    // Speaker change: re-apply only when the voice differs from the one the
    // current engine holds («смена голоса»); a fresh engine always gets the
    // speaker because `unload` reset the key. A discarded request skips the
    // call entirely.
    let speaker_changed = !aborted()
        && {
            let core = state.lock().unwrap();
            core.speaker_key.as_deref() != Some(voice_id.as_str())
        };
    if speaker_changed {
        if let Some(engine) = permit.as_mut() {
            if let Err(speaker_error) =
                engine.set_speaker_pcm(&job.voice.samples, job.voice.sample_rate)
            {
                let mapped = map_engine_error(&speaker_error, ErrorSite::Speaker);
                let code = mapped.code();
                warn!(
                    request_id,
                    code = code.as_str(),
                    detail = mapped.detail(),
                    "zonos3 speaker rejected"
                );
                let discard = finalize(&state, permit.is_some(), &cancel, captured_generation);
                return match discard {
                    Some(state) => SynthesisOutcome {
                        result: terminal_dto(
                            request_id,
                            &voice_id,
                            state,
                            None,
                            Some(discard_code(state)),
                        ),
                        pcm: None,
                    },
                    None => SynthesisOutcome {
                        result: terminal_dto(
                            request_id,
                            &voice_id,
                            RequestState::Failed,
                            None,
                            Some(code),
                        ),
                        pcm: None,
                    },
                };
            }
            state.lock().unwrap().speaker_key = Some(voice_id.clone());
            debug!(request_id, voice = %voice_id, "zonos3 speaker applied");
        }
    }

    // From here on the native computation cannot be stopped (§7.3): the only
    // promise is that a late PCM will not be delivered.
    let synthesis = if aborted() {
        None
    } else {
        let engine = permit
            .as_ref()
            .expect("slot engine present after lazy load");
        let request = build_engine_request(&job);
        Some(engine.synthesize(&request))
    };

    // §7.3.3: once the blocking call returned, the discard flag decides the
    // fate of the late PCM — read under the state lock, so a cancel that
    // completed before this point is always observed.
    let discard = finalize(&state, permit.is_some(), &cancel, captured_generation);
    finish(discard, synthesis, &job, request_id)
}

/// §7.3.3 discard check, read under the state lock so it is ordered against
/// [`Zonos3Runtime::cancel`] and [`Zonos3Runtime::unload`].
fn discard_state(
    state: &Mutex<StateCore>,
    cancel: &AtomicBool,
    captured_generation: u64,
) -> Option<RequestState> {
    let core = state.lock().unwrap();
    if cancel.load(Ordering::Relaxed) {
        return Some(RequestState::Cancelled);
    }
    if core.generation != captured_generation {
        return Some(RequestState::Stale);
    }
    None
}

/// Clear the active slot and settle the load state after the job leaves the
/// engine. `LoadFailed` (set by the load path) and `Unloading` (owned by
/// [`Zonos3Runtime::unload`]) are preserved.
fn settle(state: &Mutex<StateCore>, engine_present: bool) {
    let mut core = state.lock().unwrap();
    core.active = None;
    if core.load_state != LoadState::LoadFailed && core.load_state != LoadState::Unloading {
        core.load_state = if engine_present {
            LoadState::Loaded
        } else {
            LoadState::Unloaded
        };
    }
}

/// Final critical section of a slot job: the discard decision plus the slot
/// cleanup, in one lock acquisition.
fn finalize(
    state: &Mutex<StateCore>,
    engine_present: bool,
    cancel: &AtomicBool,
    captured_generation: u64,
) -> Option<RequestState> {
    let decision = discard_state(state, cancel, captured_generation);
    settle(state, engine_present);
    decision
}

/// Turn the slot outcome into the §6 result DTO plus the in-process audio.
///
/// `synthesis` is `Some` only when the generation actually ran; a discarded
/// PCM is dropped here without being delivered (§7.3.3), and so is the audio
/// of a generation that failed the sanity gate — `pcm` stays `None` for every
/// non-completed state.
fn finish(
    discard: Option<RequestState>,
    synthesis: Option<Result<EnginePcm, EngineError>>,
    job: &SynthesisJob,
    request_id: u64,
) -> SynthesisOutcome {
    let voice_id = job.voice.voice_id.as_str();
    if let Some(state) = discard {
        // Cancelled/stale: the late PCM (if any) is dropped entirely.
        drop(synthesis);
        return SynthesisOutcome {
            result: terminal_dto(request_id, voice_id, state, None, Some(discard_code(state))),
            pcm: None,
        };
    }
    match synthesis {
        Some(Ok(pcm)) => match classify_pcm(&pcm) {
            Ok(()) => SynthesisOutcome {
                result: completed_dto(request_id, voice_id, &pcm, job.seed),
                pcm: Some(pcm),
            },
            Err(code) => SynthesisOutcome {
                result: terminal_dto(
                    request_id,
                    voice_id,
                    RequestState::Failed,
                    job.seed,
                    Some(code),
                ),
                pcm: None,
            },
        },
        Some(Err(engine_error)) => {
            let mapped = map_engine_error(&engine_error, ErrorSite::Synthesize);
            let code = mapped.code();
            warn!(
                request_id,
                code = code.as_str(),
                detail = mapped.detail(),
                "zonos3 synthesis failed"
            );
            // §6: a failed request that reached generation reports the pinned
            // seed; a random one stays unrecorded.
            SynthesisOutcome {
                result: terminal_dto(
                    request_id,
                    voice_id,
                    RequestState::Failed,
                    job.seed,
                    Some(code),
                ),
                pcm: None,
            }
        }
        // Unreachable: `synthesis` is only `None` when a discard reason was
        // already present, and neither a cancel flag nor a generation reverts.
        None => SynthesisOutcome {
            result: terminal_dto(
                request_id,
                voice_id,
                RequestState::Failed,
                None,
                Some(Zonos3ErrorCode::RuntimeFailed),
            ),
            pcm: None,
        },
    }
}

fn discard_code(state: RequestState) -> Zonos3ErrorCode {
    match state {
        RequestState::Cancelled => Zonos3ErrorCode::Cancelled,
        RequestState::Stale => Zonos3ErrorCode::StaleRequest,
        RequestState::Completed | RequestState::Failed => Zonos3ErrorCode::RuntimeFailed,
    }
}

/// §2.3 pre-slot validation: rejected requests never occupy the slot.
fn validate_job(job: &SynthesisJob) -> Option<Zonos3ErrorCode> {
    if job.text.trim().is_empty() {
        Some(Zonos3ErrorCode::TextInvalid)
    } else if job.voice.voice_id.is_empty() || job.voice.samples.is_empty() {
        Some(Zonos3ErrorCode::VoiceMissing)
    } else if !SPEAKER_SAMPLE_RATES.contains(&job.voice.sample_rate) {
        Some(Zonos3ErrorCode::VoiceInvalidWav)
    } else {
        None
    }
}

/// v1 synthesis parameters are fixed (contract §6): registry temperature and
/// frame budget, LACI and normalization on, Russian unless prepared otherwise.
fn build_engine_request(job: &SynthesisJob) -> EngineSynthRequest {
    EngineSynthRequest {
        text: job.text.clone(),
        language: if job.language.is_empty() {
            "ru".to_string()
        } else {
            job.language.clone()
        },
        seed: job.seed,
        temperature: None,
        max_frames: None,
        laci: true,
        text_normalization: true,
    }
}

/// Minimal sanity gate before a PCM may reach the queue (§9.3: the app checks
/// the reported rate; empty or non-finite output is a generation fault).
fn classify_pcm(pcm: &EnginePcm) -> Result<(), Zonos3ErrorCode> {
    if pcm.samples.is_empty() || pcm.sample_rate == 0 {
        return Err(Zonos3ErrorCode::GenerationFailed);
    }
    if !pcm.samples.iter().all(|sample| sample.is_finite()) {
        return Err(Zonos3ErrorCode::GenerationFailed);
    }
    Ok(())
}

/// §6 completed example: audio fields present, no error code, the pinned seed
/// or `null` for a random one.
fn completed_dto(
    request_id: u64,
    voice_id: &str,
    pcm: &EnginePcm,
    seed: Option<u32>,
) -> Zonos3RequestResultDto {
    Zonos3RequestResultDto {
        request_id,
        state: RequestState::Completed,
        voice_id: voice_id.to_string(),
        sample_rate: Some(pcm.sample_rate),
        channels: Some(1),
        duration_seconds: Some(pcm.samples.len() as f64 / f64::from(pcm.sample_rate)),
        seed,
        error_code: None,
    }
}

/// §6 non-completed shapes: audio fields omitted, `error_code` required,
/// `seed` only when the caller passed the rules a value to report.
fn terminal_dto(
    request_id: u64,
    voice_id: &str,
    state: RequestState,
    seed: Option<u32>,
    error_code: Option<Zonos3ErrorCode>,
) -> Zonos3RequestResultDto {
    Zonos3RequestResultDto {
        request_id,
        state,
        voice_id: voice_id.to_string(),
        sample_rate: None,
        channels: None,
        duration_seconds: None,
        seed,
        error_code: error_code.map(|code| code.as_str().to_string()),
    }
}

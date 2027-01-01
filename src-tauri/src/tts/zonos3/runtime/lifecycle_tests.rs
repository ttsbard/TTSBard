//! Lifecycle tests of the synthesis slot (task 013 acceptance): load/release
//! counters across two requests, a model change, concurrent access,
//! cancellation, failure and recovery. The engines here are the scripted
//! [`test_engine`] and the per-generation marker engine below (task 017 PCM
//! transport), both compiled only under `cfg(test)`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::test_engine::{test_factory, TestEngineConfig};
use super::{
    classify_pcm, discard_state, EngineError, EngineFactory, EnginePcm, EngineSynthRequest,
    LifecycleCounters, StateCore, SynthEngine, SynthesisJob, VoiceSamples, Zonos3Runtime,
};
use crate::tts::zonos3::types::{LoadState, RequestState, Zonos3RequestResultDto};
use crate::tts::zonos3::Zonos3ErrorCode;

const VOICE_A: &str = "zv_01JEXA7Q8Z3M5T";
const VOICE_B: &str = "zv_01JEXA7Q8Z3M5U";
const SAMPLE_RATE: u32 = 44_100;

/// Voice A carries 4410 samples, voice B 8820, so the applied speaker is
/// distinguishable through the test stats.
fn job(voice_id: &str, seed: Option<u32>) -> SynthesisJob {
    let count = if voice_id == VOICE_A { 4_410 } else { 8_820 };
    SynthesisJob {
        text: "Привет, мир!".to_string(),
        language: "ru".to_string(),
        voice: VoiceSamples {
            voice_id: voice_id.to_string(),
            samples: vec![0.1; count],
            sample_rate: SAMPLE_RATE,
        },
        seed,
    }
}

async fn wait_until(mut condition: impl FnMut() -> bool, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

fn assert_completed(result: &Zonos3RequestResultDto, expected_id: u64, seed: Option<u32>) {
    assert_eq!(result.request_id, expected_id);
    assert_eq!(result.state, RequestState::Completed);
    assert_eq!(result.sample_rate, Some(SAMPLE_RATE));
    assert_eq!(result.channels, Some(1));
    let duration = result
        .duration_seconds
        .expect("completed result carries duration");
    assert!(
        (duration - 0.1).abs() < 1e-9,
        "4410 samples @ 44100 Hz = 0.1 s, got {duration}"
    );
    assert_eq!(result.seed, seed);
    assert_eq!(result.error_code, None);
}

/// Acceptance scenario «два запроса»: the second request reuses the loaded
/// engine — exactly one load, zero releases, one speaker application.
#[tokio::test]
async fn two_requests_share_one_load() {
    let (factory, stats) = test_factory(TestEngineConfig::default());
    let runtime = Zonos3Runtime::new(factory);

    let first = runtime.synthesize(job(VOICE_A, None)).await;
    let second = runtime.synthesize(job(VOICE_A, None)).await;

    assert_completed(&first, 1, None);
    assert_completed(&second, 2, None);
    let counters = runtime.lifecycle_counters();
    assert_eq!(
        counters,
        LifecycleCounters {
            loads: 1,
            load_attempts: 1,
            releases: 0
        }
    );
    assert_eq!(stats.synth_calls(), 2, "each request reached the engine");
    assert_eq!(stats.speaker_sets(), 1, "the same voice is applied once");
    let snapshot = runtime.snapshot();
    assert_eq!(snapshot.load_state, LoadState::Loaded);
    assert_eq!(snapshot.active_request_id, None);
    assert_eq!(snapshot.error_code, None);
}

/// Acceptance scenario «смена голоса»: the speaker is re-applied per change
/// while the engine stays loaded.
#[tokio::test]
async fn voice_change_reapplies_speaker_without_reload() {
    let (factory, stats) = test_factory(TestEngineConfig::default());
    let runtime = Zonos3Runtime::new(factory);

    for (voice, expected_sets, expected_len) in [
        (VOICE_A, 1, 4_410),
        (VOICE_B, 2, 8_820),
        (VOICE_A, 3, 4_410),
    ] {
        let result = runtime.synthesize(job(voice, None)).await;
        assert_eq!(result.state, RequestState::Completed, "voice {voice}");
        assert_eq!(stats.speaker_sets(), expected_sets);
        assert_eq!(stats.last_voice(), Some((expected_len, SAMPLE_RATE)));
    }

    assert_eq!(
        runtime.lifecycle_counters().loads,
        1,
        "no reload between voices"
    );
    assert_eq!(stats.synth_calls(), 3);
}

/// Acceptance scenario «одновременные обращения»: the slot rejects the second
/// request with `zonos3.busy` instead of queueing it, and the first call is
/// never disturbed.
#[tokio::test]
async fn concurrent_request_rejected_busy() {
    let (factory, stats) = test_factory(TestEngineConfig {
        synth_delay: Some(Duration::from_millis(300)),
        ..TestEngineConfig::default()
    });
    let runtime = Arc::new(Zonos3Runtime::new(factory));

    let first = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        async move { runtime.synthesize(job(VOICE_A, None)).await }
    });
    wait_until(
        || runtime.load_state() == LoadState::Busy,
        "the slot to become busy",
    )
    .await;

    let second = runtime.synthesize(job(VOICE_A, None)).await;
    assert_eq!(second.state, RequestState::Failed);
    assert_eq!(second.error_code.as_deref(), Some("zonos3.busy"));
    assert_eq!(second.seed, None);
    assert_eq!(second.sample_rate, None, "a rejected request has no audio");
    assert!(
        second.pcm.is_none(),
        "a busy-rejected request carries no audio"
    );
    assert_ne!(second.request_id, 0);

    let first = first.await.unwrap();
    assert_completed(&first, 1, None);
    assert_eq!(stats.synth_calls(), 1, "exactly one active generation");
    assert_eq!(runtime.lifecycle_counters().loads, 1);
    assert_eq!(runtime.snapshot().load_state, LoadState::Loaded);
}

/// Acceptance scenario «отмена» (§7.3 discard level): the flag only discards
/// the late PCM; the native computation finishes and nothing is delivered.
#[tokio::test]
async fn cancel_discards_late_pcm_and_computation_finishes() {
    let (factory, stats) = test_factory(TestEngineConfig {
        synth_delay: Some(Duration::from_millis(500)),
        ..TestEngineConfig::default()
    });
    let runtime = Arc::new(Zonos3Runtime::new(factory));

    let task = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        async move { runtime.synthesize(job(VOICE_A, Some(42))).await }
    });
    wait_until(
        || runtime.load_state() == LoadState::Busy,
        "the slot to become busy",
    )
    .await;
    let active = runtime
        .snapshot()
        .active_request_id
        .expect("an active request holds the slot");
    assert!(runtime.cancel(active), "the active request is flagged");
    assert!(
        runtime.cancel(active),
        "repeat cancel stays an idempotent no-op while the request is active"
    );

    let cancelled = task.await.unwrap();
    assert_eq!(cancelled.request_id, active);
    assert_eq!(cancelled.state, RequestState::Cancelled);
    let value = serde_json::to_value(&cancelled.result).unwrap();
    assert_eq!(value["error_code"], "zonos3.cancelled");
    assert_eq!(
        value["seed"],
        serde_json::Value::Null,
        "cancelled requests stay unseeded"
    );
    assert_eq!(
        value.get("sample_rate"),
        None,
        "the late PCM is dropped, not delivered"
    );
    assert!(
        cancelled.pcm.is_none(),
        "the finished generation is not attached to the cancelled outcome"
    );

    assert_eq!(
        stats.synth_calls(),
        1,
        "the computation is not promised to stop"
    );
    assert_eq!(
        runtime.lifecycle_counters().releases,
        0,
        "the engine stays loaded"
    );
    assert_eq!(runtime.snapshot().load_state, LoadState::Loaded);
    assert_eq!(runtime.snapshot().active_request_id, None);
    assert!(
        !runtime.cancel(active),
        "nothing is active after the finish"
    );
}

/// §2.3/§7.3.3: unloading during an active call waits for it, the result
/// becomes `stale`, and the engine is really released before `unload` returns.
#[tokio::test]
async fn unload_during_active_call_marks_result_stale_and_releases() {
    let (factory, stats) = test_factory(TestEngineConfig {
        synth_delay: Some(Duration::from_millis(500)),
        ..TestEngineConfig::default()
    });
    let runtime = Arc::new(Zonos3Runtime::new(factory));

    let task = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        async move { runtime.synthesize(job(VOICE_A, None)).await }
    });
    wait_until(
        || runtime.load_state() == LoadState::Busy,
        "the slot to become busy",
    )
    .await;

    let unload = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        async move { runtime.unload().await }
    });

    let stale = task.await.unwrap();
    assert_eq!(stale.state, RequestState::Stale);
    assert_eq!(stale.error_code.as_deref(), Some("zonos3.stale_request"));
    assert_eq!(
        serde_json::to_value(&stale.result)
            .unwrap()
            .get("sample_rate"),
        None,
        "the finished PCM is dropped on unload"
    );
    assert!(stale.pcm.is_none(), "the stale outcome carries no audio");

    unload
        .await
        .unwrap()
        .expect("unload succeeds over a busy slot");
    let counters = runtime.lifecycle_counters();
    assert_eq!(counters.loads, 1);
    assert_eq!(
        counters.releases, 1,
        "unload returns only after the real release"
    );
    assert_eq!(stats.releases(), 1);
    let snapshot = runtime.snapshot();
    assert_eq!(snapshot.load_state, LoadState::Unloaded);
    assert_eq!(snapshot.active_request_id, None);
}

/// Acceptance scenario «сбой и восстановление»: a failed load leaves
/// `load_failed` with a stable code, and the next request retries lazily.
#[tokio::test]
async fn load_failure_then_lazy_retry_recovers() {
    let (factory, stats) = test_factory(TestEngineConfig {
        fail_loads: 1,
        ..TestEngineConfig::default()
    });
    let runtime = Zonos3Runtime::new(factory);

    let failed = runtime.synthesize(job(VOICE_A, None)).await;
    assert_eq!(failed.state, RequestState::Failed);
    assert_eq!(failed.error_code.as_deref(), Some("zonos3.load_failed"));
    assert!(failed.pcm.is_none(), "a failed load delivers no audio");
    let snapshot = runtime.snapshot();
    assert_eq!(snapshot.load_state, LoadState::LoadFailed);
    assert_eq!(snapshot.error_code.as_deref(), Some("zonos3.load_failed"));
    let counters = runtime.lifecycle_counters();
    assert_eq!(counters.loads, 0);
    assert_eq!(counters.load_attempts, 1);
    assert_eq!(stats.loads(), 0, "no engine was built");

    let recovered = runtime.synthesize(job(VOICE_A, None)).await;
    assert_completed(&recovered, 2, None);
    let snapshot = runtime.snapshot();
    assert_eq!(snapshot.load_state, LoadState::Loaded);
    assert_eq!(
        snapshot.error_code, None,
        "a successful load clears the code"
    );
    let counters = runtime.lifecycle_counters();
    assert_eq!(counters.loads, 1);
    assert_eq!(counters.load_attempts, 2);
    runtime.unload().await.unwrap();
    assert_eq!(
        runtime.lifecycle_counters().releases,
        1,
        "no leak of the recovered engine"
    );
}

/// «Закрытие и повторный запуск»: unload really releases, and a later request
/// lazily loads a fresh engine with its speaker.
#[tokio::test]
async fn unload_and_restart_cycle_releases_every_engine() {
    let (factory, stats) = test_factory(TestEngineConfig::default());
    let runtime = Zonos3Runtime::new(factory);

    let first = runtime.synthesize(job(VOICE_A, None)).await;
    assert_completed(&first, 1, None);
    runtime.unload().await.unwrap();
    let counters = runtime.lifecycle_counters();
    assert_eq!(
        counters,
        LifecycleCounters {
            loads: 1,
            load_attempts: 1,
            releases: 1
        }
    );
    assert_eq!(stats.releases(), 1);
    assert_eq!(runtime.snapshot().load_state, LoadState::Unloaded);

    let second = runtime.synthesize(job(VOICE_A, None)).await;
    assert_completed(&second, 2, None);
    assert_eq!(
        stats.speaker_sets(),
        2,
        "a fresh engine needs its speaker again"
    );
    let counters = runtime.lifecycle_counters();
    assert_eq!(counters.loads, 2);

    runtime.unload().await.unwrap();
    let counters = runtime.lifecycle_counters();
    assert_eq!(counters.loads, counters.releases, "every load is released");
    assert_eq!(stats.releases(), 2);
}

/// Acceptance scenario «смена модели»: `replace_model` frees the old engine
/// exactly once, and the next request lazily loads the new kit.
#[tokio::test]
async fn model_change_swaps_factory_and_releases_old_engine() {
    let (factory_a, stats_a) = test_factory(TestEngineConfig::default());
    let (factory_b, stats_b) = test_factory(TestEngineConfig::default());
    let runtime = Zonos3Runtime::new(factory_a);

    let before = runtime.synthesize(job(VOICE_A, None)).await;
    assert_completed(&before, 1, None);
    assert_eq!(stats_a.loads(), 1);

    runtime.replace_model(factory_b).await.unwrap();
    assert_eq!(stats_a.releases(), 1, "the old engine is released once");
    assert_eq!(runtime.snapshot().load_state, LoadState::Unloaded);

    let after = runtime.synthesize(job(VOICE_A, None)).await;
    assert_completed(&after, 2, None);
    assert_eq!(stats_b.loads(), 1, "the new kit is loaded lazily");
    assert_eq!(stats_b.speaker_sets(), 1, "the new engine gets the speaker");
    assert_eq!(stats_b.synth_calls(), 1);
    assert_eq!(
        stats_a.synth_calls(),
        1,
        "no further calls on the old engine"
    );

    runtime.unload().await.unwrap();
    assert_eq!(stats_a.releases(), 1);
    assert_eq!(
        stats_b.releases(),
        1,
        "every engine of both kits is released"
    );
    let counters = runtime.lifecycle_counters();
    assert_eq!(counters.loads, 2);
    assert_eq!(counters.releases, 2);
}

/// Pre-slot validation (§2.3): rejected requests never occupy the slot and
/// never trigger the lazy load.
#[tokio::test]
async fn invalid_jobs_rejected_without_touching_the_slot() {
    let (factory, stats) = test_factory(TestEngineConfig::default());
    let runtime = Zonos3Runtime::new(factory);

    let empty_text = SynthesisJob {
        text: "   ".to_string(),
        ..job(VOICE_A, None)
    };
    let no_samples = SynthesisJob {
        voice: VoiceSamples {
            voice_id: VOICE_A.to_string(),
            samples: Vec::new(),
            sample_rate: SAMPLE_RATE,
        },
        ..job(VOICE_A, None)
    };
    let bad_rate = SynthesisJob {
        voice: VoiceSamples {
            voice_id: VOICE_A.to_string(),
            samples: vec![0.1; 4_410],
            sample_rate: 22_050,
        },
        ..job(VOICE_A, None)
    };
    let cases = [
        (empty_text, "zonos3.text_invalid"),
        (no_samples, "zonos3.voice_missing"),
        (bad_rate, "zonos3.voice_invalid_wav"),
    ];
    for (index, (job, expected_code)) in cases.into_iter().enumerate() {
        let result = runtime.synthesize(job).await;
        assert_eq!(result.request_id, index as u64 + 1, "ids stay monotonic");
        assert_eq!(result.state, RequestState::Failed);
        assert_eq!(result.error_code.as_deref(), Some(expected_code));
        assert_eq!(result.seed, None);
        assert!(result.pcm.is_none(), "a rejected request carries no audio");
    }

    let counters = runtime.lifecycle_counters();
    assert_eq!(counters.load_attempts, 0, "no load was even attempted");
    assert_eq!(stats.synth_calls(), 0);
    assert_eq!(runtime.snapshot().load_state, LoadState::Unloaded);
}

/// A generation failure keeps the loaded engine usable; the failed request
/// reports the pinned seed (§6), and the next request succeeds without reload.
#[tokio::test]
async fn generation_failure_keeps_engine_and_next_request_recovers() {
    let (factory, stats) = test_factory(TestEngineConfig {
        fail_generations: 1,
        ..TestEngineConfig::default()
    });
    let runtime = Zonos3Runtime::new(factory);

    let failed = runtime.synthesize(job(VOICE_A, Some(42))).await;
    assert_eq!(failed.state, RequestState::Failed);
    assert_eq!(
        failed.error_code.as_deref(),
        Some("zonos3.generation_failed")
    );
    assert_eq!(failed.seed, Some(42), "the seed reached the generation");
    assert!(
        failed.pcm.is_none(),
        "a failed generation delivers no audio"
    );
    let snapshot = runtime.snapshot();
    assert_eq!(
        snapshot.load_state,
        LoadState::Loaded,
        "the engine stays usable"
    );
    assert_eq!(runtime.lifecycle_counters().releases, 0);

    let recovered = runtime.synthesize(job(VOICE_A, None)).await;
    assert_completed(&recovered, 2, None);
    assert_eq!(stats.synth_calls(), 2);
    assert_eq!(
        stats.speaker_sets(),
        1,
        "no speaker re-application for the same voice"
    );
    assert_eq!(
        runtime.lifecycle_counters().loads,
        1,
        "no reload after a generation failure"
    );
}

/// A cancel that arrives while the engine is still loading prevents the
/// generation and the speaker call entirely; a load that already began is
/// finished (the ABI has no cancel for it, §7.3) and the loaded engine stays
/// usable for the next request.
#[tokio::test]
async fn cancel_during_load_skips_the_generation_and_speaker() {
    let (factory, stats) = test_factory(TestEngineConfig {
        load_delay: Some(Duration::from_millis(400)),
        ..TestEngineConfig::default()
    });
    let runtime = Arc::new(Zonos3Runtime::new(factory));

    let task = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        async move { runtime.synthesize(job(VOICE_A, Some(42))).await }
    });
    wait_until(
        || runtime.snapshot().active_request_id.is_some(),
        "the request to be registered in the slot",
    )
    .await;
    let active = runtime.snapshot().active_request_id.unwrap();
    assert!(runtime.cancel(active));

    let cancelled = task.await.unwrap();
    assert_eq!(cancelled.state, RequestState::Cancelled);
    assert_eq!(cancelled.error_code.as_deref(), Some("zonos3.cancelled"));

    assert_eq!(
        stats.synth_calls(),
        0,
        "the generation never starts after the cancel"
    );
    assert_eq!(stats.speaker_sets(), 0, "the speaker call is skipped too");
    assert_eq!(
        stats.loads(),
        1,
        "a load that already began is not aborted (no ABI cancel)"
    );
    let snapshot = runtime.snapshot();
    assert_eq!(snapshot.load_state, LoadState::Loaded);
    assert_eq!(snapshot.error_code, None);

    runtime.unload().await.unwrap();
    let counters = runtime.lifecycle_counters();
    assert_eq!(counters.loads, counters.releases, "no leak after the cancel");
}

/// The §7.3.3 priority (cancel over stale) and the PCM sanity gate.
#[test]
fn discard_priority_and_pcm_classification() {
    let cancel = Arc::new(AtomicBool::new(false));
    let core = Mutex::new(StateCore {
        load_state: LoadState::Busy,
        error_code: None,
        active: None,
        generation: 7,
        next_request_id: 0,
        speaker_key: None,
        counters: LifecycleCounters::default(),
    });

    assert_eq!(
        discard_state(&core, &cancel, 7),
        None,
        "matching generation, no cancel"
    );
    assert_eq!(discard_state(&core, &cancel, 8), Some(RequestState::Stale));
    cancel.store(true, Ordering::Relaxed);
    assert_eq!(
        discard_state(&core, &cancel, 7),
        Some(RequestState::Cancelled),
        "the cancel flag wins over staleness"
    );

    let good = super::EnginePcm {
        samples: vec![0.0; 16],
        sample_rate: SAMPLE_RATE,
    };
    assert_eq!(classify_pcm(&good), Ok(()));
    for pcm in [
        super::EnginePcm {
            samples: Vec::new(),
            sample_rate: SAMPLE_RATE,
        },
        super::EnginePcm {
            samples: vec![0.0; 16],
            sample_rate: 0,
        },
        super::EnginePcm {
            samples: vec![0.0, f32::NAN],
            sample_rate: SAMPLE_RATE,
        },
    ] {
        assert_eq!(classify_pcm(&pcm), Err(Zonos3ErrorCode::GenerationFailed));
    }
}

/// The runtime must be shareable behind an `Arc` in the provider (016).
#[test]
fn runtime_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Zonos3Runtime>();
}

/// Per-generation marker engine (task 017, PCM transport): every completed
/// call sleeps (`synth_delay`), then produces a PCM whose samples all equal
/// the 1-based call number of its engine instance — the call counter is
/// shared through the factory, so markers are globally monotonic. A delivered
/// PCM is therefore traceable to its own request, even between requests that
/// are byte-identical. Compiled only under `cfg(test)`, like [`test_engine`].
struct MarkerEngine {
    calls: Arc<AtomicU64>,
    synth_delay: Option<Duration>,
}

impl SynthEngine for MarkerEngine {
    fn set_speaker_pcm(&mut self, _samples: &[f32], _sample_rate: u32) -> Result<(), EngineError> {
        Ok(())
    }

    fn synthesize(&self, _request: &EngineSynthRequest) -> Result<EnginePcm, EngineError> {
        if let Some(delay) = self.synth_delay {
            std::thread::sleep(delay);
        }
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(EnginePcm {
            samples: vec![call as f32; 16],
            sample_rate: SAMPLE_RATE,
        })
    }
}

struct MarkerFactory {
    calls: Arc<AtomicU64>,
    synth_delay: Option<Duration>,
}

impl EngineFactory for MarkerFactory {
    fn load(&self) -> Result<Box<dyn SynthEngine>, EngineError> {
        Ok(Box::new(MarkerEngine {
            calls: Arc::clone(&self.calls),
            synth_delay: self.synth_delay,
        }))
    }
}

fn marker_factory(synth_delay: Option<Duration>) -> (Arc<dyn EngineFactory>, Arc<AtomicU64>) {
    let calls = Arc::new(AtomicU64::new(0));
    let factory = MarkerFactory {
        calls: Arc::clone(&calls),
        synth_delay,
    };
    (Arc::new(factory), calls)
}

/// Task 017: two byte-identical requests never share audio. Each outcome
/// carries the PCM of its own generation (the marker in the samples), its own
/// request id, and keeps the audio while the other request runs — the
/// handoff is per outcome, not a process-wide cell a late reader could
/// misread.
#[tokio::test]
async fn identical_texts_deliver_their_own_generation_pcm() {
    let (factory, calls) = marker_factory(None);
    let runtime = Zonos3Runtime::new(factory);

    // `job()` builds the same text, voice and seed both times: the two
    // requests are indistinguishable from the outside.
    let first = runtime.synthesize(job(VOICE_A, None)).await;
    let second = runtime.synthesize(job(VOICE_A, None)).await;

    assert_eq!(first.state, RequestState::Completed);
    assert_eq!(second.state, RequestState::Completed);
    assert_eq!(first.request_id, 1);
    assert_eq!(second.request_id, 2);
    let first_pcm = first.pcm.as_ref().expect("the first outcome carries audio");
    let second_pcm = second
        .pcm
        .as_ref()
        .expect("the second outcome carries audio");
    assert_eq!(first_pcm.samples[0], 1.0, "the first generation's marker");
    assert_eq!(second_pcm.samples[0], 2.0, "the second generation's marker");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "each request ran its own generation"
    );

    // The §6 audio fields describe the PCM delivered by the same outcome.
    for outcome in [&first, &second] {
        let pcm = outcome.pcm.as_ref().unwrap();
        assert_eq!(outcome.sample_rate, Some(pcm.sample_rate));
        let duration = outcome.duration_seconds.unwrap();
        assert!(
            (duration - pcm.samples.len() as f64 / f64::from(pcm.sample_rate)).abs() < 1e-9,
            "the DTO describes its own audio"
        );
    }

    // Ownership is per outcome: the first request keeps its audio after the
    // second one finished (no shared last-writer-wins cell).
    assert_eq!(first.pcm.as_ref().unwrap().samples[0], 1.0);
}

/// Task 017: cancellation drops the late PCM (§7.3.3) and it never resurfaces
/// — the next request receives only the audio of its own generation.
#[tokio::test]
async fn cancelled_request_drops_pcm_and_next_request_gets_its_own() {
    let (factory, calls) = marker_factory(Some(Duration::from_millis(400)));
    let runtime = Arc::new(Zonos3Runtime::new(factory));

    let task = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        async move { runtime.synthesize(job(VOICE_A, None)).await }
    });
    wait_until(
        || runtime.load_state() == LoadState::Busy,
        "the slot to become busy",
    )
    .await;
    let active = runtime
        .snapshot()
        .active_request_id
        .expect("an active request holds the slot");
    assert!(runtime.cancel(active));

    let cancelled = task.await.unwrap();
    assert_eq!(cancelled.state, RequestState::Cancelled);
    assert!(
        cancelled.pcm.is_none(),
        "the finished generation is not delivered to the cancelled request"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the engine did compute the late PCM before it was dropped"
    );

    // The slot is free again after the discarded request: the next request
    // completes and carries only its own sound.
    let next = runtime.synthesize(job(VOICE_A, None)).await;
    assert_eq!(next.state, RequestState::Completed);
    assert_eq!(next.request_id, cancelled.request_id + 1);
    let next_pcm = next.pcm.as_ref().expect("the next outcome carries audio");
    assert_eq!(
        next_pcm.samples[0], 2.0,
        "the dropped audio never resurfaces"
    );
}

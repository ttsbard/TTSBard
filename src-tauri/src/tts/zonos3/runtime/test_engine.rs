//! Scripted engine behind the [`SynthEngine`] seam for the lifecycle tests.
//!
//! Task 013: «Тестовый движок включать только в тестах» — this whole module
//! is `cfg(test)`; release builds never contain it. The factory counts loads
//! and the engine counts releases (via `Drop`), speaker applications and
//! generation calls, so the acceptance scenarios can be verified by counters.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::engine::{EngineError, EngineFactory, EnginePcm, EngineSynthRequest, SynthEngine};

/// Behaviour script of one factory/engine pair.
#[derive(Debug, Clone)]
pub(crate) struct TestEngineConfig {
    /// Sleep inside `load` (simulates the seconds-to-minutes native load).
    pub load_delay: Option<Duration>,
    /// Number of initial factory calls that fail (then loads recover).
    pub fail_loads: u64,
    /// Sleep inside `synthesize` (simulates an active generation).
    pub synth_delay: Option<Duration>,
    /// Number of initial generation calls that fail (then the engine works).
    pub fail_generations: u64,
    /// Samples per produced PCM.
    pub pcm_samples: usize,
    /// Sample rate of the produced PCM.
    pub sample_rate: u32,
}

impl Default for TestEngineConfig {
    fn default() -> Self {
        TestEngineConfig {
            load_delay: None,
            fail_loads: 0,
            synth_delay: None,
            fail_generations: 0,
            pcm_samples: 4_410,
            sample_rate: 44_100,
        }
    }
}

/// Counters shared by the factory and every engine it built.
#[derive(Debug, Default)]
pub(crate) struct TestStats {
    loads: AtomicU64,
    releases: AtomicU64,
    synth_calls: AtomicU64,
    speaker_sets: AtomicU64,
    /// `(sample_count, sample_rate)` of the last applied speaker.
    last_voice: Mutex<Option<(usize, u32)>>,
}

impl TestStats {
    pub(crate) fn loads(&self) -> u64 {
        self.loads.load(Ordering::SeqCst)
    }

    pub(crate) fn releases(&self) -> u64 {
        self.releases.load(Ordering::SeqCst)
    }

    pub(crate) fn synth_calls(&self) -> u64 {
        self.synth_calls.load(Ordering::SeqCst)
    }

    pub(crate) fn speaker_sets(&self) -> u64 {
        self.speaker_sets.load(Ordering::SeqCst)
    }

    pub(crate) fn last_voice(&self) -> Option<(usize, u32)> {
        *self.last_voice.lock().unwrap()
    }
}

pub(crate) struct TestFactory {
    config: TestEngineConfig,
    load_calls: AtomicU64,
    stats: Arc<TestStats>,
}

impl EngineFactory for TestFactory {
    fn load(&self) -> Result<Box<dyn SynthEngine>, EngineError> {
        if let Some(delay) = self.config.load_delay {
            std::thread::sleep(delay);
        }
        let call = self.load_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if call <= self.config.fail_loads {
            return Err(EngineError::Model("scripted load failure".to_string()));
        }
        self.stats.loads.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(TestEngine {
            config: self.config.clone(),
            stats: Arc::clone(&self.stats),
        }))
    }
}

pub(crate) struct TestEngine {
    config: TestEngineConfig,
    stats: Arc<TestStats>,
}

impl Drop for TestEngine {
    fn drop(&mut self) {
        self.stats.releases.fetch_add(1, Ordering::SeqCst);
    }
}

impl SynthEngine for TestEngine {
    fn set_speaker_pcm(&mut self, samples: &[f32], sample_rate: u32) -> Result<(), EngineError> {
        // Mirror the safe API: empty speaker audio is an audio error.
        if samples.is_empty() {
            return Err(EngineError::Audio("empty speaker audio".to_string()));
        }
        self.stats.speaker_sets.fetch_add(1, Ordering::SeqCst);
        *self.stats.last_voice.lock().unwrap() = Some((samples.len(), sample_rate));
        Ok(())
    }

    fn synthesize(&self, _request: &EngineSynthRequest) -> Result<EnginePcm, EngineError> {
        let call = self.stats.synth_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if call <= self.config.fail_generations {
            return Err(EngineError::Generation(
                "scripted generation failure".to_string(),
            ));
        }
        if let Some(delay) = self.config.synth_delay {
            std::thread::sleep(delay);
        }
        Ok(EnginePcm {
            samples: vec![0.2; self.config.pcm_samples],
            sample_rate: self.config.sample_rate,
        })
    }
}

/// Build a factory plus the counters its engines report to.
pub(crate) fn test_factory(config: TestEngineConfig) -> (Arc<dyn EngineFactory>, Arc<TestStats>) {
    let stats = Arc::new(TestStats::default());
    let factory = TestFactory {
        config,
        load_calls: AtomicU64::new(0),
        stats: Arc::clone(&stats),
    };
    (Arc::new(factory), stats)
}

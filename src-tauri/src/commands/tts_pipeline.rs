use crate::audio::{
    apply_effects, decode_audio, process_boundaries, AudioEffects, AudioPcm, OutputConfig,
};
use crate::config::{
    AiSettings, AppSettings, AudioEffectsSettings, AudioSettings, DspSettings, NetworkSettings,
};
use crate::speech_queue::{DeliveryPolicy, Snapshot};
use crate::state::AppState;
use crate::stress::adapters::ProviderStressAdapter;
use crate::stress::annotations::StructuredStress;
use crate::stress::runtime::RuAccentRuntimeSlot;
use crate::tts::TtsProvider;
use crate::tts_fallback::SpeechPreparationFailure;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn, Instrument};

#[derive(Debug, Clone)]
pub struct PreparedSpeech {
    pub provider_text: String,
    pub insert_text: String,
    /// ROADMAP-107: request-local external delivery text — the resolved speech
    /// content (editor route prefix stripped / incoming literal) with the
    /// configured replacements and username substitutions applied, but BEFORE
    /// number conversion, AI correction and stress markers. External channels
    /// choose between this and `insert_text` at routing time via their
    /// per-server `send_original_text` setting.
    pub delivery_text: String,
    pub audio: AudioPcm,
    pub provider_name: String,
    pub voice_name: String,
    pub cache_key: String,
    pub cache_hit: bool,
    pub cache_saved: bool,
}

// ── Piper diagnostics (ROADMAP-146 task 005) ──
//
// Correlated runtime tracing for one Piper submission: every event uses the
// single [`crate::tts::piper::runtime::PIPER_DIAG_TARGET`] target, a `stage`
// field, and the per-submit `piper_request` span as parent, so one submit
// filters as one trace (`tts_piper_diag=debug` / `trace`, or a matching
// `module_levels` entry). Events carry counts, lengths, frames, identities
// and cache keys only — never user text, phonemes, API keys, headers or full
// settings dumps. Non-Piper providers never create the span and therefore
// emit no piper_diag events at all.

/// Emit a piper_diag stage event when (and only when) a Piper request span
/// exists. `$span` is an `Option<&Span>`; the event attaches to that span as
/// its explicit parent, keeping every stage of one submission correlated.
macro_rules! piper_diag_event {
    ($span:expr, $level:expr, $stage:expr, $($field:tt)*) => {
        if let Some(span) = $span {
            tracing::event!(
                target: crate::tts::piper::runtime::PIPER_DIAG_TARGET,
                parent: span,
                $level,
                message = concat!("piper_diag ", $stage),
                stage = $stage,
                $($field)*
            );
        }
    };
}

/// Count sentence-terminal punctuation marks (`.`, `!`, `?`) in a text.
///
/// Diagnostic observation only (task 005): the per-stage counts show whether
/// terminal punctuation survives preparation. They are never used to alter
/// segmentation or to auto-correct anything.
fn count_terminal_punctuation(text: &str) -> usize {
    text.chars()
        .filter(|c| matches!(c, '.' | '!' | '?'))
        .count()
}

// ── Snapshot-friendly inner helpers ──

/// Apply the configured replacements (including username substitutions)
/// without number conversion.
///
/// This is the replacement half of [`preprocess_text_with_preprocessor`],
/// exposed separately so the external delivery representation can be built
/// after replacements but before number conversion, AI correction and stress
/// markup.
pub(crate) fn apply_replacements_with_preprocessor(
    text: &str,
    preprocessor: Option<&crate::preprocessor::TextPreprocessor>,
) -> String {
    if let Some(p) = preprocessor {
        let processed = p.process(text);
        if processed != text {
            debug!(
                original_len = text.chars().count(),
                processed_len = processed.chars().count(),
                "Replacements applied"
            );
        }
        processed
    } else {
        text.to_string()
    }
}

pub(crate) fn preprocess_text_with_preprocessor(
    text: &str,
    preprocessor: Option<&crate::preprocessor::TextPreprocessor>,
    convert_numbers: bool,
    ui_language: &str,
) -> String {
    let text = apply_replacements_with_preprocessor(text, preprocessor);
    if convert_numbers {
        crate::preprocessor::process_numbers_for_ui_language(&text, ui_language)
    } else {
        text
    }
}

pub(crate) async fn ai_correct_text_with_settings(
    text: &str,
    ai_enabled: bool,
    ai_settings: &AiSettings,
    network_settings: &NetworkSettings,
) -> Result<String, String> {
    if !ai_enabled {
        return Ok(text.to_string());
    }
    let client = crate::ai::create_ai_client(ai_settings, network_settings)
        .map_err(|e| format!("Failed to create AI client: {}", e))?;
    match client.correct(text, &ai_settings.prompt).await {
        Ok(corrected) => {
            if corrected != text {
                info!(
                    original = text.len(),
                    corrected = corrected.len(),
                    "AI correction applied"
                );
            }
            Ok(corrected)
        }
        Err(e) => {
            warn!("AI correction failed, using original text: {}", e);
            Ok(text.to_string())
        }
    }
}

pub(crate) async fn synthesize_with_provider(
    provider: &TtsProvider,
    text: &str,
) -> Result<Vec<u8>, String> {
    let audio_data = provider.synthesize(text).await.map_err(|e| {
        error!(error = %e, "synthesize() error");
        format!("Ошибка синтеза: {}", e)
    })?;
    debug!(bytes = audio_data.len(), "Audio synthesized");
    Ok(audio_data)
}

/// Typed synthesis seam of the fallback pipeline (ROADMAP-147): the legacy
/// provider API returns plain strings, so the raw error is classified at the
/// provider boundary into timeout / text-specific / provider-down before it
/// reaches the queue logic.
async fn synthesize_classified(
    provider: &TtsProvider,
    text: &str,
) -> Result<Vec<u8>, SpeechPreparationFailure> {
    let result = match provider {
        // ElevenLabs carries the classification at the provider boundary
        // (ROADMAP-147 review): text-specific rejections must not lose their
        // marker behind the safe display string.
        TtsProvider::ElevenLabs(tts) => tts.synthesize_typed(text).await.map_err(|failure| {
            error!(error = %failure.message(), "synthesize() error");
            SpeechPreparationFailure::Synthesis(failure)
        }),
        provider => provider.synthesize(text).await.map_err(|raw| {
            let failure =
                crate::tts_fallback::classify_synthesis_error(provider.provider_kind_str(), &raw);
            error!(error = %raw, "synthesize() error");
            SpeechPreparationFailure::Synthesis(failure)
        }),
    };
    result.inspect(|audio_data| {
        debug!(bytes = audio_data.len(), "Audio synthesized");
    })
}

/// Map a TTS provider to its stress-marker adapter.
///
/// Silero consumes `+` markers; Piper/eSpeak consumes U+0301 after the
/// stressed vowel; OpenAI/Fish/Local receive plain text.
///
/// ZONOS3 receives plain text: its own preparation layer (014) parses
/// markers internally, and the shared pipeline has already stripped them by
/// the time the provider boundary is crossed.
fn provider_to_stress_adapter(provider: &TtsProvider) -> ProviderStressAdapter {
    match provider {
        TtsProvider::Silero(_) => ProviderStressAdapter::Silero,
        TtsProvider::Piper(_) => ProviderStressAdapter::Piper,
        TtsProvider::Pocket(tts) if tts.language().eq_ignore_ascii_case("ru") => {
            ProviderStressAdapter::Piper
        }
        TtsProvider::OpenAi(_)
        | TtsProvider::Fish(_)
        | TtsProvider::Local(_)
        | TtsProvider::ElevenLabs(_)
        | TtsProvider::Pocket(_)
        | TtsProvider::Zonos3(_) => ProviderStressAdapter::PlainText,
    }
}

/// Render structured stress for a provider into the text handed to synthesis.
fn adapt_structured_stress(provider: &TtsProvider, stress: &StructuredStress) -> String {
    provider_to_stress_adapter(provider).adapt(stress)
}

/// Split structured stress into the two explicit representations of a phrase.
///
/// `provider_text` is the provider-specific rendering that reaches synthesis and
/// the cache key; `insert_text` is always `StructuredStress.original`, so it is
/// marker-free and never carries `ё` render-base restorations. Only
/// `provider_text` crosses the provider boundary.
fn provider_and_insert_text(provider: &TtsProvider, stress: &StructuredStress) -> (String, String) {
    let provider_text = adapt_structured_stress(provider, stress);
    let insert_text = stress.original.clone();
    (provider_text, insert_text)
}

/// Build structured stress for a text, annotating stress positions via the
/// native `ruaccent_rs` runtime when a slot is present.
///
/// Fail-open: native load/inference errors are logged with `warn!` and the
/// original text is preserved, so synthesis never blocks on the accentor.
fn structured_stress_for_text(
    runtime: Option<&RuAccentRuntimeSlot>,
    text: &str,
) -> Result<StructuredStress, String> {
    let empty = || {
        StructuredStress::new(text.to_string(), vec![])
            .map_err(|e| format!("Structured stress construction failed: {e}"))
    };
    match runtime {
        Some(slot) => match slot.annotate(text) {
            Ok(stress) => Ok(stress),
            Err(e) => {
                warn!("Native stress annotation failed, using original text: {e}");
                empty()
            }
        },
        None => empty(),
    }
}

/// Build structured stress for a text through the single shared native stress
/// pipeline used by both synthesis and preview.
///
/// The pipeline is:
/// 1. parse manual Silero `+` markers into clean text;
/// 2. run the selected native slot if present, otherwise retain the clean text;
/// 3. merge the manual markers over the automatic annotations.
///
/// The result is provider-neutral: `+` is only re-introduced by the Silero /
/// preview adapter at the rendering boundary.
pub(crate) fn native_stress(
    accentor_runtime: Option<&RuAccentRuntimeSlot>,
    text: &str,
) -> Result<StructuredStress, String> {
    let manual = crate::stress::contextual::structured_stress_from_silero_marked(text)?;
    let clean_text = manual.original.clone();
    let automatic = structured_stress_for_text(accentor_runtime, &clean_text)?;
    crate::stress::contextual::merge_manual_stress(manual, automatic)
}

/// Build structured stress through the native accentor, propagating inference
/// and output-validation errors.
///
/// Unlike [`native_stress`], this never fails open: an inference error or an
/// invalid accentor output is returned to the caller. Used by the manual
/// preview path, which must not silently return unchanged text as success.
pub(crate) fn native_stress_strict(
    accentor_runtime: &RuAccentRuntimeSlot,
    text: &str,
) -> Result<StructuredStress, String> {
    let manual = crate::stress::contextual::structured_stress_from_silero_marked(text)?;
    let clean_text = manual.original.clone();
    let automatic = accentor_runtime.annotate(&clean_text)?;
    crate::stress::contextual::merge_manual_stress(manual, automatic)
}

/// Resolve the lazy native RUAccent runtime slot for the currently enabled
/// editor homograph/accentor setting.
///
/// Returns `None` when the layer is disabled, the selected pack ID is missing
/// or unknown, no runtime slot was created for the pack, or its runtime is not
/// `Ready`. Never loads models, creates sessions, or alters text — pure slot
/// selection only.
#[allow(dead_code)]
pub(crate) fn selected_ruaccent_runtime_slot(state: &AppState) -> Option<RuAccentRuntimeSlot> {
    let accentor = state
        .settings_cache
        .read()
        .editor
        .homograph_accentor
        .clone();
    if !accentor.enabled {
        return None;
    }
    let pack_id = accentor.accentor_pack_id?;
    state
        .get_ruaccent_runtime_slot(&pack_id)
        .filter(|slot| slot.is_ready())
}

/// Resolve the lazy native RUAccent runtime slot for the editor preview path.
///
/// Unlike [`selected_ruaccent_runtime_slot`], this deliberately ignores the
/// `enabled` flag: the preview is allowed to run whenever a native-ready pack
/// is selected, even if automatic TTS preprocessing is disabled. It still
/// returns `None` when the selected pack ID is missing or unknown, when no
/// runtime slot was created for the pack, or when its runtime is not `Ready`.
/// Never loads models, creates sessions, or alters text — pure slot selection
/// only.
#[allow(dead_code)]
pub(crate) fn preview_ruaccent_runtime_slot(state: &AppState) -> Option<RuAccentRuntimeSlot> {
    let accentor = state
        .settings_cache
        .read()
        .editor
        .homograph_accentor
        .clone();
    let pack_id = accentor.accentor_pack_id?;
    state
        .get_ruaccent_runtime_slot(&pack_id)
        .filter(|slot| slot.is_ready())
}

pub(crate) fn apply_audio_effects_pipeline_with_settings(
    audio_data: Vec<u8>,
    audio_effects: &AudioEffectsSettings,
    dsp: &DspSettings,
) -> Result<AudioPcm, String> {
    let pcm = if audio_effects.enabled {
        let effects = AudioEffects::new(
            audio_effects.pitch,
            audio_effects.speed,
            audio_effects.volume,
        )
        .with_enhance(
            audio_effects.enhance_enabled,
            audio_effects.enhance_atten_db,
        )
        .with_formant_preserved(audio_effects.formant_preserved);

        let original_len = audio_data.len();
        let dsp_config = dsp.to_dsp_config();
        match apply_effects(&audio_data, &effects, Some(&dsp_config)) {
            Ok(pcm) => {
                debug!(
                    original = original_len,
                    frames = pcm.frame_count(),
                    "Audio effects applied"
                );
                pcm
            }
            Err(e) => {
                error!(error = %e, "Failed to apply audio effects");
                return Err(format!("Не удалось применить аудио эффекты: {}", e));
            }
        }
    } else {
        decode_audio(&audio_data).map_err(|e| format!("Audio decode failed: {}", e))?
    };

    if audio_effects.boundary_cleanup_enabled {
        let cleaned = process_boundaries(&pcm);
        if !cleaned.samples.is_empty()
            && cleaned.sample_rate == pcm.sample_rate
            && cleaned.channels == pcm.channels
            && cleaned.frame_count() == pcm.frame_count()
        {
            debug!(frames = cleaned.frame_count(), "Boundary cleanup applied");
            return Ok(cleaned);
        }
        warn!("Boundary cleanup produced invalid result, falling back to original PCM");
    }

    Ok(pcm)
}

// ── Blocking stage isolation ──
//
// Filesystem cache read/decode, effects/DSP/boundary processing, and WAV cache
// encode/write are CPU/IO-bound and must not run on the async worker thread.
// Each stage runs inside `spawn_blocking` with owned inputs so the speech worker
// keeps observing shutdown and other control futures while the stage executes.

/// Map a `spawn_blocking` `JoinError` into the preparation error contract.
fn join_error_to_speech_error(join_err: tokio::task::JoinError) -> String {
    if join_err.is_panic() {
        format!("Speech preparation background task panicked: {join_err}")
    } else {
        format!("Speech preparation background task was cancelled: {join_err}")
    }
}

/// Run a fallible blocking stage off the async worker thread.
///
/// The inner error is already a `String` (the preparation error contract), and
/// a `JoinError` (panic or runtime shutdown) is mapped to the same contract.
async fn spawn_blocking_prepare<F, T>(f: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(inner) => inner,
        Err(join_err) => Err(join_error_to_speech_error(join_err)),
    }
}

async fn read_cache_blocking(cache_key: String) -> Result<AudioPcm, String> {
    spawn_blocking_prepare(move || {
        crate::history::read_audio_cache(&cache_key).map_err(|e| e.to_string())
    })
    .await
}

async fn apply_effects_blocking(
    audio_data: Vec<u8>,
    audio_effects: AudioEffectsSettings,
    dsp: DspSettings,
) -> Result<AudioPcm, String> {
    spawn_blocking_prepare(move || {
        apply_audio_effects_pipeline_with_settings(audio_data, &audio_effects, &dsp)
    })
    .await
}

async fn save_cache_blocking(cache_key: String, audio: AudioPcm) -> bool {
    spawn_blocking_prepare(move || {
        crate::history::save_audio_cache(&cache_key, &audio).map_err(|e| e.to_string())
    })
    .await
    .is_ok()
}

/// Run native RUAccent inference off the async worker thread, so the ONNX
/// session never blocks the Tokio executor. The runtime mutex serialization is
/// retained inside the slot, and a panicking blocking task is mapped to the
/// preparation error contract.
async fn native_stress_blocking(
    accentor_runtime: Option<RuAccentRuntimeSlot>,
    text: String,
) -> Result<StructuredStress, String> {
    spawn_blocking_prepare(move || native_stress(accentor_runtime.as_ref(), &text)).await
}

// ── Snapshot-driven preparation (pure, no side effects) ──

/// Resolve the synthesis content text from the submitted string and the
/// delivery policy stored on the snapshot.
///
/// - Editor delivery preserves the current prefix parsing, prefix removal and
///   mismatch protection.
/// - `AudioOnly` and `Incoming` treat the complete submitted string as content;
///   a leading `!` is literal text and is never stripped or interpreted as a
///   route.
fn resolve_speech_content(snapshot: &Snapshot, original_text: &str) -> Result<String, String> {
    match &snapshot.delivery {
        DeliveryPolicy::Editor {
            skip_twitch,
            skip_webview,
        } => {
            let prefix_result = crate::preprocessor::parse_prefix(original_text);
            if prefix_result.skip_twitch != *skip_twitch
                || prefix_result.skip_webview != *skip_webview
            {
                return Err(
                    "Internal error: prefix flags mismatch between snapshot and parsed text"
                        .to_string(),
                );
            }
            Ok(prefix_result.text)
        }
        DeliveryPolicy::AudioOnly | DeliveryPolicy::Incoming { .. } => {
            Ok(original_text.to_string())
        }
    }
}

/// Build the external delivery representation for a submission: resolve the
/// route content, then apply the configured replacements and username
/// substitutions only.
///
/// Number conversion, AI correction and provider stress markup are deliberately
/// excluded — they belong to the TTS synthesis representation and must never be
/// introduced into externally delivered text.
fn resolve_delivery_text(snapshot: &Snapshot, original_text: &str) -> Result<String, String> {
    let content = resolve_speech_content(snapshot, original_text)?;
    Ok(apply_replacements_with_preprocessor(
        &content,
        snapshot.preprocessor.as_ref(),
    ))
}

/// Resolve both representations used by one submission: the external delivery
/// text (replacements only) and the internal TTS text (replacements plus the
/// optional built-in number conversion). The conversion toggle and the UI
/// language selecting the conversion language are captured on the snapshot, so
/// queued jobs keep the behavior chosen at submit time even if the settings
/// change afterwards.
fn resolve_tts_text(snapshot: &Snapshot, original_text: &str) -> Result<(String, String), String> {
    let delivery_text = resolve_delivery_text(snapshot, original_text)?;
    let tts_text = if snapshot.number_conversion_enabled {
        crate::preprocessor::process_numbers_for_ui_language(&delivery_text, &snapshot.ui_language)
    } else {
        delivery_text.clone()
    };
    Ok((delivery_text, tts_text))
}

/// Error contract for preparation stopped by per-job cancellation.
///
/// The speech worker drops the preparation future on cancellation; this error is
/// the second line of defence for stages that were already dispatched when the
/// token fired (heavy blocking RUAccent / TTS / DSP work).
const SPEECH_PREPARATION_CANCELLED: &str = "Speech preparation cancelled";

/// Bail out between heavy preparation stages once the job was cancelled.
///
/// The blocking stages themselves cannot be interrupted, so every boundary
/// checks the token to avoid starting the next expensive stage for a job whose
/// output will be discarded anyway.
fn ensure_not_cancelled(cancel: &CancellationToken) -> Result<(), String> {
    if cancel.is_cancelled() {
        Err(SPEECH_PREPARATION_CANCELLED.to_string())
    } else {
        Ok(())
    }
}

/// The shared, provider-independent text stage of one phrase: route/prefix
/// resolution, replacements, number conversion, AI correction and stress
/// annotation run EXACTLY ONCE per phrase (ROADMAP-147 review), and every
/// provider attempt renders its own provider-specific representation from
/// this single result.
#[derive(Debug, Clone)]
pub(crate) struct PreparedTextStage {
    pub delivery_text: String,
    pub stress: StructuredStress,
}

impl PreparedTextStage {
    /// Marker-free representation for external delivery of the phrase.
    fn insert_text(&self) -> String {
        self.stress.original.clone()
    }
}

/// Outcome of the primary attempt (ROADMAP-147).
#[derive(Debug)]
pub(crate) enum PrimaryAttempt {
    /// The primary produced audio (cache hit or a successful synthesis).
    Ready(PreparedSpeech),
    /// Countdown bypass with a primary cache miss: the shared text stage is
    /// handed to the caller for the fallback attempt; the primary synthesis
    /// was intentionally skipped.
    Bypassed(PreparedTextStage),
    /// The primary synthesis lost (typed provider failure); the text stage
    /// is carried so the fallback attempt reuses it without re-running the
    /// AI/stress stages or fetching a different AI revision.
    SynthesisFailed(PreparedTextStage, crate::tts_fallback::SynthesisFailure),
    /// A local stage failed (or the job was cancelled) — no fallback.
    Aborted(SpeechPreparationFailure),
}

/// Legacy String-error wrapper around the typed pipeline, kept for the
/// preparation tests (the worker uses [`prepare_speech_with_mode`]).
#[cfg(test)]
pub async fn prepare_speech(
    snapshot: &Snapshot,
    original_text: &str,
    cancel: &CancellationToken,
) -> Result<PreparedSpeech, String> {
    match prepare_speech_with_mode(
        snapshot,
        original_text,
        cancel,
        crate::tts_fallback::SynthesisAttempt::default(),
        None,
        None,
    )
    .await
    {
        PrimaryAttempt::Ready(prepared) => Ok(prepared),
        PrimaryAttempt::Bypassed(_) => Err(
            "Internal error: bypass cache-only attempt requested outside the fallback mode"
                .to_string(),
        ),
        PrimaryAttempt::SynthesisFailed(_, failure) => Err(failure.message().to_string()),
        PrimaryAttempt::Aborted(failure) => Err(failure.message()),
    }
}

/// Worker-side typed entry: the primary attempt with the mode knobs derived
/// from the job's attempt plan (timeout / cache-only bypass).
///
/// Stage error separation (ROADMAP-147): only the provider synthesis stage
/// produces a typed [`crate::tts_fallback::SynthesisFailure`]; text
/// resolution, stress and the local effects/DSP pipeline map to
/// [`SpeechPreparationFailure::PrePost`] — switching providers cannot fix a
/// local failure. Unusable provider audio (empty/undecodable payload) is
/// validated before the effects pipeline and attributed to the provider.
pub(crate) async fn prepare_speech_with_mode(
    snapshot: &Snapshot,
    original_text: &str,
    cancel: &CancellationToken,
    attempt: crate::tts_fallback::SynthesisAttempt,
    probe_signal: Option<(&crate::tts_fallback::TtsFallbackService, u64)>,
    on_probe_start: Option<&(dyn Fn() + Send + Sync)>,
) -> PrimaryAttempt {
    if ensure_not_cancelled(cancel).is_err() {
        return PrimaryAttempt::Aborted(SpeechPreparationFailure::Cancelled);
    }

    // Task 005: one diagnostic span per Piper submission. Every piper_diag
    // stage event below attaches to it explicitly, and the engine joins it
    // through Span::current() while the instrumented synthesize call polls,
    // so a whole submit filters as one correlated trace. Non-Piper providers
    // never create the span and emit nothing.
    //
    // The speech worker opens this span itself (with the job id) and
    // instruments the preparation future; when such a span is already current
    // it is reused as the explicit parent instead of creating a nested one.
    // Direct callers (unit tests) get a local fallback span without job_id.
    let provider_kind = snapshot.tts_provider.provider_kind_str();
    let current_span = tracing::Span::current();
    let reuses_worker_span = current_span
        .metadata()
        .map(|meta| meta.name() == "piper_request")
        .unwrap_or(false);
    let diag_span = match snapshot.tts_provider.piper_synthesis_settings() {
        Some(_settings) if reuses_worker_span => Some(current_span),
        Some(settings) => Some(tracing::debug_span!(
            target: crate::tts::piper::runtime::PIPER_DIAG_TARGET,
            "piper_request",
            provider = %provider_kind,
            voice = %snapshot.voice,
            sentence_split = settings.sentence_split,
            pause_ms = settings.pause_ms,
        )),
        None => None,
    };

    // ── Text stage: runs exactly once per phrase ──
    let (delivery_text, text) = match resolve_tts_text(snapshot, original_text) {
        Ok(resolved) => resolved,
        Err(e) => return PrimaryAttempt::Aborted(SpeechPreparationFailure::PrePost(e)),
    };
    // original_* show what the user actually submitted, so punctuation lost
    // by replacements/number conversion is visible against delivery/tts.
    piper_diag_event!(
        diag_span.as_ref(),
        tracing::Level::DEBUG,
        "text_resolved",
        original_chars = original_text.chars().count(),
        original_terminals = count_terminal_punctuation(original_text),
        delivery_chars = delivery_text.chars().count(),
        delivery_terminals = count_terminal_punctuation(&delivery_text),
        tts_chars = text.chars().count(),
        tts_terminals = count_terminal_punctuation(&text)
    );

    let pre_ai_chars = text.chars().count();
    let pre_ai_terminals = count_terminal_punctuation(&text);
    let text = match ai_correct_text_with_settings(
        &text,
        snapshot.ai_enabled,
        &snapshot.ai,
        &snapshot.network_settings,
    )
    .await
    {
        Ok(corrected) => corrected,
        Err(e) => {
            warn!(
                "AI client construction failed, using uncorrected text: {}",
                e
            );
            text
        }
    };
    piper_diag_event!(
        diag_span.as_ref(),
        tracing::Level::DEBUG,
        "ai_corrected",
        before_chars = pre_ai_chars,
        before_terminals = pre_ai_terminals,
        after_chars = text.chars().count(),
        after_terminals = count_terminal_punctuation(&text)
    );
    if let Err(cancelled) = ensure_not_cancelled(cancel) {
        let _ = cancelled;
        return PrimaryAttempt::Aborted(SpeechPreparationFailure::Cancelled);
    }

    let stress = match native_stress_blocking(snapshot.accentor_runtime.clone(), text.clone()).await
    {
        Ok(stress) => stress,
        Err(e) => return PrimaryAttempt::Aborted(SpeechPreparationFailure::PrePost(e)),
    };
    if ensure_not_cancelled(cancel).is_err() {
        return PrimaryAttempt::Aborted(SpeechPreparationFailure::Cancelled);
    }
    let stage = PreparedTextStage {
        delivery_text,
        stress,
    };

    // ── Primary synthesis stage ──
    match synth_stage_with_provider(
        snapshot,
        &snapshot.tts_provider,
        &snapshot.voice,
        stage,
        attempt,
        diag_span.as_ref(),
        probe_signal,
        on_probe_start,
        cancel,
    )
    .await
    {
        Ok(prepared) => PrimaryAttempt::Ready(prepared),
        Err(StageFailure::Bypassed(stage)) => PrimaryAttempt::Bypassed(*stage),
        Err(StageFailure::Failed(stage, failure)) => match failure {
            // A typed provider failure carries the stage to the fallback
            // attempt; local/cancel failures abort the phrase.
            SpeechPreparationFailure::Synthesis(f) => PrimaryAttempt::SynthesisFailed(*stage, f),
            other => PrimaryAttempt::Aborted(other),
        },
    }
}

/// ROADMAP-147: finish one phrase with the FALLBACK provider from the job's
/// snapshot plan, reusing the shared text stage of the primary attempt (no
/// second AI call, no second stress run). Ordinary provider network limits —
/// the mode timeout governs only primary attempts. `provider_name`/
/// `voice_name` and the cache key record the actual fallback provider and
/// voice, so history and cache keep the real provenance even when
/// `cache_save` fails.
pub(crate) async fn finish_fallback_from_stage(
    snapshot: &Snapshot,
    plan: &crate::tts_fallback::FallbackPlan,
    stage: PreparedTextStage,
    cancel: &CancellationToken,
) -> Result<PreparedSpeech, SpeechPreparationFailure> {
    ensure_not_cancelled(cancel).map_err(|_| SpeechPreparationFailure::Cancelled)?;

    // The fallback provider can be Piper only when the primary is not (kinds
    // must differ), so there is no worker span to reuse: create a local one.
    let fb_kind = plan.fallback_provider.provider_kind_str();
    let diag_span = plan
        .fallback_provider
        .piper_synthesis_settings()
        .map(|settings| {
            tracing::debug_span!(
                target: crate::tts::piper::runtime::PIPER_DIAG_TARGET,
                "piper_request",
                provider = %fb_kind,
                voice = %plan.fallback_voice,
                sentence_split = settings.sentence_split,
                pause_ms = settings.pause_ms,
            )
        });

    match synth_stage_with_provider(
        snapshot,
        &plan.fallback_provider,
        &plan.fallback_voice,
        stage,
        crate::tts_fallback::SynthesisAttempt::default(),
        diag_span.as_ref(),
        None,
        None,
        cancel,
    )
    .await
    {
        Ok(prepared) => Ok(prepared),
        Err(StageFailure::Bypassed(_stage)) => Err(SpeechPreparationFailure::PrePost(
            "Internal error: bypass cache-only attempt requested for the fallback provider"
                .to_string(),
        )),
        Err(StageFailure::Failed(_stage, failure)) => Err(failure),
    }
}

/// Outcome of one provider synthesis stage (render → cache → synth →
/// effects → save). The failure/bypass variants hand the text stage back so
/// the fallback attempt can reuse it without re-running AI/stress. The stage
/// is boxed to keep this error type under the `clippy::result_large_err`
/// size limit.
enum StageFailure {
    /// Cache-only bypass: the caller must switch to the fallback provider.
    Bypassed(Box<PreparedTextStage>),
    Failed(Box<PreparedTextStage>, SpeechPreparationFailure),
}

/// The shared provider synthesis stage, parameterized by the provider/voice
/// pair: provider-specific stress render, cache key + lookup (the primary
/// cache stays available during the bypass), synthesis under the attempt
/// timeout, provider payload validation, effects and cache save.
#[allow(clippy::too_many_arguments)]
async fn synth_stage_with_provider(
    snapshot: &Snapshot,
    provider: &TtsProvider,
    voice: &str,
    stage: PreparedTextStage,
    attempt: crate::tts_fallback::SynthesisAttempt,
    diag_span: Option<&tracing::Span>,
    probe_signal: Option<(&crate::tts_fallback::TtsFallbackService, u64)>,
    on_probe_start: Option<&(dyn Fn() + Send + Sync)>,
    cancel: &CancellationToken,
) -> Result<PreparedSpeech, StageFailure> {
    if ensure_not_cancelled(cancel).is_err() {
        return Err(StageFailure::Failed(
            Box::new(stage),
            SpeechPreparationFailure::Cancelled,
        ));
    }

    let provider_kind = provider.provider_kind_str();
    let insert_text = stage.insert_text();
    let (provider_text, _insert_from_render) = provider_and_insert_text(provider, &stage.stress);
    piper_diag_event!(
        diag_span,
        tracing::Level::DEBUG,
        "provider_text",
        provider_chars = provider_text.chars().count(),
        provider_terminals = count_terminal_punctuation(&provider_text),
        insert_chars = insert_text.chars().count()
    );

    let effects_fp =
        crate::history::compute_effects_fingerprint(&snapshot.audio_effects, &snapshot.dsp);
    // ROADMAP-146 follow-up: the Piper synthesis settings change the produced
    // audio, so they must be part of the cache identity. The snapshot-local
    // engine holds frozen settings (frozen at submit time by the snapshot
    // builder), hence the key used here and the settings applied by the
    // inference below can never diverge.
    let cache_key = match provider.piper_synthesis_settings() {
        Some(settings) => {
            let key = crate::history::build_piper_cache_key(
                &provider_text,
                provider_kind,
                voice,
                effects_fp,
                settings.sentence_split,
                settings.pause_ms,
            );
            piper_diag_event!(diag_span, tracing::Level::DEBUG, "cache_key",
                cache_key = %key,
                effects_fingerprint = format!("{effects_fp:x}"));
            key
        }
        None => crate::history::build_cache_key(&provider_text, provider_kind, voice, effects_fp),
    };

    match read_cache_blocking(cache_key.clone()).await {
        Ok(pcm) => {
            if ensure_not_cancelled(cancel).is_err() {
                return Err(StageFailure::Failed(
                    Box::new(stage),
                    SpeechPreparationFailure::Cancelled,
                ));
            }
            // On a hit the event itself shows that no inference ran.
            piper_diag_event!(diag_span, tracing::Level::DEBUG, "cache_lookup",
                outcome = "hit",
                cache_key = %cache_key,
                sample_rate = pcm.sample_rate,
                channels = pcm.channels,
                frames = pcm.frame_count(),
                inference_skipped = true);
            return Ok(PreparedSpeech {
                provider_text,
                insert_text,
                delivery_text: stage.delivery_text,
                audio: pcm,
                provider_name: provider_kind.to_string(),
                voice_name: voice.to_string(),
                cache_key,
                cache_hit: true,
                cache_saved: false,
            });
        }
        Err(e) => {
            if !e.contains("CacheMiss") {
                piper_diag_event!(diag_span, tracing::Level::WARN, "cache_lookup",
                    outcome = "error",
                    cache_key = %cache_key,
                    error = %e);
                return Err(StageFailure::Failed(
                    Box::new(stage),
                    SpeechPreparationFailure::PrePost(format!(
                        "Cache read error (corrupted/unreadable): {}",
                        e
                    )),
                ));
            }
            piper_diag_event!(diag_span, tracing::Level::DEBUG, "cache_lookup",
                outcome = "miss",
                cache_key = %cache_key);
        }
    }
    if ensure_not_cancelled(cancel).is_err() {
        return Err(StageFailure::Failed(
            Box::new(stage),
            SpeechPreparationFailure::Cancelled,
        ));
    }

    if attempt.skip_synthesis {
        // Fallback bypass with countdown units left and no manual probe: the
        // primary cache is available (checked above) but the primary
        // synthesis is not attempted — the caller switches this phrase to the
        // snapshot's fallback provider.
        return Err(StageFailure::Bypassed(Box::new(stage)));
    }

    // ROADMAP-147 review: the probe phase («основной проверяется») arms only
    // at the real synthesis boundary — the primary cache already missed — so
    // a cache hit never reports an in-flight probe and never consumes the
    // manual probe request (only a synthesis outcome does, in the worker).
    // The pipeline itself cannot emit events: `on_probe_start` lets the
    // worker publish the state DTO exactly here, when the probe actually
    // starts, so the UI shows the phase immediately (task 004 native pass).
    // The generation comes from the probing job's frozen plan: a pair change
    // before this boundary must not arm the new pair's in-flight flag, and a
    // stale attempt must not publish the probe start either — the publisher
    // fires only when `begin_probe` accepted the generation.
    if let Some((service, generation)) = probe_signal {
        if service.begin_probe(generation) {
            if let Some(notify) = on_probe_start {
                notify();
            }
        }
    }

    // The mode limit replaces the provider's own network timeout for this
    // attempt: the copy raises its internal limit so the mode timeout is the
    // binding constraint (an explicit provider timeout still fails the
    // attempt immediately). The fallback provider runs with ordinary limits.
    let attempt_provider = match attempt.timeout {
        Some(limit) => provider.with_raised_synthesis_timeout(limit.as_secs()),
        None => provider.clone(),
    };

    // Task 005: hold the request span current while the engine runs, so the
    // blocking pipeline joins this submission's trace. The wrapper unifies
    // the spanned and plain futures into one awaited result type.
    let synth_future = synthesize_classified(&attempt_provider, &provider_text);
    let synth_with_span = async {
        if let Some(span) = diag_span {
            synth_future.instrument(span.clone()).await
        } else {
            synth_future.await
        }
    };
    let audio_data = match attempt.timeout {
        Some(limit) => {
            // The loser future is dropped at the first completed branch, so a
            // timed-out attempt result can never complete later (no late
            // winner playback), and cancellation drops it immediately.
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return Err(StageFailure::Failed(
                        Box::new(stage),
                        SpeechPreparationFailure::Cancelled,
                    ));
                }
                result = tokio::time::timeout(limit, synth_with_span) => match result {
                    Ok(inner) => inner,
                    Err(_) => {
                        let message = format!(
                            "Primary synthesis attempt exceeded the fallback limit ({}s)",
                            limit.as_secs()
                        );
                        warn!(timeout_secs = limit.as_secs(), "Fallback mode timeout reached");
                        return Err(StageFailure::Failed(
                            Box::new(stage),
                            SpeechPreparationFailure::Synthesis(
                                crate::tts_fallback::SynthesisFailure::Timeout { message },
                            ),
                        ));
                    }
                },
            }
        }
        None => synth_with_span.await,
    };
    let audio_data = match audio_data {
        Ok(data) => data,
        Err(failure) => return Err(StageFailure::Failed(Box::new(stage), failure)),
    };
    piper_diag_event!(
        diag_span,
        tracing::Level::DEBUG,
        "synthesize_done",
        wav_bytes = audio_data.len()
    );
    if ensure_not_cancelled(cancel).is_err() {
        return Err(StageFailure::Failed(
            Box::new(stage),
            SpeechPreparationFailure::Cancelled,
        ));
    }

    // Provider payload validation (ROADMAP-147 review): empty or undecodable
    // audio means the provider did not return usable audio, so the fallback
    // is appropriate — attribute the failure to the provider, not to the
    // local effects stage. When effects are disabled the pipeline's decode
    // error is already the first failure; when they are enabled the effects
    // stage would otherwise misreport a bad payload as a local error, so the
    // payload is probed first (the pipeline decodes again internally).
    if audio_data.is_empty() {
        return Err(StageFailure::Failed(
            Box::new(stage),
            SpeechPreparationFailure::Synthesis(
                crate::tts_fallback::SynthesisFailure::ProviderDown {
                    message: "Provider returned no audio".to_string(),
                },
            ),
        ));
    }
    if snapshot.audio_effects.enabled {
        if let Err(e) = decode_audio(&audio_data) {
            return Err(StageFailure::Failed(
                Box::new(stage),
                SpeechPreparationFailure::Synthesis(
                    crate::tts_fallback::SynthesisFailure::ProviderDown {
                        message: format!("Provider returned unusable audio: {e}"),
                    },
                ),
            ));
        }
    }

    let audio = match apply_effects_blocking(
        audio_data,
        snapshot.audio_effects.clone(),
        snapshot.dsp.clone(),
    )
    .await
    {
        Ok(audio) => audio,
        Err(e) => {
            return Err(StageFailure::Failed(
                Box::new(stage),
                SpeechPreparationFailure::PrePost(e),
            ))
        }
    };
    if ensure_not_cancelled(cancel).is_err() {
        return Err(StageFailure::Failed(
            Box::new(stage),
            SpeechPreparationFailure::Cancelled,
        ));
    }
    piper_diag_event!(
        diag_span,
        tracing::Level::DEBUG,
        "effects_done",
        sample_rate = audio.sample_rate,
        channels = audio.channels,
        frames = audio.frame_count()
    );

    let cache_saved = save_cache_blocking(cache_key.clone(), audio.clone()).await;
    piper_diag_event!(diag_span, tracing::Level::DEBUG, "cache_save",
        cache_saved,
        cache_key = %cache_key,
        sample_rate = audio.sample_rate,
        channels = audio.channels,
        frames = audio.frame_count());

    Ok(PreparedSpeech {
        provider_text,
        insert_text,
        delivery_text: stage.delivery_text,
        audio,
        provider_name: provider_kind.to_string(),
        voice_name: voice.to_string(),
        cache_key,
        cache_hit: false,
        cache_saved,
    })
}

// ── Public helpers (original API wrappers for backward compatibility) ──

/// 1. Этап предварительной подготовки текста (препроцессор + замена чисел)
pub fn preprocess_text(state: &AppState, text: &str) -> String {
    // Capture the toggle and the UI language together, then release the
    // settings guard before the (potentially heavier) replacement and
    // conversion work; no settings lock is held across preprocessing.
    let (convert_numbers, ui_language) = {
        let settings = state.settings_cache.read();
        (
            settings.editor.number_conversion_enabled,
            settings.ui_language.clone(),
        )
    };
    preprocess_text_with_preprocessor(
        text,
        state.editor.get_preprocessor().as_ref(),
        convert_numbers,
        &ui_language,
    )
}

/// 2. Этап AI-исправления грамматики (с безопасным fallback)
pub async fn ai_correct_text(state: &AppState, text: &str, settings: &AppSettings) -> String {
    if !settings.editor.ai {
        return text.to_string();
    }

    match state.get_or_create_ai_client(&settings.ai, &settings.tts.network) {
        Ok(client) => match client.correct(text, &settings.ai.prompt).await {
            Ok(corrected) => {
                if corrected != text {
                    info!(
                        original = text.len(),
                        corrected = corrected.len(),
                        "AI correction applied"
                    );
                }
                corrected
            }
            Err(e) => {
                warn!("AI correction failed, using original text: {}", e);
                text.to_string()
            }
        },
        Err(e) => {
            warn!("AI client not available, skipping correction: {}", e);
            text.to_string()
        }
    }
}

/// 3. Этап синтеза аудиоданных через выбранный TTS-провайдер
pub async fn synthesize_audio(state: &AppState, text: &str) -> Result<Vec<u8>, String> {
    let provider = state.get_active_provider().ok_or_else(|| {
        error!("TTS provider not initialized");
        "TTS provider не инициализирован. Выберите провайдера в настройках.".to_string()
    })?;

    let stress =
        native_stress_blocking(selected_ruaccent_runtime_slot(state), text.to_string()).await?;
    let text = adapt_structured_stress(&provider, &stress);

    synthesize_with_provider(&provider, &text).await
}

/// Единый расчёт DSP-gain речи по общим правилам речи (громкость из
/// «Эффектов и DSP»). Один и тот же множитель применяется к локальным
/// выходам и к VBAN-источнику речи; уровень сетевого выхода (VbanTarget)
/// накладывается отдельно на сетевой микс.
pub(crate) fn speech_dsp_gain(effects_settings: &AudioEffectsSettings) -> f32 {
    if effects_settings.enabled {
        AudioEffects::new(
            effects_settings.pitch,
            effects_settings.speed,
            effects_settings.volume,
        )
        .volume_factor()
    } else {
        1.0
    }
}

/// Eligible-конфигурация микрофона для разрешённой речи независимо от
/// текущего переключателя (ROADMAP-142 review fix): речь, поставленная в
/// очередь при выключенном выходе, сохраняет кандидата с устройством и
/// DSP-gain, а живой гейт включённости применяется в момент фактического
/// старта (`mic_start_allowed`). `None` — устройство не настроено:
/// no device => no mic. Отдельно передавать кандидата для speaker-only
/// preview/маршрутов нельзя: там `None` означает сознательный запрет mic.
pub(crate) fn candidate_mic_config(
    audio_settings: &AudioSettings,
    dsp_gain: f32,
) -> Option<OutputConfig> {
    audio_settings.virtual_mic_device.as_ref().map(|device_id| {
        let base_volume = audio_settings.virtual_mic_volume as f32 / 100.0;
        OutputConfig {
            device_id: Some(device_id.clone()),
            volume: base_volume * dsp_gain,
        }
    })
}

/// Build the per-phrase output configuration captured by the speech worker.
pub(crate) fn compute_output_configs(
    audio_settings: &AudioSettings,
    effects_settings: &AudioEffectsSettings,
) -> (Option<OutputConfig>, Option<OutputConfig>) {
    let dsp_gain = speech_dsp_gain(effects_settings);

    let speaker_config = if audio_settings.speaker_enabled {
        let base_volume = audio_settings.speaker_volume as f32 / 100.0;
        Some(OutputConfig {
            device_id: audio_settings.speaker_device.clone(),
            volume: base_volume * dsp_gain,
        })
    } else {
        None
    };

    // ROADMAP-142: выключенный переключатель убирает выход, не трогая
    // сохранённое устройство; подача требует и включённости, и устройства.
    let virtual_mic_config = if audio_settings.virtual_mic_enabled {
        candidate_mic_config(audio_settings, dsp_gain)
    } else {
        None
    };

    (speaker_config, virtual_mic_config)
}

/// Конфигурации вывода для replay/history/restore (пути постановки в
/// playback-очередь, ROADMAP-142 review follow-up): спикер следует текущим
/// настройкам, микрофон передаётся eligible-кандидатом независимо от
/// переключателя на момент вызова — при активном воспроизведении фраза
/// уходит в очередь (`accept_replay`/`enqueue_state` → `queue.push_back`) и
/// может дождаться старта после включения выхода; живой гейт
/// `mic_start_allowed` решает на фактическом старте. `None` кандидата (нет
/// устройства) остаётся запретом; DSP-gain один и тот же для mic и VBAN.
pub(crate) fn replay_output_configs(
    audio_settings: &AudioSettings,
    effects_settings: &AudioEffectsSettings,
) -> (Option<OutputConfig>, Option<OutputConfig>, Option<f32>) {
    let dsp_gain = speech_dsp_gain(effects_settings);
    let (speaker, _) = compute_output_configs(audio_settings, effects_settings);
    let mic = candidate_mic_config(audio_settings, dsp_gain);
    (speaker, mic, Some(dsp_gain))
}

/// Export raw TTS audio bytes to a file — synthesis only, no effects, no playback.
pub async fn synthesize_and_export(state: &AppState, text: &str, path: &str) -> Result<(), String> {
    let settings = state.settings_cache.read().clone();

    let prefix_result = crate::preprocessor::parse_prefix(text);
    let text = prefix_result.text;

    let text = preprocess_text(state, &text);
    let text = ai_correct_text(state, &text, &settings).await;
    let audio_data = synthesize_audio(state, &text).await?;

    tokio::fs::write(path, &audio_data)
        .await
        .map_err(|e| format!("Failed to write audio file: {}", e))?;

    // Owned handle + blocking pool so the export path never performs disk I/O
    // on an async worker while holding the history slot guard.
    if let Some(history) = state.editor.history_handle() {
        let write = move || history.record_phrase(&text);
        if let Err(error) = crate::history::write_phrase_blocking(write).await {
            tracing::error!(error = %error, "Failed to persist exported phrase history");
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::VbanSettings;
    use crate::speech_queue::SubmissionSource;

    fn make_settings(boundary_cleanup: bool) -> AppSettings {
        let mut s = AppSettings::default();
        s.audio_effects.boundary_cleanup_enabled = boundary_cleanup;
        s
    }

    fn apply_pipeline(audio_data: Vec<u8>, settings: &AppSettings) -> Result<AudioPcm, String> {
        apply_audio_effects_pipeline_with_settings(
            audio_data,
            &settings.audio_effects,
            &settings.dsp,
        )
    }

    fn generate_silent_wav() -> Vec<u8> {
        let sample_rate = 48000u32;
        let channels = 1usize;
        let frames = 1000usize;
        let samples: Vec<f32> = (0..frames).map(|_| 0.0f32).collect();
        crate::audio::effects::encode_wav(&samples, sample_rate, channels).expect("encode test WAV")
    }

    /// Boundary cleanup enabled: pipeline must return valid, finite PCM.
    #[test]
    fn pipeline_with_boundary_cleanup_enabled() {
        let wav = generate_silent_wav();
        let settings = make_settings(true);
        let result =
            apply_pipeline(wav, &settings).expect("pipeline with boundary cleanup enabled");
        assert!(result.samples.iter().all(|s| s.is_finite()));
        assert_eq!(result.sample_rate, 48000);
        assert_eq!(result.channels, 1);
    }

    /// Boundary cleanup disabled: pipeline must return valid, finite PCM.
    #[test]
    fn pipeline_with_boundary_cleanup_disabled() {
        let wav = generate_silent_wav();
        let settings = make_settings(false);
        let result =
            apply_pipeline(wav, &settings).expect("pipeline with boundary cleanup disabled");
        assert!(result.samples.iter().all(|s| s.is_finite()));
        assert_eq!(result.sample_rate, 48000);
        assert_eq!(result.channels, 1);
    }

    /// Boundary cleanup disabled must preserve original samples (no fade-in/out).
    #[test]
    fn pipeline_boundary_disabled_preserves_samples() {
        let sample_rate = 48000u32;
        let channels = 1usize;
        let frames = 2000usize;
        let samples: Vec<f32> = (0..frames)
            .map(|i| {
                (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sample_rate as f32).sin() * 0.5
            })
            .collect();
        let wav = crate::audio::effects::encode_wav(&samples, sample_rate, channels)
            .expect("encode test WAV");

        let settings = make_settings(false);
        let result = apply_pipeline(wav, &settings).expect("pipeline with boundary disabled");
        for (a, b) in samples.iter().zip(result.samples.iter()) {
            assert!(
                (a - b).abs() < 0.01,
                "samples changed with boundary disabled"
            );
        }
    }

    /// Boundary cleanup enabled + effects disabled: DeepFilterNet and DSP
    /// must still be inactive (only boundary cleanup runs).
    #[test]
    fn pipeline_boundary_enabled_does_not_enable_enhance_or_dsp() {
        let wav = generate_silent_wav();
        let mut settings = make_settings(true);
        settings.audio_effects.enabled = false;
        settings.audio_effects.enhance_enabled = false;
        settings.dsp.eq.enabled = false;
        settings.dsp.compressor.enabled = false;
        settings.dsp.limiter.enabled = false;

        let result = apply_pipeline(wav, &settings)
            .expect("pipeline with boundary enabled, effects disabled");
        // Sample rate preserved (no DeepFilterNet resampling).
        assert_eq!(result.sample_rate, 48000);
        assert!(result.samples.iter().all(|s| s.is_finite()));
    }

    /// Sample rate, channels, and frame count must be preserved after boundary cleanup.
    #[test]
    fn pipeline_preserves_metadata_with_boundary() {
        let sample_rate = 44100u32;
        let channels = 2usize;
        let frames = 500usize;
        let samples: Vec<f32> = (0..frames * channels)
            .map(|i| (i as f32 * 0.001).sin() * 0.3)
            .collect();
        let wav = crate::audio::effects::encode_wav(&samples, sample_rate, channels)
            .expect("encode stereo WAV");

        let settings = make_settings(true);
        let result = apply_pipeline(wav, &settings).expect("pipeline with boundary");
        assert_eq!(result.sample_rate, sample_rate);
        assert_eq!(result.channels, channels);
        assert_eq!(result.frame_count(), frames);
    }

    // ── Focused snapshot/preparation tests ──

    fn make_snapshot(skip_twitch: bool, skip_webview: bool, ai_enabled: bool) -> Snapshot {
        use crate::config::{
            AiSettings, AudioEffectsSettings, AudioSettings, DspSettings, NetworkSettings,
        };
        Snapshot {
            provider: "test-provider".into(),
            voice: "test-voice".into(),
            source: SubmissionSource::Editor,
            delivery: DeliveryPolicy::editor(skip_twitch, skip_webview),
            ai_enabled,
            number_conversion_enabled: true,
            ui_language: "ru".into(),
            audio_effects: AudioEffectsSettings::default(),
            dsp: DspSettings::default(),
            audio: AudioSettings::default(),
            ai: AiSettings::default(),
            tts_provider: crate::tts::TtsProvider::Local(
                crate::tts::local_http_server::LocalHttpServerTts::new(),
            ),
            fallback: None,
            preprocessor: None,
            network_settings: NetworkSettings::default(),
            accentor_runtime: None,
        }
    }

    /// Prefix flag mismatch between snapshot and text fails before synthesis.
    #[tokio::test]
    async fn prefix_flag_mismatch_fails_before_synthesis() {
        let snapshot = make_snapshot(true, false, false);
        let err = prepare_speech(&snapshot, "hello world", &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            err.contains("prefix flags mismatch"),
            "expected prefix mismatch error, got: {err}"
        );
    }

    /// An already cancelled job must not start any heavy stage: the token is
    /// checked before preprocessing, AI correction, RUAccent and TTS.
    #[tokio::test]
    async fn cancelled_preparation_bails_out_before_heavy_stages() {
        let snapshot = make_snapshot(false, false, false);
        let cancel = CancellationToken::new();
        cancel.cancel();

        let err = prepare_speech(&snapshot, "hello world", &cancel)
            .await
            .unwrap_err();
        assert!(
            err.contains("cancelled"),
            "expected cancellation error, got: {err}"
        );
    }

    // ── Task 005: piper_diag capture (correlation + no-text leak) ──

    /// Shared captured buffer acting as a `MakeWriter` for the scoped test
    /// subscriber (same pattern as the editor_submit_diagnostics tests).
    #[derive(Clone, Default)]
    struct DiagBuf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for DiagBuf {
        type Writer = DiagBufWriter;

        fn make_writer(&'a self) -> Self::Writer {
            DiagBufWriter(self.0.clone())
        }
    }

    struct DiagBufWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for DiagBufWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn diag_buf_string(buf: &DiagBuf) -> String {
        String::from_utf8(buf.0.lock().unwrap().clone()).expect("capture must be UTF-8")
    }

    /// Every pre-synthesis stage of one Piper submission emits piper_diag
    /// events that carry the same request span and never contain the user
    /// text — the capture stays counts-only ASCII.
    ///
    /// No cache redirection happens here (the process-wide override would
    /// race parallel tests); the cache stages are covered by the isolated
    /// ignored probe below.
    #[tokio::test(flavor = "current_thread")]
    async fn piper_diag_events_correlate_without_user_text() {
        let buf = DiagBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("tts_piper_diag=debug"))
            .with_ansi(false)
            .with_writer(buf.clone())
            .finish();
        let _dispatch_guard = tracing::dispatcher::set_default(&tracing::Dispatch::new(subscriber));

        let mut snapshot = make_snapshot(false, false, false);
        snapshot.tts_provider = crate::tts::TtsProvider::Piper(std::sync::Arc::new(
            crate::tts::piper::runtime::LocalModelTts::new(
                "/dummy/piper-diag.onnx",
                "/dummy/piper-diag.onnx.json",
            ),
        ));

        let secret_text = "Первое секретное предложение. Второе секретное предложение.";
        // The outcome of the run itself is environment-dependent (the default
        // cache dir may or may not serve this submission); the assertions are
        // about the captured diagnostics, not the result.
        let _ = prepare_speech(&snapshot, secret_text, &CancellationToken::new()).await;

        let captured = diag_buf_string(&buf);
        for stage in [
            "piper_diag text_resolved",
            "piper_diag ai_corrected",
            "piper_diag provider_text",
            "piper_diag cache_key",
        ] {
            assert!(captured.contains(stage), "missing {stage} in:\n{captured}");
        }
        // Correlation: every diag line carries the same piper_request span.
        for line in captured.lines().filter(|line| line.contains("piper_diag")) {
            assert!(
                line.contains("piper_request"),
                "diag line must carry the request span: {line}"
            );
        }
        // Privacy: the submitted text never appears; output stays counts-only.
        assert!(
            !captured.contains("секретн"),
            "user text leaked: {captured}"
        );
        assert!(
            captured.is_ascii(),
            "piper_diag output must stay counts-only ASCII:\n{captured}"
        );
    }

    /// Ignored integration probe for the piper_diag cache stages. Run alone
    /// in a fresh process (it redirects the process-wide audio cache to an
    /// isolated temp dir, which would race parallel tests):
    ///
    /// `cargo test --lib piper_diag_cache -- --ignored --test-threads=1`
    ///
    /// Proves both outcomes for one Piper submission without touching the
    /// real user cache: an unseeded text misses and reaches the (failing
    /// dummy) engine, a seeded text hits and returns PCM with no inference —
    /// the dummy model paths would fail if the engine were called.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "run alone: redirects the process-wide audio cache to an isolated temp dir"]
    async fn piper_diag_cache_hit_miss_isolated_probe() {
        let buf = DiagBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("tts_piper_diag=debug"))
            .with_ansi(false)
            .with_writer(buf.clone())
            .finish();
        let _dispatch_guard = tracing::dispatcher::set_default(&tracing::Dispatch::new(subscriber));

        let cache_dir = std::env::temp_dir().join(format!(
            "ttsbard-piper-diag-cache-probe-{}",
            std::process::id()
        ));
        crate::history::init_audio_cache_dir(Some(cache_dir.to_string_lossy().as_ref()));

        let mut snapshot = make_snapshot(false, false, false);
        snapshot.tts_provider = crate::tts::TtsProvider::Piper(std::sync::Arc::new(
            crate::tts::piper::runtime::LocalModelTts::new(
                "/dummy/piper-diag.onnx",
                "/dummy/piper-diag.onnx.json",
            ),
        ));

        // 1) Miss: nothing is cached for this text, so preparation falls
        //    through to the dummy engine and fails there.
        let miss_text = "Первое секретное предложение. Второе секретное предложение.";
        let miss_result = prepare_speech(&snapshot, miss_text, &CancellationToken::new()).await;
        assert!(miss_result.is_err(), "unseeded text must miss the cache");

        // 2) Seed another text under the exact key the pipeline computes.
        let hit_text = "Совершенно другой секретный текст для попадания в кеш.";
        let stress = StructuredStress::new(hit_text.to_string(), vec![]).unwrap();
        let (hit_provider_text, _) = provider_and_insert_text(&snapshot.tts_provider, &stress);
        let settings = snapshot
            .tts_provider
            .piper_synthesis_settings()
            .expect("Piper provider must expose synthesis settings");
        let effects_fp =
            crate::history::compute_effects_fingerprint(&snapshot.audio_effects, &snapshot.dsp);
        let cache_key = crate::history::build_piper_cache_key(
            &hit_provider_text,
            &snapshot.provider,
            &snapshot.voice,
            effects_fp,
            settings.sentence_split,
            settings.pause_ms,
        );
        let seeded = AudioPcm::new(vec![0.25, -0.5, 0.75], 22050, 1).expect("seed PCM is valid");
        crate::history::save_audio_cache(&cache_key, &seeded).expect("seed write must succeed");

        // 3) Hit: the same submission now returns PCM without any inference.
        let prepared = prepare_speech(&snapshot, hit_text, &CancellationToken::new())
            .await
            .expect("seeded cache entry must hit");
        assert!(prepared.cache_hit, "seeded submission must be a cache hit");
        assert_eq!(prepared.audio.sample_rate, 22050);
        assert_eq!(prepared.audio.channels, 1);
        assert_eq!(prepared.audio.frame_count(), 3);

        // Restore the default cache dir before asserting so a panic still
        // leaves the process defaults untouched (the test runs alone anyway).
        crate::history::init_audio_cache_dir(None);
        let _ = std::fs::remove_dir_all(&cache_dir);

        let captured = diag_buf_string(&buf);
        // Field values render quoted by the fmt layer, hence the inner quotes.
        assert!(
            captured.contains("outcome=\"miss\"") && captured.contains("outcome=\"hit\""),
            "both cache outcomes must be captured:\n{captured}"
        );
        // The hit must visibly skip inference and carry the seeded PCM shape.
        let hit_line = captured
            .lines()
            .find(|line| line.contains("outcome=\"hit\""))
            .expect("hit line captured above");
        assert!(
            hit_line.contains("inference_skipped=true")
                && hit_line.contains("frames=3")
                && hit_line.contains("sample_rate=22050"),
            "hit line must show PCM identity and skipped inference: {hit_line}"
        );
        // No engine start: the miss fell into a failing dummy engine (before
        // its start event) and the hit never reached it.
        assert!(
            !captured.contains("stage=\"runtime_start\""),
            "the engine must not start in either run:\n{captured}"
        );
        // Correlation + privacy, same contract as the parallel test.
        for line in captured.lines().filter(|line| line.contains("piper_diag")) {
            assert!(
                line.contains("piper_request"),
                "diag line must carry the request span: {line}"
            );
        }
        assert!(
            !captured.contains("секретн"),
            "user text leaked: {captured}"
        );
        assert!(
            captured.is_ascii(),
            "piper_diag output must stay counts-only ASCII:\n{captured}"
        );
    }

    /// TASK-147: real-model cache miss→hit probe.
    ///
    /// Ignored; run alone in a fresh process with the env fixtures:
    ///   TTSBARD_PIPER_PROBE_ESPEAK_PARENT — dir containing espeak-ng-data
    ///   TTSBARD_PIPER_PROBE_MODEL         — real ONNX model path
    ///   TTSBARD_PIPER_PROBE_CONFIG        — its .onnx.json config
    ///
    /// Unlike [`piper_diag_cache_hit_miss_isolated_probe`] (dummy engine +
    /// seeded entry), this proves the FULL pipeline on the real dependency:
    /// a fresh isolated cache dir (never the user's APPDATA), one
    /// `prepare_speech` miss that really synthesizes the pre-split phrase
    /// with 2 inferences and saves the PCM, the pause visible in both the
    /// delivered and the cached WAV, and a repeat hit that returns the same
    /// PCM with zero inference.
    #[tokio::test]
    #[ignore = "set TTSBARD_PIPER_PROBE_* env vars (real model + espeak data); run alone: redirects the process-wide audio cache to an isolated temp dir"]
    async fn real_model_cache_miss_hit_probe() {
        use std::path::PathBuf;

        let parent = std::env::var("TTSBARD_PIPER_PROBE_ESPEAK_PARENT").expect(
            "TTSBARD_PIPER_PROBE_ESPEAK_PARENT must point to a dir containing espeak-ng-data",
        );
        let model_path = std::env::var("TTSBARD_PIPER_PROBE_MODEL")
            .expect("TTSBARD_PIPER_PROBE_MODEL must point to a real Piper ONNX model");
        let config_path = std::env::var("TTSBARD_PIPER_PROBE_CONFIG")
            .expect("TTSBARD_PIPER_PROBE_CONFIG must point to its JSON config");
        assert!(PathBuf::from(&model_path).is_file(), "model missing");
        assert!(PathBuf::from(&config_path).is_file(), "config missing");
        #[derive(serde::Deserialize)]
        struct ProbeAudioConfig {
            sample_rate: u32,
        }
        #[derive(serde::Deserialize)]
        struct ProbeConfig {
            audio: ProbeAudioConfig,
        }
        let config: ProbeConfig =
            serde_json::from_str(&std::fs::read_to_string(&config_path).expect("config readable"))
                .expect("config parses");

        let buf = DiagBuf::default();
        // A GLOBAL subscriber is required here (TASK-147 probe review): the
        // engine synthesizes on the blocking pool, and a thread-local
        // `dispatcher::set_default` does not capture events from
        // `spawn_blocking` threads. The probe runs alone in a fresh process,
        // so owning the global subscriber is safe.
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("tts_piper_diag=debug"))
            .with_ansi(false)
            .with_writer(buf.clone())
            .finish();
        tracing::subscriber::set_global_default(subscriber)
            .expect("the ignored probe runs alone and must own the global subscriber");

        // Fresh isolated cache dir; the process-wide redirect is restored
        // before the final assertions below.
        let cache_dir = std::env::temp_dir().join(format!(
            "ttsbard-task147-cache-probe-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&cache_dir);
        crate::history::init_audio_cache_dir(Some(cache_dir.to_string_lossy().as_ref()));

        let engine = crate::tts::piper::runtime::LocalModelTts::new(&model_path, &config_path);
        // Production espeak data lookup with the fixture parent; must run
        // before the first ensure_loaded (espeak initializes once per run).
        crate::tts::piper::runtime::LocalModelTts::init_espeak_data(Some(PathBuf::from(&parent)));
        engine.set_synthesis_settings(crate::tts::piper::runtime::PiperSynthesisSettings {
            sentence_split: true,
            pause_ms: 200,
        });

        let mut snapshot = make_snapshot(false, false, false);
        snapshot.tts_provider = crate::tts::TtsProvider::Piper(std::sync::Arc::new(engine));
        let sample_rate = config.audio.sample_rate;
        assert_eq!(sample_rate, 22050, "Piper probe fixture must be 22050 Hz");

        let text = "гномы любят хлеб и елки. как же палки копалки";
        let cancel = CancellationToken::new();

        // ── MISS: real synthesis with two pre-split inferences ──
        let prepared = prepare_speech(&snapshot, text, &cancel)
            .await
            .expect("miss run must synthesize");
        assert!(!prepared.cache_hit, "fresh cache dir must miss");
        assert!(prepared.cache_saved, "miss run must save the cache entry");
        assert_eq!(prepared.audio.sample_rate, sample_rate);
        assert_eq!(prepared.audio.channels, 1);

        let captured_miss = diag_buf_string(&buf);
        assert!(
            captured_miss.matches("stage=\"assembly_summary\"").count() == 1,
            "exactly one assembly on the miss run:\n{captured_miss}"
        );
        assert!(
            captured_miss.contains("inference_calls=2")
                && captured_miss.contains("gap_count=1")
                && captured_miss.contains("pre_split_fragments=2"),
            "miss run must show 2 inferences, 1 gap, 2 fragments:\n{captured_miss}"
        );
        assert!(
            captured_miss.contains("outcome=\"miss\"") && captured_miss.contains("cache_save"),
            "miss and save events must be captured:\n{captured_miss}"
        );

        // Delivered PCM carries the inserted 200 ms pause as an internal
        // exact-zero run (the tail post-roll is excluded by the scan) and
        // real speech — an all-zero PCM is never a success.
        let pause_frames = pause_frames_for(sample_rate, 200);
        let longest_delivered = longest_internal_zero_run(&prepared.audio.samples);
        assert!(
            longest_delivered >= pause_frames,
            "delivered PCM must contain an internal silence run >= 200 ms, longest {longest_delivered}"
        );
        assert!(
            prepared.audio.samples.iter().any(|sample| *sample != 0.0),
            "delivered PCM must contain speech, not just silence"
        );

        // The cache file holds the same PCM, pause included.
        let stress = StructuredStress::new(text.to_string(), vec![]).unwrap();
        let (provider_text, _) = provider_and_insert_text(&snapshot.tts_provider, &stress);
        let settings = snapshot
            .tts_provider
            .piper_synthesis_settings()
            .expect("Piper provider exposes synthesis settings");
        let effects_fp =
            crate::history::compute_effects_fingerprint(&snapshot.audio_effects, &snapshot.dsp);
        let key = crate::history::build_piper_cache_key(
            &provider_text,
            &snapshot.provider,
            &snapshot.voice,
            effects_fp,
            settings.sentence_split,
            settings.pause_ms,
        );
        assert_eq!(key, prepared.cache_key, "pipeline key must be derivable");
        let cached = crate::history::read_audio_cache(&key).expect("cached PCM must be readable");
        assert_eq!(cached.frame_count(), prepared.audio.frame_count());
        assert_eq!(cached.sample_rate, sample_rate);
        let longest_cached = longest_internal_zero_run(&cached.samples);
        assert!(
            longest_cached >= pause_frames,
            "cached PCM must contain the same internal pause run, longest {longest_cached}"
        );
        assert!(
            cached.samples.iter().any(|sample| *sample != 0.0),
            "cached PCM must contain speech, not just silence"
        );
        // The saved WAV re-quantizes samples, so the cached copy matches the
        // delivered PCM within one quantization step rather than exactly.
        let max_abs_diff = prepared
            .audio
            .samples
            .iter()
            .zip(&cached.samples)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_abs_diff <= 2.0 / 32768.0,
            "cached PCM must match the delivered PCM within WAV quantization, max diff {max_abs_diff}"
        );
        eprintln!(
            "cache probe: delivered={} frames, longest delivered gap={longest_delivered}, longest cached gap={longest_cached}, max |delivered-cached| diff={max_abs_diff}",
            prepared.audio.frame_count()
        );

        // ── HIT: same PCM, zero inference ──
        let prepared_hit = prepare_speech(&snapshot, text, &cancel)
            .await
            .expect("hit run must return cached audio");
        assert!(prepared_hit.cache_hit, "second submission must hit");
        assert!(!prepared_hit.cache_saved);
        assert_eq!(
            prepared_hit.audio.frame_count(),
            prepared.audio.frame_count(),
            "hit returns the cached PCM unchanged"
        );
        // The hit audio is decoded from the very same cache file: identical
        // to the directly read copy, byte for byte.
        assert_eq!(
            prepared_hit.audio.samples, cached.samples,
            "hit PCM must be identical to the cached PCM"
        );
        let captured_all = diag_buf_string(&buf);
        // Restore the process defaults before asserting so a panic still
        // leaves the cache redirect untouched (the probe runs alone anyway).
        crate::history::init_audio_cache_dir(None);
        let _ = std::fs::remove_dir_all(&cache_dir);
        assert_eq!(
            captured_all.matches("stage=\"assembly_summary\"").count(),
            1,
            "the hit run must not assemble or infer anything:\n{captured_all}"
        );
        assert_eq!(
            captured_all.matches("stage=\"runtime_start\"").count(),
            1,
            "exactly one engine start (the miss); the hit must not start the engine:\n{captured_all}"
        );
        let hit_line = captured_all
            .lines()
            .find(|line| line.contains("outcome=\"hit\""))
            .expect("hit cache_lookup captured");
        assert!(
            hit_line.contains("inference_skipped=true"),
            "hit line must show skipped inference: {hit_line}"
        );

        // Save the counts-only trace and brief metrics when an output dir is
        // provided (same fixture pattern as the runtime probe).
        if let Ok(out_dir) = std::env::var("TTSBARD_PIPER_PROBE_OUTPUT_DIR") {
            std::fs::create_dir_all(&out_dir).expect("probe output dir must be creatable");
            std::fs::write(
                std::path::Path::new(&out_dir).join("cache-probe-diag-trace.log"),
                captured_all.as_bytes(),
            )
            .expect("trace artifact must be writable");
            let metrics = format!(
                "miss: cache_hit={} cache_saved={} frames={} sample_rate={} longest_gap={longest_delivered}\n\
                 cached: frames={} longest_gap={longest_cached} max_diff_delivered={max_abs_diff}\n\
                 hit: cache_hit={} frames={}\n",
                prepared.cache_hit,
                prepared.cache_saved,
                prepared.audio.frame_count(),
                prepared.audio.sample_rate,
                cached.frame_count(),
                prepared_hit.cache_hit,
                prepared_hit.audio.frame_count(),
            );
            std::fs::write(
                std::path::Path::new(&out_dir).join("cache-probe-metrics.txt"),
                metrics,
            )
            .expect("metrics artifact must be writable");
            eprintln!("cache probe artifacts written to {out_dir}");
        }
    }

    /// Longest internal (non-tail) exact-zero run in frames (TASK-147 probe).
    fn longest_internal_zero_run(samples: &[f32]) -> usize {
        let Some(speech_end) = samples.iter().rposition(|sample| *sample != 0.0) else {
            return samples.len();
        };
        let mut longest = 0usize;
        let mut current = 0usize;
        for sample in &samples[..speech_end] {
            if *sample == 0.0 {
                current += 1;
                longest = longest.max(current);
            } else {
                current = 0;
            }
        }
        longest
    }

    /// Rounded pause frame count (mirrors the runtime's own rounding).
    fn pause_frames_for(sample_rate: u32, pause_ms: u32) -> usize {
        (f64::from(sample_rate) * f64::from(pause_ms) / 1000.0).round() as usize
    }

    /// Editor delivery preserves prefix parsing and prefix removal.
    #[test]
    fn editor_delivery_parses_and_strips_prefix() {
        let both = make_snapshot(true, true, false);
        assert_eq!(resolve_speech_content(&both, "!!hello").unwrap(), "hello");

        let skip_twitch = make_snapshot(true, false, false);
        assert_eq!(
            resolve_speech_content(&skip_twitch, "!hello").unwrap(),
            "hello"
        );

        let everywhere = make_snapshot(false, false, false);
        assert_eq!(
            resolve_speech_content(&everywhere, "hello").unwrap(),
            "hello"
        );
    }

    /// Editor delivery keeps its prefix mismatch protection intact.
    #[test]
    fn editor_delivery_preserves_prefix_mismatch_protection() {
        let snapshot = make_snapshot(true, false, false);
        let err = resolve_speech_content(&snapshot, "hello").unwrap_err();
        assert!(
            err.contains("prefix flags mismatch"),
            "expected prefix mismatch error, got: {err}"
        );
    }

    /// External audio-only treats the complete string as content; a leading `!`
    /// is literal text and is neither stripped nor interpreted as a route.
    #[test]
    fn audio_only_delivery_treats_full_string_as_content() {
        let mut snapshot = make_snapshot(false, false, false);
        snapshot.source = SubmissionSource::Server;
        snapshot.delivery = DeliveryPolicy::AudioOnly;

        assert_eq!(
            resolve_speech_content(&snapshot, "!!hello").unwrap(),
            "!!hello"
        );
        assert_eq!(
            resolve_speech_content(&snapshot, "!hello").unwrap(),
            "!hello"
        );
        assert_eq!(resolve_speech_content(&snapshot, "hello").unwrap(), "hello");
    }

    // ── External delivery representation tests ──

    /// Build a preprocessor from explicit replacement and username pairs.
    ///
    /// `ReplacementList` is re-exported to the crate only under `#[cfg(test)]`,
    /// so the test names it explicitly and mutates it via its public methods.
    fn make_preprocessor(
        replacements: &[(&str, &str)],
        usernames: &[(&str, &str)],
    ) -> crate::preprocessor::TextPreprocessor {
        let mut list: crate::preprocessor::ReplacementList = Default::default();
        for (key, value) in replacements {
            list.add_replacement(key.to_string(), value.to_string());
        }
        for (key, value) in usernames {
            list.add_username(key.to_string(), value.to_string());
        }
        crate::preprocessor::TextPreprocessor::new(list)
    }

    fn snapshot_with_preprocessor(
        skip_twitch: bool,
        skip_webview: bool,
        ai_enabled: bool,
        preprocessor: crate::preprocessor::TextPreprocessor,
    ) -> Snapshot {
        let mut snapshot = make_snapshot(skip_twitch, skip_webview, ai_enabled);
        snapshot.preprocessor = Some(preprocessor);
        snapshot
    }

    /// Replacement substitutions and username substitutions reach delivery text.
    #[test]
    fn delivery_text_applies_replacements_and_usernames() {
        let snapshot = snapshot_with_preprocessor(
            false,
            false,
            false,
            make_preprocessor(&[("fruit", "яблок")], &[("john", "Джон")]),
        );

        let delivery = resolve_delivery_text(&snapshot, r"У меня \fruit от %john").unwrap();
        assert_eq!(delivery, "У меня яблок от Джон");
    }

    /// Digits remain digits in external delivery while the TTS representation
    /// still converts them.
    #[test]
    fn delivery_text_keeps_digits_while_tts_converts() {
        let preprocessor = make_preprocessor(&[("fruit", "яблок")], &[]);
        let snapshot = snapshot_with_preprocessor(false, false, false, preprocessor.clone());

        let input = r"У меня 5 \fruit";
        let delivery = resolve_delivery_text(&snapshot, input).unwrap();
        assert_eq!(delivery, "У меня 5 яблок");
        assert!(
            delivery.contains('5'),
            "digits must stay in delivery: {delivery}"
        );
        assert!(!delivery.contains("пять"));

        let tts = preprocess_text_with_preprocessor(input, Some(&preprocessor), true, "ru");
        assert_eq!(tts, "У меня пять яблок");
        assert!(!tts.contains('5'));
    }

    /// A replacement value containing digits retains those digits in external
    /// delivery.
    #[test]
    fn delivery_text_preserves_digits_inside_replacements() {
        let preprocessor = make_preprocessor(&[("count", "5")], &[]);
        let snapshot = snapshot_with_preprocessor(false, false, false, preprocessor.clone());

        let delivery = resolve_delivery_text(&snapshot, r"\count яблок").unwrap();
        assert_eq!(delivery, "5 яблок");

        let tts =
            preprocess_text_with_preprocessor(r"\count яблок", Some(&preprocessor), true, "ru");
        assert_eq!(tts, "пять яблок");
    }

    /// Snapshot-driven TTS text converts numbers or preserves digit-producing
    /// replacements according to the captured setting.
    #[test]
    fn tts_text_number_conversion_follows_snapshot() {
        let preprocessor = make_preprocessor(&[("count", "5")], &[]);
        let mut snapshot = snapshot_with_preprocessor(false, false, false, preprocessor);

        let (delivery, tts) = resolve_tts_text(&snapshot, r"\count яблок").unwrap();
        assert_eq!(delivery, "5 яблок");
        assert_eq!(tts, "пять яблок");

        snapshot.number_conversion_enabled = false;
        let (delivery, tts) = resolve_tts_text(&snapshot, r"\count яблок").unwrap();
        assert_eq!(delivery, "5 яблок");
        assert_eq!(
            tts, "5 яблок",
            "disabled conversion must keep digits from replacements"
        );
    }

    /// A queued snapshot keeps its captured conversion choice even if the
    /// source snapshot's setting changes afterwards.
    #[test]
    fn tts_text_uses_captured_number_conversion_choice() {
        let preprocessor = make_preprocessor(&[("count", "5")], &[]);
        let mut snapshot = snapshot_with_preprocessor(false, false, false, preprocessor);
        snapshot.number_conversion_enabled = false;
        let queued = snapshot.clone();

        snapshot.number_conversion_enabled = true;

        let (_, tts) = resolve_tts_text(&queued, r"\count яблок").unwrap();
        assert_eq!(tts, "5 яблок");
        let (_, tts) = resolve_tts_text(&snapshot, r"\count яблок").unwrap();
        assert_eq!(tts, "пять яблок");
    }

    /// Snapshot-driven TTS text converts numbers to English words for an
    /// English UI language (including regional tags) while the external
    /// delivery text keeps digits.
    #[test]
    fn tts_text_conversion_follows_english_ui_language() {
        let preprocessor = make_preprocessor(&[("count", "5")], &[]);

        for tag in ["en", "en-GB", "EN"] {
            let mut snapshot =
                snapshot_with_preprocessor(false, false, false, preprocessor.clone());
            snapshot.ui_language = tag.into();

            let (delivery, tts) = resolve_tts_text(&snapshot, r"\count apples").unwrap();
            assert_eq!(delivery, "5 apples", "delivery keeps digits for {tag}");
            assert_eq!(tts, "five apples", "tts text must convert for {tag}");
        }
    }

    /// An unsupported UI language keeps digits unchanged even with conversion
    /// enabled: no silent fallback to Russian or English.
    #[test]
    fn tts_text_unsupported_ui_language_keeps_digits() {
        let preprocessor = make_preprocessor(&[("count", "5")], &[]);

        for tag in ["pt-BR", "de", ""] {
            let mut snapshot =
                snapshot_with_preprocessor(false, false, false, preprocessor.clone());
            snapshot.ui_language = tag.into();

            let (_, tts) = resolve_tts_text(&snapshot, r"\count apples").unwrap();
            assert_eq!(
                tts, "5 apples",
                "unsupported language {tag:?} must keep digits in tts text"
            );
        }
    }

    /// A queued snapshot keeps its captured UI language even if the source
    /// snapshot's language changes afterwards.
    #[test]
    fn tts_text_uses_captured_ui_language() {
        let mut snapshot = make_snapshot(false, false, false);
        snapshot.ui_language = "en".into();
        let queued = snapshot.clone();

        snapshot.ui_language = "ru".into();

        let (_, tts) = resolve_tts_text(&queued, "5 apples").unwrap();
        assert_eq!(
            tts, "five apples",
            "queued snapshot must retain the language captured at submit time"
        );
        let (_, tts) = resolve_tts_text(&snapshot, "5 яблок").unwrap();
        assert_eq!(tts, "пять яблок");
    }

    /// Incoming-server and OCR preparation: the snapshot-driven TTS text
    /// follows the captured UI language (English on/off, unsupported
    /// languages unchanged) while the external delivery text keeps digits and
    /// the existing routing behavior — an incoming leading `!` stays literal
    /// in both representations.
    #[test]
    fn incoming_and_ocr_preparation_follow_captured_language() {
        let preprocessor = make_preprocessor(&[("count", "5")], &[]);

        for source in [SubmissionSource::Server, SubmissionSource::Ocr] {
            // Conversion enabled: English interface converts, an unsupported
            // interface language keeps digits. `DeliveryPolicy::incoming` is
            // the policy `accept_external_text` submits with, so the leading
            // `!` is literal content and must never be stripped.
            for (tag, expected_tts) in [("en", "!!five apples"), ("pt-BR", "!!5 apples")] {
                let mut snapshot =
                    snapshot_with_preprocessor(false, false, false, preprocessor.clone());
                snapshot.source = source;
                snapshot.delivery = DeliveryPolicy::incoming(true, true);
                snapshot.ui_language = tag.into();

                let (delivery, tts) = resolve_tts_text(&snapshot, r"!!\count apples").unwrap();
                assert_eq!(
                    delivery, "!!5 apples",
                    "delivery keeps digits and the literal prefix for {source:?}/{tag}"
                );
                assert_eq!(
                    tts, expected_tts,
                    "tts text must follow the captured language for {source:?}/{tag}"
                );
            }

            // Conversion disabled: even an English interface keeps digits.
            let mut snapshot =
                snapshot_with_preprocessor(false, false, false, preprocessor.clone());
            snapshot.source = source;
            snapshot.delivery = DeliveryPolicy::incoming(true, true);
            snapshot.ui_language = "en".into();
            snapshot.number_conversion_enabled = false;

            let (delivery, tts) = resolve_tts_text(&snapshot, r"!!\count apples").unwrap();
            assert_eq!(delivery, "!!5 apples");
            assert_eq!(
                tts, "!!5 apples",
                "disabled conversion must keep digits for {source:?}"
            );
        }
    }

    /// The legacy preprocessing helper applies replacements in both modes but
    /// converts digits only when the captured setting allows it.
    #[test]
    fn legacy_preprocess_respects_number_conversion_setting() {
        let preprocessor = make_preprocessor(&[("count", "5")], &[]);

        assert_eq!(
            preprocess_text_with_preprocessor(r"\count яблок", Some(&preprocessor), true, "ru"),
            "пять яблок"
        );
        assert_eq!(
            preprocess_text_with_preprocessor(r"\count яблок", Some(&preprocessor), false, "ru"),
            "5 яблок"
        );
    }

    /// The legacy preprocessing helper follows the UI language: English
    /// interface converts to English words, an unsupported interface language
    /// keeps digits even with conversion enabled.
    #[test]
    fn legacy_preprocess_follows_ui_language() {
        let preprocessor = make_preprocessor(&[("count", "5")], &[]);

        assert_eq!(
            preprocess_text_with_preprocessor(r"\count apples", Some(&preprocessor), true, "en"),
            "five apples"
        );
        assert_eq!(
            preprocess_text_with_preprocessor(r"\count apples", Some(&preprocessor), true, "en-GB"),
            "five apples"
        );
        assert_eq!(
            preprocess_text_with_preprocessor(r"\count apples", Some(&preprocessor), true, "pt-BR"),
            "5 apples"
        );
    }

    /// Delivery text is built before AI correction and stress markup: an
    /// AI-enabled snapshot changes nothing and no provider stress rendering
    /// (combining acute) leaks into the delivered text.
    #[test]
    fn delivery_text_excludes_ai_and_stress_markup() {
        let snapshot = snapshot_with_preprocessor(
            false,
            false,
            true,
            make_preprocessor(&[("fruit", "яблок")], &[]),
        );

        let delivery = resolve_delivery_text(&snapshot, r"\fruit зам+ок").unwrap();
        assert_eq!(delivery, "яблок зам+ок");
        assert!(
            !delivery.contains('\u{0301}'),
            "provider stress markup leaked into delivery: {delivery}"
        );

        let stress = native_stress(None, "зам+ок").expect("stress builds");
        assert_eq!(stress.original, "замок");
    }

    /// Route-prefix stripping remains intact for external delivery, and an
    /// incoming leading `!` stays literal.
    #[test]
    fn delivery_text_preserves_route_prefix_behavior() {
        let preprocessor = make_preprocessor(&[("fruit", "яблок")], &[]);

        let both = snapshot_with_preprocessor(true, true, false, preprocessor.clone());
        assert_eq!(resolve_delivery_text(&both, r"!!\fruit").unwrap(), "яблок");

        let skip_twitch = snapshot_with_preprocessor(true, false, false, preprocessor.clone());
        assert_eq!(
            resolve_delivery_text(&skip_twitch, r"!\fruit").unwrap(),
            "яблок"
        );

        let mut incoming = snapshot_with_preprocessor(false, false, false, preprocessor.clone());
        incoming.source = SubmissionSource::Server;
        incoming.delivery = DeliveryPolicy::AudioOnly;
        assert_eq!(
            resolve_delivery_text(&incoming, r"!\fruit").unwrap(),
            "!яблок"
        );
    }

    /// ai_correct_text_with_settings with ai_enabled=false returns unchanged text.
    #[tokio::test]
    async fn ai_disabled_helper_returns_unchanged_text() {
        let result = ai_correct_text_with_settings(
            "hello world",
            false,
            &crate::config::AiSettings::default(),
            &crate::config::NetworkSettings::default(),
        )
        .await
        .expect("AI-disabled helper should never fail");
        assert_eq!(result, "hello world");
    }

    fn make_audio_settings(speaker_enabled: bool, mic_device: Option<&str>) -> AudioSettings {
        AudioSettings {
            output_format: crate::config::AudioOutputFormat::Default,
            speaker_enabled,
            speaker_device: None,
            speaker_volume: 80,
            virtual_mic_device: mic_device.map(str::to_string),
            virtual_mic_enabled: true,
            virtual_mic_volume: 60,
            vban: VbanSettings::default(),
        }
    }

    #[test]
    fn output_configs_both_enabled() {
        let audio = make_audio_settings(true, Some("mic1"));
        let effects = AudioEffectsSettings::default();
        let (speaker, mic) = compute_output_configs(&audio, &effects);

        assert_eq!(speaker.as_ref().map(|config| config.volume), Some(0.8));
        assert_eq!(
            mic.as_ref().and_then(|config| config.device_id.as_deref()),
            Some("mic1")
        );
        assert_eq!(mic.as_ref().map(|config| config.volume), Some(0.6));
    }

    #[test]
    fn output_configs_speaker_only() {
        let audio = make_audio_settings(true, None);
        let (speaker, mic) = compute_output_configs(&audio, &AudioEffectsSettings::default());

        assert!(speaker.is_some());
        assert!(mic.is_none());
    }

    #[test]
    fn output_configs_mic_only() {
        let audio = make_audio_settings(false, Some("mic1"));
        let (speaker, mic) = compute_output_configs(&audio, &AudioEffectsSettings::default());

        assert!(speaker.is_none());
        assert!(mic.is_some());
    }

    #[test]
    fn output_configs_both_disabled() {
        let audio = make_audio_settings(false, None);
        let (speaker, mic) = compute_output_configs(&audio, &AudioEffectsSettings::default());

        assert!(speaker.is_none());
        assert!(mic.is_none());
    }

    /// ROADMAP-142: выключенный переключатель убирает микрофонный выход,
    /// но сохранённое устройство и настройки спикера не трогаются.
    #[test]
    fn output_configs_mic_toggle_gates_mic_output_only() {
        let mut audio = make_audio_settings(true, Some("mic1"));
        audio.virtual_mic_enabled = false;
        let (speaker, mic) = compute_output_configs(&audio, &AudioEffectsSettings::default());

        assert!(speaker.is_some(), "speaker must ignore the mic toggle");
        assert!(mic.is_none(), "disabled toggle must drop the mic output");
        assert_eq!(
            audio.virtual_mic_device.as_deref(),
            Some("mic1"),
            "toggling must keep the selected device"
        );
    }

    /// Regression (review 2026-11-19): кандидат микрофона для очереди речи
    /// существует и при выключенном на момент постановки переключателе —
    /// с сохранённым устройством и DSP-gain; живой гейт mic_start_allowed
    /// решает на фактическом старте. Без устройства кандидата нет, а для
    /// включённого пути кандидат идентичен гейт-конфигурации
    /// compute_output_configs (замена в worker ничего не меняет).
    #[test]
    fn candidate_mic_config_keeps_device_and_gain_regardless_of_toggle() {
        let effects = AudioEffectsSettings {
            enabled: true,
            volume: 50,
            ..Default::default()
        };
        let gain = speech_dsp_gain(&effects);
        let expected_volume = 0.6 * (50.0f32 / 100.0);

        let mut audio = make_audio_settings(true, Some("mic1"));
        audio.virtual_mic_enabled = false;
        let candidate = candidate_mic_config(&audio, gain);
        assert_eq!(
            candidate
                .as_ref()
                .and_then(|config| config.device_id.as_deref()),
            Some("mic1"),
            "queued-disabled speech must keep an eligible mic candidate"
        );
        let candidate_volume = candidate
            .as_ref()
            .map(|config| config.volume)
            .unwrap_or(0.0);
        assert!(
            (candidate_volume - expected_volume).abs() < 0.0001,
            "candidate must carry the captured DSP gain"
        );

        // Включённый путь: кандидат совпадает с гейт-конфигурацией.
        audio.virtual_mic_enabled = true;
        let (_, mic_gated) = compute_output_configs(&audio, &effects);
        let candidate_enabled = candidate_mic_config(&audio, gain);
        assert_eq!(
            mic_gated
                .as_ref()
                .and_then(|config| config.device_id.as_deref()),
            candidate_enabled
                .as_ref()
                .and_then(|config| config.device_id.as_deref()),
            "enabled path must keep the same device as the candidate"
        );
        let gated_volume = mic_gated
            .as_ref()
            .map(|config| config.volume)
            .unwrap_or(0.0);
        let enabled_candidate_volume = candidate_enabled
            .as_ref()
            .map(|config| config.volume)
            .unwrap_or(0.0);
        assert!((gated_volume - enabled_candidate_volume).abs() < 0.0001);
        assert!((gated_volume - expected_volume).abs() < 0.0001);

        // No device => no mic даже для кандидата.
        assert!(candidate_mic_config(&make_audio_settings(true, None), gain).is_none());
    }

    #[test]
    fn output_configs_apply_effects_volume_factor() {
        let audio = make_audio_settings(true, Some("mic1"));
        let effects = AudioEffectsSettings {
            enabled: true,
            volume: 50,
            ..Default::default()
        };
        let (speaker, _) = compute_output_configs(&audio, &effects);
        let expected = 0.8 * (50.0f32 / 100.0);

        assert!((speaker.unwrap().volume - expected).abs() < 0.0001);
    }

    // ── VBAN speech gain (ROADMAP-138) ──

    #[test]
    fn speech_dsp_gain_is_one_without_effects() {
        let effects = AudioEffectsSettings::default();
        assert!((speech_dsp_gain(&effects) - 1.0).abs() < 0.0001);
    }

    #[test]
    fn speech_dsp_gain_follows_effects_volume() {
        let effects = AudioEffectsSettings {
            enabled: true,
            volume: 150,
            ..Default::default()
        };
        assert!((speech_dsp_gain(&effects) - 1.5).abs() < 0.0001);
    }

    // ── Snapshot identity / cache key separation tests ──

    #[test]
    fn cache_key_differs_for_openai_voices_same_text() {
        let fp = crate::history::compute_effects_fingerprint(
            &crate::config::AudioEffectsSettings::default(),
            &crate::config::DspSettings::default(),
        );
        let key_alloy = crate::history::build_cache_key("hello world", "openai", "alloy", fp);
        let key_echo = crate::history::build_cache_key("hello world", "openai", "echo", fp);
        assert_ne!(key_alloy, key_echo);
    }

    #[test]
    fn cache_key_differs_for_fish_reference_ids_same_text() {
        let fp = crate::history::compute_effects_fingerprint(
            &crate::config::AudioEffectsSettings::default(),
            &crate::config::DspSettings::default(),
        );
        let key_a = crate::history::build_cache_key("hello world", "fish", "ref-aaa", fp);
        let key_b = crate::history::build_cache_key("hello world", "fish", "ref-bbb", fp);
        assert_ne!(key_a, key_b);
    }

    #[test]
    fn snapshot_identity_reflects_provider_voice_not_registry_id() {
        use crate::config::{
            AiSettings, AudioEffectsSettings, AudioSettings, DspSettings, NetworkSettings,
        };

        let mut alloy_tts = crate::tts::openai::OpenAiTts::new("sk-test".into());
        alloy_tts.set_voice("alloy".to_string());
        let snapshot_alloy = Snapshot {
            provider: "openai".into(),
            voice: alloy_tts.voice().to_string(),
            source: SubmissionSource::Editor,
            delivery: DeliveryPolicy::editor(false, false),
            ai_enabled: false,
            number_conversion_enabled: true,
            ui_language: "ru".into(),
            audio_effects: AudioEffectsSettings::default(),
            dsp: DspSettings::default(),
            audio: AudioSettings::default(),
            ai: AiSettings::default(),
            tts_provider: crate::tts::TtsProvider::OpenAi(alloy_tts),
            fallback: None,
            preprocessor: None,
            network_settings: NetworkSettings::default(),
            accentor_runtime: None,
        };

        let mut echo_tts = crate::tts::openai::OpenAiTts::new("sk-test".into());
        echo_tts.set_voice("echo".to_string());
        let snapshot_echo = Snapshot {
            provider: "openai".into(),
            voice: echo_tts.voice().to_string(),
            source: SubmissionSource::Editor,
            delivery: DeliveryPolicy::editor(false, false),
            ai_enabled: false,
            number_conversion_enabled: true,
            ui_language: "ru".into(),
            audio_effects: AudioEffectsSettings::default(),
            dsp: DspSettings::default(),
            audio: AudioSettings::default(),
            ai: AiSettings::default(),
            tts_provider: crate::tts::TtsProvider::OpenAi(echo_tts),
            fallback: None,
            preprocessor: None,
            network_settings: NetworkSettings::default(),
            accentor_runtime: None,
        };

        assert_ne!(snapshot_alloy.voice, snapshot_echo.voice);
        assert_ne!(snapshot_alloy.provider, "openai-entry-id");
        assert_ne!(snapshot_echo.provider, "openai-entry-id");
        assert_eq!(snapshot_alloy.voice, "alloy");
        assert_eq!(snapshot_echo.voice, "echo");
    }

    #[test]
    fn snapshot_identity_distinct_cache_for_same_text_different_openai() {
        let fp = crate::history::compute_effects_fingerprint(
            &crate::config::AudioEffectsSettings::default(),
            &crate::config::DspSettings::default(),
        );
        let text = "the quick brown fox";
        let key_alloy = crate::history::build_cache_key(text, "openai", "alloy", fp);
        let key_echo = crate::history::build_cache_key(text, "openai", "echo", fp);
        let key_fable = crate::history::build_cache_key(text, "openai", "fable", fp);
        assert_ne!(key_alloy, key_echo);
        assert_ne!(key_alloy, key_fable);
        assert_ne!(key_echo, key_fable);
    }

    // ── Blocking boundary seam tests ──

    /// A control future must keep running while a deliberately delayed blocking
    /// stage is executing (the blocking stage runs off the async worker thread).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn control_future_runs_during_delayed_blocking_stage() {
        use std::time::{Duration, Instant};

        let blocking = spawn_blocking_prepare(move || -> Result<i32, String> {
            std::thread::sleep(Duration::from_millis(200));
            Ok(42)
        });

        // Control future: a short sleep that must complete while the blocking
        // task is still running (200ms). If the blocking stage stalled the async
        // worker, this sleep would take ~200ms, not ~50ms.
        let start = Instant::now();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let control_elapsed = start.elapsed();
        assert!(
            control_elapsed < Duration::from_millis(150),
            "control future was stalled by the blocking stage (took {:?})",
            control_elapsed
        );

        let value = blocking.await.expect("blocking stage result");
        assert_eq!(value, 42);
    }

    /// A panicking blocking stage surfaces as a preparation error (JoinError).
    #[tokio::test]
    async fn blocking_stage_panic_maps_to_speech_error() {
        let result: Result<i32, String> = spawn_blocking_prepare(move || -> Result<i32, String> {
            panic!("intentional panic in blocking stage");
        })
        .await;

        let err = result.expect_err("panicking blocking stage must surface an error");
        assert!(err.contains("panicked"), "unexpected error: {err}");
    }

    /// Cancellation must win over a delayed blocking stage without waiting for it,
    /// mirroring the speech worker's shutdown observation during preparation.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_wins_over_delayed_blocking_stage() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let cancel = tokio_util::sync::CancellationToken::new();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        let blocking = tokio::spawn(async move {
            spawn_blocking_prepare(move || -> Result<(), String> {
                started_tx.send(()).ok();
                // Simulate a long blocking stage until the test releases it.
                let _ = release_rx.recv();
                Ok(())
            })
            .await
        });

        tokio::task::spawn_blocking(move || started_rx.recv())
            .await
            .expect("start observer must not panic")
            .expect("blocking stage should start");

        let cancel_task = {
            let cancel = cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                cancel.cancel();
            })
        };

        let start = Instant::now();
        let outcome = tokio::select! {
            result = blocking => Some(result),
            _ = cancel.cancelled() => None,
        };

        assert!(
            outcome.is_none(),
            "cancellation should win over the blocking stage"
        );
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "cancellation should not wait for the blocking stage (took {:?})",
            start.elapsed()
        );

        // Release the detached blocking task so it can finish cleanly.
        release_tx.send(()).ok();
        cancel_task.await.expect("cancel task");
    }

    /// Inner cache-miss errors surface through the blocking seam, not a JoinError.
    #[tokio::test]
    async fn cache_read_blocking_surfaces_cache_miss() {
        let missing = uuid::Uuid::new_v4().to_string();
        let err = read_cache_blocking(missing)
            .await
            .expect_err("missing cache key must error");
        assert!(err.contains("CacheMiss"), "unexpected error: {err}");
    }

    // ── Stress adapter boundary tests ──

    fn openai_provider() -> TtsProvider {
        TtsProvider::OpenAi(crate::tts::openai::OpenAiTts::new("sk-test".into()))
    }

    fn silero_provider() -> TtsProvider {
        TtsProvider::Silero(crate::tts::silero::SileroTts::new())
    }

    fn local_provider() -> TtsProvider {
        TtsProvider::Local(crate::tts::local_http_server::LocalHttpServerTts::new())
    }

    fn fish_provider() -> TtsProvider {
        TtsProvider::Fish(crate::tts::fish::FishTts::new("sk-test".into()))
    }

    fn piper_provider() -> TtsProvider {
        TtsProvider::Piper(std::sync::Arc::new(
            crate::tts::piper::runtime::LocalModelTts::new(
                "/dummy/model.onnx",
                "/dummy/model.onnx.json",
            ),
        ))
    }

    fn all_providers() -> Vec<TtsProvider> {
        vec![
            openai_provider(),
            silero_provider(),
            local_provider(),
            fish_provider(),
            piper_provider(),
        ]
    }

    #[test]
    fn stress_adapter_maps_each_provider_exactly() {
        assert_eq!(
            provider_to_stress_adapter(&openai_provider()),
            ProviderStressAdapter::PlainText
        );
        assert_eq!(
            provider_to_stress_adapter(&silero_provider()),
            ProviderStressAdapter::Silero
        );
        assert_eq!(
            provider_to_stress_adapter(&local_provider()),
            ProviderStressAdapter::PlainText
        );
        assert_eq!(
            provider_to_stress_adapter(&fish_provider()),
            ProviderStressAdapter::PlainText
        );
        assert_eq!(
            provider_to_stress_adapter(&piper_provider()),
            ProviderStressAdapter::Piper
        );
    }

    /// Empty annotations must pass validation and preserve the text for every
    /// provider variant (no accentor runtime attached yet).
    #[test]
    fn empty_annotations_preserve_text_for_all_providers() {
        let text = "привет мир".to_string();
        for provider in all_providers() {
            let stress = StructuredStress::new(text.clone(), vec![])
                .expect("empty annotations must pass validation");
            let adapted = adapt_structured_stress(&provider, &stress);
            assert_eq!(adapted, text);
        }
    }

    /// Silero adaptation inserts `+` before the stressed vowel through the helper.
    #[test]
    fn silero_helper_adapts_annotated_text() {
        use crate::stress::annotations::StressAnnotation;
        let stress = StructuredStress::new(
            "привет".to_string(),
            vec![StressAnnotation {
                word_start: 0,
                word_end: 12,
                stressed_vowel: 8,
            }],
        )
        .expect("valid annotation");
        assert_eq!(
            adapt_structured_stress(&silero_provider(), &stress),
            "прив+ет"
        );
    }

    /// The insert text handed to labels and external routing is the marker-free
    /// `StructuredStress.original`, not the provider-rendered base.
    #[test]
    fn insert_text_is_clean_original_for_silero() {
        let stress = native_stress(None, "зам+ок и м+ука").expect("stress builds");
        let (provider_text, insert_text) = provider_and_insert_text(&silero_provider(), &stress);
        assert_eq!(provider_text, "зам+ок и м+ука");
        assert_eq!(insert_text, "замок и мука");
        assert!(!insert_text.contains('+'));
        assert!(!insert_text.contains('\u{0301}'));
    }

    /// Cache key is derived from `provider_text` (with markers), so it differs
    /// from the clean insert text and re-uses cached audio only on an exact
    /// provider-text match.
    #[test]
    fn cache_key_uses_provider_text_not_insert_text() {
        let stress = native_stress(None, "зам+ок").expect("stress builds");
        let (provider_text, insert_text) = provider_and_insert_text(&silero_provider(), &stress);
        assert_eq!(provider_text, "зам+ок");
        assert_eq!(insert_text, "замок");

        let fp = crate::history::compute_effects_fingerprint(
            &crate::config::AudioEffectsSettings::default(),
            &crate::config::DspSettings::default(),
        );
        let key_provider = crate::history::build_cache_key(&provider_text, "silero", "", fp);
        let key_insert = crate::history::build_cache_key(&insert_text, "silero", "", fp);
        assert_ne!(key_provider, key_insert);
    }

    /// `insert_text` is `StructuredStress.original`, so a `ё` render-base
    /// restoration never leaks into external routing or insertion.
    #[test]
    fn insert_text_uses_original_not_render_base() {
        use crate::stress::annotations::StressAnnotation;
        let stress = StructuredStress::with_render_base(
            "все".to_string(),
            "всё".to_string(),
            vec![StressAnnotation {
                word_start: 0,
                word_end: "все".len(),
                stressed_vowel: "вс".len(),
            }],
        )
        .expect("valid render-base stress");
        let (provider_text, insert_text) = provider_and_insert_text(&silero_provider(), &stress);
        assert_eq!(provider_text, "вс+ё");
        assert_eq!(insert_text, "все");
    }

    // ── Native accentor integration tests ──

    fn native_slot(pack_root: std::path::PathBuf) -> RuAccentRuntimeSlot {
        use crate::stress::packs::{RuAccentPackDescriptor, RuntimeCapability};
        let descriptor = RuAccentPackDescriptor {
            id: "com.example.pipeline".to_string(),
            display_name: "Pipeline".to_string(),
            runtime_version: "upstream".to_string(),
            pack_root,
            runtime_capability: RuntimeCapability::NativeTiny,
            omograph_model_id: "pipeline-model".to_string(),
        };
        RuAccentRuntimeSlot::new(descriptor)
    }

    fn empty_pack_root() -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ttsbard-tts-pipeline-accentor-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// No accentor slot: the text passes through unchanged for every provider.
    #[test]
    fn accentor_none_preserves_text() {
        let text = "привет мир".to_string();
        let stress = structured_stress_for_text(None, &text).expect("empty stress builds");
        assert!(stress.annotations.is_empty());
        for provider in all_providers() {
            assert_eq!(adapt_structured_stress(&provider, &stress), text);
        }
    }

    /// A non-loadable native pack is fail-open: the error is swallowed and the
    /// original text is synthesized unchanged.
    #[test]
    fn accentor_native_slot_error_is_fail_open() {
        let dir = empty_pack_root();
        let slot = native_slot(dir.clone());
        let text = "привет".to_string();
        let stress = structured_stress_for_text(Some(&slot), &text).expect("fail-open keeps text");
        assert!(stress.annotations.is_empty());
        assert_eq!(adapt_structured_stress(&silero_provider(), &stress), text);
        std::fs::remove_dir_all(&dir).ok();
    }

    // ── Shared native_stress pipeline tests ──

    /// With no slot present the pipeline is fail-open: manual markers are
    /// preserved and the rest of the text is retained unchanged.
    #[test]
    fn native_stress_absent_slot_preserves_manual_marks() {
        let stress = native_stress(None, "зам+ок и м+ука").expect("manual-only stress builds");
        assert_eq!(
            adapt_structured_stress(&silero_provider(), &stress),
            "зам+ок и м+ука"
        );
        assert_eq!(stress.original, "замок и мука");
    }

    /// Literal `+` that is not a Silero marker is never treated as stress.
    #[test]
    fn native_stress_keeps_literal_plus_without_slot() {
        let stress = native_stress(None, "C++ и з+амок").expect("literal plus is fine");
        assert_eq!(stress.original, "C++ и замок");
        assert_eq!(
            adapt_structured_stress(&silero_provider(), &stress),
            "C++ и з+амок"
        );
    }

    /// A non-loadable native pack is fail-open and still keeps manual markers
    /// (automatic annotation degrades to empty rather than failing synthesis).
    #[test]
    fn native_stress_manual_marks_win_over_failed_automatic() {
        let dir = empty_pack_root();
        let slot = native_slot(dir.clone());
        let stress = native_stress(Some(&slot), "зам+ок").expect("fail-open keeps manual marks");
        assert_eq!(
            adapt_structured_stress(&silero_provider(), &stress),
            "зам+ок"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Preview and synthesis must render equivalent Silero output through the
    /// same shared helper: both adapt the same `native_stress` result.
    #[test]
    fn native_stress_silero_output_matches_preview_rendering() {
        let stress = native_stress(None, "зам+ок и м+ука").expect("stress builds");
        let via_synthesis = adapt_structured_stress(&silero_provider(), &stress);
        let via_preview = ProviderStressAdapter::Silero.adapt(&stress);
        assert_eq!(via_synthesis, via_preview);
        assert_eq!(via_preview, "зам+ок и м+ука");
    }

    /// The strict preview path propagates an inference error instead of failing
    /// open with unchanged text.
    #[test]
    fn native_stress_strict_propagates_annotation_error() {
        let dir = empty_pack_root();
        let slot = native_slot(dir.clone());

        let err = native_stress_strict(&slot, "замок").unwrap_err();
        assert!(
            !err.contains('/') && !err.contains('\\'),
            "leaked path: {err}"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    // ── RUAccent lazy slot selection tests ──

    fn enable_homograph(state: &AppState, pack_id: Option<&str>) {
        use crate::config::HomographAccentorSettings;
        state.settings_cache.write().editor.homograph_accentor = HomographAccentorSettings {
            enabled: true,
            accentor_pack_id: pack_id.map(str::to_string),
            ..Default::default()
        };
    }

    fn select_homograph_disabled(state: &AppState, pack_id: Option<&str>) {
        use crate::config::HomographAccentorSettings;
        state.settings_cache.write().editor.homograph_accentor = HomographAccentorSettings {
            enabled: false,
            accentor_pack_id: pack_id.map(str::to_string),
            ..Default::default()
        };
    }

    #[test]
    fn selected_slot_none_when_layer_disabled() {
        let state = AppState::new();
        assert!(selected_ruaccent_runtime_slot(&state).is_none());
    }

    #[test]
    fn selected_slot_none_when_pack_id_missing() {
        let state = AppState::new();
        enable_homograph(&state, None);
        assert!(selected_ruaccent_runtime_slot(&state).is_none());
    }

    #[test]
    fn selected_slot_none_for_unknown_pack() {
        let state = AppState::new();
        enable_homograph(&state, Some("com.example.missing"));
        assert!(selected_ruaccent_runtime_slot(&state).is_none());
    }

    #[test]
    fn selected_slot_none_for_incomplete_pack() {
        use crate::stress::packs::test_util as tu;

        let state = AppState::new();
        let root = tu::unique_test_root("incomplete-selected");
        tu::write_incomplete_root(&root, &["legacy"]);
        state.refresh_ruaccent_packs(std::slice::from_ref(&root));

        enable_homograph(&state, Some("ruaccent.upstream.legacy"));
        assert!(selected_ruaccent_runtime_slot(&state).is_none());

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn selected_slot_returns_slot_for_complete_pack() {
        use crate::stress::packs::test_util as tu;
        use crate::stress::runtime::RuAccentRuntimeStatus;

        let state = AppState::new();
        let root = tu::unique_test_root("complete-selected");
        tu::write_upstream_pack(&root, &["tiny"]);
        state.refresh_ruaccent_packs(std::slice::from_ref(&root));

        enable_homograph(&state, Some("ruaccent.upstream.tiny"));
        assert!(selected_ruaccent_runtime_slot(&state).is_none());

        state
            .get_ruaccent_runtime_slot("ruaccent.upstream.tiny")
            .expect("slot exists")
            .mark_ready();
        let slot = selected_ruaccent_runtime_slot(&state).expect("complete pack slot selected");
        assert_eq!(slot.descriptor().id, "ruaccent.upstream.tiny");
        assert_eq!(slot.status(), RuAccentRuntimeStatus::Ready);

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn selected_slot_none_when_not_ready() {
        use crate::stress::packs::test_util as tu;

        let state = AppState::new();
        let root = tu::unique_test_root("complete-selected-not-ready");
        tu::write_upstream_pack(&root, &["tiny"]);
        state.refresh_ruaccent_packs(std::slice::from_ref(&root));

        enable_homograph(&state, Some("ruaccent.upstream.tiny"));
        assert!(selected_ruaccent_runtime_slot(&state).is_none());

        std::fs::remove_dir_all(&root).ok();
    }

    // ── Preview resolver (ignores `enabled`) tests ──

    #[test]
    fn preview_slot_returns_slot_when_selected_and_disabled() {
        use crate::stress::packs::test_util as tu;

        let state = AppState::new();
        let root = tu::unique_test_root("complete-preview-disabled");
        tu::write_upstream_pack(&root, &["tiny"]);
        state.refresh_ruaccent_packs(std::slice::from_ref(&root));

        select_homograph_disabled(&state, Some("ruaccent.upstream.tiny"));
        assert!(preview_ruaccent_runtime_slot(&state).is_none());

        state
            .get_ruaccent_runtime_slot("ruaccent.upstream.tiny")
            .expect("slot exists")
            .mark_ready();
        let slot = preview_ruaccent_runtime_slot(&state)
            .expect("preview resolver must return a slot for a selected+disabled pack");
        assert_eq!(slot.descriptor().id, "ruaccent.upstream.tiny");

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn automatic_slot_none_when_selected_and_disabled() {
        use crate::stress::packs::test_util as tu;

        let state = AppState::new();
        let root = tu::unique_test_root("complete-auto-disabled");
        tu::write_upstream_pack(&root, &["tiny"]);
        state.refresh_ruaccent_packs(std::slice::from_ref(&root));

        select_homograph_disabled(&state, Some("ruaccent.upstream.tiny"));
        assert!(selected_ruaccent_runtime_slot(&state).is_none());

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn preview_slot_none_when_pack_id_missing() {
        let state = AppState::new();
        select_homograph_disabled(&state, None);
        assert!(preview_ruaccent_runtime_slot(&state).is_none());
    }

    #[test]
    fn preview_slot_none_for_unknown_pack() {
        let state = AppState::new();
        select_homograph_disabled(&state, Some("com.example.missing"));
        assert!(preview_ruaccent_runtime_slot(&state).is_none());
    }

    #[test]
    fn preview_slot_none_for_incomplete_pack() {
        use crate::stress::packs::test_util as tu;

        let state = AppState::new();
        let root = tu::unique_test_root("incomplete-preview-disabled");
        tu::write_incomplete_root(&root, &["legacy"]);
        state.refresh_ruaccent_packs(std::slice::from_ref(&root));

        select_homograph_disabled(&state, Some("ruaccent.upstream.legacy"));
        assert!(preview_ruaccent_runtime_slot(&state).is_none());

        std::fs::remove_dir_all(&root).ok();
    }

    // ── ROADMAP-147 review: mode timeout on both sides of the ordinary
    //    provider limit, late-result suppression, probe boundary ──

    /// One-shot HTTP server with independent header/body delays. Delayed
    /// headers cut a provider total-timeout during `send()`; delayed body
    /// (headers already sent) is cut by the fallback-mode tokio limit while
    /// the provider's ordinary 30s limit would still be waiting.
    fn spawn_delayed_http_server(
        headers_delay: std::time::Duration,
        body_delay: std::time::Duration,
        body: Vec<u8>,
    ) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            if !headers_delay.is_zero() {
                std::thread::sleep(headers_delay);
            }
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            );
            let _ = stream.flush();
            if !body_delay.is_zero() {
                std::thread::sleep(body_delay);
            }
            let chunk = format!("{:x}\r\n", body.len());
            let _ = stream.write_all(chunk.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.write_all(b"\r\n0\r\n\r\n");
            let _ = stream.flush();
        });
        format!("http://{addr}")
    }

    fn spawn_delayed_body_server(body_delay: std::time::Duration, body: Vec<u8>) -> String {
        spawn_delayed_http_server(std::time::Duration::ZERO, body_delay, body)
    }

    fn local_http_snapshot(server: &str, timeout_secs: Option<u64>) -> Snapshot {
        let mut local = crate::tts::local_http_server::LocalHttpServerTts::new();
        local.set_url(server.to_string());
        let local = match timeout_secs {
            Some(secs) => local.with_synthesis_timeout_secs(secs),
            None => local,
        };
        let mut snapshot = make_snapshot(false, false, false);
        snapshot.tts_provider = crate::tts::TtsProvider::Local(local);
        snapshot
    }

    /// Mode limit BELOW the ordinary provider limit (30s): a body that only
    /// arrives after 5s is cut by the 1s mode limit, and the late body can
    /// never produce a late winner playback (the attempt future is dropped).
    #[tokio::test(flavor = "current_thread")]
    async fn fallback_mode_timeout_cuts_a_slow_http_body() {
        let server =
            spawn_delayed_body_server(std::time::Duration::from_secs(5), b"not-audio".to_vec());
        let snapshot = local_http_snapshot(&server, None);

        let started = std::time::Instant::now();
        let result = prepare_speech_with_mode(
            &snapshot,
            "fallback mode timeout probe 0x7F3A уникальный",
            &CancellationToken::new(),
            crate::tts_fallback::SynthesisAttempt {
                timeout: Some(std::time::Duration::from_secs(1)),
                skip_synthesis: false,
            },
            None,
            None,
        )
        .await;
        let elapsed = started.elapsed();

        match result {
            PrimaryAttempt::SynthesisFailed(
                _stage,
                crate::tts_fallback::SynthesisFailure::Timeout { message },
            ) => {
                assert!(message.contains("fallback limit (1s)"), "{message}");
            }
            other => panic!("expected a mode timeout, got {other:?}"),
        }
        assert!(
            elapsed < std::time::Duration::from_secs(4),
            "the mode limit must cut the attempt long before the 5s body / 30s provider limit"
        );
    }

    /// Mode limit ABOVE the provider's own limit (1s): the attempt copy
    /// raises the internal limit, so the provider timeout must not cut the
    /// attempt — the mode timeout supersedes the internal one from above.
    #[tokio::test(flavor = "current_thread")]
    async fn mode_limit_supersedes_a_shorter_provider_limit() {
        // ROADMAP-147 review: the mode timeout sits ON TOP of the provider's
        // internal one in BOTH directions. With the provider's exact 1s
        // total-timeout (test-only setter; the production attempt copy only
        // raises) the attempt copy must RAISE it to the 10s mode limit, so
        // the provider timeout must NOT cut the attempt at 1s: the 5s-delayed
        // headers/body arrive, and the attempt only ends when the response
        // ends (decoded locally as unusable payload) — the mode limit itself
        // never fires because the attempt finished first.
        let server = spawn_delayed_http_server(
            std::time::Duration::from_secs(5),
            std::time::Duration::ZERO,
            b"not-audio".to_vec(),
        );
        let mut local = crate::tts::local_http_server::LocalHttpServerTts::new();
        local.set_url(server);
        let local = local.with_exact_timeout_secs(1);
        let mut snapshot = make_snapshot(false, false, false);
        snapshot.tts_provider = crate::tts::TtsProvider::Local(local);

        let started = std::time::Instant::now();
        let result = prepare_speech_with_mode(
            &snapshot,
            "provider timeout probe 0x7F3B уникальный",
            &CancellationToken::new(),
            crate::tts_fallback::SynthesisAttempt {
                timeout: Some(std::time::Duration::from_secs(10)),
                skip_synthesis: false,
            },
            None,
            None,
        )
        .await;
        let elapsed = started.elapsed();

        match result {
            // The 5s response arrived (not cut at 1s) and its non-base64 body
            // failed inside the provider — a provider-side failure, exactly
            // what an explicit failure should look like for the fallback.
            PrimaryAttempt::SynthesisFailed(
                _stage,
                crate::tts_fallback::SynthesisFailure::ProviderDown { message },
            ) => {
                assert!(
                    message.contains("decode"),
                    "the unusable payload must surface as a provider failure: {message}"
                );
            }
            other => panic!(
                "neither the 1s provider limit nor the 10s mode limit must cut a 5s response; got {other:?}"
            ),
        }
        assert!(
            elapsed >= std::time::Duration::from_secs(5),
            "the raised copy must not let the 1s provider limit cut the attempt (elapsed {elapsed:?})"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "the attempt must end with the 5s response, not the 10s mode limit (elapsed {elapsed:?})"
        );
    }

    /// The probe phase arms at the real synthesis boundary: a synthesis that
    /// reached the provider arms it, and the worker disarm resets it.
    /// Isolated cache dir: a successful preparation must not write into the
    /// real user cache.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "run alone: redirects the process-wide audio cache to an isolated temp dir"]
    async fn probe_signal_arms_at_the_synthesis_boundary_isolated() {
        let cache_dir = std::env::temp_dir().join(format!(
            "ttsbard-probe-boundary-cache-{}",
            std::process::id()
        ));
        crate::history::init_audio_cache_dir(Some(cache_dir.to_string_lossy().as_ref()));

        let pcm = AudioPcm::new(vec![0.0f32; 480], 22050, 1).expect("probe PCM is valid");
        let wav = crate::audio::effects::encode_wav(&pcm.samples, pcm.sample_rate, pcm.channels)
            .expect("encode probe WAV");
        use base64::Engine as _;
        let body = base64::engine::general_purpose::STANDARD.encode(&wav);
        let server = spawn_delayed_body_server(std::time::Duration::ZERO, body.into_bytes());
        let snapshot = local_http_snapshot(&server, None);

        let service = crate::tts_fallback::TtsFallbackService::new();
        let generation = service.config_generation();
        // Task 004: the worker's publish callback must fire exactly at the
        // synthesis boundary (cache miss → real probe start).
        let publish_flag = std::sync::atomic::AtomicBool::new(false);
        let prepared = match prepare_speech_with_mode(
            &snapshot,
            "probe boundary 0x7F3C уникальный",
            &CancellationToken::new(),
            crate::tts_fallback::SynthesisAttempt::default(),
            Some((&service, generation)),
            Some(&|| {
                publish_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }),
        )
        .await
        {
            PrimaryAttempt::Ready(prepared) => prepared,
            other => panic!("expected a prepared phrase, got {other:?}"),
        };
        assert!(!prepared.cache_hit, "the unique text must miss the cache");
        assert!(
            service.probe_in_flight(),
            "the synthesis-boundary signal must arm during synthesis"
        );
        assert!(
            publish_flag.load(std::sync::atomic::Ordering::SeqCst),
            "the publish callback must fire with the probe start"
        );
        // Worker disarm once the outcome is known.
        service.end_probe(generation);
        assert!(!service.probe_in_flight());

        crate::history::init_audio_cache_dir(None);
        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    /// A primary cache hit never arms the probe phase: cache use neither
    /// consumes the manual probe request nor confirms recovery.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "run alone: redirects the process-wide audio cache to an isolated temp dir"]
    async fn probe_signal_stays_pending_on_cache_hit_isolated() {
        let cache_dir =
            std::env::temp_dir().join(format!("ttsbard-probe-hit-cache-{}", std::process::id()));
        crate::history::init_audio_cache_dir(Some(cache_dir.to_string_lossy().as_ref()));

        let service = crate::tts_fallback::TtsFallbackService::new();
        let generation = service.config_generation();
        // A manual probe request is pending; a cache hit must keep it that
        // way (only a synthesis outcome consumes it, in the worker).
        service.request_probe();
        // The dummy server must never be reached: the text is seeded below.
        let snapshot = local_http_snapshot("http://127.0.0.1:1", None);

        let text = "probe cache hit 0x7F3D уникальный текст";
        let stress = StructuredStress::new(text.to_string(), vec![]).expect("plain stress");
        let (provider_text, _) = provider_and_insert_text(&snapshot.tts_provider, &stress);
        let effects_fp =
            crate::history::compute_effects_fingerprint(&snapshot.audio_effects, &snapshot.dsp);
        let cache_key =
            crate::history::build_cache_key(&provider_text, "local", &snapshot.voice, effects_fp);
        let seeded = AudioPcm::new(vec![0.25, -0.5, 0.75], 22050, 1).expect("seed PCM is valid");
        crate::history::save_audio_cache(&cache_key, &seeded).expect("seed write must succeed");

        let prepared = match prepare_speech_with_mode(
            &snapshot,
            text,
            &CancellationToken::new(),
            crate::tts_fallback::SynthesisAttempt {
                timeout: Some(std::time::Duration::from_secs(5)),
                skip_synthesis: false,
            },
            Some((&service, generation)),
            None,
        )
        .await
        {
            PrimaryAttempt::Ready(prepared) => prepared,
            other => panic!("expected a cache hit, got {other:?}"),
        };
        assert!(prepared.cache_hit, "the seeded entry must hit");
        assert!(
            !service.probe_in_flight(),
            "a cache hit must never report an in-flight probe"
        );
        assert!(
            service.probe_requested(),
            "the manual probe request must stay pending on a cache hit"
        );

        crate::history::init_audio_cache_dir(None);
        let _ = std::fs::remove_dir_all(&cache_dir);
    }
}

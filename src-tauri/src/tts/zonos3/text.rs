//! Russian text preparation for Zonos3 synthesis (task 014, contract §8.6).
//!
//! The payload handed to the engine follows the existing Bard rules: manual
//! Silero `+` markers are parsed into the provider-neutral stress contract,
//! the shared native accentor contributes automatic annotations, and a manual
//! marker owns its complete word (stress and `е`/`ё` spelling). The payload is
//! always marker-free — only [`PreparedText::text`] crosses the engine
//! boundary, exactly like `provider_and_insert_text` in the shared pipeline.
//!
//! Payload variants for the ROADMAP-155 listening study
//! (`E:/ModelHub/docs/research/zonos3-mini/roadmap.md`, step 2):
//!
//! * [`PreparedTextMode::Source`] — A: source text, markers stripped;
//! * [`PreparedTextMode::Yo`] — B: accentor `ё` restoration only, no marks;
//! * [`PreparedTextMode::ManualAcute`] — C: B plus manual U+0301 marks;
//! * [`PreparedTextMode::AutomaticAcute`] — D: B plus every stress mark
//!   (manual wins per word, automatic for the rest).
//!
//! Fixed rules of this module:
//!
//! * Numbers are never expanded here — the engine runs with
//!   [`ENGINE_TEXT_NORMALIZATION`] = `true` (contract §6), so each number is
//!   normalized exactly once. Re-running an already spoken phrase is safe.
//! * English and any non-Cyrillic text pass through unchanged.
//! * A combining acute (U+0301) is never stacked on `ё`/`Ё` («не ставить
//!   акут поверх ё») and never doubled on an already marked vowel, so feeding
//!   a prepared payload back through this module cannot accumulate marks.
//! * Automatic stress fails open: an accentor that is absent or not ready
//!   yields no annotations (logged), never a synthesis failure. Broken manual
//!   markup is a user-input error and surfaces as `zonos3.text_invalid`.
//!
//! [`DEFAULT_MODE`] is provisional: choosing the production default is
//! deferred until the listening comparison (task 014), and only that constant
//! needs to change when the decision lands.

pub mod render;

use crate::stress::annotations::{StressAnnotation, StructuredStress};
use crate::stress::contextual::{merge_manual_stress, structured_stress_from_silero_marked};
use crate::stress::runtime::RuAccentRuntimeSlot;
use std::collections::HashSet;
use tracing::warn;

use super::{Zonos3Error, Zonos3ErrorCode};

/// Synthesis language fixed by contract §6 for the v1 Zonos3 provider.
pub const LANGUAGE: &str = "ru";

/// Engine-side text normalization fixed by contract §6.
///
/// `true` means the engine expands numbers, time and currency itself, so this
/// module must not apply its own normalization — Bard-side expansion would
/// normalize the same numbers twice. Kept as a constant so tests and the
/// runtime wiring (013/006) assert the pairing explicitly.
pub const ENGINE_TEXT_NORMALIZATION: bool = true;

/// Provisional payload mode used by [`prepare`] until the listening
/// comparison decides the production default.
///
/// `Source` (A) is the conservative choice: the engine tokenizer receives
/// unmodified Russian text and no combining marks it may not know. Revisit
/// only together with [`ENGINE_TEXT_NORMALIZATION`] evidence from the
/// listening study.
pub const DEFAULT_MODE: PreparedTextMode = PreparedTextMode::Source;

/// Payload variant prepared for the engine (research roadmap, step 2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PreparedTextMode {
    /// A — source text with manual markers stripped; nothing else changes.
    #[default]
    Source,
    /// B — the accentor render base: only `ё` restoration, no stress marks.
    /// Without a ready accentor this equals [`PreparedTextMode::Source`].
    Yo,
    /// C — [`PreparedTextMode::Yo`] plus U+0301 after manually stressed
    /// vowels. Automatic annotations are never rendered in this mode.
    ManualAcute,
    /// D — [`PreparedTextMode::Yo`] plus U+0301 after every stressed vowel:
    /// manual markers win per word, automatic placement covers the rest.
    AutomaticAcute,
}

impl PreparedTextMode {
    /// Roadmap letter of the mode, for logs and listening reports.
    pub fn label(self) -> &'static str {
        match self {
            PreparedTextMode::Source => "A",
            PreparedTextMode::Yo => "B",
            PreparedTextMode::ManualAcute => "C",
            PreparedTextMode::AutomaticAcute => "D",
        }
    }
}

/// Text ready for `zonos3::SynthRequest` (contract §8.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedText {
    /// The exact payload for the engine; free of Silero `+` markers.
    pub text: String,
    /// Always [`LANGUAGE`] in v1.
    pub language: String,
}

/// Prepare text with the provisional default mode (contract §8.6 signature).
///
/// No accentor is consulted; see [`prepare_with_accentor`] for the full
/// pipeline used by synthesis.
pub fn prepare(text: &str) -> Result<PreparedText, Zonos3Error> {
    prepare_with_mode(text, DEFAULT_MODE)
}

/// Prepare text in an explicit mode without automatic stress.
///
/// Manual `+` markers still apply in the acute modes, which is enough for
/// payload previews and for tests; synthesis should prefer
/// [`prepare_with_accentor`].
pub fn prepare_with_mode(text: &str, mode: PreparedTextMode) -> Result<PreparedText, Zonos3Error> {
    prepare_with_accentor(text, mode, None)
}

/// Prepare text through the full Bard pipeline: manual markers, then the
/// shared native accentor, then the mode-specific rendering.
///
/// The accentor fails open — an absent slot or a runtime that is not ready
/// yields empty automatic annotations with a `warn!` log, mirroring
/// `structured_stress_for_text` in the shared pipeline. A broken manual
/// marker (for example two markers inside one word) is rejected with
/// `zonos3.text_invalid`, like the `PrePost` abort in the shared pipeline.
pub fn prepare_with_accentor(
    text: &str,
    mode: PreparedTextMode,
    accentor: Option<&RuAccentRuntimeSlot>,
) -> Result<PreparedText, Zonos3Error> {
    if text.trim().is_empty() {
        return Err(Zonos3Error::new(
            Zonos3ErrorCode::TextInvalid,
            "text is empty after trimming",
        ));
    }
    let manual = structured_stress_from_silero_marked(text).map_err(|error| {
        Zonos3Error::new(
            Zonos3ErrorCode::TextInvalid,
            format!("manual stress markers rejected: {error}"),
        )
    })?;
    let clean_text = manual.original.clone();
    let automatic = match accentor {
        Some(slot) => match slot.annotate(&clean_text) {
            Ok(stress) => stress,
            Err(error) => {
                warn!("Zonos3 automatic stress failed, continuing without annotations: {error}");
                empty_stress(&clean_text)?
            }
        },
        None => empty_stress(&clean_text)?,
    };
    prepare_from_stress(&manual, &automatic, mode)
}

/// Pure core of the pipeline over already computed stress results.
///
/// `manual` comes from parsing the user's Silero markers, `automatic` from the
/// native accentor over the marker-free text (or an empty annotation set).
/// Both must share the same `original`. Kept public so the listening study
/// and later tasks can render every payload variant from recorded stress
/// results without re-running inference.
pub fn prepare_from_stress(
    manual: &StructuredStress,
    automatic: &StructuredStress,
    mode: PreparedTextMode,
) -> Result<PreparedText, Zonos3Error> {
    let merged = merge_manual_stress(manual.clone(), automatic.clone()).map_err(|error| {
        Zonos3Error::new(
            Zonos3ErrorCode::TextInvalid,
            format!("structured stress merge failed: {error}"),
        )
    })?;
    let manual_words: HashSet<(usize, usize)> = manual
        .annotations
        .iter()
        .map(|annotation| (annotation.word_start, annotation.word_end))
        .collect();
    let text = match mode {
        PreparedTextMode::Source => merged.original,
        PreparedTextMode::Yo => merged.render_base,
        PreparedTextMode::ManualAcute => render::insert_acute_marks(
            &merged.render_base,
            &manual_only_annotations(&merged.annotations, &manual_words),
        ),
        PreparedTextMode::AutomaticAcute => {
            render::insert_acute_marks(&merged.render_base, &merged.annotations)
        }
    };
    Ok(PreparedText {
        text,
        language: LANGUAGE.to_string(),
    })
}

/// Annotations whose word ranges were marked manually.
fn manual_only_annotations(
    annotations: &[StressAnnotation],
    manual_words: &HashSet<(usize, usize)>,
) -> Vec<StressAnnotation> {
    annotations
        .iter()
        .filter(|annotation| manual_words.contains(&(annotation.word_start, annotation.word_end)))
        .cloned()
        .collect()
}

/// Empty annotation set over `text` for the fail-open accentor path.
fn empty_stress(text: &str) -> Result<StructuredStress, Zonos3Error> {
    StructuredStress::new(text.to_string(), vec![]).map_err(|error| {
        Zonos3Error::new(
            Zonos3ErrorCode::TextInvalid,
            format!("structured stress construction failed: {error}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stress::contextual::structured_stress_from_marked;
    use crate::stress::packs::{RuAccentPackDescriptor, RuntimeCapability};
    use std::path::PathBuf;

    /// Accentor stand-in: parses `+`-marked output exactly like
    /// `RuAccentRuntimeSlot::annotate` does internally.
    fn automatic_from_marked(original: &str, marked: &str) -> StructuredStress {
        structured_stress_from_marked(original, marked).expect("valid accentor output")
    }

    fn manual_from(text: &str) -> StructuredStress {
        structured_stress_from_silero_marked(text).expect("valid manual markers")
    }

    fn prepare_stress(original: &str, marked: &str, mode: PreparedTextMode) -> PreparedText {
        prepare_from_stress(
            &manual_from(original),
            &automatic_from_marked(original, marked),
            mode,
        )
        .expect("preparation succeeds")
    }

    fn assert_text_invalid(text: &str) -> Zonos3Error {
        let error = prepare_with_mode(text, PreparedTextMode::Source).expect_err("must fail");
        assert_eq!(error.code(), Zonos3ErrorCode::TextInvalid);
        error
    }

    #[test]
    fn empty_text_is_rejected_as_text_invalid() {
        for text in ["", "   ", "\n\t "] {
            let error = assert_text_invalid(text);
            assert!(!error.detail().is_empty());
        }
    }

    #[test]
    fn broken_manual_markup_is_rejected_as_text_invalid() {
        // Two markers inside one word: overlapping word ranges.
        let error = assert_text_invalid("з+ам+ок");
        assert!(error.detail().contains("overlap") || error.detail().contains("manual"));
        assert!(!error.message().is_empty());
    }

    #[test]
    fn source_mode_strips_only_manual_markers() {
        let prepared = prepare_with_mode("з+амок под замк+ом", PreparedTextMode::Source).unwrap();
        assert_eq!(prepared.text, "замок под замком");
        assert_eq!(prepared.language, LANGUAGE);

        // A plus that is not before a Russian vowel stays literal text.
        let prepared = prepare_with_mode("C++ и з+амок", PreparedTextMode::Source).unwrap();
        assert_eq!(prepared.text, "C++ и замок");
        let prepared = prepare_with_mode("замок+ и C++", PreparedTextMode::Source).unwrap();
        assert_eq!(prepared.text, "замок+ и C++");
        // A plus before a vowel is a stress marker even at a word start.
        let prepared = prepare_with_mode("под +окном", PreparedTextMode::ManualAcute).unwrap();
        assert_eq!(
            prepared.text,
            format!("под о{}кном", render::COMBINING_ACUTE)
        );
    }

    #[test]
    fn manual_acute_renders_both_homographs() {
        // за́мок (stress on the first vowel) …
        let prepared = prepare_with_mode("Я открыл з+амок", PreparedTextMode::ManualAcute).unwrap();
        assert_eq!(
            prepared.text,
            format!("Я открыл за{}мок", render::COMBINING_ACUTE)
        );
        // … and замо́к (stress on the last vowel) in one phrase.
        let prepared = prepare_with_mode(
            "На горе стоял старый замок, а на двери висел зам+ок.",
            PreparedTextMode::ManualAcute,
        )
        .unwrap();
        assert_eq!(
            prepared.text,
            format!(
                "На горе стоял старый замок, а на двери висел замо{}к.",
                render::COMBINING_ACUTE
            )
        );
        // Exactly one acute in the payload: the unmarked homograph of the
        // pair stays mark-free in mode C.
        assert_eq!(prepared.text.matches(render::COMBINING_ACUTE).count(), 1);
    }

    #[test]
    fn numbers_pass_through_unchanged_in_every_mode() {
        let text = "В 17:45 поезд отправится с 3-го пути. Это стоит 152 рубля 30 копеек.";
        for mode in [
            PreparedTextMode::Source,
            PreparedTextMode::Yo,
            PreparedTextMode::ManualAcute,
            PreparedTextMode::AutomaticAcute,
        ] {
            let prepared = prepare_with_mode(text, mode).unwrap();
            assert_eq!(
                prepared.text,
                text,
                "mode {} must not rewrite numbers",
                mode.label()
            );
            assert!(prepared.text.contains("17:45"));
            assert!(prepared.text.contains("152 рубля 30 копеек"));
            assert!(!prepared.text.contains('\u{0301}'));
        }
        // Single normalization: the engine expands numbers, Bard does not.
        // A compile-time guarantee, so the pairing cannot silently flip.
        const { assert!(ENGINE_TEXT_NORMALIZATION) }
    }

    #[test]
    fn english_and_mixed_lines_pass_through_unchanged() {
        let text = "Я открыла GitHub и проверила новый релиз. Нажми Save as и выбери папку.";
        for mode in [
            PreparedTextMode::Source,
            PreparedTextMode::Yo,
            PreparedTextMode::ManualAcute,
            PreparedTextMode::AutomaticAcute,
        ] {
            let prepared = prepare_with_mode(text, mode).unwrap();
            assert_eq!(
                prepared.text,
                text,
                "mode {} must not touch English",
                mode.label()
            );
            assert!(prepared.text.contains("GitHub"));
            assert!(prepared.text.contains("Save as"));
        }
    }

    #[test]
    fn yo_mode_uses_the_accentor_render_base() {
        // Automatic `ё` restoration reaches mode B but never the source mode.
        let original = "все ещё";
        let marked = "вс+ё ещ+ё";
        assert_eq!(
            prepare_stress(original, marked, PreparedTextMode::Source).text,
            "все ещё"
        );
        assert_eq!(
            prepare_stress(original, marked, PreparedTextMode::Yo).text,
            "всё ещё"
        );
        // C keeps the render base; the restored `ё` takes no extra acute,
        // so with no manual markers C and D coincide with B here.
        assert_eq!(
            prepare_stress(original, marked, PreparedTextMode::ManualAcute).text,
            "всё ещё"
        );
        assert_eq!(
            prepare_stress(original, marked, PreparedTextMode::AutomaticAcute).text,
            "всё ещё"
        );
    }

    #[test]
    fn manual_word_overrides_automatic_yo_and_stress() {
        // The manual marker owns the complete word: spelling stays `все`
        // and the acute lands on the marked `е`, not on a restored `ё`.
        let manual = manual_from("вс+е ещё");
        let automatic = automatic_from_marked("все ещё", "вс+ё ещ+ё");
        let prepared =
            prepare_from_stress(&manual, &automatic, PreparedTextMode::AutomaticAcute).unwrap();
        assert_eq!(
            prepared.text,
            format!("все{} ещё", render::COMBINING_ACUTE),
            "manual е keeps its spelling and takes the acute"
        );
    }

    #[test]
    fn manual_stress_wins_over_automatic_in_the_same_word() {
        // Automatic wants за́мком, the manual marker says замко́м.
        let manual = manual_from("замк+ом и м+ука");
        let automatic = automatic_from_marked("замком и мука", "з+амком и мук+а");
        let acute = render::COMBINING_ACUTE;
        let d = prepare_from_stress(&manual, &automatic, PreparedTextMode::AutomaticAcute).unwrap();
        assert_eq!(d.text, format!("замко{}м и му{}ка", acute, acute));
        let c = prepare_from_stress(&manual, &automatic, PreparedTextMode::ManualAcute).unwrap();
        assert_eq!(c.text, format!("замко{}м и му{}ка", acute, acute));
    }

    #[test]
    fn automatic_acute_covers_words_without_manual_markers() {
        // Manual marker on му́ка; the accentor additionally wants мукá and
        // две́ри. The manual word keeps its marker, the other word gets the
        // automatic acute in D only.
        let manual = manual_from("м+ука у двери");
        let automatic = automatic_from_marked("мука у двери", "мук+а у дв+ери");
        let acute = render::COMBINING_ACUTE;
        let d = prepare_from_stress(&manual, &automatic, PreparedTextMode::AutomaticAcute).unwrap();
        assert_eq!(d.text, format!("му{}ка у две{}ри", acute, acute));
        // C renders manual markers only: the automatic word stays clean.
        let c = prepare_from_stress(&manual, &automatic, PreparedTextMode::ManualAcute).unwrap();
        assert_eq!(c.text, format!("му{}ка у двери", acute));
    }

    #[test]
    fn acute_is_never_stacked_on_an_existing_mark() {
        // The accentor marked a vowel that already carries a combining acute
        // in the source text: the payload keeps exactly one acute.
        let original = format!("за{}мок", render::COMBINING_ACUTE);
        let marked = format!("з+а{}мок", render::COMBINING_ACUTE);
        let manual = manual_from(&original);
        let automatic = automatic_from_marked(&original, &marked);
        let d = prepare_from_stress(&manual, &automatic, PreparedTextMode::AutomaticAcute).unwrap();
        assert_eq!(d.text, original);
    }

    #[test]
    fn repeated_prepare_is_deterministic_and_stable() {
        let marked = "з+амок под замк+ом";
        // Determinism: the same input yields the same payload.
        let first = prepare_with_mode(marked, PreparedTextMode::ManualAcute).unwrap();
        let second = prepare_with_mode(marked, PreparedTextMode::ManualAcute).unwrap();
        assert_eq!(first, second);
        // Feeding a payload back as user text cannot accumulate marks: the
        // acute text carries no `+` markers, so nothing is re-inserted.
        let reentry = prepare_with_mode(&first.text, PreparedTextMode::ManualAcute).unwrap();
        assert_eq!(reentry.text, first.text);
        // The marker-free source mode is a fixed point as well.
        let source = prepare_with_mode(marked, PreparedTextMode::Source).unwrap();
        let source_again = prepare_with_mode(&source.text, PreparedTextMode::Source).unwrap();
        assert_eq!(source_again.text, source.text);
    }

    #[test]
    fn accentor_failures_fail_open() {
        let descriptor = RuAccentPackDescriptor {
            id: "test-pack".to_string(),
            display_name: "Test pack".to_string(),
            runtime_version: "tiny".to_string(),
            pack_root: PathBuf::from("unused"),
            runtime_capability: RuntimeCapability::NativeTiny,
            omograph_model_id: "nn_omograph_ru".to_string(),
        };
        let slot = RuAccentRuntimeSlot::new(descriptor);
        assert!(!slot.is_ready());

        let marked = "з+амок под замк+ом";
        let with_slot = prepare_with_accentor(marked, PreparedTextMode::Yo, Some(&slot)).unwrap();
        let without_slot = prepare_with_mode(marked, PreparedTextMode::Yo).unwrap();
        assert_eq!(with_slot, without_slot);
        // Without annotations the render base equals the original text.
        assert_eq!(with_slot.text, "замок под замком");
    }

    #[test]
    fn default_mode_is_provisional_source() {
        assert_eq!(PreparedTextMode::default(), PreparedTextMode::Source);
        assert_eq!(DEFAULT_MODE, PreparedTextMode::Source);
        let prepared = prepare("з+амок").unwrap();
        assert_eq!(prepared, prepare_with_mode("з+амок", DEFAULT_MODE).unwrap());
        assert_eq!(prepared.text, "замок");
    }

    #[test]
    fn mode_labels_match_the_roadmap_letters() {
        assert_eq!(PreparedTextMode::Source.label(), "A");
        assert_eq!(PreparedTextMode::Yo.label(), "B");
        assert_eq!(PreparedTextMode::ManualAcute.label(), "C");
        assert_eq!(PreparedTextMode::AutomaticAcute.label(), "D");
    }

    #[test]
    fn prepared_text_keeps_the_contract_language() {
        let prepared = prepare("привет").unwrap();
        assert_eq!(prepared.language, "ru");
        assert_eq!(prepared.language, LANGUAGE);
    }
}

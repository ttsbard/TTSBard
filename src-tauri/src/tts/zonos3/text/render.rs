//! Acute (U+0301) rendering of structured stress for Zonos3 payloads.
//!
//! Zonos3-specific rules that differ from the shared Piper adapter:
//!
//! * a stressed `ё`/`Ё` never receives a combining acute («не ставить акут
//!   поверх ё» — `ё` is inherently stressed, see the ROADMAP-155 research
//!   roadmap, step 1);
//! * a vowel that already carries a combining acute is never marked again,
//!   so repeated preparation of an already rendered payload is stable.

use crate::stress::annotations::StressAnnotation;

/// Combining acute accent inserted after a stressed vowel.
pub const COMBINING_ACUTE: char = '\u{0301}';

/// Insert [`COMBINING_ACUTE`] after every stressed vowel of `base`.
///
/// `annotations` must belong to the same structured stress as `base` (byte
/// offsets stay aligned because a render base only swaps `е`/`ё`, both two
/// bytes). Unknown or non-boundary offsets are skipped instead of panicking.
pub fn insert_acute_marks(base: &str, annotations: &[StressAnnotation]) -> String {
    let mut points: Vec<usize> = Vec::with_capacity(annotations.len());
    for annotation in annotations {
        let vowel_start = annotation.stressed_vowel;
        let Some(vowel) = base.get(vowel_start..).and_then(|rest| rest.chars().next()) else {
            continue;
        };
        let after = vowel_start + vowel.len_utf8();
        if matches!(vowel, 'ё' | 'Ё') {
            continue;
        }
        if base.get(after..).and_then(|rest| rest.chars().next()) == Some(COMBINING_ACUTE) {
            continue;
        }
        points.push(after);
    }
    points.sort_unstable();
    points.dedup();

    let mut result = base.to_string();
    for point in points.into_iter().rev() {
        result.insert(point, COMBINING_ACUTE);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn annotation(vowel: usize) -> StressAnnotation {
        StressAnnotation {
            word_start: 0,
            word_end: 10,
            stressed_vowel: vowel,
        }
    }

    #[test]
    fn acute_is_inserted_after_the_marked_vowel() {
        assert_eq!(
            insert_acute_marks("замок", &[annotation(2)]),
            format!("за{}мок", COMBINING_ACUTE)
        );
        // No annotations — the base is returned unchanged.
        assert_eq!(insert_acute_marks("замок", &[]), "замок");
    }

    #[test]
    fn yo_never_takes_an_acute() {
        // `ё` of `всё` starts at byte 4 (Cyrillic chars are two bytes).
        let yo = || StressAnnotation {
            word_start: 0,
            word_end: 6,
            stressed_vowel: 4,
        };
        assert_eq!(insert_acute_marks("всё", &[yo()]), "всё");
        assert_eq!(insert_acute_marks("ВСЁ", &[yo()]), "ВСЁ");
    }

    #[test]
    fn an_existing_acute_is_not_doubled() {
        let marked = format!("за{}мок", COMBINING_ACUTE);
        assert_eq!(insert_acute_marks(&marked, &[annotation(2)]), marked);
    }

    #[test]
    fn multiple_marks_and_out_of_range_offsets() {
        let marked = format!("ре{}ки и мо{}ри", COMBINING_ACUTE, COMBINING_ACUTE);
        // `е` of `реки` at byte 2, `о` of `мори` at byte 14.
        let annotations = vec![
            annotation(2),
            StressAnnotation {
                word_start: 12,
                word_end: 20,
                stressed_vowel: 14,
            },
        ];
        assert_eq!(insert_acute_marks("реки и мори", &annotations), marked);
        // Offsets outside the base are skipped, not fatal.
        assert_eq!(insert_acute_marks("реки", &[annotation(100)]), "реки");
    }

    #[test]
    fn rendering_twice_does_not_accumulate_marks() {
        let once = insert_acute_marks("замок", &[annotation(2)]);
        let twice = insert_acute_marks(&once, &[annotation(2)]);
        assert_eq!(once, twice);
        assert_eq!(once.matches(COMBINING_ACUTE).count(), 1);
    }
}

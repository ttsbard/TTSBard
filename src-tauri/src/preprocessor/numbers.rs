// Number to text conversion module for RU/EN TTS
//
// Converts numbers to words following the selected UI language
// (`AppSettings.ui_language`), not voice auto-detection:
// - Russian: grammatical gender agreement ("1 книга" → "одна книга",
//   "2 книги" → "две книги") via the `russian_numbers` crate.
// - English: integer cardinals ("123" → "one hundred twenty-three") via the
//   `num2words` crate, including negative numbers.
// - Any other UI language: numbers stay unchanged (no silent fallback).

use lazy_static::lazy_static;
use num2words::{Lang, Num2Words};
use regex::Regex;
use russian_numbers::NumeralName;

/// Number conversion language derived from a UI-language tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversionLanguage {
    Russian,
    English,
    /// Any other UI language: numbers pass through unchanged.
    Unsupported,
}

/// Map a UI-language tag (`AppSettings.ui_language`, e.g. `en`, `en-GB`,
/// `ru`, `ru-RU`) to the number conversion language by its case-insensitive
/// primary subtag.
///
/// Tags that are not `ru`/`en` (including other catalog languages like
/// `pt-BR` or `zh-Hant`) map to [`ConversionLanguage::Unsupported`] so their
/// numbers stay unchanged instead of silently converting to Russian or
/// English just because the localization catalog falls back.
pub fn conversion_language_for_tag(tag: &str) -> ConversionLanguage {
    let primary = tag.split('-').next().unwrap_or("").to_ascii_lowercase();
    match primary.as_str() {
        "ru" => ConversionLanguage::Russian,
        "en" => ConversionLanguage::English,
        _ => ConversionLanguage::Unsupported,
    }
}

/// Process text: replace numbers with words following the UI language.
///
/// The language selection is made once per call from the captured tag, so a
/// UI-language change cannot alter an already queued job (the snapshot keeps
/// the tag from submission time).
pub fn process_numbers_for_ui_language(text: &str, ui_language: &str) -> String {
    match conversion_language_for_tag(ui_language) {
        ConversionLanguage::Russian => process_russian_numbers(text),
        ConversionLanguage::English => process_english_numbers(text),
        ConversionLanguage::Unsupported => text.to_string(),
    }
}

/// Detect grammatical gender of a Russian word by suffix
fn detect_gender(word: &str) -> RussianGender {
    let word_lower = word.to_lowercase();
    // Remove trailing punctuation
    let word_clean = word_lower.trim_end_matches(|c: char| "!?,.;:".contains(c));

    if word_clean.ends_with('а') || word_clean.ends_with('я') || word_clean.ends_with('ь') {
        RussianGender::Feminine
    } else if word_clean.ends_with('о') || word_clean.ends_with('е') {
        RussianGender::Neuter
    } else {
        RussianGender::Masculine
    }
}

/// Russian grammatical gender
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RussianGender {
    Masculine,
    Feminine,
    Neuter,
}

/// Convert number parts to Russian text with grammatical gender agreement
fn convert_number_parts(parts: &[&str], gender: RussianGender) -> String {
    // The NumeralName trait already provides proper gender agreement for large numbers
    // For small numbers (1, 2) we may need to adjust based on the next word's gender
    if parts.is_empty() {
        return String::new();
    }

    // For 1 and 2, override with gender-specific forms if gender is not masculine
    if parts.len() == 1 {
        let num_str = parts[0];
        if num_str == "один" || num_str == "два" {
            return match gender {
                RussianGender::Masculine => num_str.to_string(),
                RussianGender::Feminine => {
                    if num_str == "один" {
                        "одна".to_string()
                    } else {
                        "две".to_string()
                    }
                }
                RussianGender::Neuter => {
                    if num_str == "один" {
                        "одно".to_string()
                    } else {
                        "два".to_string()
                    }
                }
            };
        }
    }

    parts.join(" ")
}

// Cached regex for number matching (compiled once at startup)
lazy_static! {
    static ref NUMBER_REGEX: Regex = Regex::new(r"-?\b\d+\b").unwrap();
}

/// Process text: replace numbers with Russian words
///
/// # Examples
/// - "У меня 5 яблок" → "У меня пять яблок"
/// - "1 книга" → "одна книга"
/// - "2 книги" → "две книги" (Note: heuristic limitation for plural forms)
/// - "-10 градусов" → "минус десять градусов"
///
/// # Limitations
/// Magnitudes beyond 999,999,999,999,999,999 (including `i64::MIN`, whose
/// absolute value does not fit in `i64`) are clamped to this maximum value
/// due to `usize` conversion requirements for the `russian_numbers` crate.
/// The magnitude itself is computed with `unsigned_abs`, so taking it never
/// overflows or panics.
fn process_russian_numbers(text: &str) -> String {
    NUMBER_REGEX
        .replace_all(text, |caps: &regex::Captures| {
            let number_str = &caps[0];

            if let Ok(num) = number_str.parse::<i64>() {
                let is_negative = num < 0;
                // `unsigned_abs` is exact for every `i64`, including `MIN`;
                // `i64::abs` would overflow for `MIN`.
                let abs_num = num.unsigned_abs();

                // Find next word for gender determination
                let after_match = &text[caps.get(0).unwrap().end()..];
                let next_word = after_match.split_whitespace().next().unwrap_or("");

                // Only apply gender agreement for 1 and 2 (where it matters in Russian)
                let gender = if abs_num == 1 || abs_num == 2 {
                    detect_gender(next_word)
                } else {
                    RussianGender::Masculine
                };

                // Limit to reasonable range for usize (0-999_999_999_999_999_999)
                let abs_num_limited = abs_num.min(999_999_999_999_999_999);

                // Convert number to words using NumeralName trait
                let parts = (abs_num_limited as usize).numeral_name();
                let result = convert_number_parts(&parts, gender);

                if is_negative {
                    format!("минус {}", result)
                } else {
                    result
                }
            } else {
                number_str.to_string()
            }
        })
        .to_string()
}

/// Process text: replace numbers with English cardinal words.
///
/// Only integer cardinal conversion is used: positive, zero and negative
/// values from the signed integer token range. Unparseable or unsupported
/// tokens stay unchanged; conversion cannot panic.
fn process_english_numbers(text: &str) -> String {
    NUMBER_REGEX
        .replace_all(text, |caps: &regex::Captures| {
            convert_english_integer(&caps[0]).unwrap_or_else(|| caps[0].to_string())
        })
        .to_string()
}

/// Convert one signed integer token to English cardinal words.
///
/// Returns `None` when the token is not a valid `i64` or the library cannot
/// convert it; the caller then leaves the token unchanged. `i64::MIN` is safe:
/// the library converts through an arbitrary-precision decimal, so negation
/// never overflows and integer precision is preserved.
fn convert_english_integer(number_str: &str) -> Option<String> {
    let num = number_str.parse::<i64>().ok()?;
    Num2Words::new(num)
        .lang(Lang::English)
        .cardinal()
        .to_words()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_gender_feminine() {
        // Base feminine forms (nominative singular)
        assert_eq!(detect_gender("книга"), RussianGender::Feminine);
        assert_eq!(detect_gender("книга!"), RussianGender::Feminine);
        assert_eq!(detect_gender("семья"), RussianGender::Feminine);
        assert_eq!(detect_gender("ночь"), RussianGender::Feminine);
        assert_eq!(detect_gender("земля"), RussianGender::Feminine);
        assert_eq!(detect_gender("ручка"), RussianGender::Feminine);
    }

    #[test]
    fn test_detect_gender_neuter() {
        // Base neuter forms (nominative singular)
        assert_eq!(detect_gender("окно"), RussianGender::Neuter);
        assert_eq!(detect_gender("поле"), RussianGender::Neuter);
        assert_eq!(detect_gender("море"), RussianGender::Neuter);
        assert_eq!(detect_gender("поле"), RussianGender::Neuter);
    }

    #[test]
    fn test_detect_gender_masculine() {
        // Base masculine forms (nominative singular)
        assert_eq!(detect_gender("стол"), RussianGender::Masculine);
        assert_eq!(detect_gender("дом"), RussianGender::Masculine);
        assert_eq!(detect_gender("друг"), RussianGender::Masculine);
        assert_eq!(detect_gender("стол"), RussianGender::Masculine);
        assert_eq!(detect_gender("человек"), RussianGender::Masculine);
    }

    #[test]
    fn test_process_russian_numbers() {
        assert_eq!(
            process_russian_numbers("У меня 5 яблок"),
            "У меня пять яблок"
        );
        // Note: "книги" is plural, heuristic may not detect correctly
        // For better results, use singular form or full morphological analysis
        assert_eq!(process_russian_numbers("5 яблок"), "пять яблок");
        assert_eq!(
            process_russian_numbers("-10 градусов"),
            "минус десять градусов"
        );
    }

    #[test]
    fn test_process_numbers_with_gender_agreement() {
        // Test gender agreement with singular words (nominative case)
        // The heuristic works best with base forms (nominative singular)
        assert_eq!(process_russian_numbers("1 книга"), "одна книга");
        // Note: "книги" is plural form, heuristic limitation
        // For 2+ items, Russian uses plural, but our heuristic looks at word endings
        // "книги" ends with 'и', not 'а'/'я'/'ь', so it's detected as masculine

        // Test with singular base forms (heuristic limitation)
        assert_eq!(process_russian_numbers("1 друг"), "один друг");
        assert_eq!(process_russian_numbers("1 окно"), "одно окно");
        assert_eq!(process_russian_numbers("1 ручка"), "одна ручка");
        assert_eq!(process_russian_numbers("1 стол"), "один стол");

        // Test larger numbers (gender agreement only applies to 1 and 2)
        assert_eq!(process_russian_numbers("5 книг"), "пять книг");
        assert_eq!(process_russian_numbers("10 друзей"), "десять друзей");
    }

    #[test]
    fn test_empty_next_word() {
        // When number is at end of text, should use masculine
        assert_eq!(process_russian_numbers("У меня 5"), "У меня пять");
    }

    #[test]
    fn test_large_numbers() {
        assert_eq!(process_russian_numbers("1000"), "одна тысяча");
        assert_eq!(process_russian_numbers("1000000"), "один миллион");
        assert_eq!(process_russian_numbers("123"), "сто двадцать три");
    }

    #[test]
    fn test_negative_numbers() {
        assert_eq!(
            process_russian_numbers("-5 градусов"),
            "минус пять градусов"
        );
        assert_eq!(process_russian_numbers("-1"), "минус один");
        assert_eq!(process_russian_numbers("-100"), "минус сто");
    }

    #[test]
    fn test_mixed_positive_and_negative() {
        // Test single-pass handling of mixed positive and negative numbers
        assert_eq!(
            process_russian_numbers("У меня 5 яблок и -10 градусов"),
            "У меня пять яблок и минус десять градусов"
        );
        // Note: "2 стола" ends with 'а', heuristic detects as feminine → "две стола"
        // This is a known limitation for plural forms
        assert_eq!(
            process_russian_numbers("10 градусов, -5, 3 человека"),
            "десять градусов, минус пять, три человека"
        );
        assert_eq!(
            process_russian_numbers("-1 ручка, 5 столов"),
            "минус одна ручка, пять столов"
        );
    }

    #[test]
    fn test_conversion_language_for_tag() {
        // Case-insensitive primary subtag; regional tags follow the primary.
        assert_eq!(
            conversion_language_for_tag("ru"),
            ConversionLanguage::Russian
        );
        assert_eq!(
            conversion_language_for_tag("ru-RU"),
            ConversionLanguage::Russian
        );
        assert_eq!(
            conversion_language_for_tag("RU"),
            ConversionLanguage::Russian
        );
        assert_eq!(
            conversion_language_for_tag("en"),
            ConversionLanguage::English
        );
        assert_eq!(
            conversion_language_for_tag("en-GB"),
            ConversionLanguage::English
        );
        assert_eq!(
            conversion_language_for_tag("EN-gb"),
            ConversionLanguage::English
        );
        // Every other UI language must not fall back to Russian or English.
        assert_eq!(
            conversion_language_for_tag("pt-BR"),
            ConversionLanguage::Unsupported
        );
        assert_eq!(
            conversion_language_for_tag("de"),
            ConversionLanguage::Unsupported
        );
        assert_eq!(
            conversion_language_for_tag("zh-Hant"),
            ConversionLanguage::Unsupported
        );
        assert_eq!(
            conversion_language_for_tag(""),
            ConversionLanguage::Unsupported
        );
    }

    #[test]
    fn test_english_positive_zero_negative() {
        assert_eq!(
            process_numbers_for_ui_language("I have 5 apples", "en"),
            "I have five apples"
        );
        assert_eq!(process_numbers_for_ui_language("0", "en"), "zero");
        assert_eq!(
            process_numbers_for_ui_language("-10 degrees", "en"),
            "minus ten degrees"
        );
        assert_eq!(
            process_numbers_for_ui_language("123", "en"),
            "one hundred twenty-three"
        );
    }

    #[test]
    fn test_english_regional_tag_and_mixed_signs() {
        assert_eq!(
            process_numbers_for_ui_language("Between 3 and -5 points, plus 1000000 total", "en-GB"),
            "Between three and minus five points, plus one million total"
        );
    }

    #[test]
    fn test_english_extreme_integers_without_panic() {
        let min = process_numbers_for_ui_language("-9223372036854775808", "en");
        assert!(
            min.starts_with("minus nine quintillion"),
            "i64::MIN must convert with full precision: {min}"
        );
        assert!(
            !min.chars().any(|c| c.is_ascii_digit()),
            "no digits may remain after conversion: {min}"
        );

        let max = process_numbers_for_ui_language("9223372036854775807", "en");
        assert!(
            max.starts_with("nine quintillion two hundred twenty-three"),
            "i64::MAX must convert with full precision: {max}"
        );
        assert!(
            !max.chars().any(|c| c.is_ascii_digit()),
            "no digits may remain after conversion: {max}"
        );
    }

    #[test]
    fn test_unsupported_language_leaves_text_unchanged() {
        for tag in ["pt-BR", "de", "zh-Hant", ""] {
            let text = "У меня 5 яблок and 123 numbers";
            assert_eq!(
                process_numbers_for_ui_language(text, tag),
                text,
                "unsupported language {tag:?} must keep digits unchanged"
            );
        }
    }

    #[test]
    fn test_russian_extreme_integer_without_panic() {
        // Regression: i64::MIN magnitude must not overflow the signed abs()
        // path; the value converts as the negative of the documented clamp
        // maximum instead of panicking in debug builds.
        let min = process_numbers_for_ui_language("-9223372036854775808", "ru");
        assert!(
            min.starts_with("минус "),
            "negative sign must be preserved: {min}"
        );
        assert!(
            !min.chars().any(|c| c.is_ascii_digit()),
            "no digits may remain after conversion: {min}"
        );
        assert_eq!(
            min,
            format!(
                "минус {}",
                999_999_999_999_999_999usize.numeral_name().join(" ")
            ),
            "i64::MIN magnitude is clamped to the documented maximum"
        );
    }

    #[test]
    fn test_ui_language_selection_russian_and_english() {
        assert_eq!(
            process_numbers_for_ui_language("У меня 5 яблок и -10 градусов", "ru-RU"),
            "У меня пять яблок и минус десять градусов"
        );
        // The same digits take the English path for an English interface.
        assert_eq!(
            process_numbers_for_ui_language("I see 2 windows and 5 pictures", "en"),
            "I see two windows and five pictures"
        );
    }
}

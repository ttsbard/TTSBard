//! Conservative pre-split of Piper provider text at sentence boundaries that
//! native eSpeak NG does not place (TASK-147, ROADMAP-146 stage 3).
//!
//! The native clause reader treats a period followed by lowercase as a likely
//! abbreviation and merges the clause (`readclause.c:878`, branch
//! `iswlower(c_next) && tr->langopts.lowercase_sentence == false`; the `ru`
//! voice leaves `lowercase_sentence == false` and sets no `NUM_ORDINAL_DOT`).
//! A phrase like `…елки. как же…` therefore arrives as ONE clause: the
//! wrapper returns one segment, the runtime runs one inference and inserts no
//! inter-sentence pause. The helper adds ONLY the boundaries native misses —
//! everything native already splits (`?`, `!`, uppercase after the period,
//! newlines) is left untouched so the resulting segmentation stays
//! identical to the baseline.
//!
//! Split shape (the only one added):
//!
//! ```text
//! <period> [closing quotes/brackets]* [whitespace]+ <lowercase letter>
//! ```
//!
//! with these exceptions (no split, mirroring the conservative policy):
//!
//! - the period is part of a dot run (ellipsis, `..`, `...`) — native
//!   collapses three dots into U+2026 (a sub-clause break) and merges the
//!   rest as abbreviations;
//! - the pre-period token is a single letter (initials, `т. е.`, `т. п.`,
//!   `т. д.`, `и. о.`), in any case and with U+0301 marks stripped;
//! - the pre-period token is a known abbreviation (see [`ABBREVIATIONS`]);
//!   the token is found by skipping closing quotes/brackets between it and
//!   the period;
//! - the pre-period run holds no letters at all — digits (`25.`, `3.14`,
//!   list numbering `3. пункт`), bare punctuation (`!. как`), a leading
//!   period, or a closer run followed by other punctuation (`«т. е.». это`)
//!   — the same conservative side native's `any_alnum` guard takes.
//!
//! The final period of a dotted chain (`example.ru. а завтра`) is allowed to
//! split: with no whitespace before it the chain dot never matched anyway,
//! and the last dot genuinely ends the sentence.
//!
//! The letter classification ignores U+0301 (it may sit between the
//! whitespace run and the base letter or inside the token), and the returned
//! fragments preserve the original bytes — case, stress marks and all
//! punctuation are untouched.
//!
//! Known limitation (accepted, TASK-147): an unknown lowercase abbreviation
//! (`тв. очередь`) still splits — a dictionary cannot prove complete
//! recognition of arbitrary RU/EN chat text. Real splits are observable via
//! the `tts_piper_diag` counts.

/// Closing quotes/brackets allowed between the period and the next sentence;
/// they stay with the left fragment. Straight ASCII quotes are included
/// because chat text uses them as closers; the native bracket class
/// (`IsBracket`, `common.c`) is wider, but the helper only needs the common
/// closers — anything else simply fails the shape and stays unsplit.
const CLOSERS: &[char] = &[')', ']', '}', '»', '”', '"', '\'', '’'];

/// Minimal known-abbreviation dictionary for the conservative policy. Single
/// letters (`т.`, `е.`, `п.`, `д.`, initials) are handled by the length rule,
/// not here. Extending the list is a policy decision, not a code detail.
const ABBREVIATIONS: &[&str] = &[
    // RU addresses / measures / inter-word words.
    "ул", "пр", "пер", "бул", "пл", "наб", "руб", "коп", "тыс", "млн", "млрд", "км", "кг", "см",
    "мм", "мл", "мин", "сек", "др", "им", "тел", "кв", "стр", "проф",
    // EN per the agreed policy.
    "mr", "dr", "prof", "etc", "eg", "ie", "vs",
];

const DOT: char = '.';
const STRESS_MARK: char = '\u{0301}';

/// Whitespace that participates in the split shape. Newlines are excluded on
/// purpose: the wrapper phonemizes per line, so a newline is already a hard
/// boundary native handles — the helper adds nothing there.
fn is_split_whitespace(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// Split `text` into fragments at the sentence boundaries native eSpeak
/// misses. Returns one fragment per added boundary plus the tail; text
/// without any split shape comes back as a single-element vector with the
/// original content, so the caller's phonemization is byte-identical to the
/// unsplit path.
pub fn split_provider_text(text: &str) -> Vec<String> {
    let mut fragments = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        if ch != DOT || idx < start {
            continue;
        }
        if let Some(cut) = split_cut(text, idx) {
            fragments.push(text[start..cut].to_string());
            start = cut;
        }
    }
    fragments.push(text[start..].to_string());
    fragments
}

/// Decide whether the period at `dot_idx` adds a sentence boundary and return
/// the byte index the left fragment ends at (period and any closers included).
fn split_cut(text: &str, dot_idx: usize) -> Option<usize> {
    // Dot runs (ellipsis, `..`) never split: native merges two-dot runs and
    // collapses three or more dots into U+2026, so neither the first nor the
    // last dot of a series may become a boundary here.
    let prev = text[..dot_idx].chars().next_back()?;
    if prev == DOT || text[dot_idx + DOT.len_utf8()..].starts_with(DOT) {
        return None;
    }

    // Pre-period token: the letter run (U+0301 marks stripped) immediately
    // before the dot, skipping closing quotes/brackets that sit between the
    // token and the dot — `«т. е.». это` still classifies as the `т. е.`
    // abbreviation, not as an anonymous closer-only shape.
    let token = pre_dot_token(text, dot_idx);
    let token_chars: Vec<char> = token.chars().collect();
    // No letters before the shape (`!. как`, a leading period, digits like
    // `25.` / `3.14`) — stay conservative, mirroring native's `any_alnum`
    // guard and the numbering policy.
    if token_chars.is_empty() {
        return None;
    }
    // Single-letter tokens are initials / `т. е.` / `т. п.` class — never
    // split, whatever their case.
    if token_chars.len() == 1 {
        return None;
    }
    if ABBREVIATIONS.contains(&token.to_lowercase().as_str()) {
        return None;
    }

    // Non-consuming look-ahead from the character after the dot: closing
    // quotes/brackets stay with the left fragment.
    let after_dot = dot_idx + DOT.len_utf8();
    let mut it = text[after_dot..].chars();
    let mut cut = after_dot;
    let mut next = it.next()?;
    while CLOSERS.contains(&next) {
        cut += next.len_utf8();
        next = it.next()?;
    }

    // One or more whitespace chars (newlines excluded — the wrapper already
    // breaks clauses per line), then the first classification char. U+0301
    // never counts as the letter and is skipped wherever it appears.
    if !is_split_whitespace(next) {
        return None;
    }
    loop {
        if next == STRESS_MARK {
            next = it.next()?;
            continue;
        }
        if is_split_whitespace(next) {
            next = it.next()?;
            continue;
        }
        break;
    }
    if !(next.is_alphabetic() && next.is_lowercase()) {
        // Uppercase, digit, opener quote and the rest: native already decides
        // these; the helper adds nothing.
        return None;
    }
    Some(cut)
}

/// The run of letters and U+0301 marks immediately before the dot, with any
/// closing quotes/brackets between the token and the dot skipped, and stress
/// marks stripped from the result. Empty when no letter is found before the
/// punctuation.
fn pre_dot_token(text: &str, dot_idx: usize) -> String {
    let mut start = dot_idx;
    let mut token_end = dot_idx;
    let mut skipping_closers = true;
    for (i, ch) in text[..dot_idx].char_indices().rev() {
        if skipping_closers && CLOSERS.contains(&ch) {
            token_end = i;
            continue;
        }
        skipping_closers = false;
        if ch.is_alphabetic() || ch == STRESS_MARK {
            start = i;
        } else {
            break;
        }
    }
    if start >= token_end {
        // No letters directly before the dot — or a closer run followed by
        // other punctuation (like the tail dot of `«т. е.». это`); the
        // conservative outcome is an empty token, which never splits.
        return String::new();
    }
    text[start..token_end]
        .chars()
        .filter(|c| *c != STRESS_MARK)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(s: &str) -> Vec<String> {
        split_provider_text(s)
    }

    #[test]
    fn text_without_shape_stays_one_fragment() {
        assert_eq!(split(""), vec![""]);
        assert_eq!(split("привет мир"), vec!["привет мир"]);
        assert_eq!(
            split("гномы любят хлеб и елки. Как же палки копалки"),
            vec!["гномы любят хлеб и елки. Как же палки копалки"],
            "uppercase after the period is native's boundary, not ours"
        );
        assert_eq!(
            split("гномы любят хлеб и елки? как же палки копалки"),
            vec!["гномы любят хлеб и елки? как же палки копалки"],
            "`?` is native's boundary"
        );
    }

    #[test]
    fn lowercase_after_period_splits_with_bytes_preserved() {
        let text = "гномы любят хлеб и елки. как же палки копалки";
        assert_eq!(
            split(text),
            vec![
                "гномы любят хлеб и елки.".to_string(),
                " как же палки копалки".to_string()
            ]
        );
    }

    #[test]
    fn every_added_boundary_is_a_single_period_shape() {
        assert_eq!(
            split("раз. два. три"),
            vec!["раз.", " два.", " три"],
            "several boundaries split independently"
        );
    }

    #[test]
    fn numbers_versions_and_decimals_stay_whole() {
        assert_eq!(
            split("версия 1.9.3 вышла. а число 3.14 осталось"),
            vec![
                "версия 1.9.3 вышла.".to_string(),
                " а число 3.14 осталось".to_string()
            ],
            "only `вышла.` splits; numeric dots never match"
        );
        assert_eq!(
            split("Ему 25. а тебе"),
            vec!["Ему 25. а тебе"],
            "conservative policy: no boundary after a numeric token"
        );
        assert_eq!(
            split("3. пункта ради"),
            vec!["3. пункта ради"],
            "list numbering stays one clause"
        );
    }

    #[test]
    fn domains_stay_whole_and_chain_final_period_is_allowed() {
        assert_eq!(
            split("адрес example.ru работает. а завтра проверим снова"),
            vec![
                "адрес example.ru работает.".to_string(),
                " а завтра проверим снова".to_string()
            ],
            "the domain dot has no whitespace after it — no shape, no split;              only the real sentence boundary is added"
        );
        assert_eq!(
            split("сайт yo.ru. а завтра проверим"),
            vec!["сайт yo.ru.".to_string(), " а завтра проверим".to_string()],
            "the final period of a dotted chain ends the sentence and may split"
        );
    }

    #[test]
    fn known_abbreviations_and_initials_do_not_split() {
        assert_eq!(
            split("в г. москва на ул. ленина тепло. а завтра дождь"),
            vec![
                "в г. москва на ул. ленина тепло.".to_string(),
                " а завтра дождь".to_string()
            ],
            "address abbreviations stay, the real boundary is added"
        );
        assert_eq!(
            split("т. е. это пример. а это второй"),
            vec!["т. е. это пример.".to_string(), " а это второй".to_string()],
            "single-letter tokens never split"
        );
        assert_eq!(
            split("и т.п. а завтра"),
            vec!["и т.п. а завтра"],
            "conservative policy: т.п. never produces a boundary"
        );
        assert_eq!(
            split("Цена пять руб. за штуку."),
            vec!["Цена пять руб. за штуку."],
            "known abbreviation and the final period stay unsplit"
        );
        assert_eq!(
            split("л. н. толстой писал"),
            vec!["л. н. толстой писал"],
            "lowercase initials stay one clause"
        );
        assert_eq!(
            split("A. С. Пушкин писал"),
            vec!["A. С. Пушкин писал"],
            "uppercase initials get no NEW helper boundary"
        );
    }

    #[test]
    fn english_abbreviations_do_not_split() {
        assert_eq!(
            split("take Mr. smith home. and leave"),
            vec!["take Mr. smith home.".to_string(), " and leave".to_string()],
            "mr stays, the real boundary is added"
        );
        assert_eq!(
            split("cats etc. and dogs"),
            vec!["cats etc. and dogs"],
            "etc stays one clause"
        );
        assert_eq!(
            split("see eg. this note"),
            vec!["see eg. this note"],
            "eg stays one clause"
        );
    }

    #[test]
    fn quote_and_bracket_orders_split_correctly() {
        // Order 1: dot BEFORE the closer (still inside the quotes).
        assert_eq!(
            split("он сказал «слово.» и замолчал"),
            vec!["он сказал «слово.»".to_string(), " и замолчал".to_string()],
            "closer after the dot stays with the left fragment"
        );
        assert_eq!(
            split("первое (второе.) третье"),
            vec!["первое (второе.)".to_string(), " третье".to_string()],
        );
        // Order 2: dot AFTER the closer (quotes already closed).
        assert_eq!(
            split("он сказал «слово». и замолчал"),
            vec!["он сказал «слово».".to_string(), " и замолчал".to_string()],
            "the token before the closers classifies; boundary goes after them"
        );
        assert_eq!(
            split("см. ниже). подробнее"),
            vec!["см. ниже).".to_string(), " подробнее".to_string()],
            "closing bracket after the dot stays with the left fragment"
        );
        assert_eq!(
            split("первое (второе). третье"),
            vec!["первое (второе).".to_string(), " третье".to_string()],
        );
    }

    #[test]
    fn abbreviation_through_closers_stays_protected() {
        assert_eq!(
            split("сказал «т. е.». это значит"),
            vec!["сказал «т. е.». это значит"],
            "the token before the closers is `е.` — single letter, no split"
        );
        assert_eq!(
            split("стоит руб». а дальше"),
            vec!["стоит руб». а дальше"],
            "known abbreviation before a closer never gains a boundary"
        );
    }

    #[test]
    fn shapes_native_already_handles_are_untouched() {
        assert_eq!(
            split("слово. «Дальше» пошло"),
            vec!["слово. «Дальше» пошло"],
            "opener after the dot is native's boundary, not ours"
        );
        assert_eq!(
            split("Ну... я не знаю"),
            vec!["Ну... я не знаю"],
            "ellipsis runs never split"
        );
        assert_eq!(
            split("сказал, что придёт. потом ушёл"),
            vec!["сказал, что придёт.".to_string(), " потом ушёл".to_string()],
            "commas are not boundaries, periods after words are"
        );
        assert_eq!(
            split("вопрос? потом ответ"),
            vec!["вопрос? потом ответ"],
            "`?` boundaries belong to native"
        );
    }

    #[test]
    fn stress_marks_are_preserved_and_ignored_for_classification() {
        let marked = "красиво\u{0301}. а дальше нет";
        assert_eq!(
            split(marked),
            vec!["красиво\u{0301}.".to_string(), " а дальше нет".to_string()],
            "U+0301 stays in the bytes and does not block the split"
        );
        assert_eq!(
            split("А\u{0301}. пушкин юный"),
            vec!["А\u{0301}. пушкин юный"],
            "a marked single letter still counts as an initial"
        );
    }

    #[test]
    fn punctuation_only_and_empty_inputs_stay_unsplit() {
        assert_eq!(split("«.»"), vec!["«.»"]);
        assert_eq!(split(". как дела"), vec![". как дела"]);
        assert_eq!(split("..."), vec!["..."]);
    }

    #[test]
    fn newline_after_period_is_whole_in_one_fragment() {
        let text = "первая строка.\nвторая строка";
        assert_eq!(split(text), vec![text], "newlines are native's boundary");
    }

    #[test]
    fn non_cjk_or_uppercase_followers_block_the_shape() {
        assert_eq!(
            split("слово. 世界 значит мир"),
            vec!["слово. 世界 значит мир"],
            "letters without lowercase case do not match the shape"
        );
        assert_eq!(
            split("слово.мир"),
            vec!["слово.мир"],
            "no whitespace after the dot — no split"
        );
        assert_eq!(
            split("слово. 3 палки"),
            vec!["слово. 3 палки"],
            "a digit follower is native's sentence end, not ours"
        );
    }
}

//! The ICU4X half of the text services (D-426): collation, case mapping, segmentation and list
//! patterns. Plain Rust in, plain Rust out.

use icu_locale_core::Locale;

/// A locale tag parsed, or the root locale.
pub(in crate::intl) fn parse_locale(tag: &str) -> Locale {
    Locale::try_from_str(tag).unwrap_or(Locale::UNKNOWN)
}

/// A collator for one locale and set of `Intl.Collator` options.
pub(in crate::intl) struct Comparator(icu_collator::CollatorBorrowed<'static>);

impl std::fmt::Debug for Comparator {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Comparator")
    }
}

impl Comparator {
    /// The collator for `locale` (its `co`/`kf`/`kn` keywords included) at `sensitivity`.
    pub fn new(locale: &str, sensitivity: &str, ignore_punctuation: bool) -> Option<Self> {
        use icu_collator::options::{AlternateHandling, CaseLevel, CollatorOptions, Strength};
        let mut options = CollatorOptions::default();
        options.strength = Some(match sensitivity {
            "base" | "case" => Strength::Primary,
            "accent" => Strength::Secondary,
            _ => Strength::Tertiary,
        });
        if sensitivity == "case" {
            options.case_level = Some(CaseLevel::On);
        }
        // Set either way: a locale whose data ignores punctuation by default (`th`) must not when
        // `ignorePunctuation: false` was asked for.
        options.alternate_handling = Some(if ignore_punctuation {
            AlternateHandling::Shifted
        } else {
            AlternateHandling::NonIgnorable
        });
        let locale = parse_locale(locale);
        icu_collator::Collator::try_new((&locale).into(), options)
            .ok()
            .map(Self)
    }

    /// `-1`, `0` or `1`.
    pub fn compare(&self, left: &str, right: &str) -> i32 {
        match self.0.compare(left, right) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }
    }
}

/// `text` upper- or lower-cased by the rules of `locale` (Turkish dotted I, Lithuanian dots).
pub(in crate::intl) fn case_map(locale: &str, text: &str, upper: bool) -> String {
    let locale = parse_locale(locale);
    let mapper = icu_casemap::CaseMapper::new();
    let id = &locale.id;
    if upper {
        mapper.uppercase_to_string(text, id).into_owned()
    } else {
        mapper.lowercase_to_string(text, id).into_owned()
    }
}

/// Where a segmenter breaks `text`: the UTF-16 offsets of each boundary (0 and the length
/// included) and, for words, whether the segment that ends there is word-like.
pub(in crate::intl) fn segment(
    locale: &str,
    granularity: &str,
    text: &[u16],
) -> (Vec<usize>, Vec<bool>) {
    use icu_segmenter::options::{SentenceBreakInvariantOptions, WordBreakInvariantOptions};
    let _ = locale;
    match granularity {
        "word" => {
            let segmenter =
                icu_segmenter::WordSegmenter::new_dictionary(WordBreakInvariantOptions::default());
            let mut iterator = segmenter.segment_utf16(text);
            let mut breaks = Vec::new();
            let mut word_like = Vec::new();
            while let Some(position) = iterator.next() {
                breaks.push(position);
                word_like.push(iterator.is_word_like());
            }
            (breaks, word_like)
        }
        "sentence" => {
            let segmenter =
                icu_segmenter::SentenceSegmenter::new(SentenceBreakInvariantOptions::default());
            let breaks: Vec<usize> = segmenter.segment_utf16(text).collect();
            let flags = vec![false; breaks.len()];
            (breaks, flags)
        }
        _ => {
            let segmenter = icu_segmenter::GraphemeClusterSegmenter::new();
            let breaks: Vec<usize> = segmenter.segment_utf16(text).collect();
            let flags = vec![false; breaks.len()];
            (breaks, flags)
        }
    }
}

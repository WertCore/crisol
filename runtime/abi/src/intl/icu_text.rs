//! The ICU4X half of the text services (D-426): collation, case mapping, segmentation and list
//! patterns. Plain Rust in, plain Rust out.

use icu_locale_core::Locale;

/// A locale tag parsed, or the root locale.
pub(in crate::intl) fn parse_locale(tag: &str) -> Locale {
    Locale::try_from_str(tag).unwrap_or(Locale::UNKNOWN)
}

/// A collator for one locale and set of `Intl.Collator` options: over ICU4X's compiled data, or
/// over a tailoring `Intl` adds to it (D-441).
pub(in crate::intl) enum Comparator {
    Compiled(icu_collator::CollatorBorrowed<'static>),
    Added(Box<icu_collator::Collator>),
}

/// ICU4X's compiled collation data with the German `search` tailoring (`de-u-co-search`) that it
/// leaves out added (D-441, `data/collation.rs`).
struct GermanSearch;

impl GermanSearch {
    /// Whether `request` asks for the German `search` tailoring.
    fn asks(request: &icu_provider::DataRequest<'_>) -> bool {
        request.id.marker_attributes.as_str() == "search"
            && request.id.locale.language.as_str() == "de"
    }
}

/// Delegates the markers the tailoring does not replace to ICU4X's compiled data.
macro_rules! compiled_collation_data {
    ($($marker:ty => $baked:path),* $(,)?) => {$(
        impl icu_provider::DataProvider<$marker> for GermanSearch {
            fn load(
                &self,
                request: icu_provider::DataRequest<'_>,
            ) -> Result<icu_provider::DataResponse<$marker>, icu_provider::DataError> {
                icu_provider::DataProvider::<$marker>::load(&$baked, request)
            }
        }
    )*};
}

compiled_collation_data!(
    icu_collator::provider::CollationSpecialPrimariesV1 => icu_collator::provider::Baked,
    icu_collator::provider::CollationRootV1 => icu_collator::provider::Baked,
    icu_collator::provider::CollationDiacriticsV1 => icu_collator::provider::Baked,
    icu_collator::provider::CollationJamoV1 => icu_collator::provider::Baked,
    icu_collator::provider::CollationReorderingV1 => icu_collator::provider::Baked,
    icu_normalizer::provider::NormalizerNfdDataV1 => icu_normalizer::provider::Baked,
    icu_normalizer::provider::NormalizerNfdTablesV1 => icu_normalizer::provider::Baked,
);

impl icu_provider::DataProvider<icu_collator::provider::CollationMetadataV1> for GermanSearch {
    fn load(
        &self,
        request: icu_provider::DataRequest<'_>,
    ) -> Result<
        icu_provider::DataResponse<icu_collator::provider::CollationMetadataV1>,
        icu_provider::DataError,
    > {
        if !Self::asks(&request) {
            return icu_provider::DataProvider::load(&icu_collator::provider::Baked, request);
        }
        Ok(icu_provider::DataResponse {
            metadata: icu_provider::DataResponseMetadata::default(),
            payload: icu_provider::DataPayload::from_owned(
                icu_collator::provider::CollationMetadata {
                    bits: super::data::collation::META,
                },
            ),
        })
    }
}

impl icu_provider::DataProvider<icu_collator::provider::CollationTailoringV1> for GermanSearch {
    fn load(
        &self,
        request: icu_provider::DataRequest<'_>,
    ) -> Result<
        icu_provider::DataResponse<icu_collator::provider::CollationTailoringV1>,
        icu_provider::DataError,
    > {
        use super::data::collation::{CE32S, CES, CONTEXTS, DATA, HEADER, INDEX};
        use icu_collections::codepointtrie::{CodePointTrie, CodePointTrieHeader, TrieType};
        use zerovec::ZeroVec;
        if !Self::asks(&request) {
            return icu_provider::DataProvider::load(&icu_collator::provider::Baked, request);
        }
        let invalid = |_| icu_provider::DataError::custom("German search collation");
        let (high_start, shifted12_high_start, index3_null_offset, data_null_offset, null_value) =
            HEADER;
        let header = CodePointTrieHeader {
            high_start,
            shifted12_high_start,
            index3_null_offset,
            data_null_offset,
            null_value,
            trie_type: TrieType::Small,
        };
        let trie = CodePointTrie::try_new(
            header,
            ZeroVec::parse_bytes(INDEX).map_err(invalid)?,
            ZeroVec::parse_bytes(DATA).map_err(invalid)?,
        )
        .map_err(|_| icu_provider::DataError::custom("German search collation trie"))?;
        Ok(icu_provider::DataResponse {
            metadata: icu_provider::DataResponseMetadata::default(),
            payload: icu_provider::DataPayload::from_owned(icu_collator::provider::CollationData {
                trie,
                ces: ZeroVec::parse_bytes(CES).map_err(invalid)?,
                ce32s: ZeroVec::parse_bytes(CE32S).map_err(invalid)?,
                contexts: ZeroVec::parse_bytes(CONTEXTS).map_err(invalid)?,
            }),
        })
    }
}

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
        let co = icu_locale_core::extensions::unicode::key!("co");
        let search = locale.id.language.as_str() == "de"
            && locale
                .extensions
                .unicode
                .keywords
                .get(&co)
                .is_some_and(|value| value.to_string() == "search");
        if search {
            return icu_collator::Collator::try_new_unstable(
                &GermanSearch,
                (&locale).into(),
                options,
            )
            .ok()
            .map(|collator| Self::Added(Box::new(collator)));
        }
        icu_collator::Collator::try_new((&locale).into(), options)
            .ok()
            .map(Self::Compiled)
    }

    /// `-1`, `0` or `1`.
    pub fn compare(&self, left: &str, right: &str) -> i32 {
        let order = match self {
            Self::Compiled(collator) => collator.compare(left, right),
            Self::Added(collator) => collator.as_borrowed().compare(left, right),
        };
        match order {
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

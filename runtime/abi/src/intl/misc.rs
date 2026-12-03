//! `Intl.ListFormat`, `Intl.RelativeTimeFormat`, `Intl.Segmenter`, `Intl.DisplayNames`,
//! `Intl.DurationFormat` and the remaining locale-sensitive methods (D-426).

use super::*;

/// An `Intl.ListFormat`'s internal slots.
pub(in crate::intl) struct ListFormatRecord {}
/// An `Intl.RelativeTimeFormat`'s internal slots.
pub(in crate::intl) struct RelativeTimeFormatRecord {}
/// An `Intl.Segmenter`'s internal slots.
pub(in crate::intl) struct SegmenterRecord {}
/// A segments object's internal slots.
pub(in crate::intl) struct SegmentsRecord {}
/// A segment iterator's internal slots.
pub(in crate::intl) struct SegmentIteratorRecord {}
/// An `Intl.DisplayNames`'s internal slots.
pub(in crate::intl) struct DisplayNamesRecord {}
/// An `Intl.DurationFormat`'s internal slots.
pub(in crate::intl) struct DurationFormatRecord {}

/// Builds the remaining `Intl` constructors.
pub(super) fn install(_builder: &Builder<'_>, _intl: GcRef) {}

stub::unimplemented_natives!(
    construct_list_format,
    list_format_supported,
    list_format,
    list_format_to_parts,
    list_format_resolved,
    construct_relative_time_format,
    relative_time_format_supported,
    relative_time_format,
    relative_time_format_to_parts,
    relative_time_format_resolved,
    construct_segmenter,
    segmenter_supported,
    segmenter_segment,
    segmenter_resolved,
    segments_containing,
    segments_iterator,
    segment_iterator_next,
    construct_display_names,
    display_names_supported,
    display_names_of,
    display_names_resolved,
    construct_duration_format,
    duration_format_supported,
    duration_format,
    duration_format_to_parts,
    duration_format_resolved,
    string_to_locale_upper,
    string_to_locale_lower,
    array_to_locale_string,
    typed_array_to_locale_string
);

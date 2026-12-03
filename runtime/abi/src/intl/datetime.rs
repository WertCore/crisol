//! `Intl.DateTimeFormat` and the `Date.prototype.toLocale*String` methods (D-426).

use super::*;

/// An `Intl.DateTimeFormat`'s internal slots.
pub(in crate::intl) struct DateTimeFormatRecord {}

/// Builds `Intl.DateTimeFormat`.
pub(super) fn install(_builder: &Builder<'_>, _intl: GcRef) {}

stub::unimplemented_natives!(
    construct,
    supported,
    format_getter,
    format_to_parts,
    format_range,
    format_range_to_parts,
    resolved,
    bound_format,
    date_to_locale_string,
    date_to_locale_date_string,
    date_to_locale_time_string
);

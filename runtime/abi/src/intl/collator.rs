//! `Intl.Collator` and `String.prototype.localeCompare` (D-426).

use super::*;

/// An `Intl.Collator`'s internal slots.
pub(in crate::intl) struct CollatorRecord {}

/// Builds `Intl.Collator`.
pub(super) fn install(_builder: &Builder<'_>, _intl: GcRef) {}

stub::unimplemented_natives!(
    construct,
    supported,
    compare_getter,
    resolved,
    bound_compare,
    string_locale_compare
);

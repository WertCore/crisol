//! `Intl.ListFormat`, `Intl.RelativeTimeFormat`, `Intl.Segmenter`, `Intl.DisplayNames`,
//! `Intl.DurationFormat` and the remaining locale-sensitive methods (D-426).

use super::number::{
    Decimal, Numeric, Part, RoundingMode, RoundingType, Style, format_numeric, join_parts,
    partition_number, parts_array,
};
use super::*;

// ---- shared ---------------------------------------------------------------------------------------

/// Reads `[[RequestedLocales]]`, the options object and the matcher, as every constructor here
/// starts.
fn begin(
    locales: u64,
    options: u64,
    get_options_object: bool,
) -> Result<(Vec<String>, Option<u64>), u64> {
    let requested = canonicalize_locale_list(locales)?;
    let options = if get_options_object {
        options_object(options)?
    } else {
        coerce_options(options)?
    };
    Ok((requested, options))
}

/// The supported numbering systems, as `nu` values.
fn numbering_supported(value: &str) -> bool {
    locale::NUMBERING_SYSTEMS.contains(&value)
}

/// Reads and validates a `numberingSystem` option.
fn numbering_option(options: Option<u64>) -> Result<Option<String>, u64> {
    let numbering = string_option(options, "numberingSystem", &[], None)?;
    if numbering.as_deref().is_some_and(|n| !is_type_sequence(n)) {
        return Err(range_error("numberingSystem is invalid"));
    }
    Ok(numbering.map(|n| n.to_ascii_lowercase()))
}

/// Generates a `supportedLocalesOf`.
macro_rules! supported_of {
    ($name:ident) => {
        pub(in crate::intl) extern "C" fn $name(
            _closure: u64,
            _this_value: u64,
            _new_target: u64,
            argc: u64,
            argv: *const u64,
        ) -> u64 {
            let args = arguments(argc, argv, 2);
            supported_locales(args[0], args[1])
        }
    };
}

supported_of!(list_format_supported);
supported_of!(relative_time_format_supported);
supported_of!(segmenter_supported);
supported_of!(display_names_supported);
supported_of!(duration_format_supported);

/// Runs a constructor body over its receiver.
fn construct_with(
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
    kind: &str,
    body: impl FnOnce(u64, u64) -> Result<Slots, u64>,
) -> u64 {
    if is_undefined(new_target) {
        return type_error(&format!("Intl.{kind} must be called with new"));
    }
    let args = arguments(argc, argv, 2);
    with_rooted(&[this_value, args[0], args[1]], || {
        let object = constructed(this_value, new_target, kind);
        with_rooted(&[object], || {
            done(body(args[0], args[1]).map(|slots| {
                set_slots(object, slots);
                object
            }))
        })
    })
}

/// Builds the remaining `Intl` constructors.
pub(super) fn install(builder: &Builder<'_>, intl: GcRef) {
    let (_, prototype) = builder.constructor(
        intl,
        "ListFormat",
        N::ListFormat,
        0,
        Some(N::ListFormat_supportedLocalesOf),
    );
    builder.method(prototype, "format", N::ListFormat_format, 1);
    builder.method(prototype, "formatToParts", N::ListFormat_formatToParts, 1);
    builder.method(
        prototype,
        "resolvedOptions",
        N::ListFormat_resolvedOptions,
        0,
    );

    let (_, prototype) = builder.constructor(
        intl,
        "RelativeTimeFormat",
        N::RelativeTimeFormat,
        0,
        Some(N::RelativeTimeFormat_supportedLocalesOf),
    );
    builder.method(prototype, "format", N::RelativeTimeFormat_format, 2);
    builder.method(
        prototype,
        "formatToParts",
        N::RelativeTimeFormat_formatToParts,
        2,
    );
    builder.method(
        prototype,
        "resolvedOptions",
        N::RelativeTimeFormat_resolvedOptions,
        0,
    );

    let (_, prototype) = builder.constructor(
        intl,
        "Segmenter",
        N::Segmenter,
        0,
        Some(N::Segmenter_supportedLocalesOf),
    );
    builder.method(prototype, "segment", N::Segmenter_segment, 1);
    builder.method(
        prototype,
        "resolvedOptions",
        N::Segmenter_resolvedOptions,
        0,
    );
    let segments = builder.hidden_prototype(prototype, INTL_TARGET, "Segments");
    builder.method(segments, "containing", N::Segments_containing, 1);
    builder.symbol_method(
        segments,
        "iterator",
        N::Segments_iterator,
        "[Symbol.iterator]",
    );
    let iterator = builder.hidden_prototype(prototype, INTL_BOUND, "SegmentIterator");
    if let Some(parent) = ITERATOR_PROTOTYPE.with(std::cell::Cell::get) {
        builder.set_prototype(iterator, parent);
    }
    builder.method(iterator, "next", N::SegmentIterator_next, 0);
    builder.tag(iterator, "Segmenter String Iterator");

    let (_, prototype) = builder.constructor(
        intl,
        "DisplayNames",
        N::DisplayNames,
        2,
        Some(N::DisplayNames_supportedLocalesOf),
    );
    builder.method(prototype, "of", N::DisplayNames_of, 1);
    builder.method(
        prototype,
        "resolvedOptions",
        N::DisplayNames_resolvedOptions,
        0,
    );

    let (_, prototype) = builder.constructor(
        intl,
        "DurationFormat",
        N::DurationFormat,
        0,
        Some(N::DurationFormat_supportedLocalesOf),
    );
    builder.method(prototype, "format", N::DurationFormat_format, 1);
    builder.method(
        prototype,
        "formatToParts",
        N::DurationFormat_formatToParts,
        1,
    );
    builder.method(
        prototype,
        "resolvedOptions",
        N::DurationFormat_resolvedOptions,
        0,
    );
}

/// The slots of `this` as `$variant`, or the `TypeError`.
macro_rules! this_slots {
    ($value:expr, $variant:ident, $name:literal) => {
        match slots_of($value) {
            Some(Slots::$variant(record)) => record,
            _ => return type_error(concat!("this is not an Intl.", $name)),
        }
    };
}

// ---- Intl.ListFormat ------------------------------------------------------------------------------

/// An `Intl.ListFormat`'s internal slots.
pub(in crate::intl) struct ListFormatRecord {
    pub locale: String,
    pub data_locale: String,
    pub kind: String,
    pub style: String,
}

/// `new Intl.ListFormat(locales, options)`.
pub(in crate::intl) extern "C" fn construct_list_format(
    _closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    construct_with(
        this_value,
        new_target,
        argc,
        argv,
        "ListFormat",
        |locales, options| {
            let (requested, options) = begin(locales, options, true)?;
            matcher_option(options)?;
            let resolved = resolve_locale(&requested, &[], &|_, _, _| false, &|_, _| None);
            let kind = string_option(
                options,
                "type",
                &["conjunction", "disjunction", "unit"],
                Some("conjunction"),
            )?
            .unwrap_or_default();
            let style =
                string_option(options, "style", &["long", "short", "narrow"], Some("long"))?
                    .unwrap_or_default();
            Ok(Slots::ListFormat(Rc::new(ListFormatRecord {
                locale: resolved.locale,
                data_locale: resolved.data_locale,
                kind,
                style,
            })))
        },
    )
}

/// `StringListFromIterable(iterable)`.
fn string_list(iterable: u64) -> Result<Vec<String>, u64> {
    if is_undefined(iterable) {
        return Ok(Vec::new());
    }
    let iterator = with_rooted(&[iterable], || get_iterator_sync(iterable))?;
    with_rooted(&[iterator], || {
        let mut list = Vec::new();
        while let Some(value) = iterator_step(iterator)? {
            if Value::from_bits(value).kind() != crisol_value::Kind::String {
                let error = type_error("a list element must be a string");
                let _ = with_rooted(&[error], || iterator_close(iterator));
                return Err(error);
            }
            list.push(string_text(value).unwrap_or_default());
        }
        Ok(list)
    })
}

/// The parts of a formatted list.
fn list_parts(record: &ListFormatRecord, list: &[String]) -> Vec<Part> {
    icu::list_parts(&record.data_locale, &record.kind, &record.style, list)
}

/// `Intl.ListFormat.prototype.format(list)`.
pub(in crate::intl) extern "C" fn list_format(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, ListFormat, "ListFormat");
    let list = arguments(argc, argv, 1)[0];
    done(string_list(list).map(|list| string(&join_parts(&list_parts(&record, &list)))))
}

/// `Intl.ListFormat.prototype.formatToParts(list)`.
pub(in crate::intl) extern "C" fn list_format_to_parts(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, ListFormat, "ListFormat");
    let list = arguments(argc, argv, 1)[0];
    done(string_list(list).map(|list| parts_array(&list_parts(&record, &list), None)))
}

/// `Intl.ListFormat.prototype.resolvedOptions()`.
pub(in crate::intl) extern "C" fn list_format_resolved(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, ListFormat, "ListFormat");
    let object = new_object();
    with_rooted(&[object], || {
        put_string(object, "locale", &record.locale);
        put_string(object, "type", &record.kind);
        put_string(object, "style", &record.style);
        object
    })
}

// ---- Intl.RelativeTimeFormat ----------------------------------------------------------------------

/// An `Intl.RelativeTimeFormat`'s internal slots.
pub(in crate::intl) struct RelativeTimeFormatRecord {
    pub locale: String,
    pub data_locale: String,
    pub numbering_system: String,
    pub style: String,
    pub numeric: String,
}

/// `new Intl.RelativeTimeFormat(locales, options)`.
pub(in crate::intl) extern "C" fn construct_relative_time_format(
    _closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    construct_with(
        this_value,
        new_target,
        argc,
        argv,
        "RelativeTimeFormat",
        |locales, options| {
            let (requested, options) = begin(locales, options, false)?;
            let roots: Vec<u64> = options.into_iter().collect();
            with_rooted(&roots, || {
                matcher_option(options)?;
                let numbering = numbering_option(options)?;
                let resolved = resolve_locale(
                    &requested,
                    &[("nu", numbering)],
                    &|_, _, value| numbering_supported(value),
                    &|locale, _| Some(icu::default_numbering_system(locale).to_owned()),
                );
                let style =
                    string_option(options, "style", &["long", "short", "narrow"], Some("long"))?
                        .unwrap_or_default();
                let numeric =
                    string_option(options, "numeric", &["always", "auto"], Some("always"))?
                        .unwrap_or_default();
                Ok(Slots::RelativeTimeFormat(Rc::new(
                    RelativeTimeFormatRecord {
                        locale: resolved.locale,
                        data_locale: resolved.data_locale,
                        numbering_system: resolved.keywords[0]
                            .clone()
                            .unwrap_or_else(|| "latn".to_owned()),
                        style,
                        numeric,
                    },
                )))
            })
        },
    )
}

/// `SingularRelativeTimeUnit(unit)`.
fn singular_unit(unit: &str) -> Option<&'static str> {
    Some(match unit {
        "second" | "seconds" => "second",
        "minute" | "minutes" => "minute",
        "hour" | "hours" => "hour",
        "day" | "days" => "day",
        "week" | "weeks" => "week",
        "month" | "months" => "month",
        "quarter" | "quarters" => "quarter",
        "year" | "years" => "year",
        _ => return None,
    })
}

/// `PartitionRelativeTimePattern(relativeTimeFormat, value, unit)`.
fn relative_parts(
    record: &RelativeTimeFormatRecord,
    value: u64,
    unit: u64,
) -> Result<Vec<(Part, Option<&'static str>)>, u64> {
    let value = to_number_value(value)?;
    let unit = string_of(unit)?;
    if !value.is_finite() {
        return Err(range_error("the value must be finite"));
    }
    let unit = singular_unit(&unit).ok_or_else(|| range_error(&format!("{unit} is not a unit")))?;
    let negative = value.is_sign_negative();
    let number_record = number::plain_record(&record.data_locale, &record.numbering_system);
    let rounded = Numeric::from_f64(value.abs());
    let text = match &rounded {
        Numeric::Finite(sign, decimal) => {
            format_numeric(&number_record.digits, *sign, decimal).text
        }
        _ => rounded.plain_text(),
    };
    // `ToString(value)` names the word `numeric: "auto"` looks for, so `-0` is `0`'s.
    let auto_word = (record.numeric == "auto").then_some(value < 0.0);
    let relative = icu::relative_time(
        &record.data_locale,
        unit,
        &record.style,
        auto_word,
        negative,
        &text,
    )
    .unwrap_or_else(|| {
        if negative {
            icu::Relative::Around(String::new(), format!(" {unit} ago"))
        } else {
            icu::Relative::Around("in ".to_owned(), format!(" {unit}"))
        }
    });
    let (before, after) = match relative {
        icu::Relative::Word(text) => return Ok(vec![(("literal", text), None)]),
        icu::Relative::Around(before, after) => (before, after),
    };
    let number_parts = partition_number(&number_record, &rounded);
    let mut parts: Vec<(Part, Option<&'static str>)> = Vec::new();
    if !before.is_empty() {
        parts.push((("literal", before), None));
    }
    for part in number_parts {
        parts.push((part, Some(unit)));
    }
    if !after.is_empty() {
        parts.push((("literal", after), None));
    }
    Ok(parts)
}

/// `Intl.RelativeTimeFormat.prototype.format(value, unit)`.
pub(in crate::intl) extern "C" fn relative_time_format(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, RelativeTimeFormat, "RelativeTimeFormat");
    let args = arguments(argc, argv, 2);
    with_rooted(&[args[0], args[1]], || {
        done(relative_parts(&record, args[0], args[1]).map(|parts| {
            string(
                &parts
                    .iter()
                    .map(|((_, text), _)| text.as_str())
                    .collect::<String>(),
            )
        }))
    })
}

/// `Intl.RelativeTimeFormat.prototype.formatToParts(value, unit)`.
pub(in crate::intl) extern "C" fn relative_time_format_to_parts(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, RelativeTimeFormat, "RelativeTimeFormat");
    let args = arguments(argc, argv, 2);
    with_rooted(&[args[0], args[1]], || {
        done(relative_parts(&record, args[0], args[1]).map(|parts| unit_parts_array(&parts)))
    })
}

/// `Intl.RelativeTimeFormat.prototype.resolvedOptions()`.
pub(in crate::intl) extern "C" fn relative_time_format_resolved(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, RelativeTimeFormat, "RelativeTimeFormat");
    let object = new_object();
    with_rooted(&[object], || {
        put_string(object, "locale", &record.locale);
        put_string(object, "style", &record.style);
        put_string(object, "numeric", &record.numeric);
        put_string(object, "numberingSystem", &record.numbering_system);
        object
    })
}

// ---- Intl.Segmenter -------------------------------------------------------------------------------

/// An `Intl.Segmenter`'s internal slots.
pub(in crate::intl) struct SegmenterRecord {
    pub locale: String,
    pub granularity: String,
}

/// A segments object's internal slots: the segmenter's granularity and the string with its
/// boundaries.
pub(in crate::intl) struct SegmentsRecord {
    granularity: String,
    units: Vec<u16>,
    breaks: Vec<usize>,
    word_like: Vec<bool>,
}

/// A segment iterator's internal slots.
pub(in crate::intl) struct SegmentIteratorRecord {
    segments: Rc<SegmentsRecord>,
    position: std::cell::Cell<usize>,
}

/// `new Intl.Segmenter(locales, options)`.
pub(in crate::intl) extern "C" fn construct_segmenter(
    _closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    construct_with(
        this_value,
        new_target,
        argc,
        argv,
        "Segmenter",
        |locales, options| {
            let (requested, options) = begin(locales, options, true)?;
            matcher_option(options)?;
            let resolved = resolve_locale(&requested, &[], &|_, _, _| false, &|_, _| None);
            let granularity = string_option(
                options,
                "granularity",
                &["grapheme", "word", "sentence"],
                Some("grapheme"),
            )?
            .unwrap_or_default();
            Ok(Slots::Segmenter(Rc::new(SegmenterRecord {
                locale: resolved.locale,
                granularity,
            })))
        },
    )
}

/// `Intl.Segmenter.prototype.segment(string)`.
pub(in crate::intl) extern "C" fn segmenter_segment(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, Segmenter, "Segmenter");
    let value = arguments(argc, argv, 1)[0];
    let units = match with_rooted(&[value], || {
        if Value::from_bits(value).kind() == crisol_value::Kind::Symbol {
            return Err(type_error("cannot convert a symbol to a string"));
        }
        argument_units(value)
    }) {
        Ok(units) => units,
        Err(thrown) => return thrown,
    };
    let (breaks, word_like) = icu::segment(&record.locale, &record.granularity, &units);
    let object = new_object_of("Segments");
    set_slots(
        object,
        Slots::Segments(Rc::new(SegmentsRecord {
            granularity: record.granularity.clone(),
            units,
            breaks,
            word_like,
        })),
    );
    object
}

/// `CreateSegmentDataObject(segmenter, string, startIndex, endIndex)`.
fn segment_data(segments: &SegmentsRecord, start: usize, end: usize) -> u64 {
    let object = new_object();
    with_rooted(&[object], || {
        let segment = new_string_units(&segments.units[start..end]);
        put(object, "segment", segment);
        #[expect(clippy::cast_precision_loss, reason = "a string index fits")]
        put(object, "index", number(start as f64));
        let input = new_string_units(&segments.units);
        put(object, "input", input);
        if segments.granularity == "word" {
            let index = segments.breaks.iter().position(|b| *b == end).unwrap_or(0);
            let like = segments.word_like.get(index).copied().unwrap_or(false);
            put(object, "isWordLike", boolean(like).to_bits());
        }
        object
    })
}

/// The segment containing code unit `index`: its start and end.
fn segment_around(segments: &SegmentsRecord, index: usize) -> Option<(usize, usize)> {
    if index >= segments.units.len() {
        return None;
    }
    let end = *segments.breaks.iter().find(|b| **b > index)?;
    let start = segments
        .breaks
        .iter()
        .rev()
        .find(|b| **b <= index)
        .copied()
        .unwrap_or(0);
    Some((start, end))
}

/// `%SegmentsPrototype%.containing(index)`.
pub(in crate::intl) extern "C" fn segments_containing(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let segments = this_slots!(this_value, Segments, "Segments");
    let index = arguments(argc, argv, 1)[0];
    let n = match with_rooted(&[index], || to_integer_or_infinity(index)) {
        Ok(n) => n,
        Err(thrown) => return thrown,
    };
    if n < 0.0 || !n.is_finite() {
        return undefined();
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked"
    )]
    match segment_around(&segments, n as usize) {
        Some((start, end)) => segment_data(&segments, start, end),
        None => undefined(),
    }
}

/// `%SegmentsPrototype%[@@iterator]()`.
pub(in crate::intl) extern "C" fn segments_iterator(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let segments = this_slots!(this_value, Segments, "Segments");
    let object = new_object_of("SegmentIterator");
    set_slots(
        object,
        Slots::SegmentIterator(Rc::new(SegmentIteratorRecord {
            segments,
            position: std::cell::Cell::new(0),
        })),
    );
    object
}

/// `%SegmentIteratorPrototype%.next()`.
pub(in crate::intl) extern "C" fn segment_iterator_next(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let iterator = this_slots!(this_value, SegmentIterator, "Segmenter String Iterator");
    let start = iterator.position.get();
    let result = new_object();
    with_rooted(&[result], || {
        match segment_around(&iterator.segments, start) {
            Some((_, end)) => {
                iterator.position.set(end);
                let data = segment_data(&iterator.segments, start, end);
                put(result, "value", data);
                put(result, "done", Value::FALSE.to_bits());
            }
            None => {
                put(result, "value", undefined());
                put(result, "done", Value::TRUE.to_bits());
            }
        }
        result
    })
}

/// `Intl.Segmenter.prototype.resolvedOptions()`.
pub(in crate::intl) extern "C" fn segmenter_resolved(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, Segmenter, "Segmenter");
    let object = new_object();
    with_rooted(&[object], || {
        put_string(object, "locale", &record.locale);
        put_string(object, "granularity", &record.granularity);
        object
    })
}

// ---- Intl.DisplayNames ----------------------------------------------------------------------------

/// An `Intl.DisplayNames`'s internal slots.
pub(in crate::intl) struct DisplayNamesRecord {
    pub locale: String,
    pub style: String,
    pub kind: String,
    pub fallback: String,
    pub language_display: Option<String>,
}

/// `new Intl.DisplayNames(locales, options)`.
pub(in crate::intl) extern "C" fn construct_display_names(
    _closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    construct_with(
        this_value,
        new_target,
        argc,
        argv,
        "DisplayNames",
        |locales, options| {
            let (requested, options) = begin(locales, options, true)?;
            matcher_option(options)?;
            let resolved = resolve_locale(&requested, &[], &|_, _, _| false, &|_, _| None);
            let style =
                string_option(options, "style", &["narrow", "short", "long"], Some("long"))?
                    .unwrap_or_default();
            let kind = string_option(
                options,
                "type",
                &[
                    "language",
                    "region",
                    "script",
                    "currency",
                    "calendar",
                    "dateTimeField",
                ],
                None,
            )?
            .ok_or_else(|| type_error("DisplayNames needs a type"))?;
            let fallback = string_option(options, "fallback", &["code", "none"], Some("code"))?
                .unwrap_or_default();
            let language_display = string_option(
                options,
                "languageDisplay",
                &["dialect", "standard"],
                Some("dialect"),
            )?;
            Ok(Slots::DisplayNames(Rc::new(DisplayNamesRecord {
                locale: resolved.locale,
                style,
                language_display: (kind == "language").then_some(language_display).flatten(),
                kind,
                fallback,
            })))
        },
    )
}

/// `CanonicalCodeForDisplayNames(type, code)`, or the `RangeError`.
fn canonical_code(kind: &str, code: &str) -> Result<String, u64> {
    let invalid = || range_error(&format!("{code} is not a valid {kind} code"));
    let alpha = |s: &str| s.bytes().all(|b| b.is_ascii_alphabetic());
    match kind {
        "language" => {
            // A `unicode_language_id`: no extensions, not the root alone.
            if code.split('-').any(|part| part.len() == 1) || code.eq_ignore_ascii_case("root") {
                return Err(invalid());
            }
            let canonical = icu::canonicalize_tag(code).ok_or_else(invalid)?;
            Ok(canonical)
        }
        "region" => {
            let valid = (code.len() == 2 && alpha(code))
                || (code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()));
            if !valid {
                return Err(invalid());
            }
            Ok(code.to_ascii_uppercase())
        }
        "script" => {
            if code.len() != 4 || !alpha(code) {
                return Err(invalid());
            }
            let mut text = code.to_ascii_lowercase();
            text[..1].make_ascii_uppercase();
            Ok(text)
        }
        "calendar" => {
            if !is_type_sequence(code) {
                return Err(invalid());
            }
            Ok(datetime::calendar_alias(&code.to_ascii_lowercase()))
        }
        "dateTimeField" => {
            const FIELDS: [&str; 12] = [
                "era",
                "year",
                "quarter",
                "month",
                "weekOfYear",
                "weekday",
                "day",
                "dayPeriod",
                "hour",
                "minute",
                "second",
                "timeZoneName",
            ];
            if !FIELDS.contains(&code) {
                return Err(invalid());
            }
            Ok(code.to_owned())
        }
        _ => {
            if code.len() != 3 || !alpha(code) {
                return Err(invalid());
            }
            Ok(code.to_ascii_uppercase())
        }
    }
}

/// `Intl.DisplayNames.prototype.of(code)`.
pub(in crate::intl) extern "C" fn display_names_of(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, DisplayNames, "DisplayNames");
    let code = arguments(argc, argv, 1)[0];
    with_rooted(&[code], || {
        done((|| {
            let code = string_of(code)?;
            let canonical = canonical_code(&record.kind, &code)?;
            match icu::display_name(&record.locale, &record.kind, &canonical) {
                Some(name) => Ok(string(&name)),
                None if record.fallback == "code" => Ok(string(&canonical)),
                None => Ok(undefined()),
            }
        })())
    })
}

/// `Intl.DisplayNames.prototype.resolvedOptions()`.
pub(in crate::intl) extern "C" fn display_names_resolved(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, DisplayNames, "DisplayNames");
    let object = new_object();
    with_rooted(&[object], || {
        put_string(object, "locale", &record.locale);
        put_string(object, "style", &record.style);
        put_string(object, "type", &record.kind);
        put_string(object, "fallback", &record.fallback);
        if let Some(display) = &record.language_display {
            put_string(object, "languageDisplay", display);
        }
        object
    })
}

// ---- Intl.DurationFormat --------------------------------------------------------------------------

/// The duration units, largest first.
const DURATION_UNITS: [&str; 10] = [
    "years",
    "months",
    "weeks",
    "days",
    "hours",
    "minutes",
    "seconds",
    "milliseconds",
    "microseconds",
    "nanoseconds",
];

/// An `Intl.DurationFormat`'s internal slots.
pub(in crate::intl) struct DurationFormatRecord {
    pub locale: String,
    pub data_locale: String,
    pub numbering_system: String,
    pub style: String,
    /// Each unit's style and display, in [`DURATION_UNITS`] order.
    pub units: Vec<(String, String)>,
    pub fractional_digits: Option<i32>,
}

/// `new Intl.DurationFormat(locales, options)`.
pub(in crate::intl) extern "C" fn construct_duration_format(
    _closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    construct_with(
        this_value,
        new_target,
        argc,
        argv,
        "DurationFormat",
        |locales, options| {
            create_duration_format(locales, options)
                .map(|record| Slots::DurationFormat(Rc::new(record)))
        },
    )
}

/// The body of `new Intl.DurationFormat(locales, options)`: the record it makes.
fn create_duration_format(locales: u64, options: u64) -> Result<DurationFormatRecord, u64> {
    {
        {
            let (requested, options) = begin(locales, options, true)?;
            let roots: Vec<u64> = options.into_iter().collect();
            with_rooted(&roots, || {
                matcher_option(options)?;
                let numbering = numbering_option(options)?;
                let resolved = resolve_locale(
                    &requested,
                    &[("nu", numbering)],
                    &|_, _, value| numbering_supported(value),
                    &|locale, _| Some(icu::default_numbering_system(locale).to_owned()),
                );
                let style = string_option(
                    options,
                    "style",
                    &["long", "short", "narrow", "digital"],
                    Some("short"),
                )?
                .unwrap_or_default();
                let mut units = Vec::new();
                let mut previous = String::new();
                for unit in DURATION_UNITS {
                    let (values, digital_base): (&[&str], &str) = match unit {
                        "years" | "months" | "weeks" | "days" => {
                            (&["long", "short", "narrow"], "short")
                        }
                        "hours" | "minutes" | "seconds" => (
                            &["long", "short", "narrow", "numeric", "2-digit"],
                            "numeric",
                        ),
                        _ => (&["long", "short", "narrow", "numeric"], "numeric"),
                    };
                    let mut unit_style = string_option(options, unit, values, None)?;
                    let mut display_default = "always";
                    if unit_style.is_none() {
                        if style == "digital" {
                            if !matches!(unit, "hours" | "minutes" | "seconds") {
                                display_default = "auto";
                            }
                            unit_style = Some(digital_base.to_owned());
                        } else if matches!(previous.as_str(), "fractional" | "numeric" | "2-digit")
                        {
                            if !matches!(unit, "minutes" | "seconds") {
                                display_default = "auto";
                            }
                            unit_style = Some("numeric".to_owned());
                        } else {
                            display_default = "auto";
                            unit_style = Some(style.clone());
                        }
                    }
                    let mut unit_style = unit_style.unwrap_or_default();
                    if unit_style == "numeric"
                        && matches!(unit, "milliseconds" | "microseconds" | "nanoseconds")
                    {
                        unit_style = "fractional".to_owned();
                        display_default = "auto";
                    }
                    let display = string_option(
                        options,
                        &format!("{unit}Display"),
                        &["auto", "always"],
                        Some(display_default),
                    )?
                    .unwrap_or_default();
                    if display == "always" && unit_style == "fractional" {
                        return Err(range_error("a fractional unit cannot always display"));
                    }
                    if previous == "fractional" && unit_style != "fractional" {
                        return Err(range_error(
                            "units after a fractional unit must be fractional",
                        ));
                    }
                    if matches!(previous.as_str(), "numeric" | "2-digit") {
                        if !matches!(unit_style.as_str(), "fractional" | "numeric" | "2-digit") {
                            return Err(range_error("units after a numeric unit must be numeric"));
                        }
                        if matches!(unit, "minutes" | "seconds") {
                            unit_style = "2-digit".to_owned();
                        }
                    }
                    previous.clone_from(&unit_style);
                    units.push((unit_style, display));
                }
                let fractional_digits = number_option(options, "fractionalDigits", 0, 9, None)?;
                Ok(DurationFormatRecord {
                    locale: resolved.locale,
                    data_locale: resolved.data_locale,
                    numbering_system: resolved.keywords[0]
                        .clone()
                        .unwrap_or_else(|| "latn".to_owned()),
                    style,
                    units,
                    fractional_digits,
                })
            })
        }
    }
}

/// `Temporal.Duration.prototype.toLocaleString(locales, options)` with `Intl` present: the
/// duration's own fields formatted by `new Intl.DurationFormat(locales, options)`.
pub(in crate::intl) fn duration_to_locale(fields: &[f64; 10], locales: u64, options: u64) -> u64 {
    with_rooted(&[locales, options], || {
        done(create_duration_format(locales, options).map(|record| {
            let parts = duration_parts(&record, fields);
            string(
                &parts
                    .iter()
                    .map(|((_, text), _)| text.as_str())
                    .collect::<String>(),
            )
        }))
    })
}

/// `ToIntegerIfIntegral(value)`.
fn integer_if_integral(value: u64) -> Result<f64, u64> {
    let number = to_number_value(value)?;
    if !number.is_finite() || number.trunc() != number {
        return Err(range_error("a duration field must be an integer"));
    }
    Ok(number + 0.0)
}

/// `ToDurationRecord(input)`: the ten fields, in [`DURATION_UNITS`] order.
fn duration_record(input: u64) -> Result<[f64; 10], u64> {
    // A `Temporal.Duration` is read from its internal slots, not through its getters.
    if let Some(fields) = TEMPORAL_HOOKS
        .get()
        .and_then(|hooks| (hooks.duration_fields)(input))
    {
        return Ok(fields);
    }
    if !is_object(input) {
        if Value::from_bits(input).kind() == crisol_value::Kind::String {
            // `ToTemporalDuration` of an ISO 8601 duration string.
            return parse_duration_string(&string_of(input)?);
        }
        return Err(type_error("a duration must be an object"));
    }
    let mut fields = [0.0; 10];
    let mut any = false;
    // Read in alphabetical order, as the specification does.
    let mut order: Vec<(usize, &str)> = DURATION_UNITS.iter().copied().enumerate().collect();
    order.sort_by_key(|(_, name)| *name);
    for (index, name) in order {
        let value = get(input, name)?;
        if !is_undefined(value) {
            any = true;
            fields[index] = with_rooted(&[value], || integer_if_integral(value))?;
        }
    }
    if !any {
        return Err(type_error("a duration needs at least one field"));
    }
    let positive = fields.iter().any(|f| *f > 0.0);
    let negative = fields.iter().any(|f| *f < 0.0);
    if positive && negative {
        return Err(range_error("a duration's fields must share a sign"));
    }
    if fields[..3].iter().any(|f| f.abs() >= 4_294_967_296.0) {
        return Err(range_error("a duration's calendar fields are out of range"));
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "each field is an integer below 2^64"
    )]
    let exact = |field: f64| field as i128;
    let nanoseconds = exact(fields[3]) * 86_400_000_000_000
        + exact(fields[4]) * 3_600_000_000_000
        + exact(fields[5]) * 60_000_000_000
        + exact(fields[6]) * 1_000_000_000
        + exact(fields[7]) * 1_000_000
        + exact(fields[8]) * 1_000
        + exact(fields[9]);
    if nanoseconds.abs() / 1_000_000_000 >= 9_007_199_254_740_992 {
        return Err(range_error("a duration's time fields are out of range"));
    }
    Ok(fields)
}

/// An ISO 8601 duration string (`P1Y2M3W4DT5H6M7.008S`) as `Temporal.Duration.from` reads it.
#[cfg(feature = "temporal")]
fn parse_duration_string(text: &str) -> Result<[f64; 10], u64> {
    let duration: temporal_rs::Duration = text
        .parse()
        .map_err(|_| range_error(&format!("{text} is not a valid duration string")))?;
    #[expect(clippy::cast_precision_loss, reason = "a duration field is a double")]
    Ok([
        duration.years() as f64,
        duration.months() as f64,
        duration.weeks() as f64,
        duration.days() as f64,
        duration.hours() as f64,
        duration.minutes() as f64,
        duration.seconds() as f64,
        duration.milliseconds() as f64,
        duration.microseconds() as f64,
        duration.nanoseconds() as f64,
    ])
}

/// Without `Temporal` compiled in there is no duration string syntax to read.
#[cfg(not(feature = "temporal"))]
fn parse_duration_string(_text: &str) -> Result<[f64; 10], u64> {
    Err(range_error("a duration string is not supported"))
}

/// The exact value of an integral double, as a non-negative decimal.
fn exact_integer(value: f64) -> Decimal {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "an integral duration field, below 2^127 in magnitude"
    )]
    let magnitude = value.abs() as u128;
    Decimal {
        digits: num_bigint::BigUint::from(magnitude),
        exponent: 0,
    }
}

/// The singular unit names `Intl.NumberFormat` formats.
const SINGULAR: [&str; 10] = [
    "year",
    "month",
    "week",
    "day",
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
];

/// A field as an exact decimal, with the smaller fractional units folded into it.
fn field_decimal(fields: &[f64; 10], index: usize, fold: bool) -> (bool, Decimal) {
    let negative =
        fields[index] < 0.0 || (fields[index] == 0.0 && fields[index].is_sign_negative());
    // Each field's exact mathematical value: `4503599627370497000` is the double
    // 4503599627370497024, and the sum carries every digit of it.
    let mut total = exact_integer(fields[index]);
    if fold {
        for (offset, smaller) in (index + 1..10).enumerate() {
            let shift = -3 * i32::try_from(offset + 1).unwrap_or(0);
            total = add_decimals(&total, &exact_integer(fields[smaller]).shifted(shift));
        }
    }
    (negative, total)
}

/// The sum of two exact decimals.
fn add_decimals(left: &Decimal, right: &Decimal) -> Decimal {
    let exponent = left.exponent.min(right.exponent);
    let scale = |value: &Decimal| {
        &value.digits
            * num_bigint::BigUint::from(10u8)
                .pow(u32::try_from(value.exponent - exponent).unwrap_or(0))
    };
    Decimal {
        digits: scale(left) + scale(right),
        exponent,
    }
}

/// `PartitionDurationFormatPattern(durationFormat, duration)`, as list elements of parts.
fn duration_parts(
    record: &DurationFormatRecord,
    fields: &[f64; 10],
) -> Vec<(Part, Option<&'static str>)> {
    let mut elements: Vec<Vec<(Part, Option<&'static str>)>> = Vec::new();
    let mut sign_shown = false;
    let duration_negative = fields.iter().any(|f| *f < 0.0);
    let mut numeric: Vec<(Part, Option<&'static str>)> = Vec::new();
    let mut index = 0;
    while index < 10 {
        let (style, display) = &record.units[index];
        let next_fractional = record
            .units
            .get(index + 1)
            .is_some_and(|(next, _)| next == "fractional");
        let fold = matches!(index, 6..=8) && next_fractional;
        let (_, value) = field_decimal(fields, index, fold);
        let mut number = number::plain_record(&record.data_locale, &record.numbering_system);
        if fold {
            number.digits.minimum_fraction = record.fractional_digits.unwrap_or(0);
            number.digits.maximum_fraction = record.fractional_digits.unwrap_or(9);
            number.digits.mode = RoundingMode::Trunc;
            number.digits.rounding_type = RoundingType::FractionDigits;
        }
        let negative = duration_negative;
        if matches!(style.as_str(), "numeric" | "2-digit") {
            // Hours, minutes and seconds as one `h:mm:ss` element.
            // A zero unit with `auto` display is left out — except minutes between a shown
            // hour and shown seconds (`1:00:01`).
            let zero = value.is_zero();
            let required = index == 5
                && !numeric.is_empty()
                && (record.units[6].1 == "always" || fields[6..].iter().any(|f| *f != 0.0));
            if !zero || display != "auto" || required {
                if !numeric.is_empty() {
                    numeric.push((("literal", ":".to_owned()), None));
                }
                number.digits.minimum_integer = if style == "2-digit" { 2 } else { 1 };
                number.use_grouping = None;
                if !sign_shown && negative {
                    numeric.push((("minusSign", "-".to_owned()), Some(SINGULAR[index])));
                    sign_shown = true;
                }
                numeric.extend(
                    partition_number(&number, &Numeric::Finite(false, value))
                        .into_iter()
                        .map(|part| (part, Some(SINGULAR[index]))),
                );
            }
            if fold {
                break;
            }
            index += 1;
            continue;
        }
        if style == "fractional" {
            index += 1;
            continue;
        }
        let zero = value.is_zero();
        if display == "always" || !zero {
            number.style = Style::Unit;
            number.unit = Some(SINGULAR[index].to_owned());
            number.unit_display.clone_from(style);
            let shown_negative = negative && !sign_shown;
            if negative {
                sign_shown = true;
            }
            number.sign_display = if shown_negative { "auto" } else { "never" }.to_owned();
            elements.push(
                partition_number(&number, &Numeric::Finite(negative, value))
                    .into_iter()
                    .map(|part| (part, Some(SINGULAR[index])))
                    .collect(),
            );
        }
        if fold {
            break;
        }
        index += 1;
    }
    if !numeric.is_empty() {
        elements.push(numeric);
    }
    let style = if record.style == "digital" {
        "short"
    } else {
        record.style.as_str()
    };
    let texts: Vec<String> = elements
        .iter()
        .map(|parts| parts.iter().map(|((_, text), _)| text.as_str()).collect())
        .collect();
    let list = icu::list_parts(&record.data_locale, "unit", style, &texts);
    // Re-expand each list element into its number parts.
    let mut out = Vec::new();
    let mut next = 0;
    for (kind, text) in list {
        if kind == "element" {
            if let Some(parts) = elements.get(next) {
                out.extend(parts.iter().cloned());
            } else {
                out.push((("literal", text), None));
            }
            next += 1;
        } else {
            out.push((("literal", text), None));
        }
    }
    out
}

/// `Intl.DurationFormat.prototype.format(duration)`.
pub(in crate::intl) extern "C" fn duration_format(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, DurationFormat, "DurationFormat");
    let input = arguments(argc, argv, 1)[0];
    with_rooted(&[input], || {
        done(duration_record(input).map(|fields| {
            let parts = duration_parts(&record, &fields);
            string(
                &parts
                    .iter()
                    .map(|((_, text), _)| text.as_str())
                    .collect::<String>(),
            )
        }))
    })
}

/// `Intl.DurationFormat.prototype.formatToParts(duration)`.
pub(in crate::intl) extern "C" fn duration_format_to_parts(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, DurationFormat, "DurationFormat");
    let input = arguments(argc, argv, 1)[0];
    with_rooted(&[input], || {
        done(
            duration_record(input)
                .map(|fields| unit_parts_array(&duration_parts(&record, &fields))),
        )
    })
}

/// `Intl.DurationFormat.prototype.resolvedOptions()`.
pub(in crate::intl) extern "C" fn duration_format_resolved(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let record = this_slots!(this_value, DurationFormat, "DurationFormat");
    let object = new_object();
    with_rooted(&[object], || {
        put_string(object, "locale", &record.locale);
        put_string(object, "numberingSystem", &record.numbering_system);
        put_string(object, "style", &record.style);
        for (unit, (style, display)) in DURATION_UNITS.iter().zip(record.units.iter()) {
            let style = if style == "fractional" {
                "numeric"
            } else {
                style
            };
            put_string(object, unit, style);
            put_string(object, &format!("{unit}Display"), display);
        }
        if let Some(digits) = record.fractional_digits {
            put(object, "fractionalDigits", number(f64::from(digits)));
        }
        object
    })
}

// ---- toLocaleString of lists ----------------------------------------------------------------------

/// `Array.prototype.toLocaleString(locales, options)` over any array-like; `fixed` is a typed
/// array's validated length, which its `length` property does not override.
fn list_to_locale_string(this_value: u64, locales: u64, options: u64, fixed: Option<usize>) -> u64 {
    with_rooted(&[this_value, locales, options], || {
        done((|| {
            let object =
                to_object(this_value).ok_or_else(|| type_error("this is null or undefined"))?;
            with_rooted(&[object], || {
                let length = match fixed {
                    Some(length) => length,
                    None => {
                        let length = get(object, "length")?;
                        with_rooted(&[length], || to_length_bits(length))?
                    }
                };
                let mut out = String::new();
                for index in 0..length {
                    if index > 0 {
                        out.push(',');
                    }
                    let element = indexed_get_checked(object, index)?;
                    if Value::from_bits(element).is_nullish() {
                        continue;
                    }
                    let text = with_rooted(&[element], || {
                        let method = get(element, "toLocaleString")?;
                        if !is_callable(method) {
                            return Err(type_error("toLocaleString is not a function"));
                        }
                        let result = with_rooted(&[method], || {
                            call_value(method, element, &[locales, options])
                        });
                        if Value::from_bits(result).is_exception() {
                            return Err(result);
                        }
                        string_of(result)
                    })?;
                    out.push_str(&text);
                }
                Ok(string(&out))
            })
        })())
    })
}

/// `Array.prototype.toLocaleString(locales, options)`.
pub(in crate::intl) extern "C" fn array_to_locale_string(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    list_to_locale_string(this_value, args[0], args[1], None)
}

/// `%TypedArray%.prototype.toLocaleString(locales, options)`.
pub(in crate::intl) extern "C" fn typed_array_to_locale_string(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let length = match receiver(this_value) {
        Ok((length, _)) => length,
        Err(thrown) => return thrown,
    };
    let args = arguments(argc, argv, 2);
    list_to_locale_string(this_value, args[0], args[1], Some(length))
}

// ---- case mapping ---------------------------------------------------------------------------------

/// `TransformCase(S, locales, targetCase)`.
fn transform_case(this_value: u64, locales: u64, upper: bool) -> u64 {
    with_rooted(&[this_value, locales], || {
        done((|| {
            let text = coercible_text(this_value)?;
            let requested = canonicalize_locale_list(locales)?;
            let requested = requested
                .first()
                .cloned()
                .unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
            let base = split_unicode_extension(&requested).0;
            let language = icu::language_of(&base);
            let locale = if matches!(language, "az" | "lt" | "tr") {
                language
            } else {
                "und"
            };
            Ok(string(&icu::case_map(locale, &text, upper)))
        })())
    })
}

/// `String.prototype.toLocaleUpperCase(locales)`.
pub(in crate::intl) extern "C" fn string_to_locale_upper(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    transform_case(this_value, arguments(argc, argv, 1)[0], true)
}

/// `String.prototype.toLocaleLowerCase(locales)`.
pub(in crate::intl) extern "C" fn string_to_locale_lower(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    transform_case(this_value, arguments(argc, argv, 1)[0], false)
}

/// An array of `{ type, value, unit }` objects, `unit` only where a part has one.
fn unit_parts_array(parts: &[(Part, Option<&'static str>)]) -> u64 {
    let array = new_array();
    with_rooted(&[array], || {
        for (index, ((kind, text), unit)) in parts.iter().enumerate() {
            let object = new_object();
            with_rooted(&[object], || {
                put_string(object, "type", kind);
                put_string(object, "value", text);
                if let Some(unit) = unit {
                    put_string(object, "unit", unit);
                }
                set_index(array, index, object);
            });
        }
        array
    })
}

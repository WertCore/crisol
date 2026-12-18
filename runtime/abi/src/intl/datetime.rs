//! `Intl.DateTimeFormat` and the `Date.prototype.toLocale*String` methods (D-426).
//!
//! The options are ECMA-402's, read in its order and resolved as it resolves them. The patterns are
//! CLDR's English ones (with each locale's digits), built here from the resolved components; the
//! proleptic Gregorian calendar is the only one formatted.

use super::number::{Part, join_parts, parts_array};
use super::*;

/// The date-time components, in the order `resolvedOptions` lists them.
const COMPONENTS: [(&str, &[&str]); 10] = [
    ("weekday", &["narrow", "short", "long"]),
    ("era", &["narrow", "short", "long"]),
    ("year", &["2-digit", "numeric"]),
    ("month", &["2-digit", "numeric", "narrow", "short", "long"]),
    ("day", &["2-digit", "numeric"]),
    ("dayPeriod", &["narrow", "short", "long"]),
    ("hour", &["2-digit", "numeric"]),
    ("minute", &["2-digit", "numeric"]),
    ("second", &["2-digit", "numeric"]),
    (
        "timeZoneName",
        &[
            "short",
            "long",
            "shortOffset",
            "longOffset",
            "shortGeneric",
            "longGeneric",
        ],
    ),
];

/// Indices into [`COMPONENTS`] (and [`DateTimeFormatRecord::fields`]).
const WEEKDAY: usize = 0;
const ERA: usize = 1;
const YEAR: usize = 2;
const MONTH: usize = 3;
const DAY: usize = 4;
const DAY_PERIOD: usize = 5;
const HOUR: usize = 6;
const MINUTE: usize = 7;
const SECOND: usize = 8;
const TIME_ZONE_NAME: usize = 9;

/// An `Intl.DateTimeFormat`'s internal slots.
#[derive(Clone, Debug)]
pub(in crate::intl) struct DateTimeFormatRecord {
    pub locale: String,
    pub calendar: String,
    pub numbering_system: String,
    pub time_zone: String,
    /// The zone's offset from UTC in minutes, when it is fixed.
    offset_minutes: i32,
    pub hour_cycle: Option<String>,
    pub fields: [Option<String>; 10],
    pub fractional_second_digits: Option<u32>,
    pub date_style: Option<String>,
    pub time_style: Option<String>,
    /// Whether any component option was given — a `Temporal` value keeps the ones relevant to it,
    /// and takes its own defaults when there were none (D-425).
    explicit: bool,
    /// The components as given, before any defaults were added.
    explicit_fields: [Option<String>; 10],
    /// The hour cycle a format showing the hour uses, for a `Temporal` value that shows one where
    /// the format itself did not.
    shown_hour_cycle: Option<String>,
    /// Components a `Temporal` value does not have, dropped even where a style would show them
    /// (a `PlainYearMonth`'s day, a plain type's time zone name).
    omitted: [bool; 10],
}

/// Builds `Intl.DateTimeFormat`.
pub(super) fn install(builder: &Builder<'_>, intl: GcRef) {
    let (_, prototype) = builder.constructor(
        intl,
        "DateTimeFormat",
        N::DateTimeFormat,
        0,
        Some(N::DateTimeFormat_supportedLocalesOf),
    );
    builder.getter(prototype, "format", N::DateTimeFormat_format);
    builder.method(
        prototype,
        "formatToParts",
        N::DateTimeFormat_formatToParts,
        1,
    );
    builder.method(prototype, "formatRange", N::DateTimeFormat_formatRange, 2);
    builder.method(
        prototype,
        "formatRangeToParts",
        N::DateTimeFormat_formatRangeToParts,
        2,
    );
    builder.method(
        prototype,
        "resolvedOptions",
        N::DateTimeFormat_resolvedOptions,
        0,
    );
}

/// Which components a `toLocale*String` requires, and which it defaults.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Which {
    Date,
    Time,
    Any,
    All,
}

/// `IsTimeZoneOffsetString` and its normalization: `±HH:MM` for `±HH`, `±HHMM`, `±HH:MM`.
fn offset_time_zone(text: &str) -> Option<(String, i32)> {
    let (sign, rest) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    let digits: String = rest.chars().filter(|c| *c != ':').collect();
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let valid_shape = match rest.len() {
        2 | 4 => !rest.contains(':'),
        5 => rest.as_bytes()[2] == b':',
        _ => false,
    };
    if !valid_shape {
        return None;
    }
    let hours: i32 = digits[..2].parse().ok()?;
    let minutes: i32 = if digits.len() == 4 {
        digits[2..].parse().ok()?
    } else {
        0
    };
    if hours > 23 || minutes > 59 {
        return None;
    }
    let total = sign * (hours * 60 + minutes);
    let sign_text = if total < 0 { '-' } else { '+' };
    Some((format!("{sign_text}{hours:02}:{minutes:02}"), total))
}

/// The resolved `timeZone` and its fixed offset (0 for named zones, which are formatted as UTC).
fn resolve_time_zone(value: u64) -> Result<(String, i32), u64> {
    if is_undefined(value) {
        return Ok(("UTC".to_owned(), 0));
    }
    let text = string_of(value)?;
    if let Some(offset) = offset_time_zone(&text) {
        return Ok(offset);
    }
    if text.eq_ignore_ascii_case("UTC") {
        return Ok(("UTC".to_owned(), 0));
    }
    match icu::time_zone(&text) {
        Some((_, normalized)) => {
            // `Etc/GMT-3` is three hours *ahead* of UTC.
            let offset = normalized
                .strip_prefix("Etc/GMT")
                .and_then(|rest| rest.parse::<i32>().ok())
                .map_or(0, |hours| -hours * 60);
            Ok((normalized, offset))
        }
        None => Err(range_error(&format!("{text} is not a valid time zone"))),
    }
}

/// `CreateDateTimeFormat(newTarget, locales, options, required, defaults)`.
fn create_date_time_format(
    locales: u64,
    options: u64,
    required: Which,
    defaults: Which,
) -> Result<DateTimeFormatRecord, u64> {
    let requested = canonicalize_locale_list(locales)?;
    let options = coerce_options(options)?;
    let roots: Vec<u64> = options.into_iter().collect();
    with_rooted(&roots, || {
        matcher_option(options)?;
        let calendar = string_option(options, "calendar", &[], None)?;
        if calendar.as_deref().is_some_and(|c| !is_type_sequence(c)) {
            return Err(range_error("calendar is invalid"));
        }
        let numbering = string_option(options, "numberingSystem", &[], None)?;
        if numbering.as_deref().is_some_and(|n| !is_type_sequence(n)) {
            return Err(range_error("numberingSystem is invalid"));
        }
        let hour12 = boolean_option(options, "hour12")?;
        let mut hour_cycle =
            string_option(options, "hourCycle", &["h11", "h12", "h23", "h24"], None)?;
        if hour12.is_some() {
            hour_cycle = None;
        }
        let resolved = resolve_locale(
            &requested,
            &[
                (
                    "ca",
                    calendar.map(|c| calendar_alias(&c.to_ascii_lowercase())),
                ),
                ("hc", hour_cycle.clone()),
                ("nu", numbering.map(|n| n.to_ascii_lowercase())),
            ],
            &|_, key, value| match key {
                "ca" => locale::CALENDARS.contains(&value),
                "hc" => ["h11", "h12", "h23", "h24"].contains(&value),
                "nu" => locale::NUMBERING_SYSTEMS.contains(&value),
                _ => false,
            },
            &|locale, key| match key {
                "ca" => Some("gregory".to_owned()),
                "nu" => Some(icu::default_numbering_system(locale).to_owned()),
                _ => None,
            },
        );
        // A resolved locale keeps `hc` only when `hour12` did not override it.
        let mut locale = resolved.locale.clone();
        if hour12.is_some() && locale.contains("-hc-") {
            locale = strip_keyword(&locale, "hc");
        }
        let calendar = resolved.keywords[0]
            .clone()
            .unwrap_or_else(|| "gregory".to_owned());
        let numbering_system = resolved.keywords[2]
            .clone()
            .unwrap_or_else(|| "latn".to_owned());
        let time_zone_value = match options {
            Some(options) => get(options, "timeZone")?,
            None => undefined(),
        };
        let (time_zone, offset_minutes) =
            with_rooted(&[time_zone_value], || resolve_time_zone(time_zone_value))?;
        let mut fields: [Option<String>; 10] = Default::default();
        let mut fractional = None;
        for (index, (name, values)) in COMPONENTS.iter().enumerate() {
            if index == SECOND + 1 {
                // `fractionalSecondDigits` sits between `second` and `timeZoneName`.
                fractional = number_option(options, "fractionalSecondDigits", 1, 3, None)?;
            }
            fields[index] = string_option(options, name, values, None)?;
        }
        string_option(
            options,
            "formatMatcher",
            &["basic", "best fit"],
            Some("best fit"),
        )?;
        let date_style = string_option(
            options,
            "dateStyle",
            &["full", "long", "medium", "short"],
            None,
        )?;
        let time_style = string_option(
            options,
            "timeStyle",
            &["full", "long", "medium", "short"],
            None,
        )?;
        let has_explicit = fields.iter().any(Option::is_some) || fractional.is_some();
        let explicit_fields = fields.clone();
        if (date_style.is_some() || time_style.is_some()) && has_explicit {
            return Err(type_error(
                "dateStyle and timeStyle cannot be combined with components",
            ));
        }
        if required == Which::Date && time_style.is_some() {
            return Err(type_error("toLocaleDateString cannot use timeStyle"));
        }
        if required == Which::Time && date_style.is_some() {
            return Err(type_error("toLocaleTimeString cannot use dateStyle"));
        }
        if date_style.is_none() && time_style.is_none() {
            let date_fields = [WEEKDAY, YEAR, MONTH, DAY];
            let time_fields = [DAY_PERIOD, HOUR, MINUTE, SECOND];
            let mut need_defaults = true;
            if matches!(required, Which::Date | Which::Any)
                && date_fields.iter().any(|i| fields[*i].is_some())
            {
                need_defaults = false;
            }
            if matches!(required, Which::Time | Which::Any)
                && (time_fields.iter().any(|i| fields[*i].is_some()) || fractional.is_some())
            {
                need_defaults = false;
            }
            if need_defaults && matches!(defaults, Which::Date | Which::All) {
                for index in [YEAR, MONTH, DAY] {
                    fields[index] = Some("numeric".to_owned());
                }
            }
            if need_defaults && matches!(defaults, Which::Time | Which::All) {
                for index in [HOUR, MINUTE, SECOND] {
                    fields[index] = Some("numeric".to_owned());
                }
            }
        }
        let shows_hour = fields[HOUR].is_some() || time_style.is_some();
        let shown_cycle = {
            let region = icu::likely_region(&resolved.data_locale).unwrap_or_default();
            let default = resolved.keywords[1]
                .clone()
                .unwrap_or_else(|| icu::hour_cycle_for_region(&region).to_owned());
            Some(match hour12 {
                Some(true) => {
                    if icu::language_of(&resolved.data_locale) == "ja" {
                        "h11".to_owned()
                    } else {
                        "h12".to_owned()
                    }
                }
                Some(false) => "h23".to_owned(),
                None => hour_cycle.unwrap_or(default),
            })
        };
        let resolved_cycle = shows_hour.then(|| shown_cycle.clone()).flatten();
        Ok(DateTimeFormatRecord {
            locale,
            calendar,
            numbering_system,
            time_zone,
            offset_minutes,
            hour_cycle: resolved_cycle,
            fields,
            fractional_second_digits: fractional.and_then(|f| u32::try_from(f).ok()),
            date_style,
            time_style,
            explicit: has_explicit,
            explicit_fields,
            shown_hour_cycle: shown_cycle,
            omitted: [false; 10],
        })
    })
}

/// The format `record` applies to a `Temporal` value, and the time value it formats — or `None`
/// when `value` is not one (D-425). The value's type picks the components that apply to it (a
/// `PlainDate` shows no time, a `PlainTime` no date) and its own defaults when the format named
/// none; a plain type is wall-clock time, formatted as UTC; a calendar other than the format's (or
/// ISO, for the types with a full date) is a `RangeError`. A `ZonedDateTime` is a `TypeError`
/// unless `own_locale_string` (its own `toLocaleString`).
fn temporal_format(
    record: &DateTimeFormatRecord,
    value: u64,
    own_locale_string: bool,
) -> Option<Result<(DateTimeFormatRecord, f64), u64>> {
    let hooks = TEMPORAL_HOOKS.get()?;
    let formattable = match (hooks.formattable)(value)? {
        Ok(formattable) => formattable,
        Err(thrown) => return Some(Err(thrown)),
    };
    Some(temporal_record(record, formattable, own_locale_string))
}

/// [`temporal_format`] for a value already known to be a `Temporal` one.
fn temporal_record(
    record: &DateTimeFormatRecord,
    value: TemporalFormattable,
    own_locale_string: bool,
) -> Result<(DateTimeFormatRecord, f64), u64> {
    // The `temporal` module's kinds.
    const INSTANT: u8 = 1;
    const PLAIN_DATE: u8 = 2;
    const PLAIN_TIME: u8 = 3;
    const PLAIN_DATE_TIME: u8 = 4;
    const PLAIN_YEAR_MONTH: u8 = 5;
    const PLAIN_MONTH_DAY: u8 = 6;
    const ZONED: u8 = 7;
    if value.kind == ZONED && !own_locale_string {
        return Err(type_error(
            "Intl.DateTimeFormat cannot format a Temporal.ZonedDateTime; use toLocaleString",
        ));
    }
    // A full date in ISO formats in any calendar; a year-month or month-day only in its own.
    let calendar = calendar_alias(value.calendar);
    let calendar_fits = match value.kind {
        INSTANT | PLAIN_TIME => true,
        PLAIN_YEAR_MONTH | PLAIN_MONTH_DAY => calendar == record.calendar,
        _ => calendar == "iso8601" || calendar == record.calendar,
    };
    if !calendar_fits {
        return Err(range_error(
            "the Temporal value's calendar differs from the format's",
        ));
    }
    let all_time = [DAY_PERIOD, HOUR, MINUTE, SECOND];
    let (relevant, defaults, dates, times): (Vec<usize>, Vec<usize>, bool, bool) = match value.kind
    {
        PLAIN_DATE => (
            vec![WEEKDAY, ERA, YEAR, MONTH, DAY],
            vec![YEAR, MONTH, DAY],
            true,
            false,
        ),
        PLAIN_YEAR_MONTH => (vec![ERA, YEAR, MONTH], vec![YEAR, MONTH], true, false),
        PLAIN_MONTH_DAY => (vec![MONTH, DAY], vec![MONTH, DAY], true, false),
        PLAIN_TIME => (all_time.to_vec(), vec![HOUR, MINUTE, SECOND], false, true),
        PLAIN_DATE_TIME => (
            vec![
                WEEKDAY, ERA, YEAR, MONTH, DAY, DAY_PERIOD, HOUR, MINUTE, SECOND,
            ],
            vec![YEAR, MONTH, DAY, HOUR, MINUTE, SECOND],
            true,
            true,
        ),
        _ => (
            (0..COMPONENTS.len()).collect(),
            vec![YEAR, MONTH, DAY, HOUR, MINUTE, SECOND],
            true,
            true,
        ),
    };
    let mut out = record.clone();
    out.calendar = record.calendar.clone();
    if record.date_style.is_some() || record.time_style.is_some() {
        // A value's own `toLocaleString` refuses a style it has nothing to show for.
        if own_locale_string
            && ((!dates && record.date_style.is_some()) || (!times && record.time_style.is_some()))
        {
            return Err(type_error(
                "dateStyle/timeStyle names what this Temporal value does not have",
            ));
        }
        if !dates {
            out.date_style = None;
        }
        if !times {
            out.time_style = None;
        }
        if out.date_style.is_none() && out.time_style.is_none() {
            return Err(type_error(
                "the format's dateStyle/timeStyle does not apply to this Temporal value",
            ));
        }
    } else if record.explicit {
        out.fields.clone_from(&record.explicit_fields);
        for (index, field) in out.fields.iter_mut().enumerate() {
            if !relevant.contains(&index) {
                *field = None;
            }
        }
        if !times {
            out.fractional_second_digits = None;
        }
        // `era` and `timeZoneName` decide nothing: a format naming only those takes the value's
        // defaults; one naming other components none of which apply cannot format it.
        let determining = |fields: &[Option<String>; 10], fractional: Option<u32>| {
            fractional.is_some()
                || fields.iter().enumerate().any(|(index, field)| {
                    field.is_some() && index != ERA && index != TIME_ZONE_NAME
                })
        };
        if !determining(&out.fields, out.fractional_second_digits) {
            if determining(&record.explicit_fields, record.fractional_second_digits) {
                return Err(type_error(
                    "none of the format's components apply to this Temporal value",
                ));
            }
            for index in defaults {
                out.fields[index] = Some("numeric".to_owned());
            }
        }
    } else {
        out.fields = Default::default();
        for index in defaults {
            out.fields[index] = Some("numeric".to_owned());
        }
        if value.kind == ZONED {
            out.fields[TIME_ZONE_NAME] = Some("short".to_owned());
        }
    }
    let shows_hour = out.fields[HOUR].is_some() || out.time_style.is_some();
    out.hour_cycle = if shows_hour {
        record
            .hour_cycle
            .clone()
            .or_else(|| record.shown_hour_cycle.clone())
    } else {
        None
    };
    match (value.kind, value.zone) {
        (INSTANT, _) => {}
        (_, Some((zone, offset))) => {
            out.time_zone = zone;
            out.offset_minutes = offset;
        }
        _ => {
            out.time_zone = "UTC".to_owned();
            out.offset_minutes = 0;
            out.fields[TIME_ZONE_NAME] = None;
            out.omitted[TIME_ZONE_NAME] = true;
        }
    }
    match value.kind {
        PLAIN_YEAR_MONTH => {
            out.omitted[WEEKDAY] = true;
            out.omitted[DAY] = true;
        }
        PLAIN_MONTH_DAY => {
            out.omitted[WEEKDAY] = true;
            out.omitted[YEAR] = true;
            out.omitted[ERA] = true;
        }
        _ => {}
    }
    Ok((out, value.epoch_milliseconds))
}

/// The record and time value a `format` argument formats: a `Temporal` value's own, or the
/// format's with `ToNumber` of a date.
fn formattable(
    record: &Rc<DateTimeFormatRecord>,
    value: u64,
) -> Result<(Rc<DateTimeFormatRecord>, f64), u64> {
    match temporal_format(record, value, false) {
        Some(result) => result.map(|(out, time)| (Rc::new(out), time)),
        None => time_value(value).map(|time| (Rc::clone(record), time)),
    }
}

/// A `Temporal` value's `toLocaleString(locales, options)` (D-425): the format made from
/// `locales` and `options` as `Date.prototype.toLocaleString` makes it, applied to the value. A
/// `ZonedDateTime` formats in its own zone, and refuses a `timeZone` option.
pub(super) fn temporal_to_locale(value: u64, locales: u64, options: u64) -> u64 {
    // `Temporal.Duration.prototype.toLocaleString` formats through `Intl.DurationFormat`.
    if let Some(fields) = TEMPORAL_HOOKS
        .get()
        .and_then(|hooks| (hooks.duration_fields)(value))
    {
        return misc::duration_to_locale(&fields, locales, options);
    }
    with_rooted(&[value, locales, options], || {
        let Some(hooks) = TEMPORAL_HOOKS.get() else {
            return type_error("not a Temporal value");
        };
        let formattable = match (hooks.formattable)(value) {
            Some(Ok(formattable)) => formattable,
            Some(Err(thrown)) => return thrown,
            None => return type_error("not a Temporal value"),
        };
        if formattable.zone.is_some() && is_object(options) {
            match get(options, "timeZone") {
                Ok(zone) if !is_undefined(zone) => {
                    return type_error("a ZonedDateTime formats in its own time zone");
                }
                Err(thrown) => return thrown,
                _ => {}
            }
        }
        done(
            create_date_time_format(locales, options, Which::Any, Which::All)
                .and_then(|record| temporal_record(&record, formattable, true))
                .map(|(record, time)| string(&join_parts(&partition(&record, time)))),
        )
    })
}

/// `tag` without the Unicode keyword `key`.
fn strip_keyword(tag: &str, key: &str) -> String {
    let parts: Vec<&str> = tag.split('-').collect();
    let mut out = Vec::new();
    let mut skipping = false;
    for part in parts {
        if part == key {
            skipping = true;
            continue;
        }
        if skipping && part.len() > 2 {
            continue;
        }
        skipping = false;
        out.push(part);
    }
    let mut text = out.join("-");
    if text.ends_with("-u") {
        text.truncate(text.len() - 2);
    }
    text
}

// ---- formatting -----------------------------------------------------------------------------------

/// The calendar fields of a time value in a zone.
struct Fields {
    year: i64,
    month: u32,
    day: u32,
    weekday: u32,
    hour: u32,
    minute: u32,
    second: u32,
    millisecond: u32,
}

/// The fields of `time` (milliseconds since the epoch) shifted by `offset` milliseconds.
fn fields_of(time: f64, offset: i64) -> Fields {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a time value is within ±8.64e15"
    )]
    let local = time as i64 + offset;
    let days = local.div_euclid(86_400_000);
    let in_day = local.rem_euclid(86_400_000);
    // Days to civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let narrow = |value: i64| u32::try_from(value).unwrap_or(0);
    Fields {
        year,
        month: narrow(month),
        day: narrow(day),
        weekday: narrow((days + 4).rem_euclid(7)),
        hour: narrow(in_day / 3_600_000),
        minute: narrow(in_day / 60_000 % 60),
        second: narrow(in_day / 1000 % 60),
        millisecond: narrow(in_day % 1000),
    }
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// A number shown as `numeric` or `2-digit`, in the record's digits.
fn digits(record: &DateTimeFormatRecord, value: i64, style: &str) -> String {
    let text = if style == "2-digit" {
        format!("{:02}", value.rem_euclid(100))
    } else {
        value.to_string()
    };
    icu::transliterate_digits(&text, &record.numbering_system)
}

/// The day period of an hour, in the flexible English names.
fn flexible_day_period(hour: u32, style: &str) -> &'static str {
    match (hour, style) {
        (12, "narrow") => "n",
        (12, _) => "noon",
        (6..=11, _) => "in the morning",
        (13..=17, _) => "in the afternoon",
        (18..=20, _) => "in the evening",
        _ => "at night",
    }
}

/// Whether `zone` is an IANA zone with rules of its own, rather than UTC or a fixed offset.
fn is_named_zone(zone: &str) -> bool {
    zone != "UTC" && !zone.starts_with(['+', '-']) && !zone.starts_with("Etc/")
}

/// The offset of the record's zone from UTC at the instant `time`, in milliseconds: a named zone's
/// from the time-zone database (D-434), a fixed one's as resolved.
fn offset_at(record: &DateTimeFormatRecord, time: f64) -> i64 {
    let fixed = i64::from(record.offset_minutes) * 60_000;
    if is_named_zone(&record.time_zone) {
        icu::zone_offset_milliseconds(&record.time_zone, time).unwrap_or(fixed)
    } else {
        fixed
    }
}

/// The time zone name of the record's zone, whose offset is `offset` milliseconds at the
/// wall-clock time `f`: CLDR's names for a named zone (`Pacific Daylight Time`, `PDT`, `PT`), and
/// the localized GMT format otherwise.
fn zone_name(record: &DateTimeFormatRecord, style: &str, offset: i64, f: &Fields) -> String {
    if record.time_zone == "UTC" {
        return match style {
            "long" => "Coordinated Universal Time",
            "short" => "UTC",
            _ => "GMT",
        }
        .to_owned();
    }
    if is_named_zone(&record.time_zone)
        && let Some(pattern) = match style {
            "short" => Some("z"),
            "long" => Some("zzzz"),
            "shortGeneric" => Some("v"),
            "longGeneric" => Some("vvvv"),
            _ => None,
        }
        && let (Ok(year), Ok(month), Ok(day), Ok(hour), Ok(minute), Ok(second), Ok(seconds)) = (
            i32::try_from(f.year),
            u8::try_from(f.month),
            u8::try_from(f.day),
            u8::try_from(f.hour),
            u8::try_from(f.minute),
            u8::try_from(f.second),
            i32::try_from(offset / 1000),
        )
        && let Some(name) = icu::zone_display_name(
            &record.locale,
            &record.time_zone,
            seconds,
            (year, month, day, hour, minute, second),
            pattern,
        )
    {
        return name;
    }
    let minutes = offset.div_euclid(60_000);
    if minutes == 0 {
        return "GMT".to_owned();
    }
    let sign = if minutes < 0 { '-' } else { '+' };
    let (hours, rest) = (minutes.abs() / 60, minutes.abs() % 60);
    if style == "longOffset" || style == "long" || style == "longGeneric" || rest != 0 {
        format!("GMT{sign}{hours:02}:{rest:02}")
    } else {
        format!("GMT{sign}{hours}")
    }
}

/// The date fields of `f` written in the record's calendar when that is not the Gregorian one
/// (D-434): the same English layout, each field from ICU4X in the calendar (`Ramadan 17, 1445
/// AH`, `4bis/1/2020`, `2020(geng-zi)`). A calendar with eras shows its era with the year, as CLDR's
/// patterns for it do; the lunisolar calendars show the related Gregorian year and, with a month
/// name or alone, the cyclic year's name; Hebrew months are never numeric (CLDR-15510). `None`
/// leaves the Gregorian layout to do it.
fn calendar_date(
    record: &DateTimeFormatRecord,
    fields: &[Option<String>; 10],
    f: &Fields,
) -> Option<Vec<Part>> {
    let calendar = record.calendar.as_str();
    if matches!(calendar, "gregory" | "iso8601") {
        return None;
    }
    let lunisolar = matches!(calendar, "chinese" | "dangi");
    let hebrew = calendar == "hebrew";
    let month = fields[MONTH].as_deref();
    let text_month =
        matches!(month, Some("long" | "short" | "narrow")) || (hebrew && month.is_some());
    let month_pattern = month.map(|style| match style {
        "long" => "MMMM",
        "short" => "MMM",
        "narrow" => "MMMMM",
        _ if hebrew => "MMMM",
        "2-digit" => "MM",
        _ => "M",
    });
    let day_pattern = fields[DAY]
        .as_deref()
        .map(|style| if style == "2-digit" { "dd" } else { "d" });
    let year_pattern = fields[YEAR].as_deref().map(|style| {
        if lunisolar {
            if text_month || (month.is_none() && fields[DAY].is_none()) {
                "r(U)"
            } else {
                "r"
            }
        } else if style == "2-digit" {
            "yy"
        } else {
            "y"
        }
    });
    let era_pattern = match fields[ERA].as_deref() {
        _ if lunisolar => None,
        Some("long") => Some("GGGG"),
        Some("narrow") => Some("GGGGG"),
        Some(_) => Some("G"),
        None if year_pattern.is_some() && !hebrew => Some("G"),
        None => None,
    };
    let weekday_pattern = fields[WEEKDAY].as_deref().map(|style| match style {
        "long" => "EEEE",
        "short" => "EEE",
        _ => "EEEEE",
    });
    let mut pattern = String::new();
    if text_month {
        pattern.push_str(month_pattern.unwrap_or("MMMM"));
        if let Some(day) = day_pattern {
            pattern.push(' ');
            pattern.push_str(day);
        }
        if let Some(year) = year_pattern {
            pattern.push_str(if day_pattern.is_some() { ", " } else { " " });
            pattern.push_str(year);
        }
    } else {
        let numeric: Vec<&str> = [month_pattern, day_pattern, year_pattern]
            .into_iter()
            .flatten()
            .collect();
        pattern.push_str(&numeric.join("/"));
    }
    if let Some(era) = era_pattern {
        if !pattern.is_empty() {
            pattern.push(' ');
        }
        pattern.push_str(era);
    }
    if let Some(weekday) = weekday_pattern {
        pattern = if pattern.is_empty() {
            weekday.to_owned()
        } else {
            format!("{weekday}, {pattern}")
        };
    }
    if pattern.is_empty() {
        return Some(Vec::new());
    }
    let iso = (
        i32::try_from(f.year).ok()?,
        u8::try_from(f.month).ok()?,
        u8::try_from(f.day).ok()?,
    );
    let parts = icu::calendar_date_parts(&record.locale, calendar, iso, &pattern)?;
    Some(
        parts
            .into_iter()
            .map(|(kind, text)| {
                if matches!(kind, "year" | "relatedYear" | "month" | "day") {
                    (
                        kind,
                        icu::transliterate_digits(&text, &record.numbering_system),
                    )
                } else {
                    (kind, text)
                }
            })
            .collect(),
    )
}

/// The parts of the time value `time` formatted by `record`.
fn partition(record: &DateTimeFormatRecord, time: f64) -> Vec<Part> {
    let offset = offset_at(record, time);
    let f = fields_of(time, offset);
    let mut fields = record.fields.clone();
    let mut fractional = record.fractional_second_digits;
    let mut joiner = ", ";
    if let Some(style) = &record.date_style {
        match style.as_str() {
            "full" => {
                fields[WEEKDAY] = Some("long".to_owned());
                fields[MONTH] = Some("long".to_owned());
                joiner = " at ";
            }
            "long" => {
                fields[MONTH] = Some("long".to_owned());
                joiner = " at ";
            }
            "medium" => fields[MONTH] = Some("short".to_owned()),
            _ => {
                fields[MONTH] = Some("numeric".to_owned());
                fields[YEAR] = Some("2-digit".to_owned());
            }
        }
        fields[DAY] = Some("numeric".to_owned());
        if fields[YEAR].is_none() {
            fields[YEAR] = Some("numeric".to_owned());
        }
    }
    if let Some(style) = &record.time_style {
        fields[HOUR] = Some("numeric".to_owned());
        fields[MINUTE] = Some("2-digit".to_owned());
        if style != "short" {
            fields[SECOND] = Some("2-digit".to_owned());
        }
        match style.as_str() {
            "full" => fields[TIME_ZONE_NAME] = Some("long".to_owned()),
            "long" => fields[TIME_ZONE_NAME] = Some("short".to_owned()),
            _ => {}
        }
        fractional = None;
    }
    for (field, omitted) in fields.iter_mut().zip(record.omitted) {
        if omitted {
            *field = None;
        }
    }
    let (mut date, glue) = match cldr_date(record, &fields, &f) {
        Some((date, glue)) => (date, Some(glue)),
        None => (
            calendar_date(record, &fields, &f)
                .unwrap_or_else(|| gregorian_date(record, &fields, &f)),
            None,
        ),
    };
    let mut time: Vec<Part> = Vec::new();
    let cycle = record.hour_cycle.as_deref().unwrap_or("h23");
    let twelve = matches!(cycle, "h11" | "h12");
    if let Some(style) = &fields[HOUR] {
        let hour = match cycle {
            "h11" => f.hour % 12,
            "h12" => {
                if f.hour.is_multiple_of(12) {
                    12
                } else {
                    f.hour % 12
                }
            }
            "h24" if f.hour == 0 => 24,
            _ => f.hour,
        };
        let style = if !twelve && (fields[MINUTE].is_some()) {
            "2-digit"
        } else {
            style.as_str()
        };
        time.push(("hour", digits(record, i64::from(hour), style)));
    }
    if fields[MINUTE].is_some() {
        if !time.is_empty() {
            time.push(("literal", ":".to_owned()));
        }
        let style = if fields[HOUR].is_some() || fields[SECOND].is_some() {
            "2-digit"
        } else {
            fields[MINUTE].as_deref().unwrap_or("numeric")
        };
        time.push(("minute", digits(record, i64::from(f.minute), style)));
    }
    if fields[SECOND].is_some() || fractional.is_some() {
        if fields[SECOND].is_some() {
            if !time.is_empty() {
                time.push(("literal", ":".to_owned()));
            }
            let style = if fields[MINUTE].is_some() {
                "2-digit"
            } else {
                fields[SECOND].as_deref().unwrap_or("numeric")
            };
            time.push(("second", digits(record, i64::from(f.second), style)));
        }
        if let Some(count) = fractional {
            if !time.is_empty() {
                time.push((
                    "literal",
                    icu::decimal_separator(&record.locale, &record.numbering_system),
                ));
            }
            let text = format!("{:03}", f.millisecond);
            let text = &text[..count.clamp(1, 3) as usize];
            time.push((
                "fractionalSecond",
                icu::transliterate_digits(text, &record.numbering_system),
            ));
        }
    }
    if fields[HOUR].is_some() && twelve && fields[DAY_PERIOD].is_none() {
        time.push(("literal", " ".to_owned()));
        let period = if f.hour < 12 { "AM" } else { "PM" };
        time.push(("dayPeriod", period.to_owned()));
    } else if let Some(style) = &fields[DAY_PERIOD] {
        if fields[HOUR].is_some() && !twelve {
            // A 24-hour clock shows no day period.
        } else {
            if !time.is_empty() {
                time.push(("literal", " ".to_owned()));
            }
            time.push(("dayPeriod", flexible_day_period(f.hour, style).to_owned()));
        }
    }
    if let Some(style) = &fields[TIME_ZONE_NAME] {
        let target = if time.is_empty() {
            &mut date
        } else {
            &mut time
        };
        if !target.is_empty() {
            target.push(("literal", " ".to_owned()));
        }
        target.push(("timeZoneName", zone_name(record, style, offset, &f)));
    }
    if date.is_empty() {
        return time;
    }
    if time.is_empty() {
        return date;
    }
    if let Some(glue) = glue {
        return glued(glue, date, time);
    }
    date.push(("literal", joiner.to_owned()));
    date.extend(time);
    date
}

/// The date fields of `f` laid out by the locale's CLDR patterns (D-441), when they are bundled
/// for its language and the record's calendar: the `dateStyle` pattern, or the `availableFormats`
/// pattern LDML skeleton matching picks for the requested fields, written by ICU4X. With it the
/// glue that joins the date to a time. `None` leaves the English layout to do it.
fn cldr_date(
    record: &DateTimeFormatRecord,
    fields: &[Option<String>; 10],
    f: &Fields,
) -> Option<(Vec<Part>, &'static str)> {
    let date_kinds = [ERA, YEAR, MONTH, DAY, WEEKDAY];
    if date_kinds.iter().all(|&kind| fields[kind].is_none()) {
        return None;
    }
    let width = |index: usize, table: &[(&str, usize)]| -> usize {
        fields[index].as_deref().map_or(0, |style| {
            table
                .iter()
                .find(|(name, _)| *name == style)
                .map_or(1, |&(_, width)| width)
        })
    };
    let request = match record.date_style.as_deref() {
        Some(style) if !date_kinds.iter().any(|&kind| record.omitted[kind]) => {
            icu::DateRequest::Style(match style {
                "full" => 0,
                "long" => 1,
                "medium" => 2,
                _ => 3,
            })
        }
        _ => icu::DateRequest::Fields([
            width(ERA, &[("long", 4), ("narrow", 5), ("short", 1)]),
            width(YEAR, &[("2-digit", 2), ("numeric", 1)]),
            width(
                MONTH,
                &[
                    ("numeric", 1),
                    ("2-digit", 2),
                    ("short", 3),
                    ("long", 4),
                    ("narrow", 5),
                ],
            ),
            width(DAY, &[("2-digit", 2), ("numeric", 1)]),
            width(WEEKDAY, &[("short", 3), ("long", 4), ("narrow", 5)]),
        ]),
    };
    let (pattern, glue) = icu::cldr_date_pattern(&record.locale, &record.calendar, &request)?;
    let iso = (
        i32::try_from(f.year).ok()?,
        u8::try_from(f.month).ok()?,
        u8::try_from(f.day).ok()?,
    );
    let parts = icu::calendar_date_parts(&record.locale, &record.calendar, iso, &pattern)?;
    let parts = parts
        .into_iter()
        .map(|(kind, text)| {
            if matches!(kind, "year" | "relatedYear" | "month" | "day") {
                (
                    kind,
                    icu::transliterate_digits(&text, &record.numbering_system),
                )
            } else {
                (kind, text)
            }
        })
        .collect();
    Some((parts, glue))
}

/// `date` and `time` joined by a CLDR date-time glue pattern (`{1}` the date, `{0}` the time,
/// `'…'` quoted text).
fn glued(glue: &str, date: Vec<Part>, time: Vec<Part>) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::new();
    let mut literal = String::new();
    let (mut date, mut time) = (Some(date), Some(time));
    let mut chars = glue.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            '\'' if chars.peek() == Some(&'\'') => {
                chars.next();
                literal.push('\'');
            }
            '\'' => quoted = !quoted,
            '{' if !quoted => {
                let which = chars.next();
                chars.next();
                if !literal.is_empty() {
                    out.push(("literal", std::mem::take(&mut literal)));
                }
                let parts = if which == Some('1') {
                    date.take()
                } else {
                    time.take()
                };
                out.extend(parts.unwrap_or_default());
            }
            _ => literal.push(c),
        }
    }
    if !literal.is_empty() {
        out.push(("literal", literal));
    }
    out
}

/// The date fields of `f` in the proleptic Gregorian calendar, in CLDR's English layout
/// (`Weekday, Month Day, Year Era` or `M/D/Y Era`).
fn gregorian_date(
    record: &DateTimeFormatRecord,
    fields: &[Option<String>; 10],
    f: &Fields,
) -> Vec<Part> {
    let mut date: Vec<Part> = Vec::new();
    let text_month = fields[MONTH]
        .as_deref()
        .is_some_and(|m| matches!(m, "long" | "short" | "narrow"));
    let year_text = |style: &str| {
        let year = if fields[ERA].is_some() && f.year <= 0 {
            1 - f.year
        } else {
            f.year
        };
        digits(record, year, style)
    };
    let month_text = |style: &str| -> String {
        let name = MONTHS[(f.month as usize).saturating_sub(1) % 12];
        match style {
            "long" => name.to_owned(),
            "short" => name.chars().take(3).collect(),
            "narrow" => name.chars().take(1).collect(),
            other => digits(record, i64::from(f.month), other),
        }
    };
    if text_month {
        // `Weekday, Month Day, Year`.
        if let Some(style) = &fields[MONTH] {
            date.push(("month", month_text(style)));
        }
        if let Some(style) = &fields[DAY] {
            date.push(("literal", " ".to_owned()));
            date.push(("day", digits(record, i64::from(f.day), style)));
        }
        if let Some(style) = &fields[YEAR] {
            let separator = if fields[DAY].is_some() { ", " } else { " " };
            date.push(("literal", separator.to_owned()));
            date.push(("year", year_text(style)));
        }
    } else {
        // `M/D/Y`.
        let mut first = true;
        for (index, kind) in [(MONTH, "month"), (DAY, "day"), (YEAR, "year")] {
            if let Some(style) = &fields[index] {
                if !first {
                    date.push(("literal", "/".to_owned()));
                }
                first = false;
                let text = match index {
                    MONTH => month_text(style),
                    DAY => digits(record, i64::from(f.day), style),
                    _ => year_text(style),
                };
                date.push((kind, text));
            }
        }
    }
    if let Some(style) = &fields[ERA] {
        let bc = f.year <= 0;
        let name = match (style.as_str(), bc) {
            ("long", false) => "Anno Domini",
            ("long", true) => "Before Christ",
            ("narrow", false) => "A",
            ("narrow", true) => "B",
            (_, false) => "AD",
            (_, true) => "BC",
        };
        if !date.is_empty() {
            date.push(("literal", " ".to_owned()));
        }
        date.push(("era", name.to_owned()));
    }
    if let Some(style) = &fields[WEEKDAY] {
        let name = WEEKDAYS[f.weekday as usize % 7];
        let text: String = match style.as_str() {
            "long" => name.to_owned(),
            "short" => name.chars().take(3).collect(),
            _ => name.chars().take(1).collect(),
        };
        let mut with_weekday = vec![("weekday", text)];
        if !date.is_empty() {
            with_weekday.push(("literal", ", ".to_owned()));
        }
        with_weekday.extend(date);
        date = with_weekday;
    }
    date
}

/// `ToDateTimeFormattable`/`TimeClip` of a `format` argument: `undefined` is now.
fn time_value(value: u64) -> Result<f64, u64> {
    let time = if is_undefined(value) {
        #[expect(clippy::cast_precision_loss, reason = "milliseconds since 1970 fit")]
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_millis() as f64);
        now
    } else {
        to_number_value(value)?
    };
    time_clip(time)
}

/// `TimeClip(time)`, a `RangeError` for what it would make `NaN`.
fn time_clip(time: f64) -> Result<f64, u64> {
    if !time.is_finite() || time.abs() > 8.64e15 {
        return Err(range_error("the date is not a finite time value"));
    }
    Ok(time.trunc() + 0.0)
}

/// The `Intl.DateTimeFormat` slots of `value`.
fn date_time_format_of(value: u64) -> Option<Rc<DateTimeFormatRecord>> {
    match slots_of(value) {
        Some(Slots::DateTimeFormat(record)) => Some(record),
        _ => None,
    }
}

/// The slots of `this`, or the `TypeError`.
fn this_date_time_format(value: u64) -> Result<Rc<DateTimeFormatRecord>, u64> {
    this_date_time_format_unwrapped(value).map(|(record, _)| record)
}

/// [`this_date_time_format`] with the object holding the slots.
fn this_date_time_format_unwrapped(value: u64) -> Result<(Rc<DateTimeFormatRecord>, u64), u64> {
    let unwrapped = legacy_unwrap(value, "DateTimeFormat");
    if Value::from_bits(unwrapped).is_exception() {
        return Err(unwrapped);
    }
    date_time_format_of(unwrapped)
        .map(|record| (record, unwrapped))
        .ok_or_else(|| type_error("this is not an Intl.DateTimeFormat"))
}

/// `new Intl.DateTimeFormat(locales, options)` / `Intl.DateTimeFormat(…)`.
pub(super) extern "C" fn construct(
    _closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    with_rooted(&[this_value, args[0], args[1]], || {
        let object = constructed(this_value, new_target, "DateTimeFormat");
        with_rooted(&[object], || {
            done(
                create_date_time_format(args[0], args[1], Which::Any, Which::Date).map(|record| {
                    set_slots(object, Slots::DateTimeFormat(Rc::new(record)));
                    legacy_chain(this_value, new_target, "DateTimeFormat", object)
                }),
            )
        })
    })
}

/// `Intl.DateTimeFormat.supportedLocalesOf`.
pub(super) extern "C" fn supported(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    supported_locales(args[0], args[1])
}

/// `get Intl.DateTimeFormat.prototype.format`.
pub(super) extern "C" fn format_getter(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    match this_date_time_format_unwrapped(this_value) {
        Ok((_, unwrapped)) => bound_function(unwrapped, N::DateTimeFormat_bound, 1),
        Err(thrown) => thrown,
    }
}

/// The function `format` answers.
pub(super) extern "C" fn bound_format(
    closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let value = arguments(argc, argv, 1)[0];
    let Some(record) = date_time_format_of(bound_target(closure)) else {
        return type_error("not an Intl.DateTimeFormat");
    };
    done(
        formattable(&record, value)
            .map(|(record, time)| string(&join_parts(&partition(&record, time)))),
    )
}

/// `Intl.DateTimeFormat.prototype.formatToParts(date)`.
pub(super) extern "C" fn format_to_parts(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let value = arguments(argc, argv, 1)[0];
    let record = match this_date_time_format(this_value) {
        Ok(record) => record,
        Err(thrown) => return thrown,
    };
    done(
        formattable(&record, value)
            .map(|(record, time)| parts_array(&partition(&record, time), None)),
    )
}

/// `PartitionDateTimeRangePattern(dtf, x, y)` with each part's source.
fn range_parts(
    this_value: u64,
    start: u64,
    end: u64,
) -> Result<(Vec<Part>, Vec<&'static str>), u64> {
    let record = this_date_time_format(this_value)?;
    if is_undefined(start) || is_undefined(end) {
        return Err(type_error("formatRange needs a start and an end"));
    }
    // `ToDateTimeFormattable` of both — a number is converted, not yet clipped — before the
    // kinds are compared, so a mismatch is a `TypeError` after both conversions.
    let formattable_of = |value: u64| -> Result<Result<TemporalFormattable, f64>, u64> {
        match TEMPORAL_HOOKS
            .get()
            .and_then(|hooks| (hooks.formattable)(value))
        {
            Some(formattable) => formattable.map(Ok),
            None if is_undefined(value) => time_value(value).map(Err),
            None => to_number_value(value).map(Err),
        }
    };
    let x_value = formattable_of(start)?;
    let y_value = with_rooted(&[start, end], || formattable_of(end))?;
    let (x_record, x, y_record, y) = match (x_value, y_value) {
        (Err(x), Err(y)) => (
            Rc::clone(&record),
            time_clip(x)?,
            Rc::clone(&record),
            time_clip(y)?,
        ),
        (Ok(a), Ok(b)) if a.kind == b.kind => {
            let (ra, x) = temporal_record(&record, a, false)?;
            let (rb, y) = temporal_record(&record, b, false)?;
            (Rc::new(ra), x, Rc::new(rb), y)
        }
        _ => {
            return Err(type_error(
                "formatRange needs two dates or two Temporal values of one type",
            ));
        }
    };
    let x_parts = partition(&x_record, x);
    let y_parts = partition(&y_record, y);
    Ok(collapse_range(x_parts, y_parts))
}

/// The date fields of a format, and its time fields.
const DATE_PARTS: [&str; 7] = [
    "weekday",
    "era",
    "year",
    "month",
    "day",
    "relatedYear",
    "yearName",
];
const TIME_PARTS: [&str; 5] = ["hour", "minute", "second", "fractionalSecond", "dayPeriod"];

/// `PartitionDateTimeRangePattern`'s choice of range pattern, as CLDR's English interval formats
/// make it: when the two ends format alike the range is one date; otherwise the parts that differ
/// — widened to what the greatest differing field repeats — are shown twice around ` – ` and the
/// rest once. A differing year (or era), a numeric date or a date that differs where a time is
/// also shown repeats everything (`1/3/2019 – 1/5/2019`); a differing month repeats month, day and
/// weekday (`Jan 3 – Mar 4, 2019`); a differing day repeats day and weekday (`Jan 3 – 5, 2019`); a
/// differing time repeats the time from its first field, keeping the date, a shared day period and
/// the zone once (`8/4/2021, 12:30 – 1:30 AM`).
fn collapse_range(x: Vec<Part>, y: Vec<Part>) -> (Vec<Part>, Vec<&'static str>) {
    if x == y {
        let sources = vec!["shared"; x.len()];
        return (x, sources);
    }
    let full = |x: Vec<Part>, y: Vec<Part>| {
        let mut sources = vec!["startRange"; x.len()];
        let mut parts = x;
        parts.push(("literal", " – ".to_owned()));
        sources.push("shared");
        sources.extend(std::iter::repeat_n("endRange", y.len()));
        parts.extend(y);
        (parts, sources)
    };
    let same_shape = x.len() == y.len()
        && x.iter()
            .zip(&y)
            .all(|((a, a_text), (b, b_text))| a == b && (*a != "literal" || a_text == b_text));
    if !same_shape {
        return full(x, y);
    }
    let differing: Vec<&str> = x
        .iter()
        .zip(&y)
        .filter(|((_, a), (_, b))| a != b)
        .map(|((kind, _), _)| *kind)
        .collect();
    let has = |kinds: &[&str]| x.iter().any(|(kind, _)| kinds.contains(kind));
    let numeric_month = x
        .iter()
        .any(|(kind, text)| *kind == "month" && text.chars().all(|c| c.is_numeric()));
    let repeated: Vec<&str> = if differing.iter().any(|kind| DATE_PARTS.contains(kind)) {
        if differing
            .iter()
            .any(|kind| matches!(*kind, "era" | "year" | "relatedYear" | "yearName"))
            || has(&TIME_PARTS)
            || numeric_month
        {
            return full(x, y);
        }
        if differing.contains(&"month") {
            vec!["weekday", "month", "day"]
        } else {
            vec!["weekday", "day"]
        }
    } else if differing.iter().any(|kind| TIME_PARTS.contains(kind)) {
        let mut kinds = vec!["hour", "minute", "second", "fractionalSecond"];
        if differing.contains(&"dayPeriod") {
            kinds.push("dayPeriod");
        }
        kinds
    } else {
        return full(x, y);
    };
    let (Some(first), Some(last)) = (
        x.iter().position(|(kind, _)| repeated.contains(kind)),
        x.iter().rposition(|(kind, _)| repeated.contains(kind)),
    ) else {
        return full(x, y);
    };
    let mut parts = Vec::with_capacity(x.len() + last - first + 2);
    let mut sources = Vec::with_capacity(parts.capacity());
    for part in &x[..first] {
        parts.push(part.clone());
        sources.push("shared");
    }
    for part in &x[first..=last] {
        parts.push(part.clone());
        sources.push("startRange");
    }
    parts.push(("literal", " – ".to_owned()));
    sources.push("shared");
    for part in &y[first..=last] {
        parts.push(part.clone());
        sources.push("endRange");
    }
    for part in &x[last + 1..] {
        parts.push(part.clone());
        sources.push("shared");
    }
    (parts, sources)
}

/// `Intl.DateTimeFormat.prototype.formatRange(start, end)`.
pub(super) extern "C" fn format_range(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    with_rooted(&[args[0], args[1]], || {
        done(
            range_parts(this_value, args[0], args[1]).map(|(parts, _)| string(&join_parts(&parts))),
        )
    })
}

/// `Intl.DateTimeFormat.prototype.formatRangeToParts(start, end)`.
pub(super) extern "C" fn format_range_to_parts(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    with_rooted(&[args[0], args[1]], || {
        done(
            range_parts(this_value, args[0], args[1])
                .map(|(parts, sources)| parts_array(&parts, Some(&sources))),
        )
    })
}

/// `Intl.DateTimeFormat.prototype.resolvedOptions()`.
pub(super) extern "C" fn resolved(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let record = match this_date_time_format(this_value) {
        Ok(record) => record,
        Err(thrown) => return thrown,
    };
    let object = new_object();
    with_rooted(&[object], || {
        put_string(object, "locale", &record.locale);
        put_string(object, "calendar", &record.calendar);
        put_string(object, "numberingSystem", &record.numbering_system);
        put_string(object, "timeZone", &record.time_zone);
        if let Some(cycle) = &record.hour_cycle {
            put_string(object, "hourCycle", cycle);
            put(
                object,
                "hour12",
                boolean(matches!(cycle.as_str(), "h11" | "h12")).to_bits(),
            );
        }
        if record.date_style.is_none() && record.time_style.is_none() {
            for (index, (name, _)) in COMPONENTS.iter().enumerate() {
                if index == TIME_ZONE_NAME
                    && let Some(digits) = record.fractional_second_digits
                {
                    put(object, "fractionalSecondDigits", number(f64::from(digits)));
                }
                if let Some(value) = &record.fields[index] {
                    let value = match index {
                        HOUR | MINUTE | SECOND
                            if index != HOUR && record.fields[HOUR].is_some() =>
                        {
                            "2-digit"
                        }
                        _ => value.as_str(),
                    };
                    put_string(object, name, value);
                }
            }
        }
        if let Some(style) = &record.date_style {
            put_string(object, "dateStyle", style);
        }
        if let Some(style) = &record.time_style {
            put_string(object, "timeStyle", style);
        }
        object
    })
}

/// A `Date.prototype.toLocale*String` method.
fn date_to_locale(this_value: u64, argc: u64, argv: *const u64, which: Which) -> u64 {
    let args = arguments(argc, argv, 2);
    let time = match require_time(this_value) {
        Ok(time) => time,
        Err(thrown) => return thrown,
    };
    if time.is_nan() {
        return string("Invalid Date");
    }
    let (required, defaults) = match which {
        Which::Date => (Which::Date, Which::Date),
        Which::Time => (Which::Time, Which::Time),
        _ => (Which::Any, Which::All),
    };
    with_rooted(&[args[0], args[1]], || {
        done(
            create_date_time_format(args[0], args[1], required, defaults)
                .map(|record| string(&join_parts(&partition(&record, time)))),
        )
    })
}

/// `Date.prototype.toLocaleString(locales, options)`.
pub(super) extern "C" fn date_to_locale_string(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    date_to_locale(this_value, argc, argv, Which::All)
}

/// `Date.prototype.toLocaleDateString(locales, options)`.
pub(super) extern "C" fn date_to_locale_date_string(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    date_to_locale(this_value, argc, argv, Which::Date)
}

/// `Date.prototype.toLocaleTimeString(locales, options)`.
pub(super) extern "C" fn date_to_locale_time_string(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    date_to_locale(this_value, argc, argv, Which::Time)
}

/// The canonical name of a calendar (`islamicc` → `islamic-civil`).
pub(in crate::intl) fn calendar_alias(name: &str) -> String {
    match name {
        "islamicc" => "islamic-civil",
        "ethiopic-amete-alem" => "ethioaa",
        other => other,
    }
    .to_owned()
}

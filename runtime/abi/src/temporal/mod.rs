//! `Temporal` (D-424, D-425): the JavaScript-facing layer over a date-time engine.
//!
//! **Two halves.** [`backend`] is the one module that names the engine — `temporal_rs` today — and
//! hands the rest of this module plain records and the engine's own value types; everything else
//! here is the JavaScript surface: brand checks, property bags read in the order the specification
//! fixes, options objects, coercions and the objects themselves. A from-scratch engine replaces
//! `backend` and leaves this layer as it is.
//!
//! **Linked only when used.** Nothing outside this module names it except
//! [`crisol_enable_temporal`](super::crisol_enable_temporal), which a program's entry point calls
//! only when the program can reach `Temporal`; every other program dead-strips it, the engine and
//! its calendar and time-zone data.
//!
//! **State lives in a cell of numbers.** A `Temporal` object is an ordinary object carrying one
//! hidden property, [`TEMPORAL_DATA`](super::TEMPORAL_DATA), whose value is a cell of internal
//! slots: a marker, the kind, and the kind's fields as numbers ([`backend`] encodes and decodes
//! them). Numbers only, so the collector has nothing to trace in it, and a subclass instance —
//! whose receiver was allocated before the constructor ran — carries it exactly as a plain one.

use super::*;

mod backend;
pub(crate) use backend::with_primary_rules;
mod duration;
mod fields;
mod instant;
mod now;
mod plain_date;
mod plain_date_time;
mod plain_month_day;
mod plain_time;
mod plain_year_month;
mod support;
mod zoned;

use backend::Kind;
use support::*;

/// What a member is to its owner.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The class's constructor.
    Constructor,
    /// A function on the constructor (`Temporal.PlainDate.from`) or on a namespace.
    Static,
    /// A method on the prototype.
    Method,
    /// A getter on the prototype.
    Getter,
}

/// Where a member lives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// `Temporal.Now`.
    Now,
    /// A class, by kind.
    Class(Kind),
    /// `Date.prototype` — `toTemporalInstant`, replaced by one answering a real `Temporal.Instant`.
    Date,
}

/// One built-in function: where it goes, what it is called, its `length` and its body.
struct Member {
    owner: Owner,
    role: Role,
    name: &'static str,
    length: u8,
    function: Native,
}

/// A member of a class.
const fn member(
    kind: Kind,
    role: Role,
    name: &'static str,
    length: u8,
    function: Native,
) -> Member {
    Member {
        owner: Owner::Class(kind),
        role,
        name,
        length,
        function,
    }
}

/// Every `Temporal` function, in native-index order. Each class's constructor comes first among
/// its members.
const MEMBERS: &[Member] = &{
    use Kind::*;
    use Role::*;
    [
        // ---- Temporal.Now
        Member {
            owner: Owner::Now,
            role: Static,
            name: "timeZoneId",
            length: 0,
            function: now::time_zone_id,
        },
        Member {
            owner: Owner::Now,
            role: Static,
            name: "instant",
            length: 0,
            function: now::instant,
        },
        Member {
            owner: Owner::Now,
            role: Static,
            name: "plainDateTimeISO",
            length: 0,
            function: now::plain_date_time_iso,
        },
        Member {
            owner: Owner::Now,
            role: Static,
            name: "zonedDateTimeISO",
            length: 0,
            function: now::zoned_date_time_iso,
        },
        Member {
            owner: Owner::Now,
            role: Static,
            name: "plainDateISO",
            length: 0,
            function: now::plain_date_iso,
        },
        Member {
            owner: Owner::Now,
            role: Static,
            name: "plainTimeISO",
            length: 0,
            function: now::plain_time_iso,
        },
        // ---- Date.prototype.toTemporalInstant
        Member {
            owner: Owner::Date,
            role: Method,
            name: "toTemporalInstant",
            length: 0,
            function: date_to_temporal_instant,
        },
        // ---- Duration
        member(Duration, Constructor, "Duration", 0, duration::construct),
        member(Duration, Static, "from", 1, duration::from),
        member(Duration, Static, "compare", 2, duration::compare),
        member(Duration, Getter, "years", 0, duration::years),
        member(Duration, Getter, "months", 0, duration::months),
        member(Duration, Getter, "weeks", 0, duration::weeks),
        member(Duration, Getter, "days", 0, duration::days),
        member(Duration, Getter, "hours", 0, duration::hours),
        member(Duration, Getter, "minutes", 0, duration::minutes),
        member(Duration, Getter, "seconds", 0, duration::seconds),
        member(Duration, Getter, "milliseconds", 0, duration::milliseconds),
        member(Duration, Getter, "microseconds", 0, duration::microseconds),
        member(Duration, Getter, "nanoseconds", 0, duration::nanoseconds),
        member(Duration, Getter, "sign", 0, duration::sign),
        member(Duration, Getter, "blank", 0, duration::blank),
        member(Duration, Method, "with", 1, duration::with),
        member(Duration, Method, "negated", 0, duration::negated),
        member(Duration, Method, "abs", 0, duration::abs),
        member(Duration, Method, "add", 1, duration::add),
        member(Duration, Method, "subtract", 1, duration::subtract),
        member(Duration, Method, "round", 1, duration::round),
        member(Duration, Method, "total", 1, duration::total),
        member(Duration, Method, "toString", 0, duration::to_string),
        member(Duration, Method, "toJSON", 0, duration::to_json),
        member(
            Duration,
            Method,
            "toLocaleString",
            0,
            duration::to_locale_string,
        ),
        member(Duration, Method, "valueOf", 0, value_of),
        // ---- Instant
        member(Instant, Constructor, "Instant", 1, instant::construct),
        member(Instant, Static, "from", 1, instant::from),
        member(
            Instant,
            Static,
            "fromEpochMilliseconds",
            1,
            instant::from_epoch_milliseconds,
        ),
        member(
            Instant,
            Static,
            "fromEpochNanoseconds",
            1,
            instant::from_epoch_nanoseconds,
        ),
        member(Instant, Static, "compare", 2, instant::compare),
        member(
            Instant,
            Getter,
            "epochMilliseconds",
            0,
            instant::epoch_milliseconds,
        ),
        member(
            Instant,
            Getter,
            "epochNanoseconds",
            0,
            instant::epoch_nanoseconds,
        ),
        member(Instant, Method, "add", 1, instant::add),
        member(Instant, Method, "subtract", 1, instant::subtract),
        member(Instant, Method, "until", 1, instant::until),
        member(Instant, Method, "since", 1, instant::since),
        member(Instant, Method, "round", 1, instant::round),
        member(Instant, Method, "equals", 1, instant::equals),
        member(Instant, Method, "toString", 0, instant::to_string),
        member(
            Instant,
            Method,
            "toLocaleString",
            0,
            instant::to_locale_string,
        ),
        member(Instant, Method, "toJSON", 0, instant::to_json),
        member(Instant, Method, "valueOf", 0, value_of),
        member(
            Instant,
            Method,
            "toZonedDateTimeISO",
            1,
            instant::to_zoned_date_time_iso,
        ),
        // ---- PlainDate
        member(
            PlainDate,
            Constructor,
            "PlainDate",
            3,
            plain_date::construct,
        ),
        member(PlainDate, Static, "from", 1, plain_date::from),
        member(PlainDate, Static, "compare", 2, plain_date::compare),
        member(PlainDate, Getter, "calendarId", 0, calendar_id),
        member(PlainDate, Getter, "era", 0, era),
        member(PlainDate, Getter, "eraYear", 0, era_year),
        member(PlainDate, Getter, "year", 0, year),
        member(PlainDate, Getter, "month", 0, month),
        member(PlainDate, Getter, "monthCode", 0, month_code),
        member(PlainDate, Getter, "day", 0, day),
        member(PlainDate, Getter, "dayOfWeek", 0, day_of_week),
        member(PlainDate, Getter, "dayOfYear", 0, day_of_year),
        member(PlainDate, Getter, "weekOfYear", 0, week_of_year),
        member(PlainDate, Getter, "yearOfWeek", 0, year_of_week),
        member(PlainDate, Getter, "daysInWeek", 0, days_in_week),
        member(PlainDate, Getter, "daysInMonth", 0, days_in_month),
        member(PlainDate, Getter, "daysInYear", 0, days_in_year),
        member(PlainDate, Getter, "monthsInYear", 0, months_in_year),
        member(PlainDate, Getter, "inLeapYear", 0, in_leap_year),
        member(
            PlainDate,
            Method,
            "toPlainYearMonth",
            0,
            plain_date::to_plain_year_month,
        ),
        member(
            PlainDate,
            Method,
            "toPlainMonthDay",
            0,
            plain_date::to_plain_month_day,
        ),
        member(PlainDate, Method, "add", 1, plain_date::add),
        member(PlainDate, Method, "subtract", 1, plain_date::subtract),
        member(PlainDate, Method, "with", 1, plain_date::with),
        member(
            PlainDate,
            Method,
            "withCalendar",
            1,
            plain_date::with_calendar,
        ),
        member(PlainDate, Method, "until", 1, plain_date::until),
        member(PlainDate, Method, "since", 1, plain_date::since),
        member(PlainDate, Method, "equals", 1, plain_date::equals),
        member(
            PlainDate,
            Method,
            "toPlainDateTime",
            0,
            plain_date::to_plain_date_time,
        ),
        member(
            PlainDate,
            Method,
            "toZonedDateTime",
            1,
            plain_date::to_zoned_date_time,
        ),
        member(PlainDate, Method, "toString", 0, plain_date::to_string),
        member(
            PlainDate,
            Method,
            "toLocaleString",
            0,
            plain_date::to_locale_string,
        ),
        member(PlainDate, Method, "toJSON", 0, plain_date::to_json),
        member(PlainDate, Method, "valueOf", 0, value_of),
        // ---- PlainTime
        member(
            PlainTime,
            Constructor,
            "PlainTime",
            0,
            plain_time::construct,
        ),
        member(PlainTime, Static, "from", 1, plain_time::from),
        member(PlainTime, Static, "compare", 2, plain_time::compare),
        member(PlainTime, Getter, "hour", 0, hour),
        member(PlainTime, Getter, "minute", 0, minute),
        member(PlainTime, Getter, "second", 0, second),
        member(PlainTime, Getter, "millisecond", 0, millisecond),
        member(PlainTime, Getter, "microsecond", 0, microsecond),
        member(PlainTime, Getter, "nanosecond", 0, nanosecond),
        member(PlainTime, Method, "add", 1, plain_time::add),
        member(PlainTime, Method, "subtract", 1, plain_time::subtract),
        member(PlainTime, Method, "with", 1, plain_time::with),
        member(PlainTime, Method, "until", 1, plain_time::until),
        member(PlainTime, Method, "since", 1, plain_time::since),
        member(PlainTime, Method, "round", 1, plain_time::round),
        member(PlainTime, Method, "equals", 1, plain_time::equals),
        member(PlainTime, Method, "toString", 0, plain_time::to_string),
        member(
            PlainTime,
            Method,
            "toLocaleString",
            0,
            plain_time::to_locale_string,
        ),
        member(PlainTime, Method, "toJSON", 0, plain_time::to_json),
        member(PlainTime, Method, "valueOf", 0, value_of),
        // ---- PlainDateTime
        member(
            PlainDateTime,
            Constructor,
            "PlainDateTime",
            3,
            plain_date_time::construct,
        ),
        member(PlainDateTime, Static, "from", 1, plain_date_time::from),
        member(
            PlainDateTime,
            Static,
            "compare",
            2,
            plain_date_time::compare,
        ),
        member(PlainDateTime, Getter, "calendarId", 0, calendar_id),
        member(PlainDateTime, Getter, "era", 0, era),
        member(PlainDateTime, Getter, "eraYear", 0, era_year),
        member(PlainDateTime, Getter, "year", 0, year),
        member(PlainDateTime, Getter, "month", 0, month),
        member(PlainDateTime, Getter, "monthCode", 0, month_code),
        member(PlainDateTime, Getter, "day", 0, day),
        member(PlainDateTime, Getter, "hour", 0, hour),
        member(PlainDateTime, Getter, "minute", 0, minute),
        member(PlainDateTime, Getter, "second", 0, second),
        member(PlainDateTime, Getter, "millisecond", 0, millisecond),
        member(PlainDateTime, Getter, "microsecond", 0, microsecond),
        member(PlainDateTime, Getter, "nanosecond", 0, nanosecond),
        member(PlainDateTime, Getter, "dayOfWeek", 0, day_of_week),
        member(PlainDateTime, Getter, "dayOfYear", 0, day_of_year),
        member(PlainDateTime, Getter, "weekOfYear", 0, week_of_year),
        member(PlainDateTime, Getter, "yearOfWeek", 0, year_of_week),
        member(PlainDateTime, Getter, "daysInWeek", 0, days_in_week),
        member(PlainDateTime, Getter, "daysInMonth", 0, days_in_month),
        member(PlainDateTime, Getter, "daysInYear", 0, days_in_year),
        member(PlainDateTime, Getter, "monthsInYear", 0, months_in_year),
        member(PlainDateTime, Getter, "inLeapYear", 0, in_leap_year),
        member(PlainDateTime, Method, "with", 1, plain_date_time::with),
        member(
            PlainDateTime,
            Method,
            "withPlainTime",
            0,
            plain_date_time::with_plain_time,
        ),
        member(
            PlainDateTime,
            Method,
            "withCalendar",
            1,
            plain_date_time::with_calendar,
        ),
        member(PlainDateTime, Method, "add", 1, plain_date_time::add),
        member(
            PlainDateTime,
            Method,
            "subtract",
            1,
            plain_date_time::subtract,
        ),
        member(PlainDateTime, Method, "until", 1, plain_date_time::until),
        member(PlainDateTime, Method, "since", 1, plain_date_time::since),
        member(PlainDateTime, Method, "round", 1, plain_date_time::round),
        member(PlainDateTime, Method, "equals", 1, plain_date_time::equals),
        member(
            PlainDateTime,
            Method,
            "toString",
            0,
            plain_date_time::to_string,
        ),
        member(
            PlainDateTime,
            Method,
            "toLocaleString",
            0,
            plain_date_time::to_locale_string,
        ),
        member(PlainDateTime, Method, "toJSON", 0, plain_date_time::to_json),
        member(PlainDateTime, Method, "valueOf", 0, value_of),
        member(
            PlainDateTime,
            Method,
            "toZonedDateTime",
            1,
            plain_date_time::to_zoned_date_time,
        ),
        member(
            PlainDateTime,
            Method,
            "toPlainDate",
            0,
            plain_date_time::to_plain_date,
        ),
        member(
            PlainDateTime,
            Method,
            "toPlainTime",
            0,
            plain_date_time::to_plain_time,
        ),
        // ---- PlainYearMonth
        member(
            PlainYearMonth,
            Constructor,
            "PlainYearMonth",
            2,
            plain_year_month::construct,
        ),
        member(PlainYearMonth, Static, "from", 1, plain_year_month::from),
        member(
            PlainYearMonth,
            Static,
            "compare",
            2,
            plain_year_month::compare,
        ),
        member(PlainYearMonth, Getter, "calendarId", 0, calendar_id),
        member(PlainYearMonth, Getter, "era", 0, era),
        member(PlainYearMonth, Getter, "eraYear", 0, era_year),
        member(PlainYearMonth, Getter, "year", 0, year),
        member(PlainYearMonth, Getter, "month", 0, month),
        member(PlainYearMonth, Getter, "monthCode", 0, month_code),
        member(PlainYearMonth, Getter, "daysInYear", 0, days_in_year),
        member(PlainYearMonth, Getter, "daysInMonth", 0, days_in_month),
        member(PlainYearMonth, Getter, "monthsInYear", 0, months_in_year),
        member(PlainYearMonth, Getter, "inLeapYear", 0, in_leap_year),
        member(PlainYearMonth, Method, "with", 1, plain_year_month::with),
        member(PlainYearMonth, Method, "add", 1, plain_year_month::add),
        member(
            PlainYearMonth,
            Method,
            "subtract",
            1,
            plain_year_month::subtract,
        ),
        member(PlainYearMonth, Method, "until", 1, plain_year_month::until),
        member(PlainYearMonth, Method, "since", 1, plain_year_month::since),
        member(
            PlainYearMonth,
            Method,
            "equals",
            1,
            plain_year_month::equals,
        ),
        member(
            PlainYearMonth,
            Method,
            "toString",
            0,
            plain_year_month::to_string,
        ),
        member(
            PlainYearMonth,
            Method,
            "toLocaleString",
            0,
            plain_year_month::to_locale_string,
        ),
        member(
            PlainYearMonth,
            Method,
            "toJSON",
            0,
            plain_year_month::to_json,
        ),
        member(PlainYearMonth, Method, "valueOf", 0, value_of),
        member(
            PlainYearMonth,
            Method,
            "toPlainDate",
            1,
            plain_year_month::to_plain_date,
        ),
        // ---- PlainMonthDay
        member(
            PlainMonthDay,
            Constructor,
            "PlainMonthDay",
            2,
            plain_month_day::construct,
        ),
        member(PlainMonthDay, Static, "from", 1, plain_month_day::from),
        member(PlainMonthDay, Getter, "calendarId", 0, calendar_id),
        member(PlainMonthDay, Getter, "monthCode", 0, month_code),
        member(PlainMonthDay, Getter, "day", 0, day),
        member(PlainMonthDay, Method, "with", 1, plain_month_day::with),
        member(PlainMonthDay, Method, "equals", 1, plain_month_day::equals),
        member(
            PlainMonthDay,
            Method,
            "toString",
            0,
            plain_month_day::to_string,
        ),
        member(
            PlainMonthDay,
            Method,
            "toLocaleString",
            0,
            plain_month_day::to_locale_string,
        ),
        member(PlainMonthDay, Method, "toJSON", 0, plain_month_day::to_json),
        member(PlainMonthDay, Method, "valueOf", 0, value_of),
        member(
            PlainMonthDay,
            Method,
            "toPlainDate",
            1,
            plain_month_day::to_plain_date,
        ),
        // ---- ZonedDateTime
        member(
            ZonedDateTime,
            Constructor,
            "ZonedDateTime",
            2,
            zoned::construct,
        ),
        member(ZonedDateTime, Static, "from", 1, zoned::from),
        member(ZonedDateTime, Static, "compare", 2, zoned::compare),
        member(ZonedDateTime, Getter, "calendarId", 0, calendar_id),
        member(ZonedDateTime, Getter, "timeZoneId", 0, zoned::time_zone_id),
        member(ZonedDateTime, Getter, "era", 0, era),
        member(ZonedDateTime, Getter, "eraYear", 0, era_year),
        member(ZonedDateTime, Getter, "year", 0, year),
        member(ZonedDateTime, Getter, "month", 0, month),
        member(ZonedDateTime, Getter, "monthCode", 0, month_code),
        member(ZonedDateTime, Getter, "day", 0, day),
        member(ZonedDateTime, Getter, "hour", 0, hour),
        member(ZonedDateTime, Getter, "minute", 0, minute),
        member(ZonedDateTime, Getter, "second", 0, second),
        member(ZonedDateTime, Getter, "millisecond", 0, millisecond),
        member(ZonedDateTime, Getter, "microsecond", 0, microsecond),
        member(ZonedDateTime, Getter, "nanosecond", 0, nanosecond),
        member(
            ZonedDateTime,
            Getter,
            "epochMilliseconds",
            0,
            zoned::epoch_milliseconds,
        ),
        member(
            ZonedDateTime,
            Getter,
            "epochNanoseconds",
            0,
            zoned::epoch_nanoseconds,
        ),
        member(ZonedDateTime, Getter, "dayOfWeek", 0, day_of_week),
        member(ZonedDateTime, Getter, "dayOfYear", 0, day_of_year),
        member(ZonedDateTime, Getter, "weekOfYear", 0, week_of_year),
        member(ZonedDateTime, Getter, "yearOfWeek", 0, year_of_week),
        member(ZonedDateTime, Getter, "hoursInDay", 0, zoned::hours_in_day),
        member(ZonedDateTime, Getter, "daysInWeek", 0, days_in_week),
        member(ZonedDateTime, Getter, "daysInMonth", 0, days_in_month),
        member(ZonedDateTime, Getter, "daysInYear", 0, days_in_year),
        member(ZonedDateTime, Getter, "monthsInYear", 0, months_in_year),
        member(ZonedDateTime, Getter, "inLeapYear", 0, in_leap_year),
        member(
            ZonedDateTime,
            Getter,
            "offsetNanoseconds",
            0,
            zoned::offset_nanoseconds,
        ),
        member(ZonedDateTime, Getter, "offset", 0, zoned::offset),
        member(ZonedDateTime, Method, "with", 1, zoned::with),
        member(
            ZonedDateTime,
            Method,
            "withPlainTime",
            0,
            zoned::with_plain_time,
        ),
        member(
            ZonedDateTime,
            Method,
            "withTimeZone",
            1,
            zoned::with_time_zone,
        ),
        member(
            ZonedDateTime,
            Method,
            "withCalendar",
            1,
            zoned::with_calendar,
        ),
        member(ZonedDateTime, Method, "add", 1, zoned::add),
        member(ZonedDateTime, Method, "subtract", 1, zoned::subtract),
        member(ZonedDateTime, Method, "until", 1, zoned::until),
        member(ZonedDateTime, Method, "since", 1, zoned::since),
        member(ZonedDateTime, Method, "round", 1, zoned::round),
        member(ZonedDateTime, Method, "equals", 1, zoned::equals),
        member(ZonedDateTime, Method, "toString", 0, zoned::to_string),
        member(
            ZonedDateTime,
            Method,
            "toLocaleString",
            0,
            zoned::to_locale_string,
        ),
        member(ZonedDateTime, Method, "toJSON", 0, zoned::to_json),
        member(ZonedDateTime, Method, "valueOf", 0, value_of),
        member(ZonedDateTime, Method, "startOfDay", 0, zoned::start_of_day),
        member(
            ZonedDateTime,
            Method,
            "getTimeZoneTransition",
            1,
            zoned::get_time_zone_transition,
        ),
        member(ZonedDateTime, Method, "toInstant", 0, zoned::to_instant),
        member(
            ZonedDateTime,
            Method,
            "toPlainDate",
            0,
            zoned::to_plain_date,
        ),
        member(
            ZonedDateTime,
            Method,
            "toPlainTime",
            0,
            zoned::to_plain_time,
        ),
        member(
            ZonedDateTime,
            Method,
            "toPlainDateTime",
            0,
            zoned::to_plain_date_time,
        ),
    ]
};

/// The natives, in [`MEMBERS`] order — what [`crisol_closure_code`] reaches through
/// [`TemporalHooks`].
pub(super) static NATIVES: &[Native] = &{
    let mut natives: [Native; MEMBERS.len()] = [value_of; MEMBERS.len()];
    let mut index = 0;
    while index < MEMBERS.len() {
        natives[index] = MEMBERS[index].function;
        index += 1;
    }
    natives
};

/// Whether the native at `index` (from [`temporal_natives_base`]) is a constructor.
pub(super) fn is_constructor(index: usize) -> bool {
    MEMBERS
        .get(index)
        .is_some_and(|member| member.role == Role::Constructor)
}

natives! {
    /// `Date.prototype.toTemporalInstant()`.
    date_to_temporal_instant => date_to_temporal_instant_body;
}

fn date_to_temporal_instant_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    let time = require_time(this)?;
    if !time.is_finite() {
        return Err(range_error("an invalid date has no instant"));
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a valid time value is an integer within ±8.64e15"
    )]
    let milliseconds = time as i64;
    let value = backend::Instant::try_new(i128::from(milliseconds) * 1_000_000).or_throw()?;
    Ok(instant::to_js(&value))
}

/// `toLocaleString(locales, options)`: `Intl.DateTimeFormat`'s formatting when `Intl` is installed
/// (D-426), `fallback` (the value's `toString()`) when it is not.
fn to_locale(
    this: u64,
    kind: Kind,
    arguments: &[u64],
    fallback: impl FnOnce() -> JsResult<u64>,
) -> JsResult<u64> {
    receiver(this, kind)?;
    match INTL_HOOKS.get() {
        Some(hooks) => {
            let result = (hooks.temporal_to_locale)(this, arg(arguments, 0), arg(arguments, 1));
            if Value::from_bits(result).is_exception() {
                Err(result)
            } else {
                Ok(result)
            }
        }
        None => fallback(),
    }
}

/// What `Intl.DateTimeFormat` formats for `value` when it is a `Temporal` date or time (D-426):
/// `None` for anything else, including a `Duration`.
pub(super) fn formattable(value: u64) -> Option<Result<TemporalFormattable, u64>> {
    let (kind, data) = load(value)?;
    if kind == Kind::Duration {
        return None;
    }
    Some(formattable_of(kind, &data).or_throw())
}

/// A `Temporal.Duration`'s fields, for `Intl.DurationFormat` (D-434): `None` for anything else.
pub(super) fn duration_fields(value: u64) -> Option<[f64; 10]> {
    let data = load_kind(value, Kind::Duration)?;
    backend::decode_duration(&data)
        .ok()
        .map(|duration| backend::duration_fields(&duration))
}

/// [`formattable`] of a decoded object.
#[expect(
    clippy::cast_precision_loss,
    reason = "a time value is within ±8.64e15"
)]
fn formattable_of(kind: Kind, data: &[f64]) -> backend::TemporalResult<TemporalFormattable> {
    let milliseconds = |nanoseconds: i128| nanoseconds.div_euclid(1_000_000) as f64;
    let (epoch, calendar, zone) = match kind {
        Kind::PlainDate => {
            let value = backend::decode_date(data)?;
            (
                value.epoch_ns_for_utc().as_i128(),
                value.calendar().identifier(),
                None,
            )
        }
        Kind::PlainTime => (
            backend::decode_time(data)?.epoch_ns_for_utc().as_i128(),
            "iso8601",
            None,
        ),
        Kind::PlainDateTime => {
            let value = backend::decode_date_time(data)?;
            (
                value.epoch_ns_for_utc().as_i128(),
                value.calendar().identifier(),
                None,
            )
        }
        Kind::PlainYearMonth => {
            let value = backend::decode_year_month(data)?;
            (
                value.epoch_ns_for_utc().as_i128(),
                value.calendar().identifier(),
                None,
            )
        }
        Kind::PlainMonthDay => {
            let value = backend::decode_month_day(data)?;
            (
                value.epoch_ns_for_utc().as_i128(),
                value.calendar().identifier(),
                None,
            )
        }
        Kind::Instant => (backend::decode_instant(data)?.as_i128(), "iso8601", None),
        Kind::ZonedDateTime => {
            let value = backend::decode_zoned(data)?;
            let offset = i32::try_from(value.offset_nanoseconds() / 60_000_000_000).unwrap_or(0);
            let zone = backend::time_zone_identifier(value.time_zone())?;
            (
                value.epoch_nanoseconds().as_i128(),
                value.calendar().identifier(),
                Some((zone, offset)),
            )
        }
        Kind::Duration => return Err(backend::TemporalError::range()),
    };
    Ok(TemporalFormattable {
        kind: kind as u8,
        epoch_milliseconds: milliseconds(epoch),
        calendar,
        zone,
    })
}

/// The class name `Temporal.<name>` for a kind.
const fn class_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Duration => "Duration",
        Kind::Instant => "Instant",
        Kind::PlainDate => "PlainDate",
        Kind::PlainTime => "PlainTime",
        Kind::PlainDateTime => "PlainDateTime",
        Kind::PlainYearMonth => "PlainYearMonth",
        Kind::PlainMonthDay => "PlainMonthDay",
        Kind::ZonedDateTime => "ZonedDateTime",
    }
}

/// Builds `Temporal` into the realm being built and hangs it off its global object.
///
/// **Runs while the runtime is being built**, so nothing here may go through `with_runtime`:
/// every allocation and definition is made on `runtime` directly.
pub(super) fn install(runtime: &Runtime) {
    let Some(globals) = GLOBALS.with(std::cell::Cell::get) else {
        return;
    };
    let scope = runtime.heap.scope();
    let shape = runtime.shapes.borrow().root();
    let tag_key = to_string_tag_key(runtime, globals);
    let tag = |object: GcRef, text: &str| {
        let Some(key) = &tag_key else {
            return;
        };
        let value = runtime.string(text);
        runtime.define_keyed(object, key, value);
        if let Some(slot) = runtime
            .heap
            .shape_of(object)
            .and_then(|shape| runtime.shapes.borrow().lookup(shape, key))
        {
            runtime.heap.set_attributes(
                object,
                slot.index(),
                crisol_value::Attributes {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    accessor: false,
                },
            );
        }
    };

    let temporal = scope.alloc(shape, 0).handle();
    runtime.inherit_from_object(temporal);
    runtime.define_linking(globals, "Temporal", temporal.to_value());
    tag(temporal, "Temporal");

    let now = scope.alloc(shape, 0).handle();
    runtime.inherit_from_object(now);
    tag(now, "Temporal.Now");

    let base = temporal_natives_base();
    let mut constructors: [Option<GcRef>; KINDS] = [None; KINDS];
    let mut prototypes: [Option<GcRef>; KINDS] = [None; KINDS];
    let date_prototype = DATE_PROTOTYPE.with(std::cell::Cell::get);
    for (index, member) in MEMBERS.iter().enumerate() {
        let function = runtime.native_function(base + index);
        let function = scope.root(function).handle();
        match (member.owner, member.role) {
            (Owner::Class(kind), Role::Constructor) => {
                runtime.define_named(function, "length", Value::number(f64::from(member.length)));
                let text = runtime.string(member.name);
                runtime.define_named(function, "name", text);
                let prototype = scope.alloc(shape, 0).handle();
                runtime.inherit_from_object(prototype);
                runtime.define_frozen(function, "prototype", prototype.to_value());
                runtime.define_linking(prototype, "constructor", function.to_value());
                tag(prototype, &format!("Temporal.{}", class_name(kind)));
                constructors[kind as usize] = Some(function);
                prototypes[kind as usize] = Some(prototype);
            }
            (Owner::Now, _) => define_builtin(runtime, now, member, function),
            (Owner::Date, _) => {
                if let Some(prototype) = date_prototype {
                    define_builtin(runtime, prototype, member, function);
                }
            }
            (Owner::Class(kind), Role::Static) => {
                if let Some(constructor) = constructors[kind as usize] {
                    define_builtin(runtime, constructor, member, function);
                }
            }
            (Owner::Class(kind), Role::Method) => {
                if let Some(prototype) = prototypes[kind as usize] {
                    define_builtin(runtime, prototype, member, function);
                }
            }
            (Owner::Class(kind), Role::Getter) => {
                if let Some(prototype) = prototypes[kind as usize] {
                    runtime.install_named_getter(prototype, member.name, function);
                }
            }
        }
    }
    // The namespace's own properties, in the order the specification lists them.
    runtime.define_linking(temporal, "Now", now.to_value());
    for kind in [
        Kind::Instant,
        Kind::PlainDateTime,
        Kind::PlainDate,
        Kind::PlainTime,
        Kind::PlainYearMonth,
        Kind::PlainMonthDay,
        Kind::ZonedDateTime,
        Kind::Duration,
    ] {
        if let Some(constructor) = constructors[kind as usize] {
            runtime.define_linking(temporal, class_name(kind), constructor.to_value());
        }
    }
    // The prototypes, held in one cell's internal slots, hung off the realm's global object under
    // the hidden data name: rooted with the realm, with no realm cell of its own, so the realm code
    // every program carries does not grow.
    let holder = scope.alloc_with_internals(shape, 0, KINDS).handle();
    for (index, prototype) in prototypes.iter().enumerate() {
        if let (Some(prototype), Ok(slot)) = (prototype, u32::try_from(index)) {
            runtime
                .heap
                .set_internal(holder, slot, prototype.to_value());
        }
    }
    runtime.define_slot(globals, TEMPORAL_DATA, holder.to_value());
}

/// How many `Temporal` types have a prototype of their own.
const KINDS: usize = 8;

/// The realm's `%Temporal.<kind>.prototype%`.
fn intrinsic_prototype(runtime: &Runtime, kind: Kind) -> Option<GcRef> {
    let globals = GLOBALS.with(std::cell::Cell::get)?;
    let key = TEMPORAL_DATA.key();
    let slot = runtime
        .heap
        .shape_of(globals)
        .and_then(|shape| runtime.shapes.borrow().lookup(shape, &key))?;
    let holder = runtime
        .heap
        .get(globals, slot.index())?
        .as_address()
        .map(GcRef::from_address)?;
    runtime
        .heap
        .internal(holder, kind as u32)?
        .as_address()
        .map(GcRef::from_address)
}

/// Defines a built-in method: writable, not enumerable, configurable; then its `length` and
/// `name`, in that order.
fn define_builtin(runtime: &Runtime, object: GcRef, member: &Member, function: GcRef) {
    runtime.define(object, member.name, function.to_value());
    let key = PropertyKey::new(member.name);
    if let Some(slot) = runtime
        .heap
        .shape_of(object)
        .and_then(|shape| runtime.shapes.borrow().lookup(shape, &key))
    {
        runtime.heap.set_attributes(
            object,
            slot.index(),
            crisol_value::Attributes {
                writable: true,
                enumerable: false,
                configurable: true,
                accessor: false,
            },
        );
    }
    runtime.define_named(function, "length", Value::number(f64::from(member.length)));
    let text = runtime.string(member.name);
    runtime.define_named(function, "name", text);
}

/// `Symbol.toStringTag` as a key, read off the realm's `Symbol` without going through
/// `with_runtime` (the runtime is still being built).
fn to_string_tag_key(runtime: &Runtime, globals: GcRef) -> Option<PropertyKey> {
    let symbol = runtime.global_object(globals, "Symbol")?;
    let named = PropertyKey::new("toStringTag");
    let address = runtime
        .heap
        .shape_of(symbol)
        .and_then(|shape| runtime.shapes.borrow().lookup(shape, &named))
        .and_then(|slot| runtime.heap.get(symbol, slot.index()))
        .filter(|value| value.kind() == crisol_value::Kind::Symbol)
        .and_then(|value| value.as_address())?;
    KEY_SYMBOLS.with(|symbols| {
        if let Ok(mut entries) = symbols.try_borrow_mut() {
            entries.insert(Value::symbol(address).to_bits());
        }
    });
    Some(PropertyKey::symbol(address, "Symbol.toStringTag"))
}

// ---- the generic members -----------------------------------------------------------------------

/// Defines `extern "C"` natives over bodies of the shape
/// `fn(this, new_target, arguments) -> Result<u64, u64>`, rooting the receiver and every argument
/// for the call.
macro_rules! natives {
    ($($(#[$meta:meta])* $native:ident => $body:path;)*) => {
        $(
            $(#[$meta])*
            pub(super) extern "C" fn $native(
                _closure: u64,
                this_value: u64,
                new_target: u64,
                argc: u64,
                argv: *const u64,
            ) -> u64 {
                let count = usize::try_from(argc).unwrap_or(0);
                let arguments: Vec<u64> = if argv.is_null() {
                    Vec::new()
                } else {
                    // SAFETY: the convention guarantees `argc` readable values at `argv`.
                    unsafe { std::slice::from_raw_parts(argv, count) }.to_vec()
                };
                let mut roots = Vec::with_capacity(arguments.len() + 2);
                roots.push(this_value);
                roots.push(new_target);
                roots.extend_from_slice(&arguments);
                settle(with_rooted(&roots, || $body(this_value, new_target, &arguments)))
            }
        )*
    };
}
pub(super) use natives;

natives! {
    /// `valueOf()` on every `Temporal` type: a `TypeError`, so that `<` and friends cannot compare
    /// two of them by accident.
    value_of => value_of_body;
    /// `get calendarId`.
    calendar_id => calendar_id_body;
    /// `get era`.
    era => era_body;
    /// `get eraYear`.
    era_year => era_year_body;
    /// `get year`.
    year => year_body;
    /// `get month`.
    month => month_body;
    /// `get monthCode`.
    month_code => month_code_body;
    /// `get day`.
    day => day_body;
    /// `get dayOfWeek`.
    day_of_week => day_of_week_body;
    /// `get dayOfYear`.
    day_of_year => day_of_year_body;
    /// `get weekOfYear`.
    week_of_year => week_of_year_body;
    /// `get yearOfWeek`.
    year_of_week => year_of_week_body;
    /// `get daysInWeek`.
    days_in_week => days_in_week_body;
    /// `get daysInMonth`.
    days_in_month => days_in_month_body;
    /// `get daysInYear`.
    days_in_year => days_in_year_body;
    /// `get monthsInYear`.
    months_in_year => months_in_year_body;
    /// `get inLeapYear`.
    in_leap_year => in_leap_year_body;
    /// `get hour`.
    hour => hour_body;
    /// `get minute`.
    minute => minute_body;
    /// `get second`.
    second => second_body;
    /// `get millisecond`.
    millisecond => millisecond_body;
    /// `get microsecond`.
    microsecond => microsecond_body;
    /// `get nanosecond`.
    nanosecond => nanosecond_body;
}

fn value_of_body(_this: u64, _new_target: u64, _arguments: &[u64]) -> JsResult<u64> {
    Err(type_error(
        "a Temporal object cannot be converted to a primitive; use compare() or equals()",
    ))
}

/// The receiver as a calendar date: a `PlainDate`, `PlainDateTime`, `PlainYearMonth`,
/// `PlainMonthDay` or `ZonedDateTime` (its wall-clock date-time).
fn calendar_receiver(this: u64, kinds: &[Kind]) -> JsResult<backend::CalendarView> {
    let (kind, data) =
        load(this).ok_or_else(|| type_error("the receiver is not a Temporal object"))?;
    if !kinds.contains(&kind) {
        return Err(type_error(
            "the receiver is not of the expected Temporal type",
        ));
    }
    backend::CalendarView::decode(kind, &data).or_throw()
}

/// Every kind a date getter applies to.
const DATED: &[Kind] = &[
    Kind::PlainDate,
    Kind::PlainDateTime,
    Kind::PlainYearMonth,
    Kind::PlainMonthDay,
    Kind::ZonedDateTime,
];
/// The kinds with a full date.
const FULL_DATE: &[Kind] = &[Kind::PlainDate, Kind::PlainDateTime, Kind::ZonedDateTime];
/// The kinds with a year and a month.
const YEARED: &[Kind] = &[
    Kind::PlainDate,
    Kind::PlainDateTime,
    Kind::PlainYearMonth,
    Kind::ZonedDateTime,
];
/// The kinds with a day.
const DAYED: &[Kind] = &[
    Kind::PlainDate,
    Kind::PlainDateTime,
    Kind::PlainMonthDay,
    Kind::ZonedDateTime,
];
/// The kinds with a wall-clock time.
const TIMED: &[Kind] = &[Kind::PlainTime, Kind::PlainDateTime, Kind::ZonedDateTime];

fn calendar_id_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    let view = calendar_receiver(this, DATED)?;
    Ok(new_string(view.calendar_id()))
}

fn era_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    let view = calendar_receiver(this, YEARED)?;
    Ok(view
        .era()
        .map_or(Value::UNDEFINED.to_bits(), |era| new_string(&era)))
}

fn era_year_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    let view = calendar_receiver(this, YEARED)?;
    Ok(view
        .era_year()
        .map_or(Value::UNDEFINED.to_bits(), |year| number(f64::from(year))))
}

fn year_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(calendar_receiver(this, YEARED)?.year())))
}

fn month_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(calendar_receiver(this, YEARED)?.month())))
}

fn month_code_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(new_string(&calendar_receiver(this, DATED)?.month_code()))
}

fn day_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(calendar_receiver(this, DAYED)?.day())))
}

fn day_of_week_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(
        calendar_receiver(this, FULL_DATE)?.day_of_week(),
    )))
}

fn day_of_year_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(
        calendar_receiver(this, FULL_DATE)?.day_of_year(),
    )))
}

fn week_of_year_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(calendar_receiver(this, FULL_DATE)?
        .week_of_year()
        .map_or(Value::UNDEFINED.to_bits(), |week| number(f64::from(week))))
}

fn year_of_week_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(calendar_receiver(this, FULL_DATE)?
        .year_of_week()
        .map_or(Value::UNDEFINED.to_bits(), |year| number(f64::from(year))))
}

fn days_in_week_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(
        calendar_receiver(this, FULL_DATE)?.days_in_week(),
    )))
}

fn days_in_month_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(
        calendar_receiver(this, YEARED)?.days_in_month(),
    )))
}

fn days_in_year_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(
        calendar_receiver(this, YEARED)?.days_in_year(),
    )))
}

fn months_in_year_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(
        calendar_receiver(this, YEARED)?.months_in_year(),
    )))
}

fn in_leap_year_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(boolean(calendar_receiver(this, YEARED)?.in_leap_year()).to_bits())
}

/// The receiver's wall-clock time, as `[hour, minute, second, ms, µs, ns]`.
fn time_receiver(this: u64) -> JsResult<[u16; 6]> {
    let (kind, data) =
        load(this).ok_or_else(|| type_error("the receiver is not a Temporal object"))?;
    if !TIMED.contains(&kind) {
        return Err(type_error(
            "the receiver is not of the expected Temporal type",
        ));
    }
    backend::wall_time(kind, &data).or_throw()
}

fn hour_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(time_receiver(this)?[0])))
}

fn minute_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(time_receiver(this)?[1])))
}

fn second_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(time_receiver(this)?[2])))
}

fn millisecond_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(time_receiver(this)?[3])))
}

fn microsecond_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(time_receiver(this)?[4])))
}

fn nanosecond_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(f64::from(time_receiver(this)?[5])))
}

// ---- the objects -------------------------------------------------------------------------------

/// The marker in a data cell's internal slot zero — not a number, so the cell never reads as
/// callable. The cell is reachable only through [`TEMPORAL_DATA`], so it is never a receiver.
const DATA_MARKER: Value = Value::FALSE;

/// The kind and fields of a `Temporal` object, or `None` for anything else.
fn load(object: u64) -> Option<(Kind, Vec<f64>)> {
    if Value::from_bits(object).kind() != crisol_value::Kind::Object {
        return None;
    }
    let (_, cell) = own_slot(object, TEMPORAL_DATA)?;
    let cell = cell.as_address().map(GcRef::from_address)?;
    with_runtime(|runtime| {
        if runtime.heap.internal(cell, 0) != Some(DATA_MARKER) {
            return None;
        }
        let kind = Kind::from_tag(runtime.heap.internal(cell, 1)?.as_number()?)?;
        let mut fields = Vec::with_capacity(kind.width());
        for index in 0..kind.width() {
            let slot = u32::try_from(index + 2).ok()?;
            fields.push(runtime.heap.internal(cell, slot)?.as_number()?);
        }
        Some((kind, fields))
    })
}

/// The fields of `object` when it is a `Temporal` object of `kind`.
fn load_kind(object: u64, kind: Kind) -> Option<Vec<f64>> {
    load(object).and_then(|(found, data)| (found == kind).then_some(data))
}

/// `RequireInternalSlot(this, …)` for `kind`: the fields, or the `TypeError`.
fn receiver(this: u64, kind: Kind) -> JsResult<Vec<f64>> {
    load_kind(this, kind).ok_or_else(|| {
        type_error(&format!(
            "the receiver is not a Temporal.{}",
            class_name(kind)
        ))
    })
}

/// A new `Temporal` object of `kind` holding `fields`, inheriting the realm's prototype for the
/// kind — or `target` (a constructed receiver) made into one.
fn make(kind: Kind, fields: &[f64], target: Option<u64>) -> u64 {
    let object = target.unwrap_or_else(|| crisol_create_object());
    with_rooted(&[object], || {
        let Some(handle) = handle_of(object) else {
            return;
        };
        with_runtime(|runtime| {
            let shape = runtime.shapes.borrow().root();
            let scope = runtime.heap.scope();
            let cell = scope.alloc_with_internals(shape, 0, kind.width() + 2);
            runtime.heap.set_internal(cell.handle(), 0, DATA_MARKER);
            runtime
                .heap
                .set_internal(cell.handle(), 1, Value::number(f64::from(kind as u8)));
            for (index, field) in fields.iter().enumerate() {
                if let Ok(slot) = u32::try_from(index + 2) {
                    runtime
                        .heap
                        .set_internal(cell.handle(), slot, Value::number(*field));
                }
            }
            runtime.define_slot(handle, TEMPORAL_DATA, cell.to_value());
            if target.is_none() || runtime.heap.prototype_of(handle).is_none() {
                let prototype = intrinsic_prototype(runtime, kind);
                if prototype.is_some() {
                    runtime.heap.set_prototype(handle, prototype);
                }
            }
        });
    });
    object
}

/// The receiver a constructor initializes: `this` when reached through `new`, or the `TypeError`
/// every `Temporal` constructor answers to a plain call.
fn construct_target(this: u64, new_target: u64, kind: Kind) -> JsResult<Option<u64>> {
    if Value::from_bits(new_target).is_undefined() {
        return Err(type_error(&format!(
            "Temporal.{} must be called with new",
            class_name(kind)
        )));
    }
    Ok(constructed_receiver(this, new_target, TEMPORAL_DATA))
}

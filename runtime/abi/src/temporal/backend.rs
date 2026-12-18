//! The date-time engine behind `Temporal` (D-425) — the **only** module that names `temporal_rs`.
//!
//! The rest of the `temporal` module works through what this exports: the engine's value types
//! and option enums (re-exported under their own names), and the encoding of each value as the
//! numbers a `Temporal` object keeps in its data cell. A from-scratch engine (D-424's future
//! scope) provides the same names with the same meanings and nothing above this file changes.

pub(super) use temporal_rs::error::ErrorKind;
pub(super) use temporal_rs::fields::{CalendarFields, YearMonthCalendarFields};
pub(super) use temporal_rs::fields::{DateTimeFields, ZonedDateTimeFields};
pub(super) use temporal_rs::options::{
    DifferenceSettings, Disambiguation, DisplayCalendar, DisplayOffset, DisplayTimeZone,
    OffsetDisambiguation, Overflow, RelativeTo, RoundingIncrement, RoundingMode, RoundingOptions,
    ToStringRoundingOptions, Unit,
};
pub(super) use temporal_rs::parsed_intermediates::{
    ParsedDate, ParsedDateTime, ParsedZonedDateTime,
};
pub(super) use temporal_rs::parsers::Precision;
pub(super) use temporal_rs::partial::{
    PartialDate, PartialDateTime, PartialTime, PartialYearMonth, PartialZonedDateTime,
};
use temporal_rs::provider::TimeZoneId;
pub(super) use temporal_rs::provider::TransitionDirection;
pub(super) use temporal_rs::{
    Calendar, Duration, Instant, MonthCode, PlainDate, PlainDateTime, PlainMonthDay, PlainTime,
    PlainYearMonth, Sign, TemporalError, TimeZone, UtcOffset, ZonedDateTime,
};
pub(super) use temporal_rs::{TemporalResult, TinyAsciiStr};

/// The calendar of a stored dated object (its last field).
pub(super) fn calendar_of(kind: Kind, data: &[f64]) -> TemporalResult<Calendar> {
    match kind {
        Kind::Duration | Kind::Instant | Kind::PlainTime => Err(corrupt()),
        _ => calendar_at(*data.last().ok_or_else(corrupt)?),
    }
}

/// The eight `Temporal` types with objects of their own, in the order of their prototype cells.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::temporal) enum Kind {
    Duration = 0,
    Instant = 1,
    PlainDate = 2,
    PlainTime = 3,
    PlainDateTime = 4,
    PlainYearMonth = 5,
    PlainMonthDay = 6,
    ZonedDateTime = 7,
}

impl Kind {
    /// How many numbers an object of this kind keeps.
    pub(super) const fn width(self) -> usize {
        match self {
            Self::Duration => 13,
            Self::Instant => 2,
            Self::PlainDate | Self::PlainYearMonth | Self::PlainMonthDay => 4,
            Self::PlainTime | Self::ZonedDateTime => 6,
            Self::PlainDateTime => 10,
        }
    }

    /// The kind a stored tag names.
    pub(super) fn from_tag(tag: f64) -> Option<Self> {
        Some(match tag {
            0.0 => Self::Duration,
            1.0 => Self::Instant,
            2.0 => Self::PlainDate,
            3.0 => Self::PlainTime,
            4.0 => Self::PlainDateTime,
            5.0 => Self::PlainYearMonth,
            6.0 => Self::PlainMonthDay,
            7.0 => Self::ZonedDateTime,
            _ => return None,
        })
    }
}

/// An error for data that cannot be decoded — never seen unless a cell was corrupted.
fn corrupt() -> TemporalError {
    TemporalError::range().with_message("corrupt Temporal object")
}

// ---- numbers --------------------------------------------------------------------------------

/// Splits an integer too wide for a double into two parts that are each exact.
#[expect(
    clippy::cast_precision_loss,
    reason = "each half is below 2^53 by construction"
)]
fn split(value: i128) -> [f64; 2] {
    const BASE: i128 = 1_000_000_000_000_000;
    [(value / BASE) as f64, (value % BASE) as f64]
}

/// [`split`]'s inverse.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the halves were exact integers"
)]
fn join(high: f64, low: f64) -> i128 {
    const BASE: i128 = 1_000_000_000_000_000;
    (high as i128) * BASE + (low as i128)
}

/// A stored small integer.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the field was stored from an integer of this width"
)]
fn small<T: TryFrom<i64>>(value: f64) -> TemporalResult<T> {
    T::try_from(value as i64).map_err(|_| corrupt())
}

// ---- calendars -------------------------------------------------------------------------------

/// Every calendar, by stored index.
const CALENDARS: [Calendar; 16] = [
    Calendar::ISO,
    Calendar::BUDDHIST,
    Calendar::CHINESE,
    Calendar::COPTIC,
    Calendar::DANGI,
    Calendar::ETHIOPIAN,
    Calendar::ETHIOPIAN_AMETE_ALEM,
    Calendar::GREGORIAN,
    Calendar::HEBREW,
    Calendar::INDIAN,
    Calendar::HIJRI_TABULAR_FRIDAY,
    Calendar::HIJRI_TABULAR_THURSDAY,
    Calendar::HIJRI_UMM_AL_QURA,
    Calendar::JAPANESE,
    Calendar::PERSIAN,
    Calendar::ROC,
];

/// A calendar's stored index.
fn calendar_index(calendar: &Calendar) -> f64 {
    let index = CALENDARS
        .iter()
        .position(|known| known.identifier() == calendar.identifier())
        .unwrap_or(0);
    f64::from(u8::try_from(index).unwrap_or(0))
}

/// The calendar a stored index names.
fn calendar_at(index: f64) -> TemporalResult<Calendar> {
    let index: usize = small(index)?;
    CALENDARS.get(index).cloned().ok_or_else(corrupt)
}

// ---- time zones ------------------------------------------------------------------------------

/// A time zone as three numbers: a tag (0 named, 1 offset) and its payload.
#[expect(
    clippy::cast_precision_loss,
    reason = "time-zone ids are small table indices"
)]
fn encode_time_zone(zone: &TimeZone) -> [f64; 3] {
    match with_primary_rules(*zone) {
        TimeZone::IanaIdentifier(id) => [0.0, id.normalized.0 as f64, id.resolved.0 as f64],
        TimeZone::UtcOffset(offset) => [1.0, f64::from(offset.minutes()), 0.0],
    }
}

/// [`encode_time_zone`]'s inverse.
fn decode_time_zone(data: &[f64]) -> TemporalResult<TimeZone> {
    match data {
        [tag, normalized, resolved] if *tag == 0.0 => {
            let mut id = TimeZoneId::default();
            id.normalized.0 = small(*normalized)?;
            id.resolved.0 = small(*resolved)?;
            Ok(TimeZone::IanaIdentifier(id))
        }
        [_, minutes, _] => Ok(TimeZone::UtcOffset(UtcOffset::from_minutes(small(
            *minutes,
        )?))),
        _ => Err(corrupt()),
    }
}

// ---- the dates -------------------------------------------------------------------------------

/// The proleptic Gregorian date `days` days after 1970-01-01.
fn civil_from_days(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (
        i32::try_from(year).unwrap_or(0),
        u8::try_from(month).unwrap_or(1),
        u8::try_from(day).unwrap_or(1),
    )
}

/// The ISO date of a UTC epoch-nanosecond instant.
#[expect(clippy::cast_possible_truncation, reason = "days in range fit an i64")]
fn iso_of_epoch(nanoseconds: i128) -> (i32, u8, u8) {
    let days = nanoseconds.div_euclid(86_400_000_000_000) as i64;
    civil_from_days(days)
}

/// A `PlainDate` as `[isoYear, isoMonth, isoDay, calendar]`.
pub(super) fn encode_date(date: &PlainDate) -> Vec<f64> {
    let (year, month, day) = iso_of_epoch(date.epoch_ns_for_utc().as_i128());
    vec![
        f64::from(year),
        f64::from(month),
        f64::from(day),
        calendar_index(date.calendar()),
    ]
}

/// [`encode_date`]'s inverse.
pub(super) fn decode_date(data: &[f64]) -> TemporalResult<PlainDate> {
    let [year, month, day, calendar] = data else {
        return Err(corrupt());
    };
    PlainDate::try_new(
        small(*year)?,
        small(*month)?,
        small(*day)?,
        calendar_at(*calendar)?,
    )
}

/// A `PlainTime` as its six fields.
pub(super) fn encode_time(time: &PlainTime) -> Vec<f64> {
    vec![
        f64::from(time.hour()),
        f64::from(time.minute()),
        f64::from(time.second()),
        f64::from(time.millisecond()),
        f64::from(time.microsecond()),
        f64::from(time.nanosecond()),
    ]
}

/// [`encode_time`]'s inverse.
pub(super) fn decode_time(data: &[f64]) -> TemporalResult<PlainTime> {
    let [hour, minute, second, ms, us, ns] = data else {
        return Err(corrupt());
    };
    PlainTime::try_new(
        small(*hour)?,
        small(*minute)?,
        small(*second)?,
        small(*ms)?,
        small(*us)?,
        small(*ns)?,
    )
}

/// A `PlainDateTime` as its ISO date, its six time fields and its calendar.
pub(super) fn encode_date_time(value: &PlainDateTime) -> Vec<f64> {
    vec![
        f64::from(value.iso_year()),
        f64::from(value.iso_month()),
        f64::from(value.iso_day()),
        f64::from(value.hour()),
        f64::from(value.minute()),
        f64::from(value.second()),
        f64::from(value.millisecond()),
        f64::from(value.microsecond()),
        f64::from(value.nanosecond()),
        calendar_index(value.calendar()),
    ]
}

/// [`encode_date_time`]'s inverse.
pub(super) fn decode_date_time(data: &[f64]) -> TemporalResult<PlainDateTime> {
    let [year, month, day, hour, minute, second, ms, us, ns, calendar] = data else {
        return Err(corrupt());
    };
    PlainDateTime::try_new(
        small(*year)?,
        small(*month)?,
        small(*day)?,
        small(*hour)?,
        small(*minute)?,
        small(*second)?,
        small(*ms)?,
        small(*us)?,
        small(*ns)?,
        calendar_at(*calendar)?,
    )
}

/// A `PlainYearMonth` as its ISO reference date and calendar.
pub(super) fn encode_year_month(value: &PlainYearMonth) -> Vec<f64> {
    let (year, month, day) = iso_of_epoch(value.epoch_ns_for_utc().as_i128());
    vec![
        f64::from(year),
        f64::from(month),
        f64::from(day),
        calendar_index(value.calendar()),
    ]
}

/// [`encode_year_month`]'s inverse.
pub(super) fn decode_year_month(data: &[f64]) -> TemporalResult<PlainYearMonth> {
    let [year, month, day, calendar] = data else {
        return Err(corrupt());
    };
    PlainYearMonth::new_with_overflow(
        small(*year)?,
        small(*month)?,
        Some(small(*day)?),
        calendar_at(*calendar)?,
        Overflow::Reject,
    )
}

/// A `PlainMonthDay` as its ISO reference date and calendar.
pub(super) fn encode_month_day(value: &PlainMonthDay) -> Vec<f64> {
    vec![
        f64::from(value.iso.year),
        f64::from(value.iso.month),
        f64::from(value.iso.day),
        calendar_index(value.calendar()),
    ]
}

/// [`encode_month_day`]'s inverse.
pub(super) fn decode_month_day(data: &[f64]) -> TemporalResult<PlainMonthDay> {
    let [year, month, day, calendar] = data else {
        return Err(corrupt());
    };
    PlainMonthDay::new_with_overflow(
        small(*month)?,
        small(*day)?,
        calendar_at(*calendar)?,
        Overflow::Reject,
        Some(small(*year)?),
    )
}

/// An `Instant` as its epoch nanoseconds, split.
pub(super) fn encode_instant(value: &Instant) -> Vec<f64> {
    split(value.as_i128()).to_vec()
}

/// [`encode_instant`]'s inverse.
pub(super) fn decode_instant(data: &[f64]) -> TemporalResult<Instant> {
    let [high, low] = data else {
        return Err(corrupt());
    };
    Instant::try_new(join(*high, *low))
}

/// A `ZonedDateTime` as its epoch nanoseconds, time zone and calendar.
pub(super) fn encode_zoned(value: &ZonedDateTime) -> Vec<f64> {
    let [high, low] = split(value.epoch_nanoseconds().as_i128());
    let [tag, a, b] = encode_time_zone(value.time_zone());
    vec![high, low, tag, a, b, calendar_index(value.calendar())]
}

/// [`encode_zoned`]'s inverse.
pub(super) fn decode_zoned(data: &[f64]) -> TemporalResult<ZonedDateTime> {
    let [high, low, tag, a, b, calendar] = data else {
        return Err(corrupt());
    };
    ZonedDateTime::try_new(
        join(*high, *low),
        decode_time_zone(&[*tag, *a, *b])?,
        calendar_at(*calendar)?,
    )
}

/// A `Duration` as its ten fields, the three sub-second ones split.
#[expect(
    clippy::cast_precision_loss,
    reason = "valid durations keep these below 2^53"
)]
pub(super) fn encode_duration(value: &Duration) -> Vec<f64> {
    let [ms_high, ms_low] = split(i128::from(value.milliseconds()));
    let [us_high, us_low] = split(value.microseconds());
    let [ns_high, ns_low] = split(value.nanoseconds());
    vec![
        value.years() as f64,
        value.months() as f64,
        value.weeks() as f64,
        value.days() as f64,
        value.hours() as f64,
        value.minutes() as f64,
        value.seconds() as f64,
        ms_high,
        ms_low,
        us_high,
        us_low,
        ns_high,
        ns_low,
    ]
}

/// [`encode_duration`]'s inverse.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the fields were stored from integers"
)]
pub(super) fn decode_duration(data: &[f64]) -> TemporalResult<Duration> {
    let [y, mo, w, d, h, mi, s, ms_h, ms_l, us_h, us_l, ns_h, ns_l] = data else {
        return Err(corrupt());
    };
    Duration::new(
        *y as i64,
        *mo as i64,
        *w as i64,
        *d as i64,
        *h as i64,
        *mi as i64,
        *s as i64,
        i64::try_from(join(*ms_h, *ms_l)).map_err(|_| corrupt())?,
        join(*us_h, *us_l),
        join(*ns_h, *ns_l),
    )
}

/// A duration field as a JavaScript number (the specification keeps them as doubles).
#[expect(clippy::cast_precision_loss, reason = "a duration field is a double")]
pub(super) fn duration_fields(value: &Duration) -> [f64; 10] {
    [
        value.years() as f64,
        value.months() as f64,
        value.weeks() as f64,
        value.days() as f64,
        value.hours() as f64,
        value.minutes() as f64,
        value.seconds() as f64,
        value.milliseconds() as f64,
        value.microseconds() as f64,
        value.nanoseconds() as f64,
    ]
}

// ---- views -----------------------------------------------------------------------------------

/// A calendar-bearing value, for the getters every dated type shares.
pub(super) enum CalendarView {
    Date(PlainDate),
    DateTime(PlainDateTime),
    YearMonth(PlainYearMonth),
    MonthDay(PlainMonthDay),
}

/// Calls the same accessor on whichever value a view holds.
macro_rules! across {
    ($view:expr, $value:ident => $body:expr) => {
        match $view {
            CalendarView::Date($value) => $body,
            CalendarView::DateTime($value) => $body,
            CalendarView::YearMonth($value) => $body,
            CalendarView::MonthDay($value) => $body,
        }
    };
}

impl CalendarView {
    /// The view of a stored object of `kind`.
    pub(super) fn decode(kind: Kind, data: &[f64]) -> TemporalResult<Self> {
        Ok(match kind {
            Kind::PlainDate => Self::Date(decode_date(data)?),
            Kind::PlainDateTime => Self::DateTime(decode_date_time(data)?),
            Kind::PlainYearMonth => Self::YearMonth(decode_year_month(data)?),
            Kind::PlainMonthDay => Self::MonthDay(decode_month_day(data)?),
            Kind::ZonedDateTime => Self::DateTime(decode_zoned(data)?.to_plain_date_time()),
            _ => return Err(corrupt()),
        })
    }

    pub(super) fn calendar_id(&self) -> &'static str {
        across!(self, value => value.calendar().identifier())
    }

    pub(super) fn era(&self) -> Option<String> {
        match self {
            Self::Date(value) => value.era().map(|era| era.to_string()),
            Self::DateTime(value) => value.era().map(|era| era.to_string()),
            Self::YearMonth(value) => value.era().map(|era| era.to_string()),
            Self::MonthDay(_) => None,
        }
    }

    pub(super) fn era_year(&self) -> Option<i32> {
        match self {
            Self::Date(value) => value.era_year(),
            Self::DateTime(value) => value.era_year(),
            Self::YearMonth(value) => value.era_year(),
            Self::MonthDay(_) => None,
        }
    }

    pub(super) fn year(&self) -> i32 {
        match self {
            Self::Date(value) => value.year(),
            Self::DateTime(value) => value.year(),
            Self::YearMonth(value) => value.year(),
            Self::MonthDay(_) => 0,
        }
    }

    pub(super) fn month(&self) -> u8 {
        match self {
            Self::Date(value) => value.month(),
            Self::DateTime(value) => value.month(),
            Self::YearMonth(value) => value.month(),
            Self::MonthDay(_) => 0,
        }
    }

    pub(super) fn month_code(&self) -> String {
        across!(self, value => value.month_code().as_str().to_owned())
    }

    pub(super) fn day(&self) -> u8 {
        match self {
            Self::Date(value) => value.day(),
            Self::DateTime(value) => value.day(),
            Self::YearMonth(value) => value.reference_day(),
            Self::MonthDay(value) => value.day(),
        }
    }

    pub(super) fn day_of_week(&self) -> u16 {
        match self {
            Self::Date(value) => value.day_of_week(),
            Self::DateTime(value) => value.day_of_week(),
            _ => 0,
        }
    }

    pub(super) fn day_of_year(&self) -> u16 {
        match self {
            Self::Date(value) => value.day_of_year(),
            Self::DateTime(value) => value.day_of_year(),
            _ => 0,
        }
    }

    pub(super) fn week_of_year(&self) -> Option<u8> {
        match self {
            Self::Date(value) => value.week_of_year(),
            Self::DateTime(value) => value.week_of_year(),
            _ => None,
        }
    }

    pub(super) fn year_of_week(&self) -> Option<i32> {
        match self {
            Self::Date(value) => value.year_of_week(),
            Self::DateTime(value) => value.year_of_week(),
            _ => None,
        }
    }

    pub(super) fn days_in_week(&self) -> u16 {
        match self {
            Self::Date(value) => value.days_in_week(),
            Self::DateTime(value) => value.days_in_week(),
            _ => 7,
        }
    }

    pub(super) fn days_in_month(&self) -> u16 {
        match self {
            Self::Date(value) => value.days_in_month(),
            Self::DateTime(value) => value.days_in_month(),
            Self::YearMonth(value) => value.days_in_month(),
            Self::MonthDay(_) => 0,
        }
    }

    pub(super) fn days_in_year(&self) -> u16 {
        match self {
            Self::Date(value) => value.days_in_year(),
            Self::DateTime(value) => value.days_in_year(),
            Self::YearMonth(value) => value.days_in_year(),
            Self::MonthDay(_) => 0,
        }
    }

    pub(super) fn months_in_year(&self) -> u16 {
        match self {
            Self::Date(value) => value.months_in_year(),
            Self::DateTime(value) => value.months_in_year(),
            Self::YearMonth(value) => value.months_in_year(),
            Self::MonthDay(_) => 0,
        }
    }

    pub(super) fn in_leap_year(&self) -> bool {
        match self {
            Self::Date(value) => value.in_leap_year(),
            Self::DateTime(value) => value.in_leap_year(),
            Self::YearMonth(value) => value.in_leap_year(),
            Self::MonthDay(_) => false,
        }
    }
}

/// The wall-clock time of a stored `PlainTime`, `PlainDateTime` or `ZonedDateTime`.
pub(super) fn wall_time(kind: Kind, data: &[f64]) -> TemporalResult<[u16; 6]> {
    let time = match kind {
        Kind::PlainTime => decode_time(data)?,
        Kind::PlainDateTime => decode_date_time(data)?.to_plain_time(),
        Kind::ZonedDateTime => decode_zoned(data)?.to_plain_time(),
        _ => return Err(corrupt()),
    };
    Ok([
        u16::from(time.hour()),
        u16::from(time.minute()),
        u16::from(time.second()),
        time.millisecond(),
        time.microsecond(),
        time.nanosecond(),
    ])
}

/// The system clock, in nanoseconds since the epoch.
pub(super) fn system_nanoseconds() -> i128 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(elapsed) => i128::try_from(elapsed.as_nanos()).unwrap_or(0),
        Err(before) => -i128::try_from(before.duration().as_nanos()).unwrap_or(0),
    }
}

/// The system time zone: `TZ` when it names one the database knows, otherwise UTC.
pub(super) fn system_time_zone() -> TimeZone {
    std::env::var("TZ")
        .ok()
        .map(|name| name.trim_start_matches(':').to_owned())
        .and_then(|name| TimeZone::try_from_identifier_str(&name).ok())
        .or_else(|| TimeZone::try_from_identifier_str("UTC").ok())
        .unwrap_or(TimeZone::UtcOffset(UtcOffset::from_minutes(0)))
}

/// `zone` keeping its identifier but taking its offsets from its **primary** identifier's rules
/// (D-441). `temporal_rs` compares zones by primary identifier from its normalizer, whose links
/// follow a newer tzdb than the rules it resolves an identifier to: `EST5EDT` is a link to
/// `America/New_York` for `equals` but kept federal-only rules (no 1966 New York DST), so two
/// equal zones disagreed on offsets. A zone that is its own primary is unchanged.
pub(crate) fn with_primary_rules(zone: TimeZone) -> TimeZone {
    let TimeZone::IanaIdentifier(mut id) = zone else {
        return zone;
    };
    if let Ok(TimeZone::IanaIdentifier(primary)) = zone.primary_identifier()
        && primary.normalized != id.normalized
        && let Ok(name) = TimeZone::IanaIdentifier(primary).identifier()
        && let Ok(TimeZone::IanaIdentifier(rules)) = TimeZone::try_from_identifier_str(&name)
    {
        id.resolved = rules.resolved;
    }
    TimeZone::IanaIdentifier(id)
}

/// The time zone's identifier, as `timeZoneId` answers it.
pub(super) fn time_zone_identifier(zone: &TimeZone) -> TemporalResult<String> {
    zone.identifier()
}

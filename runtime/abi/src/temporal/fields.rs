//! Property bags: `PrepareCalendarFields` and the conversions it applies, reading each field with
//! `Get` and converting it at once, in the alphabetical order the specification fixes.

use super::backend::{
    Calendar, CalendarFields, Kind, MonthCode, Overflow, PartialTime, TimeZone, UtcOffset,
};
use super::*;

/// Which fields a bag is read for.
#[derive(Clone, Copy)]
pub(super) struct Wanted(u16);

impl Wanted {
    pub(super) const YEAR: Self = Self(1);
    pub(super) const MONTH: Self = Self(2);
    pub(super) const MONTH_CODE: Self = Self(4);
    pub(super) const DAY: Self = Self(8);
    pub(super) const TIME: Self = Self(16);
    pub(super) const OFFSET: Self = Self(32);
    pub(super) const TIME_ZONE: Self = Self(64);
    /// A full date: year, month, monthCode, day.
    pub(super) const DATE: Self = Self(1 | 2 | 4 | 8);
    /// A year and month.
    pub(super) const YEAR_MONTH: Self = Self(1 | 2 | 4);

    /// Both sets.
    pub(super) const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    const fn has(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

/// The fields a bag held, converted.
#[derive(Default, Clone)]
pub(super) struct Bag {
    pub(super) year: Option<f64>,
    pub(super) month: Option<f64>,
    /// Syntax-checked (`M` two digits, optional `L`); its value is checked when the fields are built.
    pub(super) month_code: Option<String>,
    pub(super) day: Option<f64>,
    pub(super) era: Option<String>,
    pub(super) era_year: Option<f64>,
    pub(super) hour: Option<f64>,
    pub(super) minute: Option<f64>,
    pub(super) second: Option<f64>,
    pub(super) millisecond: Option<f64>,
    pub(super) microsecond: Option<f64>,
    pub(super) nanosecond: Option<f64>,
    pub(super) offset: Option<UtcOffset>,
    pub(super) offset_text: Option<String>,
    pub(super) time_zone: Option<TimeZone>,
}

impl Bag {
    /// Whether no field was present.
    fn is_empty(&self) -> bool {
        self.year.is_none()
            && self.month.is_none()
            && self.month_code.is_none()
            && self.day.is_none()
            && self.era.is_none()
            && self.era_year.is_none()
            && !self.has_time()
            && self.offset.is_none()
            && self.time_zone.is_none()
    }

    /// Whether any time field was present.
    pub(super) fn has_time(&self) -> bool {
        self.hour.is_some()
            || self.minute.is_some()
            || self.second.is_some()
            || self.millisecond.is_some()
            || self.microsecond.is_some()
            || self.nanosecond.is_some()
    }

    /// The calendar fields as the engine takes them.
    pub(super) fn calendar_fields(&self) -> JsResult<CalendarFields> {
        let era = match &self.era {
            Some(era) => Some(
                backend::TinyAsciiStr::<19>::try_from_str(era)
                    .map_err(|_| range_error("the era is not valid"))?,
            ),
            None => None,
        };
        let month_code = match &self.month_code {
            Some(text) => Some(
                MonthCode::try_from_utf8(text.as_bytes())
                    .map_err(|_| range_error(&format!("{text} is not a valid month code")))?,
            ),
            None => None,
        };
        Ok(CalendarFields::new()
            .with_optional_year(self.year.map(clamp_i32))
            .with_optional_month(self.month.map(clamp_u8))
            .with_optional_month_code(month_code)
            .with_optional_day(self.day.map(clamp_u8))
            .with_era(era)
            .with_era_year(self.era_year.map(clamp_i32)))
    }

    /// The time fields as the engine takes them, regulated by `overflow` here: `reject` refuses a
    /// field out of its range, `constrain` clamps it (negatives to zero). Absent fields stay absent.
    pub(super) fn partial_time(&self, overflow: Overflow) -> JsResult<PartialTime> {
        let regulate = |value: Option<f64>, maximum: f64| -> JsResult<Option<f64>> {
            match value {
                None => Ok(None),
                Some(value) if (0.0..=maximum).contains(&value) => Ok(Some(value)),
                Some(_) if overflow == Overflow::Reject => {
                    Err(range_error("a time field is out of range"))
                }
                Some(value) => Ok(Some(value.clamp(0.0, maximum))),
            }
        };
        let mut time = PartialTime::new();
        time.hour = regulate(self.hour, 23.0)?.map(clamp_u8);
        time.minute = regulate(self.minute, 59.0)?.map(clamp_u8);
        time.second = regulate(self.second, 59.0)?.map(clamp_u8);
        time.millisecond = regulate(self.millisecond, 999.0)?.map(clamp_u16);
        time.microsecond = regulate(self.microsecond, 999.0)?.map(clamp_u16);
        time.nanosecond = regulate(self.nanosecond, 999.0)?.map(clamp_u16);
        Ok(time)
    }
}

/// Whether a calendar has eras, so a bag for it also reads `era` and `eraYear`.
pub(super) fn calendar_has_eras(calendar: &Calendar) -> bool {
    !matches!(calendar.identifier(), "iso8601" | "chinese" | "dangi")
}

/// `PrepareCalendarFields(calendar, bag, wanted, …)`. With `partial`, a bag with none of the
/// fields is a `TypeError` (`with` and the like); without, the caller checks what it requires.
pub(super) fn prepare(
    bag: u64,
    calendar: &Calendar,
    wanted: Wanted,
    partial: bool,
) -> JsResult<Bag> {
    let mut out = Bag::default();
    let eras = calendar_has_eras(calendar) && wanted.has(Wanted::YEAR);
    let read = |name: &str| -> JsResult<Option<u64>> {
        let value = get(bag, name)?;
        Ok((!is_undefined(value)).then_some(value))
    };
    if wanted.has(Wanted::DAY)
        && let Some(value) = read("day")?
    {
        out.day = Some(to_positive_integer_with_truncation(value)?);
    }
    if eras {
        if let Some(value) = read("era")? {
            out.era = Some(to_js_string(value)?);
        }
        if let Some(value) = read("eraYear")? {
            out.era_year = Some(to_integer_with_truncation(value)?);
        }
    }
    let time = wanted.has(Wanted::TIME);
    if time {
        if let Some(value) = read("hour")? {
            out.hour = Some(to_integer_with_truncation(value)?);
        }
        if let Some(value) = read("microsecond")? {
            out.microsecond = Some(to_integer_with_truncation(value)?);
        }
        if let Some(value) = read("millisecond")? {
            out.millisecond = Some(to_integer_with_truncation(value)?);
        }
        if let Some(value) = read("minute")? {
            out.minute = Some(to_integer_with_truncation(value)?);
        }
    }
    if wanted.has(Wanted::MONTH)
        && let Some(value) = read("month")?
    {
        out.month = Some(to_positive_integer_with_truncation(value)?);
    }
    if wanted.has(Wanted::MONTH_CODE)
        && let Some(value) = read("monthCode")?
    {
        let text = to_primitive_string(value, "monthCode")?;
        let bytes = text.as_bytes();
        let well_formed = matches!(bytes.len(), 3 | 4)
            && bytes[0] == b'M'
            && bytes[1].is_ascii_digit()
            && bytes[2].is_ascii_digit()
            && (bytes.len() == 3 || bytes[3] == b'L');
        if !well_formed {
            return Err(range_error(&format!("{text} is not a valid month code")));
        }
        out.month_code = Some(text);
    }
    if time && let Some(value) = read("nanosecond")? {
        out.nanosecond = Some(to_integer_with_truncation(value)?);
    }
    if wanted.has(Wanted::OFFSET)
        && let Some(value) = read("offset")?
    {
        let text = to_primitive_string(value, "offset")?;
        out.offset = Some(
            UtcOffset::from_utf8(text.as_bytes())
                .map_err(|_| range_error(&format!("{text} is not a valid offset")))?,
        );
        out.offset_text = Some(text);
    }
    if time && let Some(value) = read("second")? {
        out.second = Some(to_integer_with_truncation(value)?);
    }
    if wanted.has(Wanted::TIME_ZONE)
        && let Some(value) = read("timeZone")?
    {
        out.time_zone = Some(to_time_zone(value)?);
    }
    if wanted.has(Wanted::YEAR)
        && let Some(value) = read("year")?
    {
        out.year = Some(to_integer_with_truncation(value)?);
    }
    if partial && out.is_empty() {
        return Err(type_error("the object has none of the expected fields"));
    }
    Ok(out)
}

/// `CalendarResolveFields`' presence checks for the ISO calendar, as `TypeError`s; other calendars
/// leave them to the engine.
pub(super) fn require_date_fields(bag: &Bag, calendar: &Calendar, wanted: Wanted) -> JsResult<()> {
    let has_year = bag.year.is_some() || (bag.era.is_some() && bag.era_year.is_some());
    if wanted.has(Wanted::YEAR) && !has_year && (calendar.is_iso() || bag.era.is_none()) {
        return Err(type_error("year is required"));
    }
    if wanted.has(Wanted::MONTH) && bag.month.is_none() && bag.month_code.is_none() {
        return Err(type_error("month or monthCode is required"));
    }
    if wanted.has(Wanted::DAY) && bag.day.is_none() {
        return Err(type_error("day is required"));
    }
    Ok(())
}

/// `ToTemporalCalendarIdentifier(value)`: a `Temporal` object's calendar, or a string naming one
/// (an ISO string's annotation counts).
pub(super) fn to_calendar(value: u64) -> JsResult<Calendar> {
    if let Some((kind, data)) = load(value)
        && kind != Kind::Duration
        && kind != Kind::Instant
        && kind != Kind::PlainTime
    {
        return backend::calendar_of(kind, &data).or_throw();
    }
    let text = require_string(value, "calendar")?;
    reject_bare_islamic(&text)?;
    text.parse::<Calendar>()
        .map_err(|_| range_error(&format!("{text} is not a valid calendar")))
}

/// The bare `islamic` calendar is a fallback `Intl.DateTimeFormat` resolves, not a `Temporal`
/// calendar: a `RangeError` here, though the engine would read it as the tabular one.
pub(super) fn reject_bare_islamic(text: &str) -> JsResult<()> {
    let lower = text.to_ascii_lowercase();
    if lower == "islamic" || lower.contains("u-ca=islamic]") {
        return Err(range_error(
            "the islamic calendar is not supported by Temporal",
        ));
    }
    Ok(())
}

/// `GetTemporalCalendarIdentifierWithISODefault(item)`.
pub(super) fn calendar_of_bag(item: u64) -> JsResult<Calendar> {
    if let Some((kind, data)) = load(item)
        && kind != Kind::Duration
        && kind != Kind::Instant
        && kind != Kind::PlainTime
    {
        return backend::calendar_of(kind, &data).or_throw();
    }
    let value = get(item, "calendar")?;
    if is_undefined(value) {
        return Ok(Calendar::ISO);
    }
    to_calendar(value)
}

/// `ToTemporalTimeZoneIdentifier(value)`.
pub(super) fn to_time_zone(value: u64) -> JsResult<TimeZone> {
    if let Some(data) = load_kind(value, Kind::ZonedDateTime) {
        return backend::decode_zoned(&data)
            .map(|zoned| *zoned.time_zone())
            .or_throw();
    }
    let text = require_string(value, "timeZone")?;
    TimeZone::try_from_str(&text)
        .map_err(|_| range_error(&format!("{text} is not a valid time zone")))
}

/// `IsPartialTemporalObject`'s refusals: a `Temporal` object, or a bag carrying `calendar` or
/// `timeZone`, cannot be a `with` argument.
pub(super) fn require_partial(value: u64) -> JsResult<()> {
    if !is_object_value(value) {
        return Err(type_error("the argument must be an object"));
    }
    if load(value).is_some() {
        return Err(type_error("the argument must not be a Temporal object"));
    }
    if !is_undefined(get(value, "calendar")?) {
        return Err(type_error("the argument must not have a calendar property"));
    }
    if !is_undefined(get(value, "timeZone")?) {
        return Err(type_error("the argument must not have a timeZone property"));
    }
    Ok(())
}

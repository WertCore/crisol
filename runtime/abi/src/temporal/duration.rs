//! `Temporal.Duration`.

use super::backend::{Duration, Kind, RoundingOptions, ToStringRoundingOptions, Unit};
use super::*;

/// A `Duration` as a new object.
pub(super) fn to_js(value: &Duration) -> u64 {
    make(Kind::Duration, &backend::encode_duration(value), None)
}

/// The receiver's `Duration`.
fn this_duration(this: u64) -> JsResult<Duration> {
    backend::decode_duration(&receiver(this, Kind::Duration)?).or_throw()
}

/// The ten field names, in constructor order.
const FIELDS: [&str; 10] = [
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

/// The field values as the engine's integers.
#[expect(
    clippy::cast_possible_truncation,
    reason = "saturating; validated by the engine"
)]
fn from_numbers(values: [f64; 10]) -> JsResult<Duration> {
    if values.iter().any(|value| !value.is_finite()) {
        return Err(range_error("a duration field must be finite"));
    }
    Duration::new(
        values[0] as i64,
        values[1] as i64,
        values[2] as i64,
        values[3] as i64,
        values[4] as i64,
        values[5] as i64,
        values[6] as i64,
        values[7] as i64,
        values[8] as i128,
        values[9] as i128,
    )
    .or_throw()
}

/// `ToTemporalPartialDurationRecord(like)`: the fields read alphabetically, each
/// `ToIntegerIfIntegral` as it is read; a `TypeError` when none is present.
fn partial_record(like: u64) -> JsResult<[Option<f64>; 10]> {
    if !is_object_value(like) {
        return Err(type_error("the duration-like value must be an object"));
    }
    let mut out = [None; 10];
    // Alphabetical: days, hours, microseconds, milliseconds, minutes, months, nanoseconds, seconds,
    // weeks, years.
    for index in [3, 4, 8, 7, 5, 1, 9, 6, 2, 0] {
        let value = get(like, FIELDS[index])?;
        if !is_undefined(value) {
            out[index] = Some(to_integer_if_integral(value)?);
        }
    }
    if out.iter().all(Option::is_none) {
        return Err(type_error(
            "the duration-like object has no duration fields",
        ));
    }
    Ok(out)
}

/// `ToTemporalDuration(item)`.
pub(super) fn to_duration(item: u64) -> JsResult<Duration> {
    if let Some(data) = load_kind(item, Kind::Duration) {
        return backend::decode_duration(&data).or_throw();
    }
    if !is_object_value(item) {
        let text = require_string(item, "a duration")?;
        return parse(Duration::from_utf8(text.as_bytes()));
    }
    let record = partial_record(item)?;
    from_numbers(record.map(|field| field.unwrap_or(0.0)))
}

natives! {
    /// `new Temporal.Duration(years, …, nanoseconds)`.
    construct => construct_body;
    /// `Temporal.Duration.from(item)`.
    from => from_body;
    /// `Temporal.Duration.compare(one, two, options)`.
    compare => compare_body;
    years => years_body;
    months => months_body;
    weeks => weeks_body;
    days => days_body;
    hours => hours_body;
    minutes => minutes_body;
    seconds => seconds_body;
    milliseconds => milliseconds_body;
    microseconds => microseconds_body;
    nanoseconds => nanoseconds_body;
    sign => sign_body;
    blank => blank_body;
    with => with_body;
    negated => negated_body;
    abs => abs_body;
    add => add_body;
    subtract => subtract_body;
    round => round_body;
    total => total_body;
    to_string => to_string_body;
    to_json => to_json_body;
    to_locale_string => to_locale_string_body;
}

fn construct_body(this: u64, new_target: u64, arguments: &[u64]) -> JsResult<u64> {
    let target = construct_target(this, new_target, Kind::Duration)?;
    let mut values = [0.0; 10];
    for (index, value) in values.iter_mut().enumerate() {
        let given = arg(arguments, index);
        if !is_undefined(given) {
            *value = to_integer_if_integral(given)?;
        }
    }
    let duration = from_numbers(values)?;
    Ok(make(
        Kind::Duration,
        &backend::encode_duration(&duration),
        target,
    ))
}

fn from_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(to_js(&to_duration(arg(arguments, 0))?))
}

fn compare_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let one = to_duration(arg(arguments, 0))?;
    let two = to_duration(arg(arguments, 1))?;
    let options = options_object(arg(arguments, 2))?;
    let relative_to = zoned::relative_to_option(options)?;
    let ordering = one.compare(&two, relative_to).or_throw()?;
    Ok(number(match ordering {
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => 1.0,
    }))
}

/// A field getter.
fn field(this: u64, index: usize) -> JsResult<u64> {
    Ok(number(
        backend::duration_fields(&this_duration(this)?)[index],
    ))
}

fn years_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    field(this, 0)
}
fn months_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    field(this, 1)
}
fn weeks_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    field(this, 2)
}
fn days_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    field(this, 3)
}
fn hours_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    field(this, 4)
}
fn minutes_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    field(this, 5)
}
fn seconds_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    field(this, 6)
}
fn milliseconds_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    field(this, 7)
}
fn microseconds_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    field(this, 8)
}
fn nanoseconds_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    field(this, 9)
}

fn sign_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    let sign = this_duration(this)?.sign();
    Ok(number(match sign {
        backend::Sign::Positive => 1.0,
        backend::Sign::Zero => 0.0,
        backend::Sign::Negative => -1.0,
    }))
}

fn blank_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(boolean(this_duration(this)?.is_zero()).to_bits())
}

fn with_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let duration = this_duration(this)?;
    let record = partial_record(arg(arguments, 0))?;
    let current = backend::duration_fields(&duration);
    let mut merged = [0.0; 10];
    for (index, slot) in merged.iter_mut().enumerate() {
        *slot = record[index].unwrap_or(current[index]);
    }
    Ok(to_js(&from_numbers(merged)?))
}

fn negated_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(to_js(&this_duration(this)?.negated()))
}

fn abs_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(to_js(&this_duration(this)?.abs()))
}

fn add_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let duration = this_duration(this)?;
    let other = to_duration(arg(arguments, 0))?;
    Ok(to_js(&duration.add(&other).or_throw()?))
}

fn subtract_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let duration = this_duration(this)?;
    let other = to_duration(arg(arguments, 0))?;
    Ok(to_js(&duration.subtract(&other).or_throw()?))
}

fn round_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let duration = this_duration(this)?;
    let round_to = arg(arguments, 0);
    if is_undefined(round_to) {
        return Err(type_error("round requires an options argument"));
    }
    let mut options = RoundingOptions::default();
    options.largest_unit = None;
    let mut relative_to = None;
    if Value::from_bits(round_to).kind() == crisol_value::Kind::String {
        let text = text_of(round_to).unwrap_or_default();
        options.smallest_unit = Some(parse_unit(&text, "smallestUnit")?);
    } else {
        let given = options_object(round_to)?;
        options.largest_unit = unit_option(given, "largestUnit")?;
        relative_to = zoned::relative_to_option(given)?;
        options.increment = rounding_increment_option(given)?;
        options.rounding_mode = rounding_mode_option(given)?;
        options.smallest_unit = unit_option(given, "smallestUnit")?;
    }
    if options.smallest_unit == Some(Unit::Auto) {
        return Err(range_error("auto is not a valid value for smallestUnit"));
    }
    if options.smallest_unit.is_none() && options.largest_unit.is_none() {
        return Err(range_error(
            "round requires a smallestUnit or a largestUnit",
        ));
    }
    Ok(to_js(&duration.round(options, relative_to).or_throw()?))
}

fn total_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let duration = this_duration(this)?;
    let total_of = arg(arguments, 0);
    if is_undefined(total_of) {
        return Err(type_error("total requires an options argument"));
    }
    let (unit, relative_to) = if Value::from_bits(total_of).kind() == crisol_value::Kind::String {
        let text = text_of(total_of).unwrap_or_default();
        (Some(parse_unit(&text, "unit")?), None)
    } else {
        let given = options_object(total_of)?;
        let relative_to = zoned::relative_to_option(given)?;
        (unit_option(given, "unit")?, relative_to)
    };
    let unit = match unit {
        None => return Err(range_error("total requires a unit")),
        Some(Unit::Auto) => return Err(range_error("auto is not a valid unit for total")),
        Some(unit) => unit,
    };
    Ok(number(
        duration.total(unit, relative_to).or_throw()?.as_inner(),
    ))
}

/// `toString` over already-read options.
fn render(duration: &Duration, options: Option<u64>) -> JsResult<u64> {
    let precision = fractional_digits_option(options)?;
    let rounding_mode = rounding_mode_option(options)?;
    let smallest_unit = unit_option(options, "smallestUnit")?;
    if matches!(
        smallest_unit,
        Some(
            Unit::Auto
                | Unit::Hour
                | Unit::Minute
                | Unit::Day
                | Unit::Week
                | Unit::Month
                | Unit::Year
        )
    ) {
        return Err(range_error(
            "smallestUnit must be a unit of seconds or smaller",
        ));
    }
    let settings = ToStringRoundingOptions {
        precision,
        smallest_unit,
        rounding_mode,
    };
    Ok(new_string(
        &duration.as_temporal_string(settings).or_throw()?,
    ))
}

fn to_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let duration = this_duration(this)?;
    let options = options_object(arg(arguments, 0))?;
    render(&duration, options)
}

fn to_json_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    render(&this_duration(this)?, None)
}

fn to_locale_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let duration = this_duration(this)?;
    to_locale(this, Kind::Duration, arguments, || render(&duration, None))
}

//! `Temporal.PlainTime`.

use super::backend::{Calendar, Kind, PlainTime};
use super::fields::{Wanted, prepare, require_partial};
use super::*;

/// A `PlainTime` as a new object.
pub(super) fn to_js(value: &PlainTime) -> u64 {
    make(Kind::PlainTime, &backend::encode_time(value), None)
}

/// The receiver's `PlainTime`.
fn this_time(this: u64) -> JsResult<PlainTime> {
    backend::decode_time(&receiver(this, Kind::PlainTime)?).or_throw()
}

/// `ToTemporalTime(item, options)`.
pub(super) fn to_time(item: u64, options: u64) -> JsResult<PlainTime> {
    if is_object_value(item) {
        if let Some((kind, data)) = load(item) {
            let time = match kind {
                Kind::PlainTime => Some(backend::decode_time(&data).or_throw()?),
                Kind::PlainDateTime => {
                    Some(backend::decode_date_time(&data).or_throw()?.to_plain_time())
                }
                Kind::ZonedDateTime => {
                    Some(backend::decode_zoned(&data).or_throw()?.to_plain_time())
                }
                _ => None,
            };
            if let Some(time) = time {
                overflow_option(options_object(options)?)?;
                return Ok(time);
            }
        }
        let bag = prepare(item, &Calendar::ISO, Wanted::TIME, true)?;
        let overflow = overflow_option(options_object(options)?)?;
        return PlainTime::from_partial(bag.partial_time(overflow)?, Some(overflow)).or_throw();
    }
    let text = require_string(item, "a time")?;
    let time = parse(PlainTime::from_utf8(text.as_bytes()))?;
    overflow_option(options_object(options)?)?;
    Ok(time)
}

/// `ToTemporalTimeOrMidnight`: `undefined` is midnight.
pub(super) fn to_time_or_midnight(item: u64) -> JsResult<PlainTime> {
    if is_undefined(item) {
        return PlainTime::try_new(0, 0, 0, 0, 0, 0).or_throw();
    }
    to_time(item, Value::UNDEFINED.to_bits())
}

natives! {
    /// `new Temporal.PlainTime(hour, minute, second, millisecond, microsecond, nanosecond)`.
    construct => construct_body;
    from => from_body;
    compare => compare_body;
    add => add_body;
    subtract => subtract_body;
    with => with_body;
    until => until_body;
    since => since_body;
    round => round_body;
    equals => equals_body;
    to_string => to_string_body;
    to_locale_string => to_locale_string_body;
    to_json => to_json_body;
}

fn construct_body(this: u64, new_target: u64, arguments: &[u64]) -> JsResult<u64> {
    let target = construct_target(this, new_target, Kind::PlainTime)?;
    let mut values = [0.0; 6];
    for (index, value) in values.iter_mut().enumerate() {
        let given = arg(arguments, index);
        if !is_undefined(given) {
            *value = to_integer_with_truncation(given)?;
        }
    }
    let limits = [23.0, 59.0, 59.0, 999.0, 999.0, 999.0];
    if values
        .iter()
        .zip(limits)
        .any(|(value, limit)| !(0.0..=limit).contains(value))
    {
        return Err(range_error("the time is not valid"));
    }
    let time = PlainTime::try_new(
        clamp_u8(values[0]),
        clamp_u8(values[1]),
        clamp_u8(values[2]),
        clamp_u16(values[3]),
        clamp_u16(values[4]),
        clamp_u16(values[5]),
    )
    .or_throw()?;
    Ok(make(Kind::PlainTime, &backend::encode_time(&time), target))
}

fn from_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(to_js(&to_time(arg(arguments, 0), arg(arguments, 1))?))
}

fn compare_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let one = to_time(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let two = to_time(arg(arguments, 1), Value::UNDEFINED.to_bits())?;
    Ok(ordering(
        backend::encode_time(&one)
            .partial_cmp(&backend::encode_time(&two))
            .unwrap_or(std::cmp::Ordering::Equal),
    ))
}

fn add_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let time = this_time(this)?;
    let duration = duration::to_duration(arg(arguments, 0))?;
    Ok(to_js(&time.add(&duration).or_throw()?))
}

fn subtract_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let time = this_time(this)?;
    let duration = duration::to_duration(arg(arguments, 0))?;
    Ok(to_js(&time.subtract(&duration).or_throw()?))
}

fn with_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let time = this_time(this)?;
    let like = arg(arguments, 0);
    require_partial(like)?;
    let bag = prepare(like, &Calendar::ISO, Wanted::TIME, true)?;
    let overflow = overflow_option(options_object(arg(arguments, 1))?)?;
    Ok(to_js(
        &time
            .with(bag.partial_time(overflow)?, Some(overflow))
            .or_throw()?,
    ))
}

fn difference(this: u64, arguments: &[u64], since: bool) -> JsResult<u64> {
    let time = this_time(this)?;
    let other = to_time(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let settings = difference_settings(arg(arguments, 1))?;
    require_units(settings.largest_unit, TIME_UNITS, "largestUnit")?;
    require_units(settings.smallest_unit, TIME_UNITS, "smallestUnit")?;
    let result = if since {
        time.since(&other, settings)
    } else {
        time.until(&other, settings)
    };
    Ok(duration::to_js(&result.or_throw()?))
}

fn until_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    difference(this, arguments, false)
}

fn since_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    difference(this, arguments, true)
}

fn round_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let time = this_time(this)?;
    let options = round_to_options(arg(arguments, 0))?;
    require_units(options.smallest_unit, TIME_UNITS, "smallestUnit")?;
    Ok(to_js(&time.round(options).or_throw()?))
}

fn equals_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let time = this_time(this)?;
    let other = to_time(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    Ok(boolean(backend::encode_time(&time) == backend::encode_time(&other)).to_bits())
}

fn render(this: u64, options: u64) -> JsResult<u64> {
    let time = this_time(this)?;
    let options = options_object(options)?;
    let precision = fractional_digits_option(options)?;
    let rounding_mode = rounding_mode_option(options)?;
    let smallest_unit = unit_option(options, "smallestUnit")?;
    let rounding = to_string_rounding(precision, rounding_mode, smallest_unit)?;
    Ok(new_string(&time.to_ixdtf_string(rounding).or_throw()?))
}

fn to_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    render(this, arg(arguments, 0))
}

fn to_locale_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    to_locale(this, Kind::PlainTime, arguments, || {
        render(this, Value::UNDEFINED.to_bits())
    })
}

fn to_json_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    render(this, Value::UNDEFINED.to_bits())
}

//! `Temporal.PlainDateTime`.

use super::backend::{DateTimeFields, Kind, PartialDateTime, PlainDateTime};
use super::fields::{Wanted, calendar_of_bag, prepare, require_date_fields, require_partial};
use super::*;

/// A `PlainDateTime` as a new object.
pub(super) fn to_js(value: &PlainDateTime) -> u64 {
    make(Kind::PlainDateTime, &backend::encode_date_time(value), None)
}

/// The receiver's `PlainDateTime`.
fn this_date_time(this: u64) -> JsResult<PlainDateTime> {
    backend::decode_date_time(&receiver(this, Kind::PlainDateTime)?).or_throw()
}

/// `ToTemporalDateTime(item, options)`.
pub(super) fn to_date_time(item: u64, options: u64) -> JsResult<PlainDateTime> {
    if is_object_value(item) {
        if let Some((kind, data)) = load(item) {
            let value = match kind {
                Kind::PlainDateTime => Some(backend::decode_date_time(&data).or_throw()?),
                Kind::ZonedDateTime => Some(
                    backend::decode_zoned(&data)
                        .or_throw()?
                        .to_plain_date_time(),
                ),
                Kind::PlainDate => Some(
                    backend::decode_date(&data)
                        .or_throw()?
                        .to_plain_date_time(None)
                        .or_throw()?,
                ),
                _ => None,
            };
            if let Some(value) = value {
                overflow_option(options_object(options)?)?;
                return Ok(value);
            }
        }
        let calendar = calendar_of_bag(item)?;
        let bag = prepare(item, &calendar, Wanted::DATE.with(Wanted::TIME), false)?;
        let overflow = overflow_option(options_object(options)?)?;
        require_date_fields(&bag, &calendar, Wanted::DATE)?;
        let partial = PartialDateTime {
            fields: DateTimeFields {
                calendar_fields: bag.calendar_fields()?,
                time: bag.partial_time(overflow)?,
            },
            calendar,
        };
        return PlainDateTime::from_partial(partial, Some(overflow)).or_throw();
    }
    let text = require_string(item, "a date-time")?;
    fields::reject_bare_islamic(&text)?;
    let parsed = parse(backend::ParsedDateTime::from_utf8(text.as_bytes()))?;
    let value = PlainDateTime::from_parsed(parsed).or_throw()?;
    overflow_option(options_object(options)?)?;
    Ok(value)
}

natives! {
    /// `new Temporal.PlainDateTime(isoYear, isoMonth, isoDay, hour, …, calendar)`.
    construct => construct_body;
    from => from_body;
    compare => compare_body;
    with => with_body;
    with_plain_time => with_plain_time_body;
    with_calendar => with_calendar_body;
    add => add_body;
    subtract => subtract_body;
    until => until_body;
    since => since_body;
    round => round_body;
    equals => equals_body;
    to_string => to_string_body;
    to_locale_string => to_locale_string_body;
    to_json => to_json_body;
    to_zoned_date_time => to_zoned_date_time_body;
    to_plain_date => to_plain_date_body;
    to_plain_time => to_plain_time_body;
}

fn construct_body(this: u64, new_target: u64, arguments: &[u64]) -> JsResult<u64> {
    let target = construct_target(this, new_target, Kind::PlainDateTime)?;
    let year = to_integer_with_truncation(arg(arguments, 0))?;
    let month = to_integer_with_truncation(arg(arguments, 1))?;
    let day = to_integer_with_truncation(arg(arguments, 2))?;
    let mut time = [0.0; 6];
    for (index, value) in time.iter_mut().enumerate() {
        let given = arg(arguments, 3 + index);
        if !is_undefined(given) {
            *value = to_integer_with_truncation(given)?;
        }
    }
    let calendar = plain_date::calendar_argument(arg(arguments, 9))?;
    let limits = [23.0, 59.0, 59.0, 999.0, 999.0, 999.0];
    if !(1.0..=12.0).contains(&month)
        || !(1.0..=31.0).contains(&day)
        || time
            .iter()
            .zip(limits)
            .any(|(value, limit)| !(0.0..=limit).contains(value))
    {
        return Err(range_error("the date-time is not valid"));
    }
    let value = PlainDateTime::try_new(
        clamp_i32(year),
        clamp_u8(month),
        clamp_u8(day),
        clamp_u8(time[0]),
        clamp_u8(time[1]),
        clamp_u8(time[2]),
        clamp_u16(time[3]),
        clamp_u16(time[4]),
        clamp_u16(time[5]),
        calendar,
    )
    .or_throw()?;
    Ok(make(
        Kind::PlainDateTime,
        &backend::encode_date_time(&value),
        target,
    ))
}

fn from_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(to_js(&to_date_time(arg(arguments, 0), arg(arguments, 1))?))
}

fn compare_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let one = to_date_time(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let two = to_date_time(arg(arguments, 1), Value::UNDEFINED.to_bits())?;
    Ok(ordering(one.compare_iso(&two)))
}

fn with_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_date_time(this)?;
    let like = arg(arguments, 0);
    require_partial(like)?;
    let bag = prepare(
        like,
        value.calendar(),
        Wanted::DATE.with(Wanted::TIME),
        true,
    )?;
    let overflow = overflow_option(options_object(arg(arguments, 1))?)?;
    let fields = DateTimeFields {
        calendar_fields: bag.calendar_fields()?,
        time: bag.partial_time(overflow)?,
    };
    Ok(to_js(&value.with(fields, Some(overflow)).or_throw()?))
}

fn with_plain_time_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_date_time(this)?;
    let time = plain_time::to_time_or_midnight(arg(arguments, 0))?;
    Ok(to_js(&value.with_time(Some(time)).or_throw()?))
}

fn with_calendar_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_date_time(this)?;
    let calendar = fields::to_calendar(arg(arguments, 0))?;
    Ok(to_js(&value.with_calendar(calendar)))
}

fn add_or_subtract(this: u64, arguments: &[u64], negate: bool) -> JsResult<u64> {
    let value = this_date_time(this)?;
    let duration = duration::to_duration(arg(arguments, 0))?;
    let overflow = overflow_option(options_object(arg(arguments, 1))?)?;
    let result = if negate {
        value.subtract(&duration, Some(overflow))
    } else {
        value.add(&duration, Some(overflow))
    };
    Ok(to_js(&result.or_throw()?))
}

fn add_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    add_or_subtract(this, arguments, false)
}

fn subtract_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    add_or_subtract(this, arguments, true)
}

fn difference(this: u64, arguments: &[u64], since: bool) -> JsResult<u64> {
    let value = this_date_time(this)?;
    let other = to_date_time(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let settings = difference_settings(arg(arguments, 1))?;
    let result = if since {
        value.since(&other, settings)
    } else {
        value.until(&other, settings)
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
    let value = this_date_time(this)?;
    let options = round_to_options(arg(arguments, 0))?;
    let mut allowed = TIME_UNITS.to_vec();
    allowed.push(backend::Unit::Day);
    require_units(options.smallest_unit, &allowed, "smallestUnit")?;
    Ok(to_js(&value.round(options).or_throw()?))
}

fn equals_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_date_time(this)?;
    let other = to_date_time(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let same = value.compare_iso(&other) == std::cmp::Ordering::Equal
        && value.calendar().identifier() == other.calendar().identifier();
    Ok(boolean(same).to_bits())
}

fn render(this: u64, options: u64) -> JsResult<u64> {
    let value = this_date_time(this)?;
    let options = options_object(options)?;
    let show = calendar_name_option(options)?;
    let precision = fractional_digits_option(options)?;
    let rounding_mode = rounding_mode_option(options)?;
    let smallest_unit = unit_option(options, "smallestUnit")?;
    let rounding = to_string_rounding(precision, rounding_mode, smallest_unit)?;
    Ok(new_string(
        &value.to_ixdtf_string(rounding, show).or_throw()?,
    ))
}

fn to_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    render(this, arg(arguments, 0))
}

fn to_locale_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    to_locale(this, Kind::PlainDateTime, arguments, || {
        render(this, Value::UNDEFINED.to_bits())
    })
}

fn to_json_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    render(this, Value::UNDEFINED.to_bits())
}

fn to_zoned_date_time_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_date_time(this)?;
    let time_zone = fields::to_time_zone(arg(arguments, 0))?;
    let disambiguation = disambiguation_option(options_object(arg(arguments, 1))?)?;
    Ok(zoned::to_js(
        &value
            .to_zoned_date_time(time_zone, disambiguation)
            .or_throw()?,
    ))
}

fn to_plain_date_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(plain_date::to_js(&this_date_time(this)?.to_plain_date()))
}

fn to_plain_time_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(plain_time::to_js(&this_date_time(this)?.to_plain_time()))
}

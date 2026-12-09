//! `Temporal.PlainDate`.

use super::backend::{Calendar, Kind, PartialDate, PlainDate};
use super::fields::{Wanted, calendar_of_bag, prepare, require_date_fields, require_partial};
use super::*;

/// A `PlainDate` as a new object.
pub(super) fn to_js(value: &PlainDate) -> u64 {
    make(Kind::PlainDate, &backend::encode_date(value), None)
}

/// The receiver's `PlainDate`.
fn this_date(this: u64) -> JsResult<PlainDate> {
    backend::decode_date(&receiver(this, Kind::PlainDate)?).or_throw()
}

/// `ToTemporalDate(item, options)`.
pub(super) fn to_date(item: u64, options: u64) -> JsResult<PlainDate> {
    if is_object_value(item) {
        if let Some((kind, data)) = load(item) {
            let date = match kind {
                Kind::PlainDate => Some(backend::decode_date(&data).or_throw()?),
                Kind::PlainDateTime => {
                    Some(backend::decode_date_time(&data).or_throw()?.to_plain_date())
                }
                Kind::ZonedDateTime => {
                    Some(backend::decode_zoned(&data).or_throw()?.to_plain_date())
                }
                _ => None,
            };
            if let Some(date) = date {
                overflow_option(options_object(options)?)?;
                return Ok(date);
            }
        }
        let calendar = calendar_of_bag(item)?;
        let bag = prepare(item, &calendar, Wanted::DATE, false)?;
        let overflow = overflow_option(options_object(options)?)?;
        require_date_fields(&bag, &calendar, Wanted::DATE)?;
        let partial = PartialDate {
            calendar_fields: bag.calendar_fields()?,
            calendar,
        };
        return PlainDate::from_partial(partial, Some(overflow)).or_throw();
    }
    let text = require_string(item, "a date")?;
    fields::reject_bare_islamic(&text)?;
    let parsed = parse(backend::ParsedDate::from_utf8(text.as_bytes()))?;
    let date = PlainDate::from_parsed(parsed).or_throw()?;
    overflow_option(options_object(options)?)?;
    Ok(date)
}

/// `CanonicalizeCalendar` of a constructor's calendar argument: `undefined` is ISO, anything but
/// a string a `TypeError`, an unknown identifier a `RangeError`.
pub(super) fn calendar_argument(value: u64) -> JsResult<Calendar> {
    if is_undefined(value) {
        return Ok(Calendar::ISO);
    }
    let text = require_string(value, "calendar")?;
    fields::reject_bare_islamic(&text)?;
    Calendar::try_from_utf8(text.as_bytes())
        .map_err(|_| range_error(&format!("{text} is not a valid calendar")))
}

natives! {
    /// `new Temporal.PlainDate(isoYear, isoMonth, isoDay, calendar)`.
    construct => construct_body;
    from => from_body;
    compare => compare_body;
    to_plain_year_month => to_plain_year_month_body;
    to_plain_month_day => to_plain_month_day_body;
    add => add_body;
    subtract => subtract_body;
    with => with_body;
    with_calendar => with_calendar_body;
    until => until_body;
    since => since_body;
    equals => equals_body;
    to_plain_date_time => to_plain_date_time_body;
    to_zoned_date_time => to_zoned_date_time_body;
    to_string => to_string_body;
    to_locale_string => to_locale_string_body;
    to_json => to_json_body;
}

fn construct_body(this: u64, new_target: u64, arguments: &[u64]) -> JsResult<u64> {
    let target = construct_target(this, new_target, Kind::PlainDate)?;
    let year = to_integer_with_truncation(arg(arguments, 0))?;
    let month = to_integer_with_truncation(arg(arguments, 1))?;
    let day = to_integer_with_truncation(arg(arguments, 2))?;
    let calendar = calendar_argument(arg(arguments, 3))?;
    if !(1.0..=12.0).contains(&month) || !(1.0..=31.0).contains(&day) {
        return Err(range_error("the date is not valid"));
    }
    let date =
        PlainDate::try_new(clamp_i32(year), clamp_u8(month), clamp_u8(day), calendar).or_throw()?;
    Ok(make(Kind::PlainDate, &backend::encode_date(&date), target))
}

fn from_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(to_js(&to_date(arg(arguments, 0), arg(arguments, 1))?))
}

fn compare_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let one = to_date(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let two = to_date(arg(arguments, 1), Value::UNDEFINED.to_bits())?;
    Ok(ordering(one.compare_iso(&two)))
}

fn to_plain_year_month_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    let date = this_date(this)?;
    Ok(plain_year_month::to_js(
        &date.to_plain_year_month().or_throw()?,
    ))
}

fn to_plain_month_day_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    let date = this_date(this)?;
    Ok(plain_month_day::to_js(
        &date.to_plain_month_day().or_throw()?,
    ))
}

/// `AddDurationToDate`.
fn add_or_subtract(this: u64, arguments: &[u64], negate: bool) -> JsResult<u64> {
    let date = this_date(this)?;
    let duration = duration::to_duration(arg(arguments, 0))?;
    let overflow = overflow_option(options_object(arg(arguments, 1))?)?;
    let result = if negate {
        date.subtract(&duration, Some(overflow))
    } else {
        date.add(&duration, Some(overflow))
    };
    Ok(to_js(&result.or_throw()?))
}

fn add_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    add_or_subtract(this, arguments, false)
}

fn subtract_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    add_or_subtract(this, arguments, true)
}

fn with_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let date = this_date(this)?;
    let like = arg(arguments, 0);
    require_partial(like)?;
    let bag = prepare(like, date.calendar(), Wanted::DATE, true)?;
    let overflow = overflow_option(options_object(arg(arguments, 1))?)?;
    Ok(to_js(
        &date
            .with(bag.calendar_fields()?, Some(overflow))
            .or_throw()?,
    ))
}

fn with_calendar_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let date = this_date(this)?;
    let calendar = fields::to_calendar(arg(arguments, 0))?;
    Ok(to_js(&date.with_calendar(calendar)))
}

/// `DifferenceTemporalPlainDate`.
fn difference(this: u64, arguments: &[u64], since: bool) -> JsResult<u64> {
    let date = this_date(this)?;
    let other = to_date(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let settings = difference_settings(arg(arguments, 1))?;
    require_units(settings.largest_unit, DATE_UNITS, "largestUnit")?;
    require_units(settings.smallest_unit, DATE_UNITS, "smallestUnit")?;
    let result = if since {
        date.since(&other, settings)
    } else {
        date.until(&other, settings)
    };
    Ok(duration::to_js(&result.or_throw()?))
}

fn until_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    difference(this, arguments, false)
}

fn since_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    difference(this, arguments, true)
}

fn equals_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let date = this_date(this)?;
    let other = to_date(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let same = date.compare_iso(&other) == std::cmp::Ordering::Equal
        && date.calendar().identifier() == other.calendar().identifier();
    Ok(boolean(same).to_bits())
}

fn to_plain_date_time_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let date = this_date(this)?;
    let time = plain_time::to_time_or_midnight(arg(arguments, 0))?;
    Ok(plain_date_time::to_js(
        &date.to_plain_date_time(Some(time)).or_throw()?,
    ))
}

fn to_zoned_date_time_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let date = this_date(this)?;
    let item = arg(arguments, 0);
    let (time_zone, time) = if is_object_value(item) {
        let zone_like = get(item, "timeZone")?;
        if is_undefined(zone_like) {
            (fields::to_time_zone(item)?, None)
        } else {
            let zone = fields::to_time_zone(zone_like)?;
            let time = get(item, "plainTime")?;
            let time = if is_undefined(time) {
                None
            } else {
                Some(plain_time::to_time(time, Value::UNDEFINED.to_bits())?)
            };
            (zone, time)
        }
    } else {
        (fields::to_time_zone(item)?, None)
    };
    Ok(zoned::to_js(
        &date.to_zoned_date_time(time_zone, time).or_throw()?,
    ))
}

fn render(this: u64, options: u64) -> JsResult<u64> {
    let date = this_date(this)?;
    let options = options_object(options)?;
    let show = calendar_name_option(options)?;
    Ok(new_string(&date.to_ixdtf_string(show)))
}

fn to_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    render(this, arg(arguments, 0))
}

fn to_locale_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    to_locale(this, Kind::PlainDate, arguments, || {
        render(this, Value::UNDEFINED.to_bits())
    })
}

fn to_json_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    render(this, Value::UNDEFINED.to_bits())
}

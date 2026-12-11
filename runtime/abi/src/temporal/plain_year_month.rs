//! `Temporal.PlainYearMonth`.

use super::backend::{Kind, PartialYearMonth, PlainYearMonth, YearMonthCalendarFields};
use super::fields::{Wanted, calendar_of_bag, prepare, require_date_fields, require_partial};
use super::*;

/// A `PlainYearMonth` as a new object.
pub(super) fn to_js(value: &PlainYearMonth) -> u64 {
    make(
        Kind::PlainYearMonth,
        &backend::encode_year_month(value),
        None,
    )
}

/// The receiver's `PlainYearMonth`.
fn this_year_month(this: u64) -> JsResult<PlainYearMonth> {
    backend::decode_year_month(&receiver(this, Kind::PlainYearMonth)?).or_throw()
}

/// `ToTemporalYearMonth(item, options)`.
pub(super) fn to_year_month(item: u64, options: u64) -> JsResult<PlainYearMonth> {
    if is_object_value(item) {
        if let Some(data) = load_kind(item, Kind::PlainYearMonth) {
            let value = backend::decode_year_month(&data).or_throw()?;
            overflow_option(options_object(options)?)?;
            return Ok(value);
        }
        let calendar = calendar_of_bag(item)?;
        let bag = prepare(item, &calendar, Wanted::YEAR_MONTH, false)?;
        let overflow = overflow_option(options_object(options)?)?;
        require_date_fields(&bag, &calendar, Wanted::YEAR_MONTH)?;
        let partial = PartialYearMonth {
            calendar_fields: YearMonthCalendarFields::from(bag.calendar_fields()?),
            calendar,
        };
        return PlainYearMonth::from_partial(partial, Some(overflow)).or_throw();
    }
    let text = require_string(item, "a year-month")?;
    fields::reject_bare_islamic(&text)?;
    let parsed = parse(backend::ParsedDate::year_month_from_utf8(text.as_bytes()))?;
    let value = PlainYearMonth::from_parsed(parsed).or_throw()?;
    overflow_option(options_object(options)?)?;
    Ok(value)
}

natives! {
    /// `new Temporal.PlainYearMonth(isoYear, isoMonth, calendar, referenceISODay)`.
    construct => construct_body;
    from => from_body;
    compare => compare_body;
    with => with_body;
    add => add_body;
    subtract => subtract_body;
    until => until_body;
    since => since_body;
    equals => equals_body;
    to_string => to_string_body;
    to_locale_string => to_locale_string_body;
    to_json => to_json_body;
    to_plain_date => to_plain_date_body;
}

fn construct_body(this: u64, new_target: u64, arguments: &[u64]) -> JsResult<u64> {
    let target = construct_target(this, new_target, Kind::PlainYearMonth)?;
    let year = to_integer_with_truncation(arg(arguments, 0))?;
    let month = to_integer_with_truncation(arg(arguments, 1))?;
    let calendar = plain_date::calendar_argument(arg(arguments, 2))?;
    let reference = arg(arguments, 3);
    let day = if is_undefined(reference) {
        1.0
    } else {
        to_integer_with_truncation(reference)?
    };
    if !(1.0..=12.0).contains(&month) || !(1.0..=31.0).contains(&day) {
        return Err(range_error("the year-month is not valid"));
    }
    let value = PlainYearMonth::new_with_overflow(
        clamp_i32(year),
        clamp_u8(month),
        Some(clamp_u8(day)),
        calendar,
        backend::Overflow::Reject,
    )
    .or_throw()?;
    Ok(make(
        Kind::PlainYearMonth,
        &backend::encode_year_month(&value),
        target,
    ))
}

fn from_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(to_js(&to_year_month(arg(arguments, 0), arg(arguments, 1))?))
}

fn compare_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let one = to_year_month(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let two = to_year_month(arg(arguments, 1), Value::UNDEFINED.to_bits())?;
    Ok(ordering(one.compare_iso(&two)))
}

fn with_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_year_month(this)?;
    let like = arg(arguments, 0);
    require_partial(like)?;
    let bag = prepare(like, value.calendar(), Wanted::YEAR_MONTH, true)?;
    let overflow = overflow_option(options_object(arg(arguments, 1))?)?;
    Ok(to_js(
        &value
            .with(
                YearMonthCalendarFields::from(bag.calendar_fields()?),
                Some(overflow),
            )
            .or_throw()?,
    ))
}

fn add_or_subtract(this: u64, arguments: &[u64], negate: bool) -> JsResult<u64> {
    let value = this_year_month(this)?;
    let duration = duration::to_duration(arg(arguments, 0))?;
    let overflow = overflow_option(options_object(arg(arguments, 1))?)?;
    let result = if negate {
        value.subtract(&duration, overflow)
    } else {
        value.add(&duration, overflow)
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
    let value = this_year_month(this)?;
    let other = to_year_month(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let settings = difference_settings(arg(arguments, 1))?;
    let allowed = [backend::Unit::Year, backend::Unit::Month];
    require_units(settings.largest_unit, &allowed, "largestUnit")?;
    require_units(settings.smallest_unit, &allowed, "smallestUnit")?;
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

fn equals_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_year_month(this)?;
    let other = to_year_month(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let same = value.compare_iso(&other) == std::cmp::Ordering::Equal
        && value.calendar().identifier() == other.calendar().identifier();
    Ok(boolean(same).to_bits())
}

fn render(this: u64, options: u64) -> JsResult<u64> {
    let value = this_year_month(this)?;
    let options = options_object(options)?;
    let show = calendar_name_option(options)?;
    Ok(new_string(&value.to_ixdtf_string(show)))
}

fn to_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    render(this, arg(arguments, 0))
}

fn to_locale_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    to_locale(this, Kind::PlainYearMonth, arguments, || {
        render(this, Value::UNDEFINED.to_bits())
    })
}

fn to_json_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    render(this, Value::UNDEFINED.to_bits())
}

fn to_plain_date_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_year_month(this)?;
    let item = arg(arguments, 0);
    if !is_object_value(item) {
        return Err(type_error("toPlainDate requires an object with a day"));
    }
    let bag = prepare(item, value.calendar(), Wanted::DAY, false)?;
    if bag.day.is_none() {
        return Err(type_error("day is required"));
    }
    Ok(plain_date::to_js(
        &value
            .to_plain_date(Some(bag.calendar_fields()?))
            .or_throw()?,
    ))
}

//! `Temporal.PlainMonthDay`.

use super::backend::{Kind, PartialDate, PlainMonthDay};
use super::fields::{Wanted, calendar_of_bag, prepare, require_partial};
use super::*;

/// A `PlainMonthDay` as a new object.
pub(super) fn to_js(value: &PlainMonthDay) -> u64 {
    make(Kind::PlainMonthDay, &backend::encode_month_day(value), None)
}

/// The receiver's `PlainMonthDay`.
fn this_month_day(this: u64) -> JsResult<PlainMonthDay> {
    backend::decode_month_day(&receiver(this, Kind::PlainMonthDay)?).or_throw()
}

/// `ToTemporalMonthDay(item, options)`.
pub(super) fn to_month_day(item: u64, options: u64) -> JsResult<PlainMonthDay> {
    if is_object_value(item) {
        if let Some(data) = load_kind(item, Kind::PlainMonthDay) {
            let value = backend::decode_month_day(&data).or_throw()?;
            overflow_option(options_object(options)?)?;
            return Ok(value);
        }
        let calendar = calendar_of_bag(item)?;
        let mut bag = prepare(item, &calendar, Wanted::DATE, false)?;
        let overflow = overflow_option(options_object(options)?)?;
        // With the ISO calendar the year only decides whether February has a 29th — it is never
        // range-checked (D-448). Saturated to an `i32`, 1000000000000004 read as a common year;
        // the year in 2000–2399 with the same place in the 400-year Gregorian cycle is a leap year
        // exactly when it is.
        if calendar.is_iso()
            && let Some(year) = bag.year
        {
            bag.year = Some(2000.0 + year.rem_euclid(400.0));
        }
        if bag.day.is_none() {
            return Err(type_error("day is required"));
        }
        if bag.month.is_none() && bag.month_code.is_none() {
            return Err(type_error("month or monthCode is required"));
        }
        let partial = PartialDate {
            calendar_fields: bag.calendar_fields()?,
            calendar,
        };
        return PlainMonthDay::from_partial(partial, Some(overflow)).or_throw();
    }
    let text = require_string(item, "a month-day")?;
    fields::reject_bare_islamic(&text)?;
    let parsed = parse(backend::ParsedDate::month_day_from_utf8(text.as_bytes()))?;
    let value = PlainMonthDay::from_parsed(parsed).or_throw()?;
    overflow_option(options_object(options)?)?;
    Ok(value)
}

natives! {
    /// `new Temporal.PlainMonthDay(isoMonth, isoDay, calendar, referenceISOYear)`.
    construct => construct_body;
    from => from_body;
    with => with_body;
    equals => equals_body;
    to_string => to_string_body;
    to_locale_string => to_locale_string_body;
    to_json => to_json_body;
    to_plain_date => to_plain_date_body;
}

fn construct_body(this: u64, new_target: u64, arguments: &[u64]) -> JsResult<u64> {
    let target = construct_target(this, new_target, Kind::PlainMonthDay)?;
    let month = to_integer_with_truncation(arg(arguments, 0))?;
    let day = to_integer_with_truncation(arg(arguments, 1))?;
    let calendar = plain_date::calendar_argument(arg(arguments, 2))?;
    let reference = arg(arguments, 3);
    let year = if is_undefined(reference) {
        1972.0
    } else {
        to_integer_with_truncation(reference)?
    };
    if !(1.0..=12.0).contains(&month) || !(1.0..=31.0).contains(&day) {
        return Err(range_error("the month-day is not valid"));
    }
    let value = PlainMonthDay::new_with_overflow(
        clamp_u8(month),
        clamp_u8(day),
        calendar,
        backend::Overflow::Reject,
        Some(clamp_i32(year)),
    )
    .or_throw()?;
    Ok(make(
        Kind::PlainMonthDay,
        &backend::encode_month_day(&value),
        target,
    ))
}

fn from_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(to_js(&to_month_day(arg(arguments, 0), arg(arguments, 1))?))
}

fn with_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_month_day(this)?;
    let like = arg(arguments, 0);
    require_partial(like)?;
    let bag = prepare(like, value.calendar(), Wanted::DATE, true)?;
    let overflow = overflow_option(options_object(arg(arguments, 1))?)?;
    Ok(to_js(
        &value
            .with(bag.calendar_fields()?, Some(overflow))
            .or_throw()?,
    ))
}

fn equals_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_month_day(this)?;
    let other = to_month_day(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let same = backend::encode_month_day(&value) == backend::encode_month_day(&other);
    Ok(boolean(same).to_bits())
}

fn render(this: u64, options: u64) -> JsResult<u64> {
    let value = this_month_day(this)?;
    let options = options_object(options)?;
    let show = calendar_name_option(options)?;
    Ok(new_string(&value.to_ixdtf_string(show)))
}

fn to_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    render(this, arg(arguments, 0))
}

fn to_locale_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    to_locale(this, Kind::PlainMonthDay, arguments, || {
        render(this, Value::UNDEFINED.to_bits())
    })
}

fn to_json_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    render(this, Value::UNDEFINED.to_bits())
}

fn to_plain_date_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_month_day(this)?;
    let item = arg(arguments, 0);
    if !is_object_value(item) {
        return Err(type_error("toPlainDate requires an object with a year"));
    }
    let bag = prepare(item, value.calendar(), Wanted::YEAR, false)?;
    if bag.year.is_none() && bag.era_year.is_none() {
        return Err(type_error("year is required"));
    }
    Ok(plain_date::to_js(
        &value
            .to_plain_date(Some(bag.calendar_fields()?))
            .or_throw()?,
    ))
}

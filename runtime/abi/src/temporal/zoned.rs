//! `Temporal.ZonedDateTime`, and the `relativeTo` option that may name one.

use super::backend::{
    Calendar, Disambiguation, Kind, OffsetDisambiguation, Overflow, PartialDate,
    PartialZonedDateTime, PlainDate, RelativeTo, TimeZone, TransitionDirection, ZonedDateTime,
    ZonedDateTimeFields,
};
use super::fields::{Bag, Wanted, calendar_of_bag, prepare, require_date_fields, require_partial};
use super::*;

/// A `ZonedDateTime` as a new object.
pub(super) fn to_js(value: &ZonedDateTime) -> u64 {
    make(Kind::ZonedDateTime, &backend::encode_zoned(value), None)
}

/// The receiver's `ZonedDateTime`.
fn this_zoned(this: u64) -> JsResult<ZonedDateTime> {
    backend::decode_zoned(&receiver(this, Kind::ZonedDateTime)?).or_throw()
}

/// The date, time, offset and time-zone fields of a bag as the engine takes them.
fn partial_of(bag: &Bag, calendar: Calendar, overflow: Overflow) -> JsResult<PartialZonedDateTime> {
    let mut fields = ZonedDateTimeFields::new();
    fields.calendar_fields = bag.calendar_fields()?;
    fields.time = bag.partial_time(overflow)?;
    fields.offset = bag.offset;
    let mut partial = PartialZonedDateTime::new();
    partial.fields = fields;
    partial.timezone = bag.time_zone;
    partial.calendar = calendar;
    Ok(partial)
}

/// `ToTemporalZonedDateTime(item, options)`.
pub(super) fn to_zoned(item: u64, options: u64) -> JsResult<ZonedDateTime> {
    if is_object_value(item) {
        if let Some(data) = load_kind(item, Kind::ZonedDateTime) {
            let value = backend::decode_zoned(&data).or_throw()?;
            let options = options_object(options)?;
            disambiguation_option(options)?;
            offset_option(options, OffsetDisambiguation::Reject)?;
            overflow_option(options)?;
            return Ok(value);
        }
        let calendar = calendar_of_bag(item)?;
        let wanted = Wanted::DATE
            .with(Wanted::TIME)
            .with(Wanted::OFFSET)
            .with(Wanted::TIME_ZONE);
        let bag = prepare(item, &calendar, wanted, false)?;
        if bag.time_zone.is_none() {
            return Err(type_error("timeZone is required"));
        }
        let options = options_object(options)?;
        let disambiguation = disambiguation_option(options)?;
        let offset = offset_option(options, OffsetDisambiguation::Reject)?;
        let overflow = overflow_option(options)?;
        require_date_fields(&bag, &calendar, Wanted::DATE)?;
        let partial = partial_of(&bag, calendar, overflow)?;
        return ZonedDateTime::from_partial(
            partial,
            Some(overflow),
            Some(disambiguation),
            Some(offset),
        )
        .or_throw();
    }
    let text = require_string(item, "a zoned date-time")?;
    fields::reject_bare_islamic(&text)?;
    let parsed = parse(backend::ParsedZonedDateTime::from_utf8(text.as_bytes()))?;
    let options = options_object(options)?;
    let disambiguation = disambiguation_option(options)?;
    let offset = offset_option(options, OffsetDisambiguation::Reject)?;
    overflow_option(options)?;
    ZonedDateTime::from_parsed(parsed, disambiguation, offset).or_throw()
}

/// `GetTemporalRelativeToOption(options)`.
pub(super) fn relative_to_option(options: Option<u64>) -> JsResult<Option<RelativeTo>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let value = get(options, "relativeTo")?;
    if is_undefined(value) {
        return Ok(None);
    }
    if is_object_value(value) {
        if let Some((kind, data)) = load(value) {
            match kind {
                Kind::ZonedDateTime => {
                    return Ok(Some(RelativeTo::ZonedDateTime(
                        backend::decode_zoned(&data).or_throw()?,
                    )));
                }
                Kind::PlainDate => {
                    return Ok(Some(RelativeTo::PlainDate(
                        backend::decode_date(&data).or_throw()?,
                    )));
                }
                Kind::PlainDateTime => {
                    return Ok(Some(RelativeTo::PlainDate(
                        backend::decode_date_time(&data).or_throw()?.to_plain_date(),
                    )));
                }
                _ => {}
            }
        }
        let calendar = calendar_of_bag(value)?;
        let wanted = Wanted::DATE
            .with(Wanted::TIME)
            .with(Wanted::OFFSET)
            .with(Wanted::TIME_ZONE);
        let bag = prepare(value, &calendar, wanted, false)?;
        require_date_fields(&bag, &calendar, Wanted::DATE)?;
        if bag.time_zone.is_none() {
            let partial = PartialDate {
                calendar_fields: bag.calendar_fields()?,
                calendar,
            };
            // The time fields are regulated even though a date does not keep them.
            bag.partial_time(Overflow::Constrain)?;
            return Ok(Some(RelativeTo::PlainDate(
                PlainDate::from_partial(partial, Some(Overflow::Constrain)).or_throw()?,
            )));
        }
        let partial = partial_of(&bag, calendar, Overflow::Constrain)?;
        return Ok(Some(RelativeTo::ZonedDateTime(
            ZonedDateTime::from_partial(
                partial,
                Some(Overflow::Constrain),
                Some(Disambiguation::Compatible),
                Some(OffsetDisambiguation::Reject),
            )
            .or_throw()?,
        )));
    }
    let text = require_string(value, "relativeTo")?;
    parse(RelativeTo::try_from_str(&text)).map(Some)
}

natives! {
    /// `new Temporal.ZonedDateTime(epochNanoseconds, timeZone, calendar)`.
    construct => construct_body;
    from => from_body;
    compare => compare_body;
    time_zone_id => time_zone_id_body;
    epoch_milliseconds => epoch_milliseconds_body;
    epoch_nanoseconds => epoch_nanoseconds_body;
    hours_in_day => hours_in_day_body;
    offset_nanoseconds => offset_nanoseconds_body;
    offset => offset_body;
    with => with_body;
    with_plain_time => with_plain_time_body;
    with_time_zone => with_time_zone_body;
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
    start_of_day => start_of_day_body;
    get_time_zone_transition => get_time_zone_transition_body;
    to_instant => to_instant_body;
    to_plain_date => to_plain_date_body;
    to_plain_time => to_plain_time_body;
    to_plain_date_time => to_plain_date_time_body;
}

fn construct_body(this: u64, new_target: u64, arguments: &[u64]) -> JsResult<u64> {
    let target = construct_target(this, new_target, Kind::ZonedDateTime)?;
    let nanoseconds = instant::to_epoch_nanoseconds(arg(arguments, 0))?;
    let zone_text = require_string(arg(arguments, 1), "timeZone")?;
    let zone = TimeZone::try_from_identifier_str(&zone_text)
        .map_err(|_| range_error(&format!("{zone_text} is not a valid time zone")))?;
    let calendar = plain_date::calendar_argument(arg(arguments, 2))?;
    let value = ZonedDateTime::try_new(nanoseconds, zone, calendar).or_throw()?;
    Ok(make(
        Kind::ZonedDateTime,
        &backend::encode_zoned(&value),
        target,
    ))
}

fn from_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(to_js(&to_zoned(arg(arguments, 0), arg(arguments, 1))?))
}

fn compare_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let one = to_zoned(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    let two = to_zoned(arg(arguments, 1), Value::UNDEFINED.to_bits())?;
    Ok(ordering(one.compare_instant(&two)))
}

fn time_zone_id_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    let value = this_zoned(this)?;
    Ok(new_string(
        &backend::time_zone_identifier(value.time_zone()).or_throw()?,
    ))
}

fn epoch_milliseconds_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds stay below 2^53"
    )]
    Ok(number(this_zoned(this)?.epoch_milliseconds() as f64))
}

fn epoch_nanoseconds_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(instant::epoch_bigint(
        this_zoned(this)?.epoch_nanoseconds().as_i128(),
    ))
}

fn hours_in_day_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(number(this_zoned(this)?.hours_in_day().or_throw()?))
}

fn offset_nanoseconds_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    #[expect(clippy::cast_precision_loss, reason = "an offset is below a day")]
    Ok(number(this_zoned(this)?.offset_nanoseconds() as f64))
}

fn offset_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(new_string(&this_zoned(this)?.offset()))
}

fn with_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_zoned(this)?;
    let like = arg(arguments, 0);
    require_partial(like)?;
    let wanted = Wanted::DATE.with(Wanted::TIME).with(Wanted::OFFSET);
    let bag = prepare(like, value.calendar(), wanted, true)?;
    let options = options_object(arg(arguments, 1))?;
    let disambiguation = disambiguation_option(options)?;
    let offset = offset_option(options, OffsetDisambiguation::Prefer)?;
    let overflow = overflow_option(options)?;
    let mut fields = ZonedDateTimeFields::new();
    fields.calendar_fields = bag.calendar_fields()?;
    fields.time = bag.partial_time(overflow)?;
    fields.offset = bag.offset;
    Ok(to_js(
        &value
            .with(fields, Some(disambiguation), Some(offset), Some(overflow))
            .or_throw()?,
    ))
}

fn with_plain_time_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_zoned(this)?;
    let time = arg(arguments, 0);
    let time = if is_undefined(time) {
        None
    } else {
        Some(plain_time::to_time(time, Value::UNDEFINED.to_bits())?)
    };
    Ok(to_js(&value.with_plain_time(time).or_throw()?))
}

fn with_time_zone_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_zoned(this)?;
    let zone = fields::to_time_zone(arg(arguments, 0))?;
    Ok(to_js(&value.with_timezone(zone).or_throw()?))
}

fn with_calendar_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_zoned(this)?;
    let calendar = fields::to_calendar(arg(arguments, 0))?;
    Ok(to_js(&value.with_calendar(calendar)))
}

fn add_or_subtract(this: u64, arguments: &[u64], negate: bool) -> JsResult<u64> {
    let value = this_zoned(this)?;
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
    let value = this_zoned(this)?;
    let other = to_zoned(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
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
    let value = this_zoned(this)?;
    let options = round_to_options(arg(arguments, 0))?;
    let mut allowed = TIME_UNITS.to_vec();
    allowed.push(backend::Unit::Day);
    require_units(options.smallest_unit, &allowed, "smallestUnit")?;
    Ok(to_js(&value.round(options).or_throw()?))
}

fn equals_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_zoned(this)?;
    let other = to_zoned(arg(arguments, 0), Value::UNDEFINED.to_bits())?;
    Ok(boolean(value.equals(&other).or_throw()?).to_bits())
}

fn render(this: u64, options: u64) -> JsResult<u64> {
    let value = this_zoned(this)?;
    let options = options_object(options)?;
    let show_calendar = calendar_name_option(options)?;
    let precision = fractional_digits_option(options)?;
    let show_offset = offset_display_option(options)?;
    let rounding_mode = rounding_mode_option(options)?;
    let smallest_unit = unit_option(options, "smallestUnit")?;
    let show_zone = time_zone_name_option(options)?;
    let rounding = to_string_rounding(precision, rounding_mode, smallest_unit)?;
    Ok(new_string(
        &value
            .to_ixdtf_string(show_offset, show_zone, show_calendar, rounding)
            .or_throw()?,
    ))
}

fn to_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    render(this, arg(arguments, 0))
}

fn to_locale_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    to_locale(this, Kind::ZonedDateTime, arguments, || {
        render(this, Value::UNDEFINED.to_bits())
    })
}

fn to_json_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    render(this, Value::UNDEFINED.to_bits())
}

fn start_of_day_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(to_js(&this_zoned(this)?.start_of_day().or_throw()?))
}

fn get_time_zone_transition_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_zoned(this)?;
    let given = arg(arguments, 0);
    if is_undefined(given) {
        return Err(type_error("getTimeZoneTransition requires a direction"));
    }
    let direction = if Value::from_bits(given).kind() == crisol_value::Kind::String {
        Some(text_of(given).unwrap_or_default())
    } else {
        string_option(options_object(given)?, "direction")?
    };
    let direction = match direction.as_deref() {
        Some("next") => TransitionDirection::Next,
        Some("previous") => TransitionDirection::Previous,
        Some(other) => {
            return Err(range_error(&format!(
                "{other} is not a valid value for direction"
            )));
        }
        None => return Err(range_error("direction is required")),
    };
    Ok(value
        .get_time_zone_transition(direction)
        .or_throw()?
        .map_or(Value::NULL.to_bits(), |found| to_js(&found)))
}

fn to_instant_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(instant::to_js(&this_zoned(this)?.to_instant()))
}

fn to_plain_date_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(plain_date::to_js(&this_zoned(this)?.to_plain_date()))
}

fn to_plain_time_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(plain_time::to_js(&this_zoned(this)?.to_plain_time()))
}

fn to_plain_date_time_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(plain_date_time::to_js(
        &this_zoned(this)?.to_plain_date_time(),
    ))
}

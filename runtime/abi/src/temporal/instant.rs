//! `Temporal.Instant`.

use super::backend::{Instant, Kind};
use super::*;

/// An `Instant` as a new object.
pub(super) fn to_js(value: &Instant) -> u64 {
    make(Kind::Instant, &backend::encode_instant(value), None)
}

/// The receiver's `Instant`.
fn this_instant(this: u64) -> JsResult<Instant> {
    backend::decode_instant(&receiver(this, Kind::Instant)?).or_throw()
}

/// Epoch nanoseconds as a BigInt value.
pub(super) fn epoch_bigint(nanoseconds: i128) -> u64 {
    new_bigint(&BigInt::from(nanoseconds))
}

/// `ToBigInt(value)` as epoch nanoseconds, the `RangeError` for anything outside the valid range.
pub(super) fn to_epoch_nanoseconds(value: u64) -> JsResult<i128> {
    let big = with_rooted(&[value], || to_bigint(value));
    if Value::from_bits(big).is_exception() {
        return Err(big);
    }
    let limit = 8_640_000_000_000_000_000_000_i128;
    bigint_of(big)
        .and_then(|value| value.to_i128())
        .filter(|value| (-limit..=limit).contains(value))
        .ok_or_else(|| range_error("the epoch nanoseconds are out of range"))
}

/// `ToTemporalInstant(item)`.
pub(super) fn to_instant(item: u64) -> JsResult<Instant> {
    let mut item = item;
    if is_object_value(item) {
        if let Some((kind, data)) = load(item) {
            match kind {
                Kind::Instant => return backend::decode_instant(&data).or_throw(),
                Kind::ZonedDateTime => {
                    return Ok(backend::decode_zoned(&data).or_throw()?.to_instant());
                }
                _ => {}
            }
        }
        item = with_rooted(&[item], || coerce_primitive_hinted(item, "string"))?;
    }
    let text = require_string(item, "an instant")?;
    parse(Instant::from_utf8(text.as_bytes()))
}

natives! {
    /// `new Temporal.Instant(epochNanoseconds)`.
    construct => construct_body;
    from => from_body;
    from_epoch_milliseconds => from_epoch_milliseconds_body;
    from_epoch_nanoseconds => from_epoch_nanoseconds_body;
    compare => compare_body;
    epoch_milliseconds => epoch_milliseconds_body;
    epoch_nanoseconds => epoch_nanoseconds_body;
    add => add_body;
    subtract => subtract_body;
    until => until_body;
    since => since_body;
    round => round_body;
    equals => equals_body;
    to_string => to_string_body;
    to_locale_string => to_locale_string_body;
    to_json => to_json_body;
    to_zoned_date_time_iso => to_zoned_date_time_iso_body;
}

fn construct_body(this: u64, new_target: u64, arguments: &[u64]) -> JsResult<u64> {
    let target = construct_target(this, new_target, Kind::Instant)?;
    let nanoseconds = to_epoch_nanoseconds(arg(arguments, 0))?;
    let value = Instant::try_new(nanoseconds).or_throw()?;
    Ok(make(
        Kind::Instant,
        &backend::encode_instant(&value),
        target,
    ))
}

fn from_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(to_js(&to_instant(arg(arguments, 0))?))
}

fn from_epoch_milliseconds_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let milliseconds = to_number_value(arg(arguments, 0))?;
    if !milliseconds.is_finite() || milliseconds.trunc() != milliseconds {
        return Err(range_error("epoch milliseconds must be an integer"));
    }
    if milliseconds.abs() > 8.64e15 {
        return Err(range_error("the epoch milliseconds are out of range"));
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "checked to be within ±8.64e15"
    )]
    let milliseconds = milliseconds as i64;
    Ok(to_js(
        &Instant::from_epoch_milliseconds(milliseconds).or_throw()?,
    ))
}

fn from_epoch_nanoseconds_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let nanoseconds = to_epoch_nanoseconds(arg(arguments, 0))?;
    Ok(to_js(&Instant::try_new(nanoseconds).or_throw()?))
}

fn compare_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let one = to_instant(arg(arguments, 0))?;
    let two = to_instant(arg(arguments, 1))?;
    Ok(ordering(one.as_i128().cmp(&two.as_i128())))
}

fn epoch_milliseconds_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds stay below 2^53"
    )]
    Ok(number(this_instant(this)?.epoch_milliseconds() as f64))
}

fn epoch_nanoseconds_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(epoch_bigint(this_instant(this)?.as_i128()))
}

fn add_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_instant(this)?;
    let duration = duration::to_duration(arg(arguments, 0))?;
    Ok(to_js(&value.add(&duration).or_throw()?))
}

fn subtract_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_instant(this)?;
    let duration = duration::to_duration(arg(arguments, 0))?;
    Ok(to_js(&value.subtract(&duration).or_throw()?))
}

fn difference(this: u64, arguments: &[u64], since: bool) -> JsResult<u64> {
    let value = this_instant(this)?;
    let other = to_instant(arg(arguments, 0))?;
    let settings = difference_settings(arg(arguments, 1))?;
    require_units(settings.largest_unit, TIME_UNITS, "largestUnit")?;
    require_units(settings.smallest_unit, TIME_UNITS, "smallestUnit")?;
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
    let value = this_instant(this)?;
    let options = round_to_options(arg(arguments, 0))?;
    require_units(options.smallest_unit, TIME_UNITS, "smallestUnit")?;
    Ok(to_js(&value.round(options).or_throw()?))
}

fn equals_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_instant(this)?;
    let other = to_instant(arg(arguments, 0))?;
    Ok(boolean(value.as_i128() == other.as_i128()).to_bits())
}

fn render(this: u64, options: u64) -> JsResult<u64> {
    let value = this_instant(this)?;
    let options = options_object(options)?;
    let precision = fractional_digits_option(options)?;
    let rounding_mode = rounding_mode_option(options)?;
    let smallest_unit = unit_option(options, "smallestUnit")?;
    let zone = match options {
        Some(options) => get(options, "timeZone")?,
        None => Value::UNDEFINED.to_bits(),
    };
    let rounding = to_string_rounding(precision, rounding_mode, smallest_unit)?;
    let zone = if is_undefined(zone) {
        None
    } else {
        Some(fields::to_time_zone(zone)?)
    };
    Ok(new_string(
        &value.to_ixdtf_string(zone, rounding).or_throw()?,
    ))
}

fn to_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    render(this, arg(arguments, 0))
}

fn to_locale_string_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    to_locale(this, Kind::Instant, arguments, || {
        render(this, Value::UNDEFINED.to_bits())
    })
}

fn to_json_body(this: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    render(this, Value::UNDEFINED.to_bits())
}

fn to_zoned_date_time_iso_body(this: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    let value = this_instant(this)?;
    let zone = fields::to_time_zone(arg(arguments, 0))?;
    Ok(zoned::to_js(
        &value.to_zoned_date_time_iso(zone).or_throw()?,
    ))
}

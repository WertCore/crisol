//! `Temporal.Now`: the system clock and the system time zone.

use super::backend::{Calendar, Instant, TimeZone, ZonedDateTime};
use super::*;

/// The time zone argument, or the system's when `undefined`.
fn zone_argument(value: u64) -> JsResult<TimeZone> {
    if is_undefined(value) {
        return Ok(backend::system_time_zone());
    }
    fields::to_time_zone(value)
}

/// Now, in `zone`.
fn zoned_now(value: u64) -> JsResult<ZonedDateTime> {
    let zone = zone_argument(value)?;
    ZonedDateTime::try_new(backend::system_nanoseconds(), zone, Calendar::ISO).or_throw()
}

natives! {
    /// `Temporal.Now.timeZoneId()`.
    time_zone_id => time_zone_id_body;
    /// `Temporal.Now.instant()`.
    instant => instant_body;
    /// `Temporal.Now.plainDateTimeISO(timeZone)`.
    plain_date_time_iso => plain_date_time_iso_body;
    /// `Temporal.Now.zonedDateTimeISO(timeZone)`.
    zoned_date_time_iso => zoned_date_time_iso_body;
    /// `Temporal.Now.plainDateISO(timeZone)`.
    plain_date_iso => plain_date_iso_body;
    /// `Temporal.Now.plainTimeISO(timeZone)`.
    plain_time_iso => plain_time_iso_body;
}

fn time_zone_id_body(_: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(new_string(
        &backend::time_zone_identifier(&backend::system_time_zone()).or_throw()?,
    ))
}

fn instant_body(_: u64, _: u64, _: &[u64]) -> JsResult<u64> {
    Ok(instant::to_js(
        &Instant::try_new(backend::system_nanoseconds()).or_throw()?,
    ))
}

fn plain_date_time_iso_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(plain_date_time::to_js(
        &zoned_now(arg(arguments, 0))?.to_plain_date_time(),
    ))
}

fn zoned_date_time_iso_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(zoned::to_js(&zoned_now(arg(arguments, 0))?))
}

fn plain_date_iso_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(plain_date::to_js(
        &zoned_now(arg(arguments, 0))?.to_plain_date(),
    ))
}

fn plain_time_iso_body(_: u64, _: u64, arguments: &[u64]) -> JsResult<u64> {
    Ok(plain_time::to_js(
        &zoned_now(arg(arguments, 0))?.to_plain_time(),
    ))
}

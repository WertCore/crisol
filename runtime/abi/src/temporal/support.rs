//! The abstract operations every `Temporal` type shares: coercions, options objects and errors,
//! each observable step in the order the specification performs it.

use super::backend::{
    DifferenceSettings, Disambiguation, DisplayCalendar, DisplayOffset, DisplayTimeZone, ErrorKind,
    OffsetDisambiguation, Overflow, Precision, RoundingIncrement, RoundingMode, TemporalError,
    TemporalResult, Unit,
};
use super::*;

/// A native's outcome: a value, or the exception sentinel of a throw already raised.
pub(super) type JsResult<T> = Result<T, u64>;

/// Raises a `TypeError`.
pub(super) fn type_error(message: &str) -> u64 {
    raise(message, "TypeError")
}

/// Raises a `RangeError`.
pub(super) fn range_error(message: &str) -> u64 {
    raise(message, "RangeError")
}

/// Raises the JavaScript error an engine error stands for. A parse failure is a `RangeError` in
/// `Temporal`, as is every error the engine does not class as a `TypeError`.
pub(super) fn throw_temporal(error: TemporalError) -> u64 {
    let kind = error.kind();
    let message = error.into_message();
    let message = if message.is_empty() {
        "invalid Temporal value"
    } else {
        message
    };
    match kind {
        ErrorKind::Type => type_error(message),
        _ => range_error(message),
    }
}

/// [`throw_temporal`] over a `Result`.
pub(super) trait OrThrow<T> {
    /// The value, or the raised error.
    fn or_throw(self) -> JsResult<T>;
}

impl<T> OrThrow<T> for TemporalResult<T> {
    fn or_throw(self) -> JsResult<T> {
        self.map_err(throw_temporal)
    }
}

/// A number as a value; `-0` reads as `0`, as every `Temporal` field does.
pub(super) fn number(value: f64) -> u64 {
    from_number(value + 0.0)
}

/// Argument `index`, or `undefined`.
pub(super) fn arg(arguments: &[u64], index: usize) -> u64 {
    arguments
        .get(index)
        .copied()
        .unwrap_or(Value::UNDEFINED.to_bits())
}

/// Whether `value` is an object.
pub(super) fn is_object_value(value: u64) -> bool {
    Value::from_bits(value).kind() == crisol_value::Kind::Object
}

/// Whether `value` is `undefined`.
pub(super) fn is_undefined(value: u64) -> bool {
    Value::from_bits(value).is_undefined()
}

/// `Get(object, name)`.
pub(super) fn get(object: u64, name: &str) -> JsResult<u64> {
    let value = with_rooted(&[object], || property_of(object, name));
    if Value::from_bits(value).is_exception() {
        Err(value)
    } else {
        Ok(value)
    }
}

/// `ToNumber`.
pub(super) fn to_number_value(value: u64) -> JsResult<f64> {
    with_rooted(&[value], || coerce_number_strict(value))
}

/// `ToIntegerWithTruncation`: a `RangeError` for `NaN` and the infinities.
pub(super) fn to_integer_with_truncation(value: u64) -> JsResult<f64> {
    let number = to_number_value(value)?;
    if !number.is_finite() {
        return Err(range_error("the value must be a finite number"));
    }
    Ok(number.trunc() + 0.0)
}

/// `ToPositiveIntegerWithTruncation`.
pub(super) fn to_positive_integer_with_truncation(value: u64) -> JsResult<f64> {
    let integer = to_integer_with_truncation(value)?;
    if integer <= 0.0 {
        return Err(range_error("the value must be a positive integer"));
    }
    Ok(integer)
}

/// `ToIntegerIfIntegral`: a `RangeError` unless the number is an integer.
pub(super) fn to_integer_if_integral(value: u64) -> JsResult<f64> {
    let number = to_number_value(value)?;
    if !number.is_finite() || number.trunc() != number {
        return Err(range_error("the value must be an integer"));
    }
    Ok(number + 0.0)
}

/// `ToString`.
pub(super) fn to_js_string(value: u64) -> JsResult<String> {
    with_rooted(&[value], || string_argument(value))
}

/// `ToPrimitive(value, string)`, which must then be a string — the coercion `monthCode` and
/// `offset` fields get.
pub(super) fn to_primitive_string(value: u64, what: &str) -> JsResult<String> {
    let primitive = with_rooted(&[value], || coerce_primitive_hinted(value, "string"))?;
    if Value::from_bits(primitive).kind() != crisol_value::Kind::String {
        return Err(type_error(&format!("{what} must be a string")));
    }
    Ok(text_of(primitive).unwrap_or_default())
}

/// A value that must already be a string (`TypeError` otherwise), as text.
pub(super) fn require_string(value: u64, what: &str) -> JsResult<String> {
    if Value::from_bits(value).kind() != crisol_value::Kind::String {
        return Err(type_error(&format!("{what} must be a string")));
    }
    Ok(text_of(value).unwrap_or_default())
}

/// A number clamped into an integer type — the constrained value is checked afterwards against
/// the real range, so saturating here never turns an invalid input into a valid one.
#[expect(
    clippy::cast_possible_truncation,
    reason = "saturating is the point: anything outside is out of range anyway"
)]
pub(super) fn clamp_i32(value: f64) -> i32 {
    value.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// [`clamp_i32`] into a `u8`.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "saturating is the point"
)]
pub(super) fn clamp_u8(value: f64) -> u8 {
    value.clamp(0.0, 255.0) as u8
}

/// [`clamp_i32`] into a `u16`.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "saturating is the point"
)]
pub(super) fn clamp_u16(value: f64) -> u16 {
    value.clamp(0.0, 65535.0) as u16
}

// ---- options ---------------------------------------------------------------------------------

/// `GetOptionsObject(options)`: `None` for `undefined`, the object itself, or the `TypeError`.
pub(super) fn options_object(options: u64) -> JsResult<Option<u64>> {
    if is_undefined(options) {
        return Ok(None);
    }
    if !is_object_value(options) {
        return Err(type_error("options must be an object or undefined"));
    }
    Ok(Some(options))
}

/// `GetOption(options, name, string, …)` before the allowed-values check: `None` for `undefined`,
/// otherwise `ToString` of the value.
pub(super) fn string_option(options: Option<u64>, name: &str) -> JsResult<Option<String>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let value = get(options, name)?;
    if is_undefined(value) {
        return Ok(None);
    }
    to_js_string(value).map(Some)
}

/// A string option restricted to `table`: `RangeError` for any other value.
pub(super) fn choice<T: Copy>(
    options: Option<u64>,
    name: &str,
    table: &[(&str, T)],
) -> JsResult<Option<T>> {
    let Some(text) = string_option(options, name)? else {
        return Ok(None);
    };
    table
        .iter()
        .find(|(spelling, _)| *spelling == text)
        .map(|(_, value)| Some(*value))
        .ok_or_else(|| range_error(&format!("{text} is not a valid value for {name}")))
}

/// `GetTemporalOverflowOption`.
pub(super) fn overflow_option(options: Option<u64>) -> JsResult<Overflow> {
    Ok(choice(
        options,
        "overflow",
        &[
            ("constrain", Overflow::Constrain),
            ("reject", Overflow::Reject),
        ],
    )?
    .unwrap_or(Overflow::Constrain))
}

/// `GetTemporalDisambiguationOption`.
pub(super) fn disambiguation_option(options: Option<u64>) -> JsResult<Disambiguation> {
    Ok(choice(
        options,
        "disambiguation",
        &[
            ("compatible", Disambiguation::Compatible),
            ("earlier", Disambiguation::Earlier),
            ("later", Disambiguation::Later),
            ("reject", Disambiguation::Reject),
        ],
    )?
    .unwrap_or(Disambiguation::Compatible))
}

/// `GetTemporalOffsetOption(options, fallback)`.
pub(super) fn offset_option(
    options: Option<u64>,
    fallback: OffsetDisambiguation,
) -> JsResult<OffsetDisambiguation> {
    Ok(choice(
        options,
        "offset",
        &[
            ("prefer", OffsetDisambiguation::Prefer),
            ("use", OffsetDisambiguation::Use),
            ("ignore", OffsetDisambiguation::Ignore),
            ("reject", OffsetDisambiguation::Reject),
        ],
    )?
    .unwrap_or(fallback))
}

/// `GetRoundingModeOption(options, fallback)`.
pub(super) fn rounding_mode_option(options: Option<u64>) -> JsResult<Option<RoundingMode>> {
    choice(
        options,
        "roundingMode",
        &[
            ("ceil", RoundingMode::Ceil),
            ("floor", RoundingMode::Floor),
            ("expand", RoundingMode::Expand),
            ("trunc", RoundingMode::Trunc),
            ("halfCeil", RoundingMode::HalfCeil),
            ("halfFloor", RoundingMode::HalfFloor),
            ("halfExpand", RoundingMode::HalfExpand),
            ("halfTrunc", RoundingMode::HalfTrunc),
            ("halfEven", RoundingMode::HalfEven),
        ],
    )
}

/// `GetTemporalShowCalendarNameOption`.
pub(super) fn calendar_name_option(options: Option<u64>) -> JsResult<DisplayCalendar> {
    Ok(choice(
        options,
        "calendarName",
        &[
            ("auto", DisplayCalendar::Auto),
            ("always", DisplayCalendar::Always),
            ("never", DisplayCalendar::Never),
            ("critical", DisplayCalendar::Critical),
        ],
    )?
    .unwrap_or(DisplayCalendar::Auto))
}

/// `GetTemporalShowTimeZoneNameOption`.
pub(super) fn time_zone_name_option(options: Option<u64>) -> JsResult<DisplayTimeZone> {
    Ok(choice(
        options,
        "timeZoneName",
        &[
            ("auto", DisplayTimeZone::Auto),
            ("never", DisplayTimeZone::Never),
            ("critical", DisplayTimeZone::Critical),
        ],
    )?
    .unwrap_or(DisplayTimeZone::Auto))
}

/// `GetTemporalShowOffsetOption`.
pub(super) fn offset_display_option(options: Option<u64>) -> JsResult<DisplayOffset> {
    Ok(choice(
        options,
        "offset",
        &[
            ("auto", DisplayOffset::Auto),
            ("never", DisplayOffset::Never),
        ],
    )?
    .unwrap_or(DisplayOffset::Auto))
}

/// Every unit spelling, singular and plural, and `auto`.
const UNITS: &[(&str, Unit)] = &[
    ("auto", Unit::Auto),
    ("year", Unit::Year),
    ("years", Unit::Year),
    ("month", Unit::Month),
    ("months", Unit::Month),
    ("week", Unit::Week),
    ("weeks", Unit::Week),
    ("day", Unit::Day),
    ("days", Unit::Day),
    ("hour", Unit::Hour),
    ("hours", Unit::Hour),
    ("minute", Unit::Minute),
    ("minutes", Unit::Minute),
    ("second", Unit::Second),
    ("seconds", Unit::Second),
    ("millisecond", Unit::Millisecond),
    ("milliseconds", Unit::Millisecond),
    ("microsecond", Unit::Microsecond),
    ("microseconds", Unit::Microsecond),
    ("nanosecond", Unit::Nanosecond),
    ("nanoseconds", Unit::Nanosecond),
];

/// A unit spelled as text, or the `RangeError`.
pub(super) fn parse_unit(text: &str, name: &str) -> JsResult<Unit> {
    UNITS
        .iter()
        .find(|(spelling, _)| *spelling == text)
        .map(|(_, unit)| *unit)
        .ok_or_else(|| range_error(&format!("{text} is not a valid value for {name}")))
}

/// `GetTemporalUnitValuedOption` before the group check: `auto` comes back as [`Unit::Auto`].
pub(super) fn unit_option(options: Option<u64>, name: &str) -> JsResult<Option<Unit>> {
    choice(options, name, UNITS)
}

/// `GetRoundingIncrementOption`.
pub(super) fn rounding_increment_option(
    options: Option<u64>,
) -> JsResult<Option<RoundingIncrement>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let value = get(options, "roundingIncrement")?;
    if is_undefined(value) {
        return Ok(None);
    }
    let integer = to_integer_with_truncation(value)?;
    if !(1.0..=1_000_000_000.0).contains(&integer) {
        return Err(range_error("roundingIncrement must be from 1 to 1e9"));
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked to be within 1..=1e9"
    )]
    let increment = integer as u32;
    RoundingIncrement::try_new(increment).or_throw().map(Some)
}

/// `GetTemporalFractionalSecondDigitsOption`.
pub(super) fn fractional_digits_option(options: Option<u64>) -> JsResult<Precision> {
    let Some(options) = options else {
        return Ok(Precision::Auto);
    };
    let value = get(options, "fractionalSecondDigits")?;
    if is_undefined(value) {
        return Ok(Precision::Auto);
    }
    if Value::from_bits(value).kind() != crisol_value::Kind::Number {
        let text = to_js_string(value)?;
        if text != "auto" {
            return Err(range_error(&format!(
                "{text} is not a valid value for fractionalSecondDigits"
            )));
        }
        return Ok(Precision::Auto);
    }
    let digits = Value::from_bits(value).as_number().unwrap_or(f64::NAN);
    if !digits.is_finite() {
        return Err(range_error("fractionalSecondDigits must be finite"));
    }
    let digits = digits.floor();
    if !(0.0..=9.0).contains(&digits) {
        return Err(range_error("fractionalSecondDigits must be from 0 to 9"));
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked to be within 0..=9"
    )]
    Ok(Precision::Digit(digits as u8))
}

/// `GetDifferenceSettings`' reads, in order: `largestUnit`, `roundingIncrement`, `roundingMode`,
/// `smallestUnit`. The engine validates the units against the operation.
pub(super) fn difference_settings(options: u64) -> JsResult<DifferenceSettings> {
    let options = options_object(options)?;
    let mut settings = DifferenceSettings::default();
    settings.largest_unit = unit_option(options, "largestUnit")?;
    settings.increment = rounding_increment_option(options)?;
    settings.rounding_mode = rounding_mode_option(options)?;
    settings.smallest_unit = unit_option(options, "smallestUnit")?;
    if settings.smallest_unit == Some(Unit::Auto) {
        return Err(range_error("auto is not a valid value for smallestUnit"));
    }
    Ok(settings)
}

/// Checks a difference or rounding unit belongs to `allowed` (`auto` aside): the `RangeError`
/// `ValidateTemporalUnitValue` raises.
pub(super) fn require_units(unit: Option<Unit>, allowed: &[Unit], name: &str) -> JsResult<()> {
    match unit {
        Some(unit) if unit != Unit::Auto && !allowed.contains(&unit) => {
            Err(range_error(&format!("{name} is not allowed here")))
        }
        _ => Ok(()),
    }
}

/// The date units.
pub(super) const DATE_UNITS: &[Unit] = &[Unit::Year, Unit::Month, Unit::Week, Unit::Day];
/// The time units.
pub(super) const TIME_UNITS: &[Unit] = &[
    Unit::Hour,
    Unit::Minute,
    Unit::Second,
    Unit::Millisecond,
    Unit::Microsecond,
    Unit::Nanosecond,
];
/// The `round(roundTo)` argument of `PlainTime`, `PlainDateTime`, `Instant` and `ZonedDateTime`:
/// a unit string, or an options object read for `roundingIncrement`, `roundingMode` and
/// `smallestUnit` (which is required).
pub(super) fn round_to_options(round_to: u64) -> JsResult<backend::RoundingOptions> {
    if is_undefined(round_to) {
        return Err(type_error("round requires an options argument"));
    }
    let mut options = backend::RoundingOptions::default();
    options.largest_unit = None;
    if Value::from_bits(round_to).kind() == crisol_value::Kind::String {
        let text = text_of(round_to).unwrap_or_default();
        options.smallest_unit = Some(parse_unit(&text, "smallestUnit")?);
    } else {
        let given = options_object(round_to)?;
        options.increment = rounding_increment_option(given)?;
        options.rounding_mode = rounding_mode_option(given)?;
        options.smallest_unit = unit_option(given, "smallestUnit")?;
    }
    match options.smallest_unit {
        None => Err(range_error("round requires a smallestUnit")),
        Some(Unit::Auto) => Err(range_error("auto is not a valid value for smallestUnit")),
        Some(_) => Ok(options),
    }
}

/// `toString`'s rounding: the digits, mode and unit already read, the unit checked to be minutes
/// or smaller.
pub(super) fn to_string_rounding(
    precision: Precision,
    rounding_mode: Option<RoundingMode>,
    smallest_unit: Option<Unit>,
) -> JsResult<backend::ToStringRoundingOptions> {
    if let Some(unit) = smallest_unit
        && !matches!(
            unit,
            Unit::Minute | Unit::Second | Unit::Millisecond | Unit::Microsecond | Unit::Nanosecond
        )
    {
        return Err(range_error("smallestUnit must be minutes or smaller"));
    }
    let options = backend::ToStringRoundingOptions {
        precision,
        smallest_unit,
        rounding_mode,
    };
    Ok(options)
}

/// A comparison as `-1`, `0` or `1`.
pub(super) fn ordering(order: std::cmp::Ordering) -> u64 {
    number(match order {
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => 1.0,
    })
}

/// Text that must parse: an engine parse failure is a `RangeError`.
pub(super) fn parse<T>(result: TemporalResult<T>) -> JsResult<T> {
    result.map_err(|error| {
        let message = error.into_message();
        range_error(if message.is_empty() {
            "the string is not a valid Temporal value"
        } else {
            message
        })
    })
}

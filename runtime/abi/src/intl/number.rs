//! `Intl.NumberFormat`, `Intl.PluralRules` and `Number`/`BigInt.prototype.toLocaleString`
//! (D-426).
//!
//! The digits are this module's: ECMA-402's rounding (`ToRawPrecision`, `ToRawFixed`, the
//! rounding modes and priorities) runs on an exact decimal here, so what ICU4X is handed is already
//! the string of digits to show. ICU4X supplies the locale's symbols, grouping and plural rules.

use super::*;
use num_bigint::BigUint;
use num_traits::{One, Zero};

// ---- exact decimals -------------------------------------------------------------------------------

/// A finite, non-negative exact decimal: `digits × 10^exponent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::intl) struct Decimal {
    pub digits: BigUint,
    pub exponent: i32,
}

impl Decimal {
    /// Zero.
    pub fn zero() -> Self {
        Self {
            digits: BigUint::zero(),
            exponent: 0,
        }
    }

    /// Whether this is zero.
    pub fn is_zero(&self) -> bool {
        self.digits.is_zero()
    }

    /// `floor(log10(self))`, for a non-zero value.
    pub fn magnitude(&self) -> i32 {
        let length = i32::try_from(self.digits.to_string().len()).unwrap_or(0);
        length - 1 + self.exponent
    }

    /// `self × 10^shift`.
    pub fn shifted(&self, shift: i32) -> Self {
        Self {
            digits: self.digits.clone(),
            exponent: self.exponent + shift,
        }
    }

    /// The value as a plain decimal string (`"1234.5"`, `"0.001"`), trailing zeros of the fraction
    /// dropped.
    pub fn plain(&self) -> String {
        if self.is_zero() {
            return "0".to_owned();
        }
        let text = self.digits.to_string();
        let (mut text, mut exponent) = (text, self.exponent);
        while exponent < 0 && text.ends_with('0') {
            text.pop();
            exponent += 1;
        }
        if exponent >= 0 {
            let zeros = "0".repeat(usize::try_from(exponent).unwrap_or(0));
            return format!("{text}{zeros}");
        }
        let fraction = usize::try_from(-exponent).unwrap_or(0);
        if text.len() > fraction {
            let (whole, part) = text.split_at(text.len() - fraction);
            format!("{whole}.{part}")
        } else {
            format!("0.{}{text}", "0".repeat(fraction - text.len()))
        }
    }
}

/// A value a formatter formats: `ToIntlMathematicalValue`'s answer.
#[derive(Clone, Debug)]
pub(in crate::intl) enum Numeric {
    /// A finite value, with its sign (`true` for negative, including negative zero).
    Finite(bool, Decimal),
    /// `±∞`.
    Infinity(bool),
    /// `NaN`.
    NaN,
}

impl Numeric {
    /// The exact decimal of a finite double, by its shortest round-trip digits — the digits
    /// `Number.prototype.toString` shows, which is what ICU formats too.
    pub fn from_f64(value: f64) -> Self {
        if value.is_nan() {
            return Self::NaN;
        }
        if value.is_infinite() {
            return Self::Infinity(value < 0.0);
        }
        let negative = value.is_sign_negative();
        if value == 0.0 {
            return Self::Finite(negative, Decimal::zero());
        }
        let text = format!("{:e}", value.abs());
        let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let exponent: i32 = exponent.parse().unwrap_or(0);
        let fraction = mantissa.split_once('.').map_or(0, |(_, f)| f.len());
        let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
        Self::Finite(
            negative,
            Decimal {
                digits: digits.parse().unwrap_or_default(),
                exponent: exponent - i32::try_from(fraction).unwrap_or(0),
            },
        )
    }

    /// A `StringNumericLiteral`, exactly (`"1.10"`, `"-1e400"`, `"0x1F"`), or `NaN`.
    pub fn from_text(text: &str) -> Self {
        let trimmed = text.trim_matches(|c: char| is_js_whitespace(c));
        if trimmed.is_empty() {
            return Self::Finite(false, Decimal::zero());
        }
        for (prefix, radix) in [
            ("0x", 16),
            ("0X", 16),
            ("0o", 8),
            ("0O", 8),
            ("0b", 2),
            ("0B", 2),
        ] {
            if let Some(body) = trimmed.strip_prefix(prefix) {
                return BigUint::parse_bytes(body.as_bytes(), radix).map_or(Self::NaN, |digits| {
                    Self::Finite(
                        false,
                        Decimal {
                            digits,
                            exponent: 0,
                        },
                    )
                });
            }
        }
        let (negative, body) = match trimmed.as_bytes()[0] {
            b'-' => (true, &trimmed[1..]),
            b'+' => (false, &trimmed[1..]),
            _ => (false, trimmed),
        };
        if body == "Infinity" {
            return Self::Infinity(negative);
        }
        let (mantissa, exponent) = match body.find(['e', 'E']) {
            Some(position) => (&body[..position], Some(&body[position + 1..])),
            None => (body, None),
        };
        let exponent: i64 = match exponent {
            Some(text) => {
                let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Self::NaN;
                }
                text.parse().unwrap_or(if text.starts_with('-') {
                    -1_000_000
                } else {
                    1_000_000
                })
            }
            None => 0,
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        if (whole.is_empty() && fraction.is_empty())
            || !whole.bytes().all(|b| b.is_ascii_digit())
            || !fraction.bytes().all(|b| b.is_ascii_digit())
        {
            return Self::NaN;
        }
        let digits: BigUint = format!("{whole}{fraction}").parse().unwrap_or_default();
        let exponent = exponent - i64::try_from(fraction.len()).unwrap_or(0);
        let exponent = i32::try_from(exponent.clamp(-100_000, 100_000)).unwrap_or(0);
        Self::Finite(negative, Decimal { digits, exponent })
    }
}

impl Numeric {
    /// `ToIntlMathematicalValue`'s step 9: a string's exact value is kept only while it is
    /// inside a Number's range.
    ///
    /// **The bound is the Number the value would round to** (`RoundMVResult`, here the exactly
    /// rounded one): a value that rounds to `+∞𝔽` is `±∞`, one that rounds to `+0𝔽` is `±0`, and
    /// anything between keeps every digit it was written with. So the 309 digits of
    /// 2¹⁰²⁴ − 2⁹⁷⁰ — halfway between the largest double and 2¹⁰²⁴, which ties to the even
    /// 2¹⁰²⁴ — format as `∞`, and the same digits less one do not. A BigInt is never bounded
    /// (step 2 returns before this), and a Number already is.
    fn bounded(self) -> Self {
        let Self::Finite(negative, value) = &self else {
            return self;
        };
        if value.is_zero() {
            return self;
        }
        // Rust's `f64` parser rounds a decimal of any length correctly (ties to even), and the
        // exponent `from_text` keeps is clamped to ±100000, far past both ends of the range.
        let rounded: f64 = format!("{}e{}", value.digits, value.exponent)
            .parse()
            .unwrap_or(f64::INFINITY);
        if rounded.is_infinite() {
            Self::Infinity(*negative)
        } else if rounded == 0.0 {
            Self::Finite(*negative, Decimal::zero())
        } else {
            self
        }
    }

    /// The value's digits without its sign, as plain decimal text.
    pub fn plain_text(&self) -> String {
        match self {
            Self::Finite(_, value) => value.plain(),
            _ => "0".to_owned(),
        }
    }
}

/// A decimal formatter for `data_locale` in `numbering` with every option at its default — what
/// the other formatters format their numbers with.
pub(in crate::intl) fn plain_record(data_locale: &str, numbering: &str) -> NumberFormatRecord {
    NumberFormatRecord {
        locale: data_locale.to_owned(),
        data_locale: data_locale.to_owned(),
        numbering_system: numbering.to_owned(),
        style: Style::Decimal,
        currency: None,
        currency_display: "symbol".to_owned(),
        currency_sign: "standard".to_owned(),
        unit: None,
        unit_display: "short".to_owned(),
        digits: DigitOptions {
            minimum_integer: 1,
            minimum_fraction: 0,
            maximum_fraction: 3,
            minimum_significant: 1,
            maximum_significant: 21,
            rounding_type: RoundingType::FractionDigits,
            computed_priority: "auto",
            increment: 1,
            mode: RoundingMode::HalfExpand,
            strip_if_integer: false,
        },
        notation: Notation::Standard,
        compact_display: "short".to_owned(),
        use_grouping: Some("auto".to_owned()),
        sign_display: "auto".to_owned(),
    }
}

/// `ToIntlMathematicalValue(value)`: a number, a BigInt, or a string read exactly.
pub(in crate::intl) fn to_intl_mathematical_value(value: u64) -> Result<Numeric, u64> {
    let primitive = with_rooted(&[value], || coerce_primitive(value, false))?;
    let held = Value::from_bits(primitive);
    match held.kind() {
        crisol_value::Kind::BigInt => {
            let text = bigint_text(primitive);
            let (negative, digits) = text
                .strip_prefix('-')
                .map_or((false, text.as_str()), |rest| (true, rest));
            Ok(Numeric::Finite(
                negative,
                Decimal {
                    digits: digits.parse().unwrap_or_default(),
                    exponent: 0,
                },
            ))
        }
        crisol_value::Kind::String => {
            let text = string_text(primitive).unwrap_or_default();
            Ok(Numeric::from_text(&text).bounded())
        }
        _ => Ok(Numeric::from_f64(to_number_value(primitive)?)),
    }
}

/// The decimal text of a BigInt value.
fn bigint_text(value: u64) -> String {
    bigint_of(value).map_or_else(|| "0".to_owned(), |big| big.to_string())
}

// ---- rounding -------------------------------------------------------------------------------------

/// The rounding modes, as ECMA-402 names them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::intl) enum RoundingMode {
    Ceil,
    Floor,
    Expand,
    Trunc,
    HalfCeil,
    HalfFloor,
    HalfExpand,
    HalfTrunc,
    HalfEven,
}

const ROUNDING_MODES: [&str; 9] = [
    "ceil",
    "floor",
    "expand",
    "trunc",
    "halfCeil",
    "halfFloor",
    "halfExpand",
    "halfTrunc",
    "halfEven",
];

impl RoundingMode {
    fn parse(text: &str) -> Self {
        match text {
            "ceil" => Self::Ceil,
            "floor" => Self::Floor,
            "expand" => Self::Expand,
            "trunc" => Self::Trunc,
            "halfCeil" => Self::HalfCeil,
            "halfFloor" => Self::HalfFloor,
            "halfTrunc" => Self::HalfTrunc,
            "halfEven" => Self::HalfEven,
            _ => Self::HalfExpand,
        }
    }

    fn name(self) -> &'static str {
        ROUNDING_MODES[self as usize]
    }
}

/// `GetUnsignedRoundingMode`'s answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unsigned {
    Infinity,
    Zero,
    HalfInfinity,
    HalfZero,
    HalfEven,
}

/// `GetUnsignedRoundingMode(mode, sign)`.
fn unsigned_mode(mode: RoundingMode, negative: bool) -> Unsigned {
    match (mode, negative) {
        (RoundingMode::Ceil, false) | (RoundingMode::Floor, true) | (RoundingMode::Expand, _) => {
            Unsigned::Infinity
        }
        (RoundingMode::Ceil, true) | (RoundingMode::Floor, false) | (RoundingMode::Trunc, _) => {
            Unsigned::Zero
        }
        (RoundingMode::HalfCeil, false)
        | (RoundingMode::HalfFloor, true)
        | (RoundingMode::HalfExpand, _) => Unsigned::HalfInfinity,
        (RoundingMode::HalfCeil, true)
        | (RoundingMode::HalfFloor, false)
        | (RoundingMode::HalfTrunc, _) => Unsigned::HalfZero,
        (RoundingMode::HalfEven, _) => Unsigned::HalfEven,
    }
}

/// `x` rounded to a multiple of `increment × 10^magnitude`: the multiplier `n` (a multiple of
/// `increment`) such that the result is `n × 10^magnitude`.
fn round_to(x: &Decimal, magnitude: i32, increment: u32, mode: Unsigned) -> BigUint {
    let ten = BigUint::from(10u8);
    let (numerator, denominator) = if x.exponent >= magnitude {
        (
            &x.digits * ten.pow(u32::try_from(x.exponent - magnitude).unwrap_or(0)),
            BigUint::one(),
        )
    } else {
        (
            x.digits.clone(),
            ten.pow(u32::try_from(magnitude - x.exponent).unwrap_or(0)),
        )
    };
    let unit = &denominator * BigUint::from(increment);
    let lower = &numerator / &unit;
    let remainder = &numerator % &unit;
    let up = if remainder.is_zero() {
        false
    } else {
        let twice = &remainder * BigUint::from(2u8);
        match mode {
            Unsigned::Zero => false,
            Unsigned::Infinity => true,
            Unsigned::HalfInfinity => twice >= unit,
            Unsigned::HalfZero => twice > unit,
            Unsigned::HalfEven => {
                twice > unit || (twice == unit && (&lower % BigUint::from(2u8)) == BigUint::one())
            }
        }
    };
    (if up { lower + BigUint::one() } else { lower }) * BigUint::from(increment)
}

/// What `ToRawPrecision`/`ToRawFixed` answer.
#[derive(Clone, Debug)]
pub(in crate::intl) struct RawFormat {
    /// The digits to show, with a `.` when there is a fraction.
    pub text: String,
    /// The rounded value.
    pub rounded: Decimal,
    /// How many integer digits `text` has.
    pub integer_digits: usize,
    /// The power of ten rounding happened at.
    pub magnitude: i32,
}

/// Drops up to `cut` trailing zeros of a fraction, and a bare trailing `.`.
fn trim_fraction(mut text: String, mut cut: i32) -> String {
    if text.contains('.') {
        while cut > 0 && text.ends_with('0') {
            text.pop();
            cut -= 1;
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    text
}

/// `ToRawPrecision(x, minPrecision, maxPrecision, unsignedRoundingMode)`.
fn to_raw_precision(x: &Decimal, min: i32, max: i32, mode: Unsigned) -> RawFormat {
    let p = max;
    let (digits, e, rounded) = if x.is_zero() {
        (
            "0".repeat(usize::try_from(p).unwrap_or(1)),
            0,
            Decimal::zero(),
        )
    } else {
        let mut e = x.magnitude();
        let mut n = round_to(x, e - p + 1, 1, mode);
        if n == BigUint::from(10u8).pow(u32::try_from(p).unwrap_or(0)) {
            n /= BigUint::from(10u8);
            e += 1;
        }
        let rounded = Decimal {
            digits: n.clone(),
            exponent: e - p + 1,
        };
        (n.to_string(), e, rounded)
    };
    let (text, integer_digits) = if e >= p - 1 {
        let zeros = "0".repeat(usize::try_from(e - p + 1).unwrap_or(0));
        (
            format!("{digits}{zeros}"),
            usize::try_from(e + 1).unwrap_or(1),
        )
    } else if e >= 0 {
        let split = usize::try_from(e + 1).unwrap_or(1);
        (format!("{}.{}", &digits[..split], &digits[split..]), split)
    } else {
        let zeros = "0".repeat(usize::try_from(-(e + 1)).unwrap_or(0));
        (format!("0.{zeros}{digits}"), 1)
    };
    RawFormat {
        text: trim_fraction(text, max - min),
        rounded,
        integer_digits,
        magnitude: e - p + 1,
    }
}

/// `ToRawFixed(x, minFraction, maxFraction, roundingIncrement, unsignedRoundingMode)`.
fn to_raw_fixed(x: &Decimal, min: i32, max: i32, increment: u32, mode: Unsigned) -> RawFormat {
    let f = max;
    let n = round_to(x, -f, increment, mode);
    let rounded = Decimal {
        digits: n.clone(),
        exponent: -f,
    };
    let mut m = if n.is_zero() {
        "0".to_owned()
    } else {
        n.to_string()
    };
    let integer_digits;
    if f != 0 {
        let fraction = usize::try_from(f).unwrap_or(0);
        let mut k = m.len();
        if k <= fraction {
            m = format!("{}{m}", "0".repeat(fraction + 1 - k));
            k = fraction + 1;
        }
        let (a, b) = m.split_at(k - fraction);
        integer_digits = a.len();
        m = format!("{a}.{b}");
    } else {
        integer_digits = m.len();
    }
    RawFormat {
        text: trim_fraction(m, max - min),
        rounded,
        integer_digits,
        magnitude: -f,
    }
}

// ---- digit options --------------------------------------------------------------------------------

/// How a formatter rounds: `[[RoundingType]]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::intl) enum RoundingType {
    FractionDigits,
    SignificantDigits,
    MorePrecision,
    LessPrecision,
}

/// The digit options `SetNumberFormatDigitOptions` resolves, shared with `Intl.PluralRules`.
#[derive(Clone, Debug)]
pub(in crate::intl) struct DigitOptions {
    pub minimum_integer: i32,
    pub minimum_fraction: i32,
    pub maximum_fraction: i32,
    pub minimum_significant: i32,
    pub maximum_significant: i32,
    pub rounding_type: RoundingType,
    pub computed_priority: &'static str,
    pub increment: u32,
    pub mode: RoundingMode,
    pub strip_if_integer: bool,
}

/// `SetNumberFormatDigitOptions(intlObj, options, mnfdDefault, mxfdDefault, notation)`.
pub(in crate::intl) fn digit_options(
    options: Option<u64>,
    mut fraction_min_default: i32,
    fraction_max_default: i32,
    compact: bool,
) -> Result<DigitOptions, u64> {
    let minimum_integer =
        number_option(options, "minimumIntegerDigits", 1, 21, Some(1))?.unwrap_or(1);
    let read = |name: &str| match options {
        Some(options) => get(options, name),
        None => Ok(undefined()),
    };
    let mnfd = read("minimumFractionDigits")?;
    let mxfd = read("maximumFractionDigits")?;
    let mnsd = read("minimumSignificantDigits")?;
    let mxsd = read("maximumSignificantDigits")?;
    with_rooted(&[mnfd, mxfd, mnsd, mxsd], || {
        let increment = number_option(options, "roundingIncrement", 1, 5000, Some(1))?.unwrap_or(1);
        if ![
            1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
        ]
        .contains(&increment)
        {
            return Err(range_error("roundingIncrement is not an allowed value"));
        }
        let mode = string_option(options, "roundingMode", &ROUNDING_MODES, Some("halfExpand"))?
            .map_or(RoundingMode::HalfExpand, |mode| RoundingMode::parse(&mode));
        let priority = string_option(
            options,
            "roundingPriority",
            &["auto", "morePrecision", "lessPrecision"],
            Some("auto"),
        )?
        .unwrap_or_default();
        let trailing = string_option(
            options,
            "trailingZeroDisplay",
            &["auto", "stripIfInteger"],
            Some("auto"),
        )?
        .unwrap_or_default();
        let mut fraction_max_default = fraction_max_default;
        if increment != 1 {
            fraction_max_default = fraction_min_default;
        }
        let has_sd = !is_undefined(mnsd) || !is_undefined(mxsd);
        let has_fd = !is_undefined(mnfd) || !is_undefined(mxfd);
        let mut need_sd = true;
        let mut need_fd = true;
        if priority == "auto" {
            need_sd = has_sd;
            if need_sd || (!has_fd && compact) {
                need_fd = false;
            }
        }
        let mut result = DigitOptions {
            minimum_integer,
            minimum_fraction: 0,
            maximum_fraction: 0,
            minimum_significant: 1,
            maximum_significant: 21,
            rounding_type: RoundingType::FractionDigits,
            computed_priority: "auto",
            increment: u32::try_from(increment).unwrap_or(1),
            mode,
            strip_if_integer: trailing == "stripIfInteger",
        };
        if need_sd && has_sd {
            let min = default_number_option(mnsd, 1, 21, Some(1), "minimumSignificantDigits")?
                .unwrap_or(1);
            let max = default_number_option(mxsd, min, 21, Some(21), "maximumSignificantDigits")?
                .unwrap_or(21);
            result.minimum_significant = min;
            result.maximum_significant = max;
        }
        if need_fd {
            if has_fd {
                let min = default_number_option(mnfd, 0, 100, None, "minimumFractionDigits")?;
                let max = default_number_option(mxfd, 0, 100, None, "maximumFractionDigits")?;
                let (min, max) = match (min, max) {
                    (None, Some(max)) => (fraction_min_default.min(max), max),
                    (Some(min), None) => (min, fraction_max_default.max(min)),
                    (Some(min), Some(max)) if min > max => {
                        return Err(range_error(
                            "minimumFractionDigits is greater than maximumFractionDigits",
                        ));
                    }
                    (Some(min), Some(max)) => (min, max),
                    (None, None) => (fraction_min_default, fraction_max_default),
                };
                result.minimum_fraction = min;
                result.maximum_fraction = max;
            } else {
                fraction_min_default = fraction_min_default.min(fraction_max_default);
                result.minimum_fraction = fraction_min_default;
                result.maximum_fraction = fraction_max_default;
            }
        }
        if !need_sd && !need_fd {
            result.minimum_fraction = 0;
            result.maximum_fraction = 0;
            result.minimum_significant = 1;
            result.maximum_significant = 2;
            result.rounding_type = RoundingType::MorePrecision;
            result.computed_priority = "morePrecision";
        } else if priority == "auto" {
            result.rounding_type = if has_sd {
                RoundingType::SignificantDigits
            } else {
                RoundingType::FractionDigits
            };
        } else if priority == "morePrecision" {
            result.rounding_type = RoundingType::MorePrecision;
            result.computed_priority = "morePrecision";
        } else {
            result.rounding_type = RoundingType::LessPrecision;
            result.computed_priority = "lessPrecision";
        }
        if increment != 1 {
            if result.rounding_type != RoundingType::FractionDigits {
                return Err(type_error(
                    "roundingIncrement needs fraction-digit rounding",
                ));
            }
            if result.maximum_fraction != result.minimum_fraction {
                return Err(range_error(
                    "roundingIncrement needs equal minimum and maximum fraction digits",
                ));
            }
        }
        Ok(result)
    })
}

/// `FormatNumericToString(intlObject, x)` for a non-negative `x`, with the sign that decides the
/// rounding direction.
pub(in crate::intl) fn format_numeric(
    options: &DigitOptions,
    negative: bool,
    x: &Decimal,
) -> RawFormat {
    let mode = unsigned_mode(options.mode, negative);
    let significant = || {
        to_raw_precision(
            x,
            options.minimum_significant,
            options.maximum_significant,
            mode,
        )
    };
    let fixed = || {
        to_raw_fixed(
            x,
            options.minimum_fraction,
            options.maximum_fraction,
            options.increment,
            mode,
        )
    };
    let mut result = match options.rounding_type {
        RoundingType::SignificantDigits => significant(),
        RoundingType::FractionDigits => fixed(),
        RoundingType::MorePrecision | RoundingType::LessPrecision => {
            let s = significant();
            let f = fixed();
            let s_more_precise = s.magnitude <= f.magnitude;
            if (options.rounding_type == RoundingType::MorePrecision) == s_more_precise {
                s
            } else {
                f
            }
        }
    };
    if options.strip_if_integer
        && (result.rounded.is_zero() || result.rounded.plain().find('.').is_none())
        && let Some(position) = result.text.find('.')
    {
        result.text.truncate(position);
    }
    let minimum = usize::try_from(options.minimum_integer).unwrap_or(1);
    if result.integer_digits < minimum {
        let pad = "0".repeat(minimum - result.integer_digits);
        result.text = format!("{pad}{}", result.text);
        result.integer_digits = minimum;
    }
    result
}

// ---- Intl.NumberFormat ----------------------------------------------------------------------------

/// `[[Style]]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::intl) enum Style {
    Decimal,
    Percent,
    Currency,
    Unit,
}

/// `[[Notation]]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::intl) enum Notation {
    Standard,
    Scientific,
    Engineering,
    Compact,
}

/// An `Intl.NumberFormat`'s internal slots.
#[derive(Clone, Debug)]
pub(in crate::intl) struct NumberFormatRecord {
    pub locale: String,
    pub data_locale: String,
    pub numbering_system: String,
    pub style: Style,
    pub currency: Option<String>,
    pub currency_display: String,
    pub currency_sign: String,
    pub unit: Option<String>,
    pub unit_display: String,
    pub digits: DigitOptions,
    pub notation: Notation,
    pub compact_display: String,
    /// `"always"`, `"auto"`, `"min2"`, or `None` for `false`.
    pub use_grouping: Option<String>,
    pub sign_display: String,
}

/// An `Intl.PluralRules`'s internal slots.
pub(in crate::intl) struct PluralRulesRecord {
    pub locale: String,
    pub ordinal: bool,
    pub digits: DigitOptions,
    pub notation: Notation,
    pub compact_display: Option<String>,
}

/// Builds `Intl.NumberFormat` and `Intl.PluralRules`.
pub(super) fn install(builder: &Builder<'_>, intl: GcRef) {
    let (_, prototype) = builder.constructor(
        intl,
        "NumberFormat",
        N::NumberFormat,
        0,
        Some(N::NumberFormat_supportedLocalesOf),
    );
    builder.getter(prototype, "format", N::NumberFormat_format);
    builder.method(prototype, "formatToParts", N::NumberFormat_formatToParts, 1);
    builder.method(prototype, "formatRange", N::NumberFormat_formatRange, 2);
    builder.method(
        prototype,
        "formatRangeToParts",
        N::NumberFormat_formatRangeToParts,
        2,
    );
    builder.method(
        prototype,
        "resolvedOptions",
        N::NumberFormat_resolvedOptions,
        0,
    );
    let (_, prototype) = builder.constructor(
        intl,
        "PluralRules",
        N::PluralRules,
        0,
        Some(N::PluralRules_supportedLocalesOf),
    );
    builder.method(prototype, "select", N::PluralRules_select, 1);
    builder.method(prototype, "selectRange", N::PluralRules_selectRange, 2);
    builder.method(
        prototype,
        "resolvedOptions",
        N::PluralRules_resolvedOptions,
        0,
    );
}

/// Whether `code` is a well-formed currency code (three ASCII letters).
fn is_well_formed_currency(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Whether `unit` is a well-formed unit identifier: a sanctioned unit, or two joined by `-per-`.
pub(in crate::intl) fn is_well_formed_unit(unit: &str) -> bool {
    if locale::SIMPLE_UNITS.contains(&unit) {
        return true;
    }
    unit.split_once("-per-")
        .is_some_and(|(numerator, denominator)| {
            locale::SIMPLE_UNITS.contains(&numerator) && locale::SIMPLE_UNITS.contains(&denominator)
        })
}

/// ISO 4217 minor units, for the currencies that do not have two.
pub(in crate::intl) fn currency_digits(code: &str) -> i32 {
    match code {
        "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "JPY" | "KMF" | "KRW" | "PYG" | "RWF" | "UGX"
        | "UYI" | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        "CLF" | "UYW" => 4,
        _ => 2,
    }
}

/// The `nu` values a locale supports: the numbering systems with simple digit mappings.
fn supports_numbering(value: &str) -> bool {
    locale::NUMBERING_SYSTEMS.contains(&value)
}

/// `InitializeNumberFormat(numberFormat, locales, options)`.
fn initialize_number_format(locales: u64, options: u64) -> Result<NumberFormatRecord, u64> {
    let requested = canonicalize_locale_list(locales)?;
    let options = coerce_options(options)?;
    let roots: Vec<u64> = options.into_iter().collect();
    with_rooted(&roots, || {
        matcher_option(options)?;
        let numbering = string_option(options, "numberingSystem", &[], None)?;
        if numbering.as_deref().is_some_and(|n| !is_type_sequence(n)) {
            return Err(range_error("numberingSystem is invalid"));
        }
        let resolved = resolve_locale(
            &requested,
            &[("nu", numbering.map(|n| n.to_ascii_lowercase()))],
            &|_, _, value| supports_numbering(value),
            &|locale, _| Some(icu::default_numbering_system(locale).to_owned()),
        );
        let numbering_system = resolved.keywords[0]
            .clone()
            .unwrap_or_else(|| "latn".to_owned());
        // SetNumberFormatUnitOptions.
        let style = string_option(
            options,
            "style",
            &["decimal", "percent", "currency", "unit"],
            Some("decimal"),
        )?
        .unwrap_or_default();
        let style = match style.as_str() {
            "percent" => Style::Percent,
            "currency" => Style::Currency,
            "unit" => Style::Unit,
            _ => Style::Decimal,
        };
        let currency = string_option(options, "currency", &[], None)?;
        match &currency {
            None if style == Style::Currency => {
                return Err(type_error("currency style needs a currency"));
            }
            Some(code) if !is_well_formed_currency(code) => {
                return Err(range_error("the currency code is invalid"));
            }
            _ => {}
        }
        let currency_display = string_option(
            options,
            "currencyDisplay",
            &["code", "symbol", "narrowSymbol", "name"],
            Some("symbol"),
        )?
        .unwrap_or_default();
        let currency_sign = string_option(
            options,
            "currencySign",
            &["standard", "accounting"],
            Some("standard"),
        )?
        .unwrap_or_default();
        let unit = string_option(options, "unit", &[], None)?;
        match &unit {
            None if style == Style::Unit => {
                return Err(type_error("unit style needs a unit"));
            }
            Some(unit) if !is_well_formed_unit(unit) => {
                return Err(range_error("the unit is invalid"));
            }
            _ => {}
        }
        let unit_display = string_option(
            options,
            "unitDisplay",
            &["short", "narrow", "long"],
            Some("short"),
        )?
        .unwrap_or_default();
        let notation = string_option(
            options,
            "notation",
            &["standard", "scientific", "engineering", "compact"],
            Some("standard"),
        )?
        .unwrap_or_default();
        let notation = match notation.as_str() {
            "scientific" => Notation::Scientific,
            "engineering" => Notation::Engineering,
            "compact" => Notation::Compact,
            _ => Notation::Standard,
        };
        let currency = currency.map(|code| code.to_ascii_uppercase());
        let (fraction_min, fraction_max) = match (style, &currency) {
            (Style::Currency, Some(code)) if notation == Notation::Standard => {
                let digits = currency_digits(code);
                (digits, digits)
            }
            (Style::Percent, _) => (0, 0),
            _ => (0, 3),
        };
        let digits = digit_options(
            options,
            fraction_min,
            fraction_max,
            notation == Notation::Compact,
        )?;
        let compact_display =
            string_option(options, "compactDisplay", &["short", "long"], Some("short"))?
                .unwrap_or_default();
        let default_grouping = if notation == Notation::Compact {
            "min2"
        } else {
            "auto"
        };
        let use_grouping = grouping_option(options, default_grouping)?;
        let sign_display = string_option(
            options,
            "signDisplay",
            &["auto", "never", "always", "exceptZero", "negative"],
            Some("auto"),
        )?
        .unwrap_or_default();
        Ok(NumberFormatRecord {
            locale: resolved.locale,
            data_locale: resolved.data_locale,
            numbering_system,
            style,
            currency: (style == Style::Currency).then_some(currency).flatten(),
            currency_display,
            currency_sign,
            unit: (style == Style::Unit).then_some(unit).flatten(),
            unit_display,
            digits,
            notation,
            compact_display,
            use_grouping,
            sign_display,
        })
    })
}

/// `GetBooleanOrStringNumberFormatOption(options, "useGrouping", …, fallback)`.
fn grouping_option(options: Option<u64>, fallback: &str) -> Result<Option<String>, u64> {
    let Some(options) = options else {
        return Ok(Some(fallback.to_owned()));
    };
    let value = get(options, "useGrouping")?;
    if is_undefined(value) {
        return Ok(Some(fallback.to_owned()));
    }
    if Value::from_bits(value).as_boolean() == Some(true) {
        return Ok(Some("always".to_owned()));
    }
    if !to_boolean(value) {
        return Ok(None);
    }
    let text = string_of(value)?;
    if text == "true" || text == "false" {
        return Ok(Some(fallback.to_owned()));
    }
    if !["min2", "auto", "always"].contains(&text.as_str()) {
        return Err(range_error("useGrouping is invalid"));
    }
    Ok(Some(text))
}

/// The `Intl.NumberFormat` slots of `value`.
fn number_format_of(value: u64) -> Option<Rc<NumberFormatRecord>> {
    match slots_of(value) {
        Some(Slots::NumberFormat(record)) => Some(record),
        _ => None,
    }
}

/// `UnwrapNumberFormat(nf)`, with the legacy `Intl.NumberFormat.call(Object.create(…))`
/// fallback through `[[FallbackSymbol]]` not supported.
fn this_number_format(value: u64) -> Result<Rc<NumberFormatRecord>, u64> {
    this_number_format_unwrapped(value).map(|(record, _)| record)
}

/// [`this_number_format`] with the object holding the slots.
fn this_number_format_unwrapped(value: u64) -> Result<(Rc<NumberFormatRecord>, u64), u64> {
    let unwrapped = legacy_unwrap(value, "NumberFormat");
    if Value::from_bits(unwrapped).is_exception() {
        return Err(unwrapped);
    }
    number_format_of(unwrapped)
        .map(|record| (record, unwrapped))
        .ok_or_else(|| type_error("this is not an Intl.NumberFormat"))
}

/// `new Intl.NumberFormat(locales, options)` / `Intl.NumberFormat(…)`.
pub(super) extern "C" fn construct_number_format(
    _closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    with_rooted(&[this_value, args[0], args[1]], || {
        let object = constructed(this_value, new_target, "NumberFormat");
        with_rooted(&[object], || {
            done(initialize_number_format(args[0], args[1]).map(|record| {
                set_slots(object, Slots::NumberFormat(Rc::new(record)));
                legacy_chain(this_value, new_target, "NumberFormat", object)
            }))
        })
    })
}

/// `Intl.NumberFormat.supportedLocalesOf`.
pub(super) extern "C" fn number_format_supported(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    supported_locales(args[0], args[1])
}

/// `get Intl.NumberFormat.prototype.format`.
pub(super) extern "C" fn format_getter(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    match this_number_format_unwrapped(this_value) {
        Ok((_, unwrapped)) => bound_function(unwrapped, N::NumberFormat_bound, 1),
        Err(thrown) => thrown,
    }
}

/// The function `format` answers: formats its argument with the bound formatter.
pub(super) extern "C" fn bound_format(
    closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let value = arguments(argc, argv, 1)[0];
    let target = bound_target(closure);
    let Some(record) = number_format_of(target) else {
        return type_error("not an Intl.NumberFormat");
    };
    with_rooted(&[value], || {
        done(to_intl_mathematical_value(value).map(|x| {
            let parts = partition_number(&record, &x);
            string(&join_parts(&parts))
        }))
    })
}

/// `Intl.NumberFormat.prototype.formatToParts(value)`.
pub(super) extern "C" fn format_to_parts(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let value = arguments(argc, argv, 1)[0];
    let record = match this_number_format(this_value) {
        Ok(record) => record,
        Err(thrown) => return thrown,
    };
    with_rooted(&[value], || {
        done(to_intl_mathematical_value(value).map(|x| {
            let parts = partition_number(&record, &x);
            parts_array(&parts, None)
        }))
    })
}

/// One part of a formatted value: its type and its text.
pub(in crate::intl) type Part = (&'static str, String);

/// The concatenated text of `parts`.
pub(in crate::intl) fn join_parts(parts: &[Part]) -> String {
    parts.iter().map(|(_, text)| text.as_str()).collect()
}

/// An array of `{ type, value }` (and `source`, when given per part) objects.
pub(in crate::intl) fn parts_array(parts: &[Part], sources: Option<&[&'static str]>) -> u64 {
    let array = new_array();
    with_rooted(&[array], || {
        for (index, (kind, text)) in parts.iter().enumerate() {
            let object = new_object();
            with_rooted(&[object], || {
                put_string(object, "type", kind);
                put_string(object, "value", text);
                if let Some(source) = sources.and_then(|sources| sources.get(index)) {
                    put_string(object, "source", source);
                }
                set_index(array, index, object);
            });
        }
        array
    })
}

/// Whether the formatted value shows a sign, and which: `Some(true)` minus, `Some(false)` plus.
fn sign_of(display: &str, negative: bool, zero: bool, nan: bool) -> Option<bool> {
    match display {
        "never" => None,
        "always" => Some(negative && !nan),
        "exceptZero" => {
            if zero || nan {
                None
            } else {
                Some(negative)
            }
        }
        "negative" => (negative && !zero && !nan).then_some(true),
        _ => (negative && !nan).then_some(true),
    }
}

/// `PartitionNumberPattern(numberFormat, x)`.
pub(in crate::intl) fn partition_number(record: &NumberFormatRecord, x: &Numeric) -> Vec<Part> {
    let symbols = icu::number_symbols(&record.data_locale, &record.numbering_system);
    let (negative, mut number_parts, exponent, zero, nan) = match x {
        Numeric::NaN => (false, vec![("nan", symbols.nan.clone())], None, false, true),
        Numeric::Infinity(negative) => (
            *negative,
            vec![("infinity", symbols.infinity.clone())],
            None,
            false,
            false,
        ),
        Numeric::Finite(negative, value) => {
            let value = if record.style == Style::Percent {
                value.shifted(2)
            } else {
                value.clone()
            };
            let (exponent, raw) = scale_and_round(record, *negative, &value);
            let zero = raw.rounded.is_zero();
            let grouping = record.use_grouping.as_deref();
            let parts = icu::digit_parts(
                &record.data_locale,
                &record.numbering_system,
                &raw.text,
                grouping,
                &symbols,
            );
            (*negative, parts, exponent, zero, false)
        }
    };
    let sign = sign_of(&record.sign_display, negative, zero, nan);
    // Exponent and compact suffixes stay with the number.
    if let Some(exponent) = exponent {
        match record.notation {
            Notation::Scientific | Notation::Engineering => {
                number_parts.push(("exponentSeparator", symbols.exponent.clone()));
                if exponent < 0 {
                    number_parts.push(("exponentMinusSign", symbols.minus.clone()));
                }
                let digits = icu::transliterate_digits(
                    &exponent.unsigned_abs().to_string(),
                    &record.numbering_system,
                );
                number_parts.push(("exponentInteger", digits));
            }
            Notation::Compact => {
                let affix = icu::compact_affix(
                    &record.data_locale,
                    record.compact_display == "long",
                    exponent,
                    &join_parts(&number_parts),
                );
                if let Some((before, text)) = affix {
                    if before {
                        number_parts.insert(0, ("compact", text));
                    } else {
                        let (literal, compact) = split_leading_space(&text);
                        if !literal.is_empty() {
                            number_parts.push(("literal", literal));
                        }
                        number_parts.push(("compact", compact));
                    }
                }
            }
            Notation::Standard => {}
        }
    }
    icu::apply_pattern(record, &symbols, sign, number_parts, x)
}

/// Splits a compact suffix into its leading space (a literal) and the rest.
fn split_leading_space(text: &str) -> (String, String) {
    let trimmed = text.trim_start_matches([' ', '\u{a0}', '\u{202f}']);
    (
        text[..text.len() - trimmed.len()].to_owned(),
        trimmed.to_owned(),
    )
}

/// The exponent (for scientific, engineering and compact notation) and the rounded digits.
fn scale_and_round(
    record: &NumberFormatRecord,
    negative: bool,
    value: &Decimal,
) -> (Option<i32>, RawFormat) {
    if record.notation == Notation::Standard {
        return (None, format_numeric(&record.digits, negative, value));
    }
    if value.is_zero() {
        return (Some(0), format_numeric(&record.digits, negative, value));
    }
    let magnitude = value.magnitude();
    let mut exponent = exponent_for_magnitude(record, magnitude);
    let mut raw = format_numeric(&record.digits, negative, &value.shifted(-exponent));
    if !raw.rounded.is_zero() {
        let new_magnitude = raw.rounded.magnitude();
        if new_magnitude != magnitude - exponent {
            exponent = exponent_for_magnitude(record, magnitude + 1);
            raw = format_numeric(&record.digits, negative, &value.shifted(-exponent));
        }
    }
    (Some(exponent), raw)
}

/// `ComputeExponentForMagnitude(numberFormat, magnitude)`.
fn exponent_for_magnitude(record: &NumberFormatRecord, magnitude: i32) -> i32 {
    match record.notation {
        Notation::Scientific => magnitude,
        Notation::Engineering => magnitude.div_euclid(3) * 3,
        Notation::Compact => icu::compact_exponent(
            &record.data_locale,
            record.compact_display == "long",
            magnitude,
        ),
        Notation::Standard => 0,
    }
}

/// `Intl.NumberFormat.prototype.formatRange(start, end)`.
pub(super) extern "C" fn format_range(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    with_rooted(&[args[0], args[1]], || {
        done(
            range_parts(this_value, args[0], args[1]).map(|(parts, _)| string(&join_parts(&parts))),
        )
    })
}

/// `Intl.NumberFormat.prototype.formatRangeToParts(start, end)`.
pub(super) extern "C" fn format_range_to_parts(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    with_rooted(&[args[0], args[1]], || {
        done(
            range_parts(this_value, args[0], args[1])
                .map(|(parts, sources)| parts_array(&parts, Some(&sources))),
        )
    })
}

/// `PartitionNumberRangePattern(numberFormat, x, y)` with each part's source.
fn range_parts(
    this_value: u64,
    start: u64,
    end: u64,
) -> Result<(Vec<Part>, Vec<&'static str>), u64> {
    let record = this_number_format(this_value)?;
    if is_undefined(start) || is_undefined(end) {
        return Err(type_error("formatRange needs a start and an end"));
    }
    let x = to_intl_mathematical_value(start)?;
    let y = to_intl_mathematical_value(end)?;
    if matches!(x, Numeric::NaN) || matches!(y, Numeric::NaN) {
        return Err(range_error("formatRange cannot format NaN"));
    }
    let x_parts = partition_number(&record, &x);
    let y_parts = partition_number(&record, &y);
    if join_parts(&x_parts) == join_parts(&y_parts) {
        let mut parts = Vec::with_capacity(x_parts.len() + 1);
        let insert = x_parts
            .iter()
            .position(|(kind, _)| !matches!(*kind, "plusSign" | "minusSign"))
            .unwrap_or(0);
        for (index, part) in x_parts.into_iter().enumerate() {
            if index == insert {
                parts.push(("approximatelySign", "~".to_owned()));
            }
            parts.push(part);
        }
        let sources = vec!["shared"; parts.len()];
        return Ok((parts, sources));
    }
    Ok(collapse_range(&record.data_locale, x_parts, y_parts))
}

/// The parts of a number that are the number itself rather than an affix around it.
fn is_number_core(kind: &str) -> bool {
    matches!(
        kind,
        "integer"
            | "group"
            | "decimal"
            | "fraction"
            | "exponentSeparator"
            | "exponentMinusSign"
            | "exponentInteger"
            | "compact"
            | "nan"
            | "infinity"
    )
}

/// `FormatNumericRange`'s collapsing, as ICU's `auto` collapse does it: when both ends carry the
/// same affixes (sign, currency, percent, unit) and they are more than one code point, they are
/// shown once around the two numbers (`+$2.90–3.10`, `3 - 5 €`); a one-code-point affix is
/// repeated (`$3 – $5`). The locale's range pattern joins them, with spaces added around a bare
/// dash when anything is repeated.
fn collapse_range(locale: &str, x: Vec<Part>, y: Vec<Part>) -> (Vec<Part>, Vec<&'static str>) {
    let split = |parts: &[Part]| {
        let first = parts.iter().position(|(kind, _)| is_number_core(kind));
        let last = parts.iter().rposition(|(kind, _)| is_number_core(kind));
        match (first, last) {
            (Some(first), Some(last)) => (first, last + 1),
            _ => (0, parts.len()),
        }
    };
    let (x_start, x_end) = split(&x);
    let (y_start, y_end) = split(&y);
    let affix_text = |parts: &[Part]| join_parts(parts);
    let same_affixes = x[..x_start] == y[..y_start] && x[x_end..] == y[y_end..];
    let affix_length =
        affix_text(&x[..x_start]).chars().count() + affix_text(&x[x_end..]).chars().count();
    let collapse = same_affixes && affix_length > 1;
    let repeated = (!collapse && affix_length > 0)
        || x.iter()
            .chain(&y)
            .any(|(kind, _)| matches!(*kind, "compact" | "exponentSeparator"));
    let mut separator = icu::number_range_separator(locale).to_owned();
    if repeated && !separator.starts_with(char::is_whitespace) {
        separator = format!(" {separator} ");
    }
    let mut parts = Vec::new();
    let mut sources = Vec::new();
    let mut push = |part: &Part, source: &'static str| {
        parts.push(part.clone());
        sources.push(source);
    };
    if collapse {
        x[..x_start].iter().for_each(|part| push(part, "shared"));
        x[x_start..x_end]
            .iter()
            .for_each(|part| push(part, "startRange"));
        push(&("literal", separator), "shared");
        y[y_start..y_end]
            .iter()
            .for_each(|part| push(part, "endRange"));
        x[x_end..].iter().for_each(|part| push(part, "shared"));
    } else {
        x.iter().for_each(|part| push(part, "startRange"));
        push(&("literal", separator), "shared");
        y.iter().for_each(|part| push(part, "endRange"));
    }
    (parts, sources)
}

/// `Intl.NumberFormat.prototype.resolvedOptions()`.
pub(super) extern "C" fn number_format_resolved(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let record = match this_number_format(this_value) {
        Ok(record) => record,
        Err(thrown) => return thrown,
    };
    let object = new_object();
    with_rooted(&[object], || {
        put_string(object, "locale", &record.locale);
        put_string(object, "numberingSystem", &record.numbering_system);
        let style = match record.style {
            Style::Decimal => "decimal",
            Style::Percent => "percent",
            Style::Currency => "currency",
            Style::Unit => "unit",
        };
        put_string(object, "style", style);
        if let Some(currency) = &record.currency {
            put_string(object, "currency", currency);
            put_string(object, "currencyDisplay", &record.currency_display);
            put_string(object, "currencySign", &record.currency_sign);
        }
        if let Some(unit) = &record.unit {
            put_string(object, "unit", unit);
            put_string(object, "unitDisplay", &record.unit_display);
        }
        put_digit_options(object, &record.digits, true);
        let grouping = record
            .use_grouping
            .as_ref()
            .map_or(Value::FALSE.to_bits(), |grouping| string(grouping));
        put(object, "useGrouping", grouping);
        let notation = match record.notation {
            Notation::Standard => "standard",
            Notation::Scientific => "scientific",
            Notation::Engineering => "engineering",
            Notation::Compact => "compact",
        };
        put_string(object, "notation", notation);
        if record.notation == Notation::Compact {
            put_string(object, "compactDisplay", &record.compact_display);
        }
        put_string(object, "signDisplay", &record.sign_display);
        put_rounding_options(object, &record.digits);
        object
    })
}

/// The digit options of a resolved-options object.
fn put_digit_options(object: u64, digits: &DigitOptions, integer: bool) {
    if integer {
        put(
            object,
            "minimumIntegerDigits",
            number(f64::from(digits.minimum_integer)),
        );
    }
    if digits.rounding_type != RoundingType::SignificantDigits {
        put(
            object,
            "minimumFractionDigits",
            number(f64::from(digits.minimum_fraction)),
        );
        put(
            object,
            "maximumFractionDigits",
            number(f64::from(digits.maximum_fraction)),
        );
    }
    if digits.rounding_type != RoundingType::FractionDigits {
        put(
            object,
            "minimumSignificantDigits",
            number(f64::from(digits.minimum_significant)),
        );
        put(
            object,
            "maximumSignificantDigits",
            number(f64::from(digits.maximum_significant)),
        );
    }
}

/// The rounding options of a resolved-options object.
fn put_rounding_options(object: u64, digits: &DigitOptions) {
    put(
        object,
        "roundingIncrement",
        number(f64::from(digits.increment)),
    );
    put_string(object, "roundingMode", digits.mode.name());
    put_string(object, "roundingPriority", digits.computed_priority);
    put_string(
        object,
        "trailingZeroDisplay",
        if digits.strip_if_integer {
            "stripIfInteger"
        } else {
            "auto"
        },
    );
}

/// `Number.prototype.toLocaleString(locales, options)`.
pub(super) extern "C" fn number_to_locale_string(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    let value = match require_number(this_value) {
        Ok(value) => value,
        Err(thrown) => return thrown,
    };
    with_rooted(&[args[0], args[1]], || {
        done(initialize_number_format(args[0], args[1]).map(|record| {
            let parts = partition_number(&record, &Numeric::from_f64(value));
            string(&join_parts(&parts))
        }))
    })
}

/// `BigInt.prototype.toLocaleString(locales, options)`.
pub(super) extern "C" fn bigint_to_locale_string(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    let value = match require_bigint(this_value) {
        Ok(value) => value,
        Err(thrown) => return thrown,
    };
    with_rooted(&[args[0], args[1]], || {
        done((|| {
            let record = initialize_number_format(args[0], args[1])?;
            let x = Numeric::Finite(
                value.sign() == num_bigint::Sign::Minus,
                Decimal {
                    digits: value.magnitude().clone(),
                    exponent: 0,
                },
            );
            Ok(string(&join_parts(&partition_number(&record, &x))))
        })())
    })
}

// ---- Intl.PluralRules -----------------------------------------------------------------------------

/// The `Intl.PluralRules` slots of `value`.
fn this_plural_rules(value: u64) -> Result<Rc<PluralRulesRecord>, u64> {
    match slots_of(value) {
        Some(Slots::PluralRules(record)) => Ok(record),
        _ => Err(type_error("this is not an Intl.PluralRules")),
    }
}

/// `new Intl.PluralRules(locales, options)`.
pub(super) extern "C" fn construct_plural_rules(
    _closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    if is_undefined(new_target) {
        return type_error("Intl.PluralRules must be called with new");
    }
    let args = arguments(argc, argv, 2);
    with_rooted(&[this_value, args[0], args[1]], || {
        let object = constructed(this_value, new_target, "PluralRules");
        with_rooted(&[object], || {
            done((|| {
                let requested = canonicalize_locale_list(args[0])?;
                let options = coerce_options(args[1])?;
                let roots: Vec<u64> = options.into_iter().collect();
                with_rooted(&roots, || {
                    matcher_option(options)?;
                    let kind =
                        string_option(options, "type", &["cardinal", "ordinal"], Some("cardinal"))?
                            .unwrap_or_default();
                    let notation = string_option(
                        options,
                        "notation",
                        &["standard", "scientific", "engineering", "compact"],
                        Some("standard"),
                    )?
                    .unwrap_or_default();
                    let notation = match notation.as_str() {
                        "scientific" => Notation::Scientific,
                        "engineering" => Notation::Engineering,
                        "compact" => Notation::Compact,
                        _ => Notation::Standard,
                    };
                    let compact_display = string_option(
                        options,
                        "compactDisplay",
                        &["short", "long"],
                        Some("short"),
                    )?;
                    let digits = digit_options(options, 0, 3, notation == Notation::Compact)?;
                    let resolved = resolve_locale(&requested, &[], &|_, _, _| false, &|_, _| None);
                    set_slots(
                        object,
                        Slots::PluralRules(Rc::new(PluralRulesRecord {
                            locale: resolved.locale,
                            ordinal: kind == "ordinal",
                            digits,
                            notation,
                            compact_display: (notation == Notation::Compact)
                                .then_some(compact_display)
                                .flatten(),
                        })),
                    );
                    Ok(object)
                })
            })())
        })
    })
}

/// `Intl.PluralRules.supportedLocalesOf`.
pub(super) extern "C" fn plural_rules_supported(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    supported_locales(args[0], args[1])
}

/// `ResolvePlural(pluralRules, n)`: the category of `n`, and the digits it would be shown with.
///
/// `n` is an Intl mathematical value (`ToIntlMathematicalValue`'s answer), not a Number, so a
/// BigInt is chosen for by its value and a string by every digit it was written with:
/// `"1.0000000000000001"` under `roundingMode: "ceil"` is shown, and chosen for, as `2`.
/// `NaN` and `±∞` are `"other"`; their text only needs to tell them apart from a finite value.
fn resolve_plural(record: &PluralRulesRecord, n: &Numeric) -> (&'static str, String) {
    let (negative, value) = match n {
        Numeric::Finite(negative, value) => (*negative, value),
        Numeric::Infinity(negative) => {
            return ("other", if *negative { "-∞" } else { "∞" }.to_owned());
        }
        Numeric::NaN => return ("other", "NaN".to_owned()),
    };
    // The number is formatted as `Intl.NumberFormat` with the same notation would show it, so a
    // compact `1.5 M` is chosen for as `1.5c6` (CLDR's compact exponent operand).
    let mut format = plain_record(&record.locale, "latn");
    format.digits = record.digits.clone();
    format.notation = record.notation;
    if let Some(display) = &record.compact_display {
        format.compact_display.clone_from(display);
    }
    let (exponent, raw) = scale_and_round(&format, negative, value);
    let text = match exponent {
        Some(exponent) if exponent != 0 => format!("{}c{exponent}", raw.text),
        _ => raw.text,
    };
    (
        icu::plural_category(&record.locale, record.ordinal, &text),
        text,
    )
}

/// `Intl.PluralRules.prototype.select(value)`.
pub(super) extern "C" fn plural_select(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let value = arguments(argc, argv, 1)[0];
    let record = match this_plural_rules(this_value) {
        Ok(record) => record,
        Err(thrown) => return thrown,
    };
    with_rooted(&[value], || {
        done(to_intl_mathematical_value(value).map(|n| string(resolve_plural(&record, &n).0)))
    })
}

/// `Intl.PluralRules.prototype.selectRange(start, end)`.
pub(super) extern "C" fn plural_select_range(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    let record = match this_plural_rules(this_value) {
        Ok(record) => record,
        Err(thrown) => return thrown,
    };
    with_rooted(&[args[0], args[1]], || {
        done((|| {
            if is_undefined(args[0]) || is_undefined(args[1]) {
                return Err(type_error("selectRange needs a start and an end"));
            }
            let x = to_intl_mathematical_value(args[0])?;
            let y = to_intl_mathematical_value(args[1])?;
            if matches!(x, Numeric::NaN) || matches!(y, Numeric::NaN) {
                return Err(range_error("selectRange cannot select NaN"));
            }
            let (start, start_text) = resolve_plural(&record, &x);
            let (end, end_text) = resolve_plural(&record, &y);
            // ResolvePluralRange step 4: a range whose two ends are shown alike is that value.
            if start_text == end_text {
                return Ok(string(start));
            }
            Ok(string(icu::plural_range(
                &record.locale,
                record.ordinal,
                start,
                end,
            )))
        })())
    })
}

/// `Intl.PluralRules.prototype.resolvedOptions()`.
pub(super) extern "C" fn plural_rules_resolved(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let record = match this_plural_rules(this_value) {
        Ok(record) => record,
        Err(thrown) => return thrown,
    };
    let object = new_object();
    with_rooted(&[object], || {
        put_string(object, "locale", &record.locale);
        put_string(
            object,
            "type",
            if record.ordinal {
                "ordinal"
            } else {
                "cardinal"
            },
        );
        let notation = match record.notation {
            Notation::Standard => "standard",
            Notation::Scientific => "scientific",
            Notation::Engineering => "engineering",
            Notation::Compact => "compact",
        };
        put_string(object, "notation", notation);
        if let Some(display) = &record.compact_display {
            put_string(object, "compactDisplay", display);
        }
        put_digit_options(object, &record.digits, true);
        let categories = icu::plural_categories(&record.locale, record.ordinal);
        let array = string_array(&categories);
        put(object, "pluralCategories", array);
        put_rounding_options(object, &record.digits);
        object
    })
}

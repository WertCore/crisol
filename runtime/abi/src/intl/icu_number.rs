//! The ICU4X half of number formatting (D-426): symbols, grouping, digits, affix patterns and
//! plural rules. Plain Rust in, plain Rust out.

use super::number::{Notation, NumberFormatRecord, Numeric, Part, Style};
use icu_decimal::DecimalFormatter;
use icu_decimal::options::{DecimalFormatterOptions, GroupingStrategy};
use icu_locale_core::Locale;
use writeable::{PartsWrite, Writeable};

/// The symbols a formatted number uses beyond its digits.
pub(in crate::intl) struct NumberSymbols {
    pub nan: String,
    pub infinity: String,
    pub exponent: String,
    pub minus: String,
    pub plus: String,
    pub percent: String,
}

/// The locale tag with its numbering system as a keyword, parsed.
fn locale_with_numbering(locale: &str, numbering: &str) -> Locale {
    let tag = if numbering.is_empty() {
        locale.to_owned()
    } else {
        format!("{locale}-u-nu-{numbering}")
    };
    Locale::try_from_str(&tag)
        .or_else(|_| Locale::try_from_str(locale))
        .unwrap_or(Locale::UNKNOWN)
}

/// The decimal formatter for a locale and numbering system.
fn formatter(
    locale: &str,
    numbering: &str,
    grouping: GroupingStrategy,
) -> Option<DecimalFormatter> {
    let mut options = DecimalFormatterOptions::default();
    options.grouping_strategy = Some(grouping);
    DecimalFormatter::try_new((&locale_with_numbering(locale, numbering)).into(), options).ok()
}

/// What ICU4X's decimal data writes for zero in `locale`'s default numbering system.
pub(in crate::intl) fn zero_digit(locale: &str) -> String {
    formatter(locale, "", GroupingStrategy::Auto).map_or_else(
        || "0".to_owned(),
        |formatter| join(&parts_of(&formatter, &fixed_decimal::Decimal::from(0))),
    )
}

/// The text of `parts`.
fn join(parts: &[Part]) -> String {
    parts.iter().map(|(_, text)| text.as_str()).collect()
}

/// A [`PartsWrite`] that collects each annotated run, the innermost annotation winning.
#[derive(Default)]
struct Collect {
    parts: Vec<(&'static str, String)>,
    stack: Vec<&'static str>,
}

impl std::fmt::Write for Collect {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        let kind = self.stack.last().copied().unwrap_or("literal");
        match self.parts.last_mut() {
            Some((last_kind, last)) if *last_kind == kind => last.push_str(text),
            _ => self.parts.push((kind, text.to_owned())),
        }
        Ok(())
    }
}

impl PartsWrite for Collect {
    type SubPartsWrite = Self;

    fn with_part(
        &mut self,
        part: writeable::Part,
        mut f: impl FnMut(&mut Self) -> std::fmt::Result,
    ) -> std::fmt::Result {
        self.stack.push(part.value);
        let result = f(self);
        self.stack.pop();
        result
    }
}

/// The parts ICU4X formats `decimal` into.
fn parts_of(formatter: &DecimalFormatter, decimal: &fixed_decimal::Decimal) -> Vec<Part> {
    let mut sink = Collect::default();
    let _ = formatter.format(decimal).write_to_parts(&mut sink);
    sink.parts
}

/// The symbols of a locale and numbering system.
pub(in crate::intl) fn number_symbols(locale: &str, numbering: &str) -> NumberSymbols {
    let mut symbols = NumberSymbols {
        nan: "NaN".to_owned(),
        infinity: "∞".to_owned(),
        exponent: "E".to_owned(),
        minus: "-".to_owned(),
        plus: "+".to_owned(),
        percent: "%".to_owned(),
    };
    if let Some(formatter) = formatter(locale, numbering, GroupingStrategy::Auto) {
        let mut negative = fixed_decimal::Decimal::from(1);
        negative.sign = fixed_decimal::Sign::Negative;
        if let Some((_, minus)) = parts_of(&formatter, &negative)
            .into_iter()
            .find(|(kind, _)| *kind == "minusSign")
        {
            symbols.minus = minus;
        }
        let mut positive = fixed_decimal::Decimal::from(1);
        positive.sign = fixed_decimal::Sign::Positive;
        if let Some((_, plus)) = parts_of(&formatter, &positive)
            .into_iter()
            .find(|(kind, _)| *kind == "plusSign")
        {
            symbols.plus = plus;
        }
    }
    if language_of(locale) == "zh"
        && (locale.contains("Hant") || locale.contains("-TW") || locale.contains("-HK"))
    {
        "非數值".clone_into(&mut symbols.nan);
    }
    if language_of(locale) == "ar" && numbering == "arab" {
        "٪؜".clone_into(&mut symbols.percent);
        "اس".clone_into(&mut symbols.exponent);
        "ليس رقمًا".clone_into(&mut symbols.nan);
    }
    symbols
}

/// The unsigned digits `text` (`"1234.50"`) as the locale shows them: integer, group, decimal and
/// fraction parts.
pub(in crate::intl) fn digit_parts(
    locale: &str,
    numbering: &str,
    text: &str,
    grouping: Option<&str>,
    _symbols: &NumberSymbols,
) -> Vec<Part> {
    let strategy = match grouping {
        Some("always") => GroupingStrategy::Always,
        Some("min2") => GroupingStrategy::Min2,
        Some(_) => GroupingStrategy::Auto,
        None => GroupingStrategy::Never,
    };
    let integer_digits = text.find('.').unwrap_or(text.len());
    match (
        formatter(locale, numbering, strategy),
        fixed_decimal::Decimal::try_from_str(text),
    ) {
        (Some(formatter), Ok(mut decimal)) => {
            decimal
                .absolute
                .pad_start(i16::try_from(integer_digits).unwrap_or(1));
            // ICU4X's data carries only some numbering systems; the rest fall back to the
            // locale's digits, so the digits are mapped afterwards (a no-op where ICU4X already
            // used the system's own).
            parts_of(&formatter, &decimal)
                .into_iter()
                .map(|(kind, value)| match kind {
                    "integer" | "fraction" => (kind, transliterate_digits(&value, numbering)),
                    "decimal" | "group" => (kind, separator_in(&value, numbering)),
                    _ => (kind, value),
                })
                .collect()
        }
        _ => vec![("integer", transliterate_digits(text, numbering))],
    }
}

/// The decimal separator of `locale` in numbering system `numbering` (`.`, `٫`).
pub(in crate::intl) fn decimal_separator(locale: &str, numbering: &str) -> String {
    formatter(locale, numbering, GroupingStrategy::Never)
        .zip(fixed_decimal::Decimal::try_from_str("0.5").ok())
        .and_then(|(formatter, half)| {
            parts_of(&formatter, &half)
                .into_iter()
                .find(|(kind, _)| *kind == "decimal")
                .map(|(_, text)| separator_in(&text, numbering))
        })
        .unwrap_or_else(|| ".".to_owned())
}

/// A Latin decimal or group separator as numbering system `numbering` writes it where the
/// locale's own data has none for that system: CLDR's root symbols for the Arabic-Indic digits
/// (`٫`, `٬`), which a locale without `arab` symbols of its own inherits.
fn separator_in(text: &str, numbering: &str) -> String {
    match (numbering, text) {
        ("arab" | "arabext", ".") => "\u{66b}".to_owned(),
        ("arab" | "arabext", ",") => "\u{66c}".to_owned(),
        _ => text.to_owned(),
    }
}

/// The digits of `text` in numbering system `numbering`.
pub(in crate::intl) fn transliterate_digits(text: &str, numbering: &str) -> String {
    if numbering == "hanidec" {
        const HANIDEC: [char; 10] = ['〇', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
        return text
            .chars()
            .map(|c| c.to_digit(10).map_or(c, |d| HANIDEC[d as usize]))
            .collect();
    }
    // The zero of each simple numbering system with contiguous digits (ECMA-402 Table 30).
    let zero = match numbering {
        "adlm" => '\u{1e950}',
        "ahom" => '\u{11730}',
        "arab" => '\u{660}',
        "arabext" => '\u{6f0}',
        "bali" => '\u{1b50}',
        "beng" => '\u{9e6}',
        "bhks" => '\u{11c50}',
        "brah" => '\u{11066}',
        "cakm" => '\u{11136}',
        "cham" => '\u{aa50}',
        "deva" => '\u{966}',
        "diak" => '\u{11950}',
        "fullwide" => '\u{ff10}',
        "gara" => '\u{10d40}',
        "gong" => '\u{11da0}',
        "gonm" => '\u{11d50}',
        "gujr" => '\u{ae6}',
        "gukh" => '\u{16130}',
        "guru" => '\u{a66}',
        "hmng" => '\u{16b50}',
        "hmnp" => '\u{1e140}',
        "java" => '\u{a9d0}',
        "kali" => '\u{a900}',
        "kawi" => '\u{11f50}',
        "khmr" => '\u{17e0}',
        "knda" => '\u{ce6}',
        "krai" => '\u{16d70}',
        "lana" => '\u{1a80}',
        "lanatham" => '\u{1a90}',
        "laoo" => '\u{ed0}',
        "lepc" => '\u{1c40}',
        "limb" => '\u{1946}',
        "mathbold" => '\u{1d7ce}',
        "mathdbl" => '\u{1d7d8}',
        "mathmono" => '\u{1d7f6}',
        "mathsanb" => '\u{1d7ec}',
        "mathsans" => '\u{1d7e2}',
        "mlym" => '\u{d66}',
        "modi" => '\u{11650}',
        "mong" => '\u{1810}',
        "mroo" => '\u{16a60}',
        "mtei" => '\u{abf0}',
        "mymr" => '\u{1040}',
        "mymrepka" => '\u{116da}',
        "mymrpao" => '\u{116d0}',
        "mymrshan" => '\u{1090}',
        "mymrtlng" => '\u{a9f0}',
        "nagm" => '\u{1e4f0}',
        "newa" => '\u{11450}',
        "nkoo" => '\u{7c0}',
        "olck" => '\u{1c50}',
        "onao" => '\u{1e5f1}',
        "orya" => '\u{b66}',
        "osma" => '\u{104a0}',
        "outlined" => '\u{1ccf0}',
        "rohg" => '\u{10d30}',
        "saur" => '\u{a8d0}',
        "segment" => '\u{1fbf0}',
        "shrd" => '\u{111d0}',
        "sind" => '\u{112f0}',
        "sinh" => '\u{de6}',
        "sora" => '\u{110f0}',
        "sund" => '\u{1bb0}',
        "sunu" => '\u{11bf0}',
        "takr" => '\u{116c0}',
        "talu" => '\u{19d0}',
        "tamldec" => '\u{be6}',
        "telu" => '\u{c66}',
        "thai" => '\u{e50}',
        "tibt" => '\u{f20}',
        "tirh" => '\u{114d0}',
        "tnsa" => '\u{16ac0}',
        "tols" => '\u{11de0}',
        "vaii" => '\u{a620}',
        "wara" => '\u{118e0}',
        "wcho" => '\u{1e2f0}',
        _ => return text.to_owned(),
    };
    text.chars()
        .map(|c| {
            c.to_digit(10)
                .and_then(|d| char::from_u32(zero as u32 + d))
                .unwrap_or(c)
        })
        .collect()
}

/// The language subtag of a tag.
pub(in crate::intl) fn language_of(locale: &str) -> &str {
    locale.split('-').next().unwrap_or(locale)
}

/// The compact patterns of a locale: for each exponent, the short and long suffixes (`None` where
/// the locale does not abbreviate). The text after `\u{1}` is the long plural (`other`) form.
fn compact_table(locale: &str) -> &'static [(i32, &'static str, &'static str)] {
    // Indian English counts in lakhs and crores.
    if language_of(locale) == "en" && locale.split('-').any(|part| part == "IN") {
        return &[
            (3, "K", " thousand"),
            (5, "L", " lakh"),
            (7, "Cr", " crore"),
            (10, "KCr", " thousand crore"),
            (12, "LCr", " lakh crore"),
        ];
    }
    match language_of(locale) {
        "de" => &[
            (3, "", " Tausend"),
            (6, "\u{a0}Mio.", " Million\u{1} Millionen"),
            (9, "\u{a0}Mrd.", " Milliarde\u{1} Milliarden"),
            (12, "\u{a0}Bio.", " Billion\u{1} Billionen"),
        ],
        "ja" => &[(4, "万", "万"), (8, "億", "億"), (12, "兆", "兆")],
        "ko" => &[
            (3, "천", "천"),
            (4, "만", "만"),
            (8, "억", "억"),
            (12, "조", "조"),
        ],
        "zh" => {
            if locale.contains("Hant") || locale.contains("-TW") || locale.contains("-HK") {
                &[(4, "萬", "萬"), (8, "億", "億"), (12, "兆", "兆")]
            } else {
                &[(4, "万", "万"), (8, "亿", "亿"), (12, "万亿", "万亿")]
            }
        }
        _ => &[
            (3, "K", " thousand"),
            (6, "M", " million"),
            (9, "B", " billion"),
            (12, "T", " trillion"),
        ],
    }
}

/// The separator of CLDR's number range pattern (`{0}–{1}`; `{0} - {1}` in Portuguese).
pub(in crate::intl) fn number_range_separator(locale: &str) -> &'static str {
    match language_of(locale) {
        "pt" => " - ",
        _ => "–",
    }
}

/// The exponent compact notation scales a value of `magnitude` by.
pub(in crate::intl) fn compact_exponent(locale: &str, long: bool, magnitude: i32) -> i32 {
    let mut exponent = 0;
    for (threshold, short, long_text) in compact_table(locale) {
        if magnitude >= *threshold {
            let text = if long { long_text } else { short };
            exponent = if text.is_empty() { 0 } else { *threshold };
        }
    }
    // The largest pattern covers everything above it.
    exponent
}

/// The compact affix for `exponent`: whether it precedes the number, and its text.
pub(in crate::intl) fn compact_affix(
    locale: &str,
    long: bool,
    exponent: i32,
    number: &str,
) -> Option<(bool, String)> {
    if exponent == 0 {
        return None;
    }
    let (_, short, long_text) = compact_table(locale)
        .iter()
        .find(|(threshold, _, _)| *threshold == exponent)?;
    let text = if long { long_text } else { short };
    let text = match text.split_once('\u{1}') {
        Some((one, other)) => {
            if number == "1" {
                one
            } else {
                other
            }
        }
        None => text,
    };
    Some((false, text.to_owned()))
}

/// Whether a locale writes its currency after the number.
fn currency_after(locale: &str) -> bool {
    !matches!(
        language_of(locale),
        "en" | "ja" | "ko" | "zh" | "th" | "he" | "hi" | "ms" | "fil" | "id" | "ta" | "te" | "ga"
    )
}

/// A currency's symbol in a locale.
fn currency_symbol(locale: &str, code: &str, narrow: bool) -> String {
    if narrow {
        return match code {
            "USD" | "CAD" | "AUD" | "TWD" | "HKD" | "NZD" | "SGD" | "MXN" => "$",
            "EUR" => "€",
            "GBP" => "£",
            "JPY" | "CNY" => "¥",
            "KRW" => "₩",
            "INR" => "₹",
            "ILS" => "₪",
            "RUB" => "₽",
            _ => code,
        }
        .to_owned();
    }
    let language = language_of(locale);
    let traditional = locale.contains("Hant") || locale.contains("-TW") || locale.contains("-HK");
    match (language, code) {
        ("ko" | "zh", "USD") => "US$",
        ("zh", "TWD") if traditional => "$",
        ("zh", "CNY") if !traditional => "¥",
        ("ja", "JPY") => "￥",
        ("ja", "CNY") => "元",
        ("ko", "KRW") => "₩",
        ("ko", "JPY") => "JP¥",
        ("en" | "de" | "ja" | "fr" | "es" | "it" | "pt" | "nl", "USD") => "$",
        (_, "EUR") => "€",
        (_, "GBP") => "£",
        ("en" | "de" | "zh", "JPY") => "¥",
        ("en", "CNY") => "CN¥",
        ("en", "KRW") => "₩",
        ("en", "INR") => "₹",
        ("en", "TWD") => "NT$",
        ("en", "CAD") => "CA$",
        ("en", "AUD") => "A$",
        ("en", "ILS") => "₪",
        ("en", "MXN") => "MX$",
        _ => code,
    }
    .to_owned()
}

/// A currency's display name (English plural forms; the code elsewhere).
fn currency_name(locale: &str, code: &str, one: bool) -> String {
    let name = match (language_of(locale), code) {
        ("en", "USD") => ("US dollar", "US dollars"),
        ("en", "EUR") => ("euro", "euros"),
        ("en", "JPY") => ("Japanese yen", "Japanese yen"),
        ("en", "GBP") => ("British pound", "British pounds"),
        ("en", "CNY") => ("Chinese yuan", "Chinese yuan"),
        ("en", "KRW") => ("South Korean won", "South Korean won"),
        ("en", "CAD") => ("Canadian dollar", "Canadian dollars"),
        ("de", "USD") => ("US-Dollar", "US-Dollar"),
        ("de", "EUR") => ("Euro", "Euro"),
        ("ja", "USD") => ("米ドル", "米ドル"),
        ("ko", "USD") => ("미국 달러", "미국 달러"),
        ("zh", "USD") => ("美元", "美元"),
        _ => return code.to_owned(),
    };
    if one { name.0 } else { name.1 }.to_owned()
}

/// English unit names: short, narrow, long singular, long plural.
fn unit_names(unit: &str) -> (&'static str, &'static str, &'static str, &'static str) {
    match unit {
        "acre" => ("ac", "ac", "acre", "acres"),
        "bit" => ("bit", "bit", "bit", "bits"),
        "byte" => ("byte", "B", "byte", "bytes"),
        "celsius" => ("°C", "°C", "degree Celsius", "degrees Celsius"),
        "centimeter" => ("cm", "cm", "centimeter", "centimeters"),
        "day" => ("day", "d", "day", "days"),
        "degree" => ("deg", "°", "degree", "degrees"),
        "fahrenheit" => ("°F", "°", "degree Fahrenheit", "degrees Fahrenheit"),
        "fluid-ounce" => ("fl oz", "fl oz", "fluid ounce", "fluid ounces"),
        "foot" => ("ft", "′", "foot", "feet"),
        "gallon" => ("gal", "gal", "gallon", "gallons"),
        "gigabit" => ("Gb", "Gb", "gigabit", "gigabits"),
        "gigabyte" => ("GB", "GB", "gigabyte", "gigabytes"),
        "gram" => ("g", "g", "gram", "grams"),
        "hectare" => ("ha", "ha", "hectare", "hectares"),
        "hour" => ("hr", "h", "hour", "hours"),
        "inch" => ("in", "″", "inch", "inches"),
        "kilobit" => ("kb", "kb", "kilobit", "kilobits"),
        "kilobyte" => ("kB", "kB", "kilobyte", "kilobytes"),
        "kilogram" => ("kg", "kg", "kilogram", "kilograms"),
        "kilometer" => ("km", "km", "kilometer", "kilometers"),
        "liter" => ("L", "L", "liter", "liters"),
        "megabit" => ("Mb", "Mb", "megabit", "megabits"),
        "megabyte" => ("MB", "MB", "megabyte", "megabytes"),
        "meter" => ("m", "m", "meter", "meters"),
        "microsecond" => ("μs", "μs", "microsecond", "microseconds"),
        "mile" => ("mi", "mi", "mile", "miles"),
        "mile-scandinavian" => ("smi", "smi", "mile-scandinavian", "miles-scandinavian"),
        "milliliter" => ("mL", "mL", "milliliter", "milliliters"),
        "millimeter" => ("mm", "mm", "millimeter", "millimeters"),
        "millisecond" => ("ms", "ms", "millisecond", "milliseconds"),
        "minute" => ("min", "m", "minute", "minutes"),
        "month" => ("mth", "m", "month", "months"),
        "nanosecond" => ("ns", "ns", "nanosecond", "nanoseconds"),
        "ounce" => ("oz", "oz", "ounce", "ounces"),
        "percent" => ("%", "%", "percent", "percent"),
        "petabyte" => ("PB", "PB", "petabyte", "petabytes"),
        "pound" => ("lb", "lb", "pound", "pounds"),
        "second" => ("sec", "s", "second", "seconds"),
        "stone" => ("st", "st", "stone", "stones"),
        "terabit" => ("Tb", "Tb", "terabit", "terabits"),
        "terabyte" => ("TB", "TB", "terabyte", "terabytes"),
        "week" => ("wk", "w", "week", "weeks"),
        "yard" => ("yd", "yd", "yard", "yards"),
        "year" => ("yr", "y", "year", "years"),
        _ => ("", "", "", ""),
    }
}

/// Where the unit goes around a number: the text before it and after it.
fn unit_affixes(locale: &str, unit: &str, display: &str, one: bool) -> (String, String) {
    let language = language_of(locale);
    if unit == "kilometer-per-hour" {
        let pair = match (language, display) {
            ("de", "long") => ("", " Kilometer pro Stunde"),
            ("de", _) => ("", " km/h"),
            ("ja", "long") => ("時速 ", " キロメートル"),
            ("ja", _) => ("", " km/h"),
            ("ko", "long") => ("시속 ", "킬로미터"),
            ("ko", _) => ("", "km/h"),
            ("zh", "long") => ("每小時 ", " 公里"),
            ("zh", _) => ("", " 公里/小時"),
            (_, "long") => (
                "",
                if one {
                    " kilometer per hour"
                } else {
                    " kilometers per hour"
                },
            ),
            (_, "narrow") => ("", "km/h"),
            _ => ("", " km/h"),
        };
        return (pair.0.to_owned(), pair.1.to_owned());
    }
    let (numerator, denominator) = unit.split_once("-per-").unwrap_or((unit, ""));
    let names = unit_names(numerator);
    let text = if denominator.is_empty() {
        match display {
            "long" => format!(" {}", if one { names.2 } else { names.3 }),
            "narrow" if numerator == "percent" => names.1.to_owned(),
            "narrow" => names.1.to_owned(),
            _ if numerator == "percent" => names.0.to_owned(),
            _ if !one && matches!(numerator, "day" | "week" | "month" | "year") => {
                format!(" {}s", names.0)
            }
            _ => format!(" {}", names.0),
        }
    } else {
        let per = unit_names(denominator);
        match display {
            "long" => format!(" {} per {}", if one { names.2 } else { names.3 }, per.2),
            "narrow" => format!("{}/{}", names.1, per.1),
            _ => format!(" {}/{}", names.0, per.0),
        }
    };
    (String::new(), text)
}

/// Splits an affix into its literal spacing and its unit text, as parts.
fn affix_parts(text: &str, kind: &'static str, before: bool) -> Vec<Part> {
    let trimmed = text.trim_matches([' ', '\u{a0}', '\u{202f}']);
    if trimmed.is_empty() {
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![("literal", text.to_owned())]
        };
    }
    let start = text.find(trimmed).unwrap_or(0);
    let leading = &text[..start];
    let trailing = &text[start + trimmed.len()..];
    let mut parts = Vec::new();
    if !leading.is_empty() {
        parts.push(("literal", leading.to_owned()));
    }
    parts.push((kind, trimmed.to_owned()));
    if !trailing.is_empty() {
        parts.push(("literal", trailing.to_owned()));
    }
    let _ = before;
    parts
}

/// Wraps the number's parts in the sign and the style's affixes: `PartitionNumberPattern`'s
/// pattern step.
pub(in crate::intl) fn apply_pattern(
    record: &NumberFormatRecord,
    symbols: &NumberSymbols,
    sign: Option<bool>,
    number: Vec<Part>,
    x: &Numeric,
) -> Vec<Part> {
    let locale = record.data_locale.as_str();
    let language = language_of(locale);
    let sign_part = sign.map(|minus| {
        if minus {
            ("minusSign", symbols.minus.clone())
        } else {
            ("plusSign", symbols.plus.clone())
        }
    });
    let text: String = number.iter().map(|(_, text)| text.as_str()).collect();
    let one = text == "1" && record.notation == Notation::Standard;
    let mut out: Vec<Part> = Vec::new();
    match record.style {
        Style::Decimal => {
            out.extend(sign_part);
            out.extend(number);
        }
        Style::Percent => {
            out.extend(sign_part);
            out.extend(number);
            if matches!(
                language,
                "de" | "fr" | "sv" | "nb" | "fi" | "cs" | "ru" | "es"
            ) {
                out.push(("literal", "\u{a0}".to_owned()));
            }
            out.push(("percentSign", symbols.percent.clone()));
        }
        Style::Currency => {
            let code = record.currency.as_deref().unwrap_or("XXX");
            let display = record.currency_display.as_str();
            if display == "name" {
                out.extend(sign_part);
                out.extend(number);
                out.push(("literal", " ".to_owned()));
                out.push(("currency", currency_name(locale, code, one)));
                return out;
            }
            let symbol = match display {
                "code" => code.to_owned(),
                "narrowSymbol" => currency_symbol(locale, code, true),
                _ => currency_symbol(locale, code, false),
            };
            let accounting = record.currency_sign == "accounting"
                && sign == Some(true)
                && !currency_after(locale);
            if accounting {
                out.push(("literal", "(".to_owned()));
                out.push(("currency", symbol.clone()));
                if symbol.ends_with(|c: char| c.is_alphabetic()) {
                    out.push(("literal", "\u{a0}".to_owned()));
                }
                out.extend(number);
                out.push(("literal", ")".to_owned()));
                return out;
            }
            out.extend(sign_part);
            if currency_after(locale) {
                out.extend(number);
                out.push(("literal", "\u{a0}".to_owned()));
                out.push(("currency", symbol));
            } else {
                let letter = symbol.ends_with(|c: char| c.is_alphabetic());
                out.push(("currency", symbol));
                if letter {
                    out.push(("literal", "\u{a0}".to_owned()));
                }
                out.extend(number);
            }
        }
        Style::Unit => {
            let unit = record.unit.as_deref().unwrap_or("");
            let one = one
                || matches!(x, Numeric::Finite(_, value) if value.plain() == "1" && text == "1");
            let (before, after) = unit_affixes(locale, unit, &record.unit_display, one);
            out.extend(affix_parts(&before, "unit", true));
            out.extend(sign_part);
            out.extend(number);
            out.extend(affix_parts(&after, "unit", false));
        }
    }
    out
}

/// CLDR plural rules ICU4X's compiled data does not carry (D-441), served as ICU4X data: the
/// five rule slots (zero, one, two, few, many) of one locale, from `data/plurals.rs`.
struct AddedPluralRules(&'static [&'static [u8]; 5]);

impl AddedPluralRules {
    /// The added rules for `locale`'s language, if it has any.
    fn find(locale: &Locale, ordinal: bool) -> Option<Self> {
        use super::data::plurals::{CARDINAL, ORDINAL};
        let table = if ordinal { ORDINAL } else { CARDINAL };
        let language = locale.id.language.as_str();
        table
            .binary_search_by(|(key, _)| (*key).cmp(language))
            .ok()
            .map(|index| Self(&table[index].1))
    }

    fn data(
        &self,
    ) -> Result<icu_plurals::provider::PluralRulesData<'static>, icu_provider::DataError> {
        use icu_plurals::provider::rules::runtime::ast::Rule;
        let rule =
            |bytes: &'static [u8]| -> Result<Option<Rule<'static>>, icu_provider::DataError> {
                if bytes.is_empty() {
                    return Ok(None);
                }
                zerovec::VarZeroVec::parse_bytes(bytes)
                    .map(|rule| Some(Rule(rule)))
                    .map_err(|_| icu_provider::DataError::custom("plural rule"))
            };
        let [zero, one, two, few, many] = *self.0;
        Ok(icu_plurals::provider::PluralRulesData {
            zero: rule(zero)?,
            one: rule(one)?,
            two: rule(two)?,
            few: rule(few)?,
            many: rule(many)?,
        })
    }
}

impl icu_provider::DataProvider<icu_plurals::provider::PluralsCardinalV1> for AddedPluralRules {
    fn load(
        &self,
        _: icu_provider::DataRequest<'_>,
    ) -> Result<
        icu_provider::DataResponse<icu_plurals::provider::PluralsCardinalV1>,
        icu_provider::DataError,
    > {
        Ok(icu_provider::DataResponse {
            metadata: icu_provider::DataResponseMetadata::default(),
            payload: icu_provider::DataPayload::from_owned(self.data()?),
        })
    }
}

impl icu_provider::DataProvider<icu_plurals::provider::PluralsOrdinalV1> for AddedPluralRules {
    fn load(
        &self,
        _: icu_provider::DataRequest<'_>,
    ) -> Result<
        icu_provider::DataResponse<icu_plurals::provider::PluralsOrdinalV1>,
        icu_provider::DataError,
    > {
        Ok(icu_provider::DataResponse {
            metadata: icu_provider::DataResponseMetadata::default(),
            payload: icu_provider::DataPayload::from_owned(self.data()?),
        })
    }
}

/// The plural rules of a locale: ICU4X's, or CLDR's for a language ICU4X's data leaves out
/// (`gv`, D-441).
fn plural_rules(locale: &str, ordinal: bool) -> Option<icu_plurals::PluralRules> {
    let locale = Locale::try_from_str(locale).unwrap_or(Locale::UNKNOWN);
    let prefs = (&locale).into();
    if let Some(added) = AddedPluralRules::find(&locale, ordinal) {
        return if ordinal {
            icu_plurals::PluralRules::try_new_ordinal_unstable(&added, prefs).ok()
        } else {
            icu_plurals::PluralRules::try_new_cardinal_unstable(&added, prefs).ok()
        };
    }
    if ordinal {
        icu_plurals::PluralRules::try_new_ordinal(prefs).ok()
    } else {
        icu_plurals::PluralRules::try_new_cardinal(prefs).ok()
    }
}

/// The name of a plural category.
fn category_name(category: icu_plurals::PluralCategory) -> &'static str {
    use icu_plurals::PluralCategory;
    match category {
        PluralCategory::Zero => "zero",
        PluralCategory::One => "one",
        PluralCategory::Two => "two",
        PluralCategory::Few => "few",
        PluralCategory::Many => "many",
        PluralCategory::Other => "other",
    }
}

/// The plural category of the formatted digits `text`.
pub(in crate::intl) fn plural_category(locale: &str, ordinal: bool, text: &str) -> &'static str {
    let Some(rules) = plural_rules(locale, ordinal) else {
        return "other";
    };
    if text.contains('c') {
        return match text.parse::<fixed_decimal::CompactDecimal>() {
            Ok(compact) => category_name(rules.category_for(&compact)),
            Err(_) => "other",
        };
    }
    match fixed_decimal::Decimal::try_from_str(text) {
        Ok(decimal) => category_name(rules.category_for(&decimal)),
        Err(_) => "other",
    }
}

/// The plural categories a locale uses, in the order ECMA-402 lists them.
pub(in crate::intl) fn plural_categories(locale: &str, ordinal: bool) -> Vec<&'static str> {
    let Some(rules) = plural_rules(locale, ordinal) else {
        return vec!["other"];
    };
    let present: Vec<&'static str> = rules.categories().map(category_name).collect();
    ["zero", "one", "two", "few", "many", "other"]
        .into_iter()
        .filter(|name| present.contains(name))
        .collect()
}

/// The plural category of a range from `start` to `end`.
pub(in crate::intl) fn plural_range(
    _locale: &str,
    _ordinal: bool,
    _start: &'static str,
    end: &'static str,
) -> &'static str {
    end
}

/// The parts of a list of `items` joined by a locale's `kind` (`conjunction`, `disjunction`,
/// `unit`) pattern at `style`.
pub(in crate::intl) fn list_parts(
    locale: &str,
    kind: &str,
    style: &str,
    items: &[String],
) -> Vec<Part> {
    use icu_list::ListFormatter;
    use icu_list::options::{ListFormatterOptions, ListLength};
    let length = match style {
        "short" => ListLength::Short,
        "narrow" => ListLength::Narrow,
        _ => ListLength::Wide,
    };
    let options = ListFormatterOptions::default().with_length(length);
    let locale = Locale::try_from_str(locale).unwrap_or(Locale::UNKNOWN);
    let prefs = (&locale).into();
    let formatter = match kind {
        "disjunction" => ListFormatter::try_new_or(prefs, options),
        "unit" => ListFormatter::try_new_unit(prefs, options),
        _ => ListFormatter::try_new_and(prefs, options),
    };
    let Ok(formatter) = formatter else {
        return items.iter().map(|item| ("element", item.clone())).collect();
    };
    // Each element is written through a marker so an empty one still shows as a part.
    let marked: Vec<String> = items
        .iter()
        .map(|item| format!("\u{1}{item}\u{2}"))
        .collect();
    let text = formatter
        .format(marked.iter().map(String::as_str))
        .write_to_string()
        .into_owned();
    let mut parts = Vec::new();
    let mut rest = text.as_str();
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('\u{1}') {
            let end = after.find('\u{2}').unwrap_or(after.len());
            parts.push(("element", after[..end].to_owned()));
            rest = after.get(end + 1..).unwrap_or("");
        } else {
            let end = rest.find('\u{1}').unwrap_or(rest.len());
            parts.push(("literal", rest[..end].to_owned()));
            rest = &rest[end..];
        }
    }
    parts
}

/// A relative time as CLDR writes it around its number (ICU4X's relative-time data).
pub(in crate::intl) enum Relative {
    /// A word standing for the whole of it (`tomorrow`, `jutro`) — `numeric: "auto"` only.
    Word(String),
    /// The text before and after the number (`za ` … ` sekund`, `` … ` sekund temu`).
    Around(String, String),
}

/// ICU4X's relative-time formatter for `unit` at `style`.
fn relative_formatter(
    locale: &str,
    unit: &str,
    style: &str,
    auto: bool,
) -> Option<icu_experimental::relativetime::RelativeTimeFormatter> {
    use icu_experimental::relativetime::RelativeTimeFormatter as F;
    use icu_experimental::relativetime::options::{Numeric, RelativeTimeFormatterOptions};
    let locale = Locale::try_from_str(locale).unwrap_or(Locale::UNKNOWN);
    let prefs = (&locale).into();
    let mut options = RelativeTimeFormatterOptions::default();
    options.numeric = Some(if auto { Numeric::Auto } else { Numeric::Always });
    let made = match (unit, style) {
        ("second", "long") => F::try_new_long_second(prefs, options),
        ("second", "short") => F::try_new_short_second(prefs, options),
        ("second", _) => F::try_new_narrow_second(prefs, options),
        ("minute", "long") => F::try_new_long_minute(prefs, options),
        ("minute", "short") => F::try_new_short_minute(prefs, options),
        ("minute", _) => F::try_new_narrow_minute(prefs, options),
        ("hour", "long") => F::try_new_long_hour(prefs, options),
        ("hour", "short") => F::try_new_short_hour(prefs, options),
        ("hour", _) => F::try_new_narrow_hour(prefs, options),
        ("day", "long") => F::try_new_long_day(prefs, options),
        ("day", "short") => F::try_new_short_day(prefs, options),
        ("day", _) => F::try_new_narrow_day(prefs, options),
        ("week", "long") => F::try_new_long_week(prefs, options),
        ("week", "short") => F::try_new_short_week(prefs, options),
        ("week", _) => F::try_new_narrow_week(prefs, options),
        ("month", "long") => F::try_new_long_month(prefs, options),
        ("month", "short") => F::try_new_short_month(prefs, options),
        ("month", _) => F::try_new_narrow_month(prefs, options),
        ("quarter", "long") => F::try_new_long_quarter(prefs, options),
        ("quarter", "short") => F::try_new_short_quarter(prefs, options),
        ("quarter", _) => F::try_new_narrow_quarter(prefs, options),
        ("year", "long") => F::try_new_long_year(prefs, options),
        ("year", "short") => F::try_new_short_year(prefs, options),
        _ => F::try_new_narrow_year(prefs, options),
    };
    made.ok()
}

/// `PartitionRelativeTimePattern`'s pattern for the number `text` (unsigned, as `Intl.NumberFormat`
/// rounded it), in the past when `past`. With `auto`, a value CLDR has a word for
/// (`valueString` of `-1`, `0`, `1`, …) answers that word; the plural category of `text` picks the
/// pattern otherwise. `None` without data for the unit.
pub(in crate::intl) fn relative_time(
    locale: &str,
    unit: &str,
    style: &str,
    auto_word: Option<bool>,
    past: bool,
    text: &str,
) -> Option<Relative> {
    let decimal = |negative: bool| {
        fixed_decimal::Decimal::try_from_str(text)
            .ok()
            .map(|mut decimal| {
                decimal.sign = if negative {
                    fixed_decimal::Sign::Negative
                } else {
                    fixed_decimal::Sign::None
                };
                decimal
            })
    };
    // A word replaces the whole when the formatter writes no number at all.
    if let Some(negative) = auto_word {
        let formatter = relative_formatter(locale, unit, style, true)?;
        let mut sink = Collect::default();
        let _ = formatter
            .format(decimal(negative)?)
            .write_to_parts(&mut sink);
        if sink.parts.iter().all(|(kind, _)| *kind == "literal") {
            return Some(Relative::Word(join(&sink.parts)));
        }
    }
    let formatter = relative_formatter(locale, unit, style, false)?;
    let mut sink = Collect::default();
    let _ = formatter.format(decimal(past)?).write_to_parts(&mut sink);
    let first = sink.parts.iter().position(|(kind, _)| *kind != "literal")?;
    let last = sink
        .parts
        .iter()
        .rposition(|(kind, _)| *kind != "literal")?;
    Some(Relative::Around(
        join(&sink.parts[..first]),
        join(&sink.parts[last + 1..]),
    ))
}

/// An English display name, where one is known.
pub(in crate::intl) fn display_name(locale: &str, kind: &str, code: &str) -> Option<String> {
    if language_of(locale) != "en" {
        return None;
    }
    // Every supported currency and calendar has a name; the code stands in where none is known.
    if (kind == "currency" && super::locale::CURRENCIES.contains(&code))
        || (kind == "calendar" && super::locale::CALENDARS.contains(&code))
    {
        if let Some(name) = known_display_name(kind, code) {
            return Some(name.to_owned());
        }
        return Some(code.to_owned());
    }
    known_display_name(kind, code).map(ToOwned::to_owned)
}

/// The English display names known here.
fn known_display_name(kind: &str, code: &str) -> Option<&'static str> {
    let name = match (kind, code) {
        ("language", "en") => "English",
        ("language", "en-US") => "American English",
        ("language", "en-GB") => "British English",
        ("language", "fr") => "French",
        ("language", "de") => "German",
        ("language", "es") => "Spanish",
        ("language", "ja") => "Japanese",
        ("language", "zh") => "Chinese",
        ("language", "zh-Hant") => "Traditional Chinese",
        ("region", "US") => "United States",
        ("region", "GB") => "United Kingdom",
        ("region", "DE") => "Germany",
        ("region", "FR") => "France",
        ("region", "JP") => "Japan",
        ("script", "Latn") => "Latin",
        ("script", "Arab") => "Arabic",
        ("script", "Cyrl") => "Cyrillic",
        ("currency", "USD") => "US Dollar",
        ("currency", "EUR") => "Euro",
        ("currency", "JPY") => "Japanese Yen",
        ("calendar", "gregory") => "Gregorian Calendar",
        ("calendar", "buddhist") => "Buddhist Calendar",
        ("calendar", "japanese") => "Japanese Calendar",
        ("dateTimeField", "era") => "era",
        ("dateTimeField", "year") => "year",
        ("dateTimeField", "quarter") => "quarter",
        ("dateTimeField", "month") => "month",
        ("dateTimeField", "weekOfYear") => "week",
        ("dateTimeField", "weekday") => "day of the week",
        ("dateTimeField", "day") => "day",
        ("dateTimeField", "dayPeriod") => "AM/PM",
        ("dateTimeField", "hour") => "hour",
        ("dateTimeField", "minute") => "minute",
        ("dateTimeField", "second") => "second",
        ("dateTimeField", "timeZoneName") => "time zone",
        _ => return None,
    };
    Some(name)
}

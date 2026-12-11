//! The ICU4X half of `Intl.DateTimeFormat` (D-434): a date in a calendar other than the
//! Gregorian one written through a CLDR pattern, the display names of an IANA time zone, and —
//! with `Temporal` compiled in — a zone's offset at an instant. Plain Rust in, plain Rust out.

use super::number::Part;
use icu_calendar::{Date, cal};
use icu_datetime::fieldsets::enums::{DateFieldSet, ZoneFieldSet};
use icu_datetime::pattern::{DateTimePattern, FixedCalendarDateTimeNames};
use icu_datetime::scaffold::CldrCalendar;
use icu_locale_core::Locale;
use writeable::{PartsWrite, TryWriteable};

/// A [`PartsWrite`] that collects each run under its **outermost** annotation: a date-time field
/// (`year`, `month`, …) rather than the decimal parts ICU4X writes inside it.
#[derive(Default)]
struct Fields {
    parts: Vec<Part>,
    stack: Vec<&'static str>,
}

impl std::fmt::Write for Fields {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        let kind = self.stack.first().copied().unwrap_or("literal");
        match self.parts.last_mut() {
            Some((last_kind, last)) if *last_kind == kind => last.push_str(text),
            _ => self.parts.push((kind, text.to_owned())),
        }
        Ok(())
    }
}

impl PartsWrite for Fields {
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

/// `locale` parsed, or the root locale.
fn parse(locale: &str) -> Locale {
    Locale::try_from_str(locale).unwrap_or(Locale::UNKNOWN)
}

/// The ISO date `iso` written by the CLDR `pattern` in calendar `C`, or `None` when the pattern
/// asks for something the calendar's data does not have.
fn write_in<C>(calendar: C, locale: &Locale, iso: (i32, u8, u8), pattern: &str) -> Option<Vec<Part>>
where
    C: CldrCalendar + icu_calendar::Calendar,
    icu_datetime::provider::Baked:
        icu_provider::DataProvider<C::YearNamesV1> + icu_provider::DataProvider<C::MonthNamesV1>,
{
    let date = Date::try_new_iso(iso.0, iso.1, iso.2)
        .ok()?
        .to_calendar(calendar);
    let pattern = DateTimePattern::try_from_pattern_str(pattern).ok()?;
    let mut names: FixedCalendarDateTimeNames<C, DateFieldSet> =
        FixedCalendarDateTimeNames::try_new(locale.into()).ok()?;
    let formatter = names.include_for_pattern(&pattern).ok()?;
    let mut sink = Fields::default();
    formatter
        .format(&date)
        .try_write_to_parts(&mut sink)
        .ok()?
        .ok()?;
    Some(sink.parts)
}

/// The ISO date `iso` written by the CLDR date `pattern` in the ECMA-402 calendar `calendar`
/// (`islamic-civil`, `chinese`, …), with `locale`'s names and digits. `None` for a calendar ICU4X
/// does not have, or a field it cannot write in that calendar.
pub(in crate::intl) fn calendar_date_parts(
    locale: &str,
    calendar: &str,
    iso: (i32, u8, u8),
    pattern: &str,
) -> Option<Vec<Part>> {
    use cal::hijri::{TabularAlgorithmEpoch, TabularAlgorithmLeapYears};
    let locale = parse(locale);
    match calendar {
        "gregory" | "iso8601" => write_in(cal::Gregorian, &locale, iso, pattern),
        "buddhist" => write_in(cal::Buddhist, &locale, iso, pattern),
        "chinese" => write_in(cal::ChineseTraditional::new(), &locale, iso, pattern),
        "coptic" => write_in(cal::Coptic, &locale, iso, pattern),
        "dangi" => write_in(cal::KoreanTraditional::new(), &locale, iso, pattern),
        "ethiopic" => write_in(cal::Ethiopian::new(), &locale, iso, pattern),
        "ethioaa" => write_in(
            cal::Ethiopian::new_with_era_style(cal::EthiopianEraStyle::AmeteAlem),
            &locale,
            iso,
            pattern,
        ),
        "hebrew" => write_in(cal::Hebrew, &locale, iso, pattern),
        "indian" => write_in(cal::Indian, &locale, iso, pattern),
        "islamic-civil" => write_in(
            cal::Hijri::new_tabular(
                TabularAlgorithmLeapYears::TypeII,
                TabularAlgorithmEpoch::Friday,
            ),
            &locale,
            iso,
            pattern,
        ),
        "islamic-tbla" => write_in(
            cal::Hijri::new_tabular(
                TabularAlgorithmLeapYears::TypeII,
                TabularAlgorithmEpoch::Thursday,
            ),
            &locale,
            iso,
            pattern,
        ),
        "islamic-umalqura" => write_in(cal::Hijri::new_umm_al_qura(), &locale, iso, pattern),
        "japanese" => write_in(cal::Japanese::new(), &locale, iso, pattern),
        "persian" => write_in(cal::Persian, &locale, iso, pattern),
        "roc" => write_in(cal::Roc, &locale, iso, pattern),
        _ => None,
    }
}

// ---- CLDR date layouts (D-441) ------------------------------------------------------------------

/// The date fields a skeleton or pattern can hold, in this order: era, year, month, day, weekday.
const DATE_KINDS: usize = 5;

/// What a date layout is asked for: a `dateStyle` (0 full … 3 short), or the width of each date
/// field (`DATE_KINDS` order, 0 when absent) as the letters of an LDML skeleton count them —
/// `y`/`yy`, `M`…`MMMMM`, `d`/`dd`, `G`/`GGGG`/`GGGGG`, `EEE`/`EEEE`/`EEEEE`.
pub(in crate::intl) enum DateRequest {
    Style(usize),
    Fields([usize; DATE_KINDS]),
}

/// The field kind (`DATE_KINDS` order) of a pattern or skeleton letter, `None` for a letter that
/// is not a date field.
fn date_kind(letter: char) -> Option<usize> {
    match letter {
        'G' => Some(0),
        'y' | 'Y' | 'u' | 'r' | 'U' => Some(1),
        'M' | 'L' => Some(2),
        'd' => Some(3),
        'E' | 'c' => Some(4),
        _ => None,
    }
}

/// Whether a field of kind `kind` and width `width` is text (a name) rather than a number.
fn is_text(kind: usize, width: usize) -> bool {
    match kind {
        0 | 4 => true,
        2 => width >= 3,
        _ => false,
    }
}

/// The widths of the date fields of an `availableFormats` skeleton, `None` when it has any other.
fn skeleton_widths(skeleton: &str) -> Option<[usize; DATE_KINDS]> {
    let mut widths = [0; DATE_KINDS];
    for letter in skeleton.chars() {
        widths[date_kind(letter)?] += 1;
    }
    Some(widths)
}

/// The locale's bundled patterns for `calendar`: the language's, or for Chinese the traditional
/// script's when the locale is written in it (`zh-Hant`, `zh-TW`, `zh-HK`, `zh-MO`).
fn date_patterns(locale: &Locale, calendar: &str) -> Option<&'static super::data::DatePatterns> {
    use super::data::date_patterns::DATE_PATTERNS;
    let language = locale.id.language.as_str();
    let traditional = language == "zh"
        && (locale.id.script.is_some_and(|s| s.as_str() == "Hant")
            || (locale.id.script.is_none()
                && locale
                    .id
                    .region
                    .is_some_and(|r| matches!(r.as_str(), "TW" | "HK" | "MO"))));
    let key = match (calendar, traditional) {
        ("gregory" | "iso8601", true) => "zh-Hant".to_owned(),
        ("gregory" | "iso8601", false) => language.to_owned(),
        (_, false) => format!("{language}/{calendar}"),
        (_, true) => return None,
    };
    DATE_PATTERNS
        .binary_search_by(|(k, _)| (*k).cmp(key.as_str()))
        .ok()
        .map(|index| &DATE_PATTERNS[index].1)
}

/// The `availableFormats` pattern that best matches the requested field widths, with its field
/// widths adjusted to the request — LDML's skeleton matching (UTS #35 §2.6.2.1) as ICU's
/// `DateTimePatternGenerator` does it, for date fields:
///
/// - a skeleton must have exactly the requested fields;
/// - of those, the one with the smallest distance wins, a field that is text where the request
///   is numeric (or the reverse) costing `0x100` and a difference in width its size;
/// - each field of the pattern then takes the requested width, unless the skeleton already had
///   that width or the pattern writes the field as text where the skeleton has a number (or the
///   reverse). The letter is the pattern's (`L`, `c`, `r` stay), and a cyclic or related year
///   (`U`, `r`) keeps its width.
fn best_pattern(
    available: &[(&'static str, &'static str)],
    request: &[usize; DATE_KINDS],
) -> Option<String> {
    let mut best: Option<(usize, &str, [usize; DATE_KINDS])> = None;
    for &(skeleton, pattern) in available {
        let Some(widths) = skeleton_widths(skeleton) else {
            continue;
        };
        let mut distance = 0;
        let mut fits = true;
        for kind in 0..DATE_KINDS {
            let (asked, has) = (request[kind], widths[kind]);
            if (asked == 0) != (has == 0) {
                fits = false;
                break;
            }
            if asked == 0 {
                continue;
            }
            distance += if is_text(kind, asked) == is_text(kind, has) {
                asked.abs_diff(has)
            } else {
                0x100
            };
        }
        if fits && best.is_none_or(|(d, _, _)| distance < d) {
            best = Some((distance, pattern, widths));
        }
    }
    let (_, pattern, widths) = best?;
    Some(adjust_widths(pattern, request, &widths))
}

/// `pattern` with each date field widened or narrowed to the request (see [`best_pattern`]).
fn adjust_widths(
    pattern: &str,
    request: &[usize; DATE_KINDS],
    skeleton: &[usize; DATE_KINDS],
) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    let mut quoted = false;
    while index < chars.len() {
        let letter = chars[index];
        if letter == '\'' {
            quoted = !quoted;
            out.push(letter);
            index += 1;
            continue;
        }
        let mut run = 1;
        while index + run < chars.len() && chars[index + run] == letter {
            run += 1;
        }
        let width = match date_kind(letter) {
            Some(kind)
                if !quoted
                    && request[kind] != 0
                    && skeleton[kind] != request[kind]
                    && !matches!(letter, 'U' | 'r')
                    && is_text(kind, run) == is_text(kind, skeleton[kind]) =>
            {
                request[kind]
            }
            _ => run,
        };
        out.extend(std::iter::repeat_n(letter, width));
        index += run;
    }
    out
}

/// The CLDR date pattern `locale` lays out `request` with in `calendar`, and the glue
/// (`{1}` the date, `{0}` the time) that joins it to a time: `None` when no patterns for the
/// locale and calendar are bundled, or none has the requested fields.
pub(in crate::intl) fn cldr_date_pattern(
    locale: &str,
    calendar: &str,
    request: &DateRequest,
) -> Option<(String, &'static str)> {
    let patterns = date_patterns(&parse(locale), calendar)?;
    match *request {
        DateRequest::Style(style) => Some((
            patterns.styles.get(style)?.to_string(),
            patterns.glue_at_time.get(style)?,
        )),
        DateRequest::Fields(ref widths) => {
            let pattern = best_pattern(patterns.available, widths)?;
            let glue = match widths[2] {
                4 if widths[4] != 0 => patterns.glue[0],
                4 => patterns.glue[1],
                3 => patterns.glue[2],
                _ => patterns.glue[3],
            };
            Some((pattern, glue))
        }
    }
}

/// The name of the IANA zone `zone` written by the CLDR zone `pattern` (`z`, `zzzz`, `v`,
/// `vvvv`) for `locale`, at the wall-clock time `local` when its offset is `offset_seconds`
/// (which picks standard or daylight names). `None` without data for the zone.
pub(in crate::intl) fn zone_display_name(
    locale: &str,
    zone: &str,
    offset_seconds: i32,
    local: (i32, u8, u8, u8, u8, u8),
    pattern: &str,
) -> Option<String> {
    let id = icu_time::TimeZone::from_iana_id(zone);
    if id.is_unknown() {
        return None;
    }
    let offset = icu_time::zone::UtcOffset::try_from_seconds(offset_seconds).ok()?;
    let date_time = icu_time::DateTime {
        date: Date::try_new_iso(local.0, local.1, local.2).ok()?,
        time: icu_time::Time::try_new(local.3, local.4, local.5, 0).ok()?,
    };
    let info = id.with_offset(Some(offset)).at_date_time(date_time);
    let pattern = DateTimePattern::try_from_pattern_str(pattern).ok()?;
    let mut names: FixedCalendarDateTimeNames<(), ZoneFieldSet> =
        FixedCalendarDateTimeNames::try_new((&parse(locale)).into()).ok()?;
    let formatter = names.include_for_pattern(&pattern).ok()?;
    let mut sink = Fields::default();
    formatter
        .format(&info)
        .try_write_to_parts(&mut sink)
        .ok()?
        .ok()?;
    Some(sink.parts.into_iter().map(|(_, text)| text).collect())
}

/// The offset from UTC, in milliseconds, of the IANA zone `zone` at the instant `epoch_ms`, from
/// the time-zone database `Temporal` carries. `None` for a zone it does not know.
#[cfg(feature = "temporal")]
pub(in crate::intl) fn zone_offset_milliseconds(zone: &str, epoch_ms: f64) -> Option<i64> {
    let zone = crate::temporal::with_primary_rules(
        temporal_rs::TimeZone::try_from_identifier_str(zone).ok()?,
    );
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a time value is an integer within ±8.64e15"
    )]
    let nanoseconds = i128::from(epoch_ms as i64) * 1_000_000;
    let zoned =
        temporal_rs::ZonedDateTime::try_new(nanoseconds, zone, temporal_rs::Calendar::ISO).ok()?;
    Some(zoned.offset_nanoseconds() / 1_000_000)
}

/// Without `Temporal` compiled in there is no time-zone database: named zones format as UTC.
#[cfg(not(feature = "temporal"))]
pub(in crate::intl) fn zone_offset_milliseconds(_zone: &str, _epoch_ms: f64) -> Option<i64> {
    None
}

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
    let zone = temporal_rs::TimeZone::try_from_identifier_str(zone).ok()?;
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

//! `Date`, as a time value and the arithmetic on it.
//!
//! A `Date` is one number: milliseconds since 1970-01-01T00:00:00Z. Everything else —
//! `getMonth`, `setDate`, the constructor's seven arguments — is arithmetic on that number.
//!
//! # `Invalid Date` is a real, reachable state
//!
//! The time value must be an **integer** with magnitude at most `8.64e15` (100 million days
//! either side of the epoch). Anything else — a fraction, a larger number, `NaN` — becomes
//! `NaN`, and the `Date` is permanently invalid. `new Date(8.64e15 + 1).getTime()` is `NaN`,
//! not a clamped value.
//!
//! That is `TimeClip`, and it must run on **every** construction and mutation. An
//! implementation that clamped instead of invalidating would let a date silently become a
//! different date, which is worse than an obviously broken one.
//!
//! # Months wrap; days are 1-based and months are not
//!
//! `new Date(2020, 12, 1)` is **January 2021**, because month 12 is one past December (month
//! 11). `new Date(2020, 0, 0)` is **31 December 2019**, because day 0 is the day before the
//! first. Both are specified, both are used deliberately — `new Date(y, m + 1, 0)` is the
//! idiomatic "last day of month m".
//!
//! And `getMonth` is **0-based** while `getDate` is **1-based**. That inconsistency is in the
//! language, not in this implementation, and normalising it here would make every ported
//! program wrong by one month.
//!
//! # Only UTC
//!
//! Local-time accessors need the host's zone and its historical transition table, which is
//! M15's to supply. Implementing them here against a guess would produce a date that is right
//! in one timezone and silently wrong in the rest.

/// The largest magnitude a time value may have: 100 million days in milliseconds.
pub const MAX_TIME: f64 = 8.64e15;

/// Milliseconds in a day.
pub const MS_PER_DAY: f64 = 86_400_000.0;

/// `TimeClip` — the rule that makes `Invalid Date` reachable.
///
/// Returns `NaN` for a non-finite value, for one beyond [`MAX_TIME`], and truncates a
/// fractional one toward zero. Clamping instead would let a date silently become a *different*
/// date, which is worse than an obviously broken one.
#[must_use]
pub fn time_clip(time: f64) -> f64 {
    if !time.is_finite() || time.abs() > MAX_TIME {
        return f64::NAN;
    }
    // Truncate toward zero, not floor: -1.5 ms becomes -1, matching `ToIntegerOrInfinity`.
    let truncated = time.trunc();
    // `-0` is normalised to `0`, so two dates one millisecond either side of the epoch do not
    // compare unequal through a sign nobody can see.
    if truncated == 0.0 { 0.0 } else { truncated }
}

/// Whether a year is a leap year.
///
/// Divisible by 4, except centuries, unless divisible by 400. 1900 was not a leap year and
/// 2000 was — the case that a naive `% 4` gets wrong once a century and that shipped in a
/// great many spreadsheets.
#[must_use]
pub fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Days in a month, 0-based as JavaScript numbers them.
#[must_use]
pub fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        0 | 2 | 4 | 6 | 7 | 9 | 11 => 31,
        3 | 5 | 8 | 10 => 30,
        1 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Days since the epoch for a civil date, with **month 0 = January**.
///
/// Months and days outside their usual range are *not* errors: they roll over, which is what
/// makes `new Date(y, m + 1, 0)` the last day of month `m`.
#[must_use]
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    // Normalise the month first, carrying into the year. This is what makes month 12 mean
    // January of the next year rather than a failure.
    let year = year + month.div_euclid(12);
    let month = month.rem_euclid(12);

    // Howard Hinnant's civil-from-days, shifted so March starts the year and the leap day lands
    // at the end. `day` is left un-normalised and added at the end, so day 0 and day 32 both
    // roll the way the specification says.
    let y = if month <= 1 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let year_of_era = y - era * 400;
    let month_shifted = if month <= 1 { month + 10 } else { month - 2 };
    let day_of_year = (153 * month_shifted + 2) / 5;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468 + (day - 1)
}

/// The civil date for a day count, as `(year, month, day)` with month 0-based.
#[must_use]
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_shifted + 2) / 5 + 1;
    let month = if month_shifted < 10 {
        month_shifted + 2
    } else {
        month_shifted - 10
    };
    let year = if month <= 1 { year + 1 } else { year };
    (year, month, day)
}

/// `MakeTime` — milliseconds within a day. Components roll over rather than erroring.
///
/// **Each part is truncated and a non-finite one is `NaN`**, and the arithmetic is the
/// specification's own sequence of separate `*` and `+` — not a fused multiply-add, whose single
/// rounding answers differently once the parts are large enough to lose precision
/// (`Date.UTC(1970, 0, 1, 80063993375, 29, 1, -288230376151711740)` is exactly 29312).
#[must_use]
pub fn make_time(hour: f64, minute: f64, second: f64, millisecond: f64) -> f64 {
    if !(hour.is_finite() && minute.is_finite() && second.is_finite() && millisecond.is_finite()) {
        return f64::NAN;
    }
    let (h, m, s, ms) = (
        hour.trunc(),
        minute.trunc(),
        second.trunc(),
        millisecond.trunc(),
    );
    ((h * 3_600_000.0 + m * 60_000.0) + s * 1000.0) + ms
}

/// `MakeDate` — a day count and a time within it, combined; `NaN` when either is not finite.
/// Separate operations for the same reason as [`make_time`].
#[must_use]
pub fn make_date(day: f64, time: f64) -> f64 {
    if !day.is_finite() || !time.is_finite() {
        return f64::NAN;
    }
    let value = day * MS_PER_DAY + time;
    if value.is_finite() { value } else { f64::NAN }
}

/// A full time value from civil components, with `Invalid Date` for anything out of range.
///
/// Month and day roll over: `(2020, 12, 1)` is January 2021 and `(2020, 0, 0)` is 31 December
/// 2019.
#[must_use]
pub fn time_from_civil(
    year: i64,
    month: i64,
    day: i64,
    hour: f64,
    minute: f64,
    second: f64,
    millisecond: f64,
) -> f64 {
    let days = days_from_civil(year, month, day);
    #[expect(
        clippy::cast_precision_loss,
        reason = "TimeClip rejects anything past 8.64e15 ms, far inside f64's exact-integer range"
    )]
    let combined = make_date(days as f64, make_time(hour, minute, second, millisecond));
    time_clip(combined)
}

/// The day number a time value falls in, flooring so that times before the epoch go the right
/// way.
///
/// Truncating instead would put 1969-12-31T23:00Z in day 0 rather than day -1, which is the
/// classic off-by-one for every date before 1970.
#[must_use]
pub fn day_from_time(time: f64) -> f64 {
    (time / MS_PER_DAY).floor()
}

/// Milliseconds within the day, always non-negative.
///
/// `rem_euclid` rather than `%`: for a negative time value the plain remainder is negative,
/// and an hour of -1 is not a time of day.
#[must_use]
pub fn time_within_day(time: f64) -> f64 {
    time.rem_euclid(MS_PER_DAY)
}

/// The day of the week, `0` = Sunday.
///
/// The epoch was a **Thursday**, which is why the offset is 4 and not 0. Getting that constant
/// wrong shifts every weekday in the program by a fixed amount, which looks like a timezone
/// bug and is not.
#[must_use]
pub fn week_day(time: f64) -> Option<u8> {
    if time.is_nan() {
        return None;
    }
    let day = day_from_time(time);
    let weekday = (day + 4.0).rem_euclid(7.0);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "rem_euclid(7) is in 0..7"
    )]
    Some(weekday as u8)
}

/// The broken-down UTC fields of a time value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fields {
    /// Full year, not offset by 1900.
    pub year: i64,
    /// **0-based**, as `getMonth` reports it.
    pub month: i64,
    /// **1-based**, as `getDate` reports it.
    pub day: i64,
    /// Hour, 0-23.
    pub hour: i64,
    /// Minute, 0-59.
    pub minute: i64,
    /// Second, 0-59.
    pub second: i64,
    /// Millisecond, 0-999.
    pub millisecond: i64,
    /// 0 = Sunday.
    pub week_day: u8,
}

/// Breaks a time value into UTC fields, or `None` for an invalid date.
///
/// `None` rather than zeroes: every accessor on an `Invalid Date` reports `NaN`, and returning
/// plausible-looking components would let an invalid date print as 1 January 1970.
#[must_use]
pub fn fields(time: f64) -> Option<Fields> {
    if time.is_nan() {
        return None;
    }
    let day = day_from_time(time);
    let within = time_within_day(time);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "both are bounded by TimeClip's 8.64e15 ms limit"
    )]
    let (year, month, date) = civil_from_days(day as i64);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "rem_euclid keeps this under 86_400_000 and non-negative"
    )]
    let ms = within as i64;
    Some(Fields {
        year,
        month,
        day: date,
        hour: ms / 3_600_000,
        minute: (ms / 60_000) % 60,
        second: (ms / 1000) % 60,
        millisecond: ms % 1000,
        week_day: week_day(time)?,
    })
}

/// `Date.prototype.toISOString`, or `None` for an invalid date.
///
/// `toISOString` **throws** a `RangeError` on an invalid date rather than returning
/// `"Invalid Date"` — unlike `toString`, which returns it. Two methods on the same object with
/// different failure modes, and reporting `None` lets the caller pick the right one.
#[must_use]
pub fn to_iso_string(time: f64) -> Option<String> {
    let f = fields(time)?;
    // Years outside 0..9999 use the expanded six-digit form with a mandatory sign.
    let year = if (0..=9999).contains(&f.year) {
        format!("{:04}", f.year)
    } else {
        format!("{}{:06}", if f.year < 0 { '-' } else { '+' }, f.year.abs())
    };
    Some(format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        f.month + 1,
        f.day,
        f.hour,
        f.minute,
        f.second,
        f.millisecond
    ))
}

/// `Date.prototype.toString` for an invalid date.
pub const INVALID_DATE: &str = "Invalid Date";

/// The three-letter day names, Sunday first, as `Date.prototype.toString` spells them.
///
/// **Not localised, and that is the specification's own choice** for `toString` and
/// `toUTCString`: both have a fixed English form, which is why a test can compare against a
/// literal at all. `toLocaleString` is the one that may vary.
const DAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// The three-letter month names, January first.
const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A year as `toString` spells it: at least four digits, and a leading `-` for a negative one
/// (`-0001` — the six-digit expanded form is `toISOString`'s, not this one's).
fn year_text(year: i64) -> String {
    if year < 0 {
        return format!("-{:04}", year.abs());
    }
    format!("{year:04}")
}

/// `Date.prototype.toDateString` — `"Thu Jan 01 1970"`.
#[must_use]
pub fn to_date_string(time: f64) -> Option<String> {
    let f = fields(time)?;
    let day = DAY_NAMES.get(f.week_day as usize)?;
    let month = MONTH_NAMES.get(usize::try_from(f.month).ok()?)?;
    Some(format!("{day} {month} {:02} {}", f.day, year_text(f.year)))
}

/// `Date.prototype.toTimeString` — `"00:00:00 GMT+0000 (Coordinated Universal Time)"`.
///
/// **The engine keeps one zone, and it is UTC.** `getTimezoneOffset` answers zero, so
/// printing a local offset here would contradict it; the two have to agree or a program that
/// reconstructs a date from its own printed form lands an hour out.
#[must_use]
pub fn to_time_string(time: f64) -> Option<String> {
    let f = fields(time)?;
    Some(format!(
        "{:02}:{:02}:{:02} GMT+0000 (Coordinated Universal Time)",
        f.hour, f.minute, f.second
    ))
}

/// `Date.prototype.toString` — `"Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)"`.
#[must_use]
pub fn to_date_time_string(time: f64) -> Option<String> {
    Some(format!(
        "{} {}",
        to_date_string(time)?,
        to_time_string(time)?
    ))
}

/// `Date.prototype.toUTCString` — `"Thu, 01 Jan 1970 00:00:00 GMT"`.
///
/// A different order and a comma, which is the whole difference from `toString` and the
/// reason it cannot be spelled as a reformat of it.
#[must_use]
pub fn to_utc_string(time: f64) -> Option<String> {
    let f = fields(time)?;
    let day = DAY_NAMES.get(f.week_day as usize)?;
    let month = MONTH_NAMES.get(usize::try_from(f.month).ok()?)?;
    Some(format!(
        "{day}, {:02} {month} {} {:02}:{:02}:{:02} GMT",
        f.day,
        year_text(f.year),
        f.hour,
        f.minute,
        f.second
    ))
}

/// `Date.parse` — the time value a string names, or `NaN` for one this does not read.
///
/// **The Date Time String Format first, strictly**: an out-of-range field (`2000-13-01`,
/// `T25:00`) or a stray character is not a near miss to round off but not that format at all.
/// Then the forms `toString`, `toUTCString` and `toDateString` produce, which the
/// specification requires to round-trip through `parse`. A missing offset is local time for a
/// date-time and UTC for a date alone — the same here, where local time is UTC.
#[must_use]
pub fn parse(text: &str) -> f64 {
    parse_iso(text)
        .or_else(|| parse_printed(text.trim()))
        .map_or(f64::NAN, time_clip)
}

/// [`parse`] with the browser heuristics of [`parse_heuristic`] (D-451): the Date Time String
/// Format first, then the heuristics — which read this engine's printed forms too, and read
/// `may 1 0` as the year 2000 as `5/1/0` is, where the printed forms' reader takes `0` literally
/// — then the printed forms for anything the heuristics refuse. Separate from [`parse`], so a
/// runtime links it only into a program that can construct a `Date` from a string.
#[must_use]
pub fn parse_fallback(text: &str) -> f64 {
    parse_iso(text)
        .or_else(|| parse_heuristic(text))
        .or_else(|| parse_printed(text.trim_ascii()))
        .map_or(f64::NAN, time_clip)
}

/// `year` as a non-ISO form writes it: under 50 is 20yy, 50 to 99 is 19yy (D-451).
fn fixup_year(year: i64) -> i64 {
    match year {
        ..50 => year + 2000,
        50..100 => year + 1900,
        _ => year,
    }
}

/// The 1-based month whose English name `word` begins with (three letters at least).
fn month_prefixed(word: &[u8]) -> Option<i64> {
    if word.len() < 3 {
        return None;
    }
    MONTH_NAMES
        .iter()
        .position(|name| name.as_bytes().eq_ignore_ascii_case(&word[..3]))
        .and_then(|index| i64::try_from(index + 1).ok())
}

/// Up to `limit` digits at `*at`, advancing past them; `None` (and `*at` untouched) for none.
fn up_to_digits(chars: &[u8], at: &mut usize, limit: usize) -> Option<(i64, usize)> {
    let start = *at;
    let mut value = 0i64;
    while *at < chars.len() && *at - start < limit && chars[*at].is_ascii_digit() {
        value = value * 10 + i64::from(chars[*at] - b'0');
        *at += 1;
    }
    (*at > start).then_some((value, *at - start))
}

/// `dd-MMM-yyyy`, `MMM-dd-yy` (a month name already read) and the like: `(year, month, day)`.
fn dashed_named_prefix(chars: &[u8], at: &mut usize, month: i64) -> Option<(i64, i64, i64)> {
    let mut i = *at;
    let (mut day, mut day_digits) = up_to_digits(chars, &mut i, 6)?;
    if chars.get(i) != Some(&b'-') {
        return None;
    }
    i += 1;
    let mut named = month;
    if month < 0 {
        let start = i;
        while i < chars.len() && chars[i].is_ascii_alphabetic() {
            i += 1;
        }
        named = month_prefixed(&chars[start..i])?;
        if chars.get(i) != Some(&b'-') {
            return None;
        }
        i += 1;
    }
    let (mut year, mut year_digits) = up_to_digits(chars, &mut i, 6)?;
    if chars.get(i).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    if day > 31 && year <= 31 && year_digits < 4 {
        std::mem::swap(&mut day, &mut year);
        std::mem::swap(&mut day_digits, &mut year_digits);
    }
    if day > 31 || day_digits > 2 {
        return None;
    }
    *at = i;
    Some((fixup_year(year), named, day))
}

/// `yyyy-m-d`, `m-d-yyyy` with one- or two-digit fields — a date ahead of a space-separated time.
fn dashed_numeric_prefix(chars: &[u8], at: &mut usize) -> Option<(i64, i64, i64)> {
    let mut i = *at;
    let (first, _) = up_to_digits(chars, &mut i, 6)?;
    if chars.get(i) != Some(&b'-') {
        return None;
    }
    i += 1;
    let (second, _) = up_to_digits(chars, &mut i, 2)?;
    if chars.get(i) != Some(&b'-') {
        return None;
    }
    i += 1;
    let (third, _) = up_to_digits(chars, &mut i, 6)?;
    // 1 to 12 first is a month; 0 or past 31 a year; 13 to 31 is ambiguous.
    let (year, month, day) = match first {
        1..=12 => (third, first, second),
        0 | 32.. => (first, second, third),
        _ => return None,
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    *at = i;
    Some((fixup_year(year), month, day))
}

/// The implementation-defined fallback of `Date.parse` (§21.4.3.2: "any implementation-specific
/// heuristics"), for strings neither the Date Time String Format nor the printed forms read
/// (D-451). It reads what browsers read, with SpiderMonkey's rules where they differ:
/// `1997-3-8 1:1:1.5` (one-digit fields, a space for the `T`), `3/8/97` and `97/3/8` (two-digit
/// years: under 50 is 20yy, else 19yy), `8 Mar 1997`, `1997 Mar 8` and `Mar 1997 8` (a written
/// month in any position), `12:30 PM`, `GMT-3`, `EST`, and parenthesised comments. A field it
/// cannot place makes the whole string `NaN`. Local time is UTC here, so no offset is local.
#[expect(
    clippy::too_many_lines,
    reason = "one left-to-right scan whose state is the fields read so far"
)]
fn parse_heuristic(text: &str) -> Option<f64> {
    // Read as bytes: every character the scan places is ASCII, so any other byte is the "any other
    // character" that fails it — outside a parenthesised comment, which skips anything. U+202F
    // (NARROW NO-BREAK SPACE, which `toLocaleString` puts before AM/PM) reads as a space.
    let normalized = text.replace('\u{202F}', " ");
    let chars = normalized.as_bytes();
    let length = chars.len();
    if length == 0 {
        return None;
    }
    let is_delimiter = |c: u8| matches!(c, b' ' | b',' | b'.' | b'-' | b'/');
    let mut at = 0;
    let mut month = -1i64;
    let mut seen_month_name = false;
    // Words before the first number: a weekday is skipped, a month remembered.
    while at < length {
        let c = chars[at];
        if is_delimiter(c) {
            at += 1;
            continue;
        }
        if !c.is_ascii_alphabetic() {
            break;
        }
        let start = at;
        while at < length && chars[at].is_ascii_alphabetic() {
            at += 1;
        }
        if at >= length {
            return None;
        }
        if let Some(named) = month_prefixed(&chars[start..at]) {
            month = named;
            seen_month_name = true;
            if chars[at].is_ascii_digit() {
                break;
            }
        } else if !is_delimiter(chars[at]) {
            return None;
        }
        at += 1;
    }
    let (mut year, mut day) = (-1i64, -1i64);
    let (mut hour, mut minute, mut second, mut millisecond) = (-1i64, -1i64, -1i64, 0i64);
    let mut offset = -1i64;
    let mut previous = 0;
    let mut seen_plus_minus = false;
    let mut seen_full_year = false;
    let mut negative_year = false;
    let mut seen_gmt = false;
    let dashed = dashed_named_prefix(chars, &mut at, month)
        .or_else(|| dashed_numeric_prefix(chars, &mut at));
    if let Some((y, m, d)) = dashed {
        if chars
            .get(at)
            .is_some_and(|c| matches!(*c, b'T' | b':' | b'+'))
        {
            return None;
        }
        (year, month, day) = (y, m, d);
    }
    while at < length {
        let c = chars[at];
        at += 1;
        if matches!(c, b'+' | b'-')
            && ((seen_plus_minus && year != -1)
                || (year != -1
                    && hour == -1
                    && !seen_gmt
                    && !(at >= 2 && chars[at - 2].is_ascii_digit())))
        {
            return None;
        }
        if c <= b' ' || c == b'.' || c == b',' {
            continue;
        }
        if matches!(c, b'/' | b':' | b'+') {
            previous = c;
            continue;
        }
        if c == b'-' {
            if chars.get(at).is_some_and(u8::is_ascii_digit) {
                previous = c;
            }
            continue;
        }
        if c == b'(' {
            let mut depth = 1;
            while at < length {
                let inner = chars[at];
                at += 1;
                if inner == b'(' {
                    depth += 1;
                } else if inner == b')' {
                    depth -= 1;
                    if depth <= 0 {
                        break;
                    }
                }
            }
            continue;
        }
        if c.is_ascii_digit() {
            let start = at - 1;
            let mut n = i64::from(c - b'0');
            // Capped well past any field, so the arithmetic below cannot overflow.
            while at < length && chars[at].is_ascii_digit() {
                n = (n * 10 + i64::from(chars[at] - b'0')).min(10_000_000_000);
                at += 1;
            }
            let digits = at - start;
            let next = chars.get(at).copied().unwrap_or(0);
            let at_end = at >= length;
            if previous == b'-' && (offset != 0 || seen_plus_minus) && digits >= 4 && year < 0 {
                // A negative, possibly zero-padded year (`-0001`), not an offset like `-08`.
                year = n;
                seen_full_year = true;
                negative_year = true;
            } else if matches!(previous, b'+' | b'-') && (seen_gmt || hour != -1) {
                // An offset: `GMT-3`, `-0430`; the `:30` of `GMT+4:30` comes below.
                seen_plus_minus = true;
                let mut minutes = if n < 24 && digits <= 2 {
                    n * 60
                } else {
                    n % 100 + n / 100 * 60
                };
                if previous == b'+' {
                    minutes = -minutes;
                }
                if offset != 0 && offset != -1 {
                    return None;
                }
                offset = minutes;
            } else if previous == b'/' && month >= 0 && day >= 0 && year < 0 {
                if next <= b' ' || next == b',' || next == b'/' || at_end {
                    year = n;
                    seen_full_year = digits >= 4;
                } else {
                    return None;
                }
            } else if next == b':' {
                if hour < 0 {
                    hour = n;
                } else if minute < 0 {
                    minute = n;
                } else {
                    return None;
                }
            } else if next == b'/' {
                // Kept 1-based until it is known to be the month.
                if month < 0 {
                    month = n;
                } else if day < 0 {
                    day = n;
                } else {
                    return None;
                }
            } else if !at_end
                && next != b','
                && next > b' '
                && next != b'-'
                && next != b'('
                && (next != b'.' || second != -1)
                && !(hour != -1 && matches!(next, b'Z' | b'z' | b'+'))
                && (!next.is_ascii_alphabetic()
                    || (month != -1
                        && !(matches!(next, b'A' | b'a' | b'P' | b'p')
                            && at + 1 < length
                            && matches!(chars[at + 1], b'M' | b'm'))))
            {
                return None;
            } else if seen_plus_minus && n < 60 {
                offset = if offset < 0 { offset - n } else { offset + n };
            } else if hour >= 0 && minute < 0 {
                minute = n;
            } else if previous == b':' && minute >= 0 && second < 0 {
                second = n;
                if next == b'.' {
                    at += 1;
                    let start = at;
                    let mut factor = 100;
                    millisecond = 0;
                    while at < length && chars[at].is_ascii_digit() {
                        if at - start < 3 {
                            millisecond += i64::from(chars[at] - b'0') * factor;
                            factor /= 10;
                        }
                        at += 1;
                    }
                    if at == start {
                        return None;
                    }
                }
            } else if month < 0 {
                month = n;
            } else if day < 0 {
                day = n;
            } else if year < 0 {
                year = n;
                seen_full_year = digits >= 4;
            } else {
                return None;
            }
            previous = 0;
            continue;
        }
        if c.is_ascii_alphabetic() {
            let start = at - 1;
            while at < length && chars[at].is_ascii_alphabetic() {
                at += 1;
            }
            let word = &chars[start..at];
            if let Some(named) = month_prefixed(word) {
                // A second month name replaces the first; a first one moves a number already
                // read as the month on to the day or the year.
                if !seen_month_name && month >= 0 {
                    if day < 0 {
                        day = month;
                    } else if year < 0 {
                        // `f l month` reads as `f month l` and `month f l` do.
                        if day > 0 {
                            year = day;
                            day = month;
                        } else {
                            year = month;
                        }
                    } else {
                        return None;
                    }
                }
                seen_month_name = true;
                month = named;
                previous = 0;
                continue;
            }
            let lower = String::from_utf8_lossy(word).to_ascii_lowercase();
            match lower.as_str() {
                "am" | "pm" => {
                    if !(0..=12).contains(&hour) {
                        return None;
                    }
                    if lower == "am" && hour == 12 {
                        hour = 0;
                    } else if lower == "pm" && hour != 12 {
                        hour += 12;
                    }
                }
                "gmt" | "z" | "ut" | "utc" => {
                    seen_gmt = true;
                    offset = 0;
                }
                "est" => offset = 5 * 60,
                "edt" | "cst" => offset = if lower == "edt" { 4 * 60 } else { 6 * 60 },
                "cdt" | "mst" => offset = if lower == "cdt" { 5 * 60 } else { 7 * 60 },
                "mdt" | "pst" => offset = if lower == "mdt" { 6 * 60 } else { 8 * 60 },
                "pdt" => offset = 7 * 60,
                _ => return None,
            }
            previous = 0;
            continue;
        }
        return None;
    }
    // A lone number: 1 to 12 is that month of 2001, 13 to 31 nothing, anything else a year.
    if month != -1 && year < 0 && day < 0 {
        if (13..=31).contains(&month) {
            return None;
        }
        day = 1;
        if (1..=12).contains(&month) {
            year = 2001;
        } else {
            year = fixup_year(month);
            month = 1;
        }
    }
    if year < 0 || month < 0 || day < 0 {
        return None;
    }
    if dashed.is_none() {
        if seen_month_name {
            // `month f l`, `f month l` and `f l month` are one date: the year is `l`, or `f` when
            // that cannot be a day.
            if day >= 100 && month >= 100 {
                return None;
            }
            if year > 0 && (day == 0 || day > 31) && !seen_full_year {
                std::mem::swap(&mut year, &mut day);
            }
            if day <= 0 || day > 31 {
                return None;
            }
        } else if (1..=12).contains(&month) && (1..=31).contains(&day) {
            // month/day/year
        } else if month > 31 && day <= 12 && year <= 31 && !seen_full_year {
            // year/month/day
            (year, month, day) = (month, day, year);
        } else {
            return None;
        }
        // A year written with four digits or more is that year (`-0001`, as `toString` prints it).
        if !seen_full_year {
            year = fixup_year(year);
        }
        if negative_year {
            year = -year;
        }
    }
    let shift = if offset == -1 { 0 } else { offset * 60_000 };
    #[expect(
        clippy::cast_precision_loss,
        reason = "every field is a bounded run of digits"
    )]
    let time = make_date(
        days_from_civil(year, month - 1, day) as f64,
        make_time(
            hour.max(0) as f64,
            minute.max(0) as f64,
            second.max(0) as f64,
            millisecond as f64,
        ),
    ) + shift as f64;
    Some(time)
}

/// Exactly `count` ASCII digits at `*at`, advancing past them.
fn digits(bytes: &[u8], at: &mut usize, count: usize) -> Option<i64> {
    let field = bytes.get(*at..*at + count)?;
    if !field.iter().all(u8::is_ascii_digit) {
        return None;
    }
    *at += count;
    Some(
        field
            .iter()
            .fold(0, |sum, digit| sum * 10 + i64::from(digit - b'0')),
    )
}

/// The time value of validated civil fields (1-based month), before any offset.
fn civil_time(year: i64, month: i64, day: i64, clock: [i64; 4]) -> Option<f64> {
    let [hour, minute, second, millisecond] = clock;
    let valid = (1..=12).contains(&month)
        && (1..=days_in_month(year, month - 1)).contains(&day)
        && (0..=59).contains(&minute)
        && (0..=59).contains(&second)
        && ((0..=23).contains(&hour)
            || (hour == 24 && minute == 0 && second == 0 && millisecond == 0));
    if !valid {
        return None;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "every field is a handful of digits"
    )]
    let time = make_date(
        days_from_civil(year, month - 1, day) as f64,
        make_time(
            hour as f64,
            minute as f64,
            second as f64,
            millisecond as f64,
        ),
    );
    Some(time)
}

/// `YYYY[-MM[-DD]][THH:mm[:ss[.sss]][Z|±HH:mm]]`, with `±YYYYYY` for an expanded year.
// Inlined into each parse, as it was into the one before there were two (D-451).
#[inline(always)]
fn parse_iso(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    let mut at = 0;
    let year = match bytes.first()? {
        sign @ (b'+' | b'-') => {
            at = 1;
            let year = digits(bytes, &mut at, 6)?;
            // **`-000000` is not a year**: zero is positive and spelled `+000000`.
            if *sign == b'-' && year == 0 {
                return None;
            }
            if *sign == b'-' { -year } else { year }
        }
        _ => digits(bytes, &mut at, 4)?,
    };
    let (mut month, mut day) = (1, 1);
    if bytes.get(at) == Some(&b'-') {
        at += 1;
        month = digits(bytes, &mut at, 2)?;
        if bytes.get(at) == Some(&b'-') {
            at += 1;
            day = digits(bytes, &mut at, 2)?;
        }
    }
    let mut clock = [0; 4];
    let mut offset = 0;
    if bytes.get(at) == Some(&b'T') {
        at += 1;
        clock[0] = digits(bytes, &mut at, 2)?;
        if bytes.get(at) != Some(&b':') {
            return None;
        }
        at += 1;
        clock[1] = digits(bytes, &mut at, 2)?;
        if bytes.get(at) == Some(&b':') {
            at += 1;
            clock[2] = digits(bytes, &mut at, 2)?;
            if bytes.get(at) == Some(&b'.') {
                at += 1;
                let start = at;
                while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                    at += 1;
                }
                if at == start {
                    return None;
                }
                // Milliseconds are the first three digits; any further precision is dropped.
                clock[3] = bytes[start..at]
                    .iter()
                    .chain(std::iter::repeat(&b'0'))
                    .take(3)
                    .fold(0, |sum, digit| sum * 10 + i64::from(digit - b'0'));
            }
        }
        match bytes.get(at) {
            Some(b'Z') => at += 1,
            Some(sign @ (b'+' | b'-')) => {
                let negative = *sign == b'-';
                at += 1;
                let hours = digits(bytes, &mut at, 2)?;
                if bytes.get(at) != Some(&b':') {
                    return None;
                }
                at += 1;
                let minutes = digits(bytes, &mut at, 2)?;
                if hours > 23 || minutes > 59 {
                    return None;
                }
                offset = (hours * 60 + minutes) * if negative { -1 } else { 1 };
            }
            _ => {}
        }
    }
    if at != bytes.len() {
        return None;
    }
    #[expect(clippy::cast_precision_loss, reason = "an offset of under a day")]
    let shift = (offset * 60_000) as f64;
    Some(civil_time(year, month, day, clock)? - shift)
}

/// The 0-based month a three-letter name spells.
fn month_named(word: &str) -> Option<i64> {
    MONTH_NAMES
        .iter()
        .position(|name| name.eq_ignore_ascii_case(word))
        .and_then(|index| i64::try_from(index).ok())
}

/// A run of digits as a number, refusing anything else (and anything absurdly long).
fn number(word: &str) -> Option<i64> {
    if word.is_empty() || word.len() > 9 || !word.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    word.parse().ok()
}

/// The forms this engine prints: `Thu Jan 01 1970 00:00:00 GMT+0000 (…)`,
/// `Thu, 01 Jan 1970 00:00:00 GMT`, and `Thu Jan 01 1970`.
// Inlined into each parse, as it was into the one before there were two (D-451).
#[inline(always)]
fn parse_printed(text: &str) -> Option<f64> {
    // A trailing parenthesised zone name is commentary.
    let text = text.split_once('(').map_or(text, |(head, _)| head);
    let mut words = text
        .split_whitespace()
        .map(|word| word.trim_end_matches(','))
        .peekable();
    if words
        .peek()
        .is_some_and(|word| DAY_NAMES.iter().any(|name| name.eq_ignore_ascii_case(word)))
    {
        words.next();
    }
    let first = words.next()?;
    let second = words.next()?;
    let (month, day) = match month_named(first) {
        Some(month) => (month, number(second)?),
        None => (month_named(second)?, number(first)?),
    };
    let year_word = words.next()?;
    let year = match year_word.strip_prefix('-') {
        Some(digits) => -number(digits)?,
        None => number(year_word)?,
    };
    let mut clock = [0; 4];
    let mut offset = 0;
    for word in words {
        if word.contains(':') {
            let mut parts = word.split(':');
            clock[0] = number(parts.next()?)?;
            clock[1] = number(parts.next()?)?;
            if let Some(second) = parts.next() {
                clock[2] = number(second)?;
            }
            if parts.next().is_some() {
                return None;
            }
            continue;
        }
        let zone = word
            .strip_prefix("GMT")
            .or_else(|| word.strip_prefix("UTC"))
            .or_else(|| word.strip_prefix('Z'))
            .unwrap_or(word);
        if zone.is_empty() {
            continue;
        }
        let (negative, rest) = match zone.as_bytes().first()? {
            b'+' => (false, &zone[1..]),
            b'-' => (true, &zone[1..]),
            _ => return None,
        };
        if rest.len() != 4 {
            return None;
        }
        let value = number(rest)?;
        let (hours, minutes) = (value / 100, value % 100);
        if hours > 23 || minutes > 59 {
            return None;
        }
        offset = (hours * 60 + minutes) * if negative { -1 } else { 1 };
    }
    #[expect(clippy::cast_precision_loss, reason = "an offset of under a day")]
    let shift = (offset * 60_000) as f64;
    Some(civil_time(year, month + 1, day, clock)? - shift)
}

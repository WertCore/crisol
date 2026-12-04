//! The ICU4X half of `Intl` (D-426): plain Rust in, plain Rust out.
//!
//! **The narrow interface a from-scratch implementation replaces.** Nothing here touches a
//! JavaScript value; nothing outside here names an ICU4X type.

use icu_locale::{LocaleCanonicalizer, LocaleExpander};
use icu_locale_core::Locale;

pub(in crate::intl) use super::icu_date::*;
pub(in crate::intl) use super::icu_number::*;
pub(in crate::intl) use super::icu_text::*;

/// Whether `tag` is a structurally valid `unicode_locale_id` as ECMA-402 accepts it
/// (`IsStructurallyValidLanguageTag`, §6.2.1): no grandfathered or private-use-only tags, no
/// duplicate variants (in the tag or its transformed-content language), no duplicate singletons.
pub(super) fn is_structurally_valid(tag: &str) -> bool {
    let parts: Vec<&str> = tag.split('-').collect();
    let alpha = |s: &str| s.bytes().all(|b| b.is_ascii_alphabetic());
    let digit = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let alnum = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric());
    let mut index = 0;
    let language_id = |index: &mut usize, required: bool| -> bool {
        // unicode_language_subtag
        match parts.get(*index) {
            Some(language) if alpha(language) && matches!(language.len(), 2 | 3 | 5..=8) => {
                *index += 1;
            }
            _ => return !required,
        }
        if let Some(script) = parts.get(*index)
            && script.len() == 4
            && alpha(script)
        {
            *index += 1;
        }
        if let Some(region) = parts.get(*index)
            && ((region.len() == 2 && alpha(region)) || (region.len() == 3 && digit(region)))
        {
            *index += 1;
        }
        let mut variants: Vec<String> = Vec::new();
        while let Some(variant) = parts.get(*index) {
            let is_variant = alnum(variant)
                && ((5..=8).contains(&variant.len())
                    || (variant.len() == 4 && variant.as_bytes()[0].is_ascii_digit()));
            if !is_variant {
                break;
            }
            let lower = variant.to_ascii_lowercase();
            if variants.contains(&lower) {
                return false;
            }
            variants.push(lower);
            *index += 1;
        }
        true
    };
    if !language_id(&mut index, true) || parts.get(..index).is_none_or(<[&str]>::is_empty) {
        return false;
    }
    let mut singletons: Vec<u8> = Vec::new();
    while index < parts.len() {
        let singleton = parts[index];
        if singleton.len() != 1 || !alnum(singleton) {
            return false;
        }
        let letter = singleton.as_bytes()[0].to_ascii_lowercase();
        index += 1;
        if letter == b'x' {
            // Private use runs to the end: one or more 1–8 alphanumerics.
            let rest = &parts[index..];
            return !rest.is_empty() && rest.iter().all(|p| alnum(p) && p.len() <= 8);
        }
        if singletons.contains(&letter) {
            return false;
        }
        singletons.push(letter);
        let start = index;
        match letter {
            b'u' => {
                while let Some(part) = parts.get(index) {
                    if !alnum(part) || part.len() < 2 || part.len() > 8 {
                        break;
                    }
                    if part.len() == 2 {
                        // A key: alphanum alpha.
                        if !part.as_bytes()[1].is_ascii_alphabetic() {
                            return false;
                        }
                    } else if part.len() < 3 {
                        return false;
                    }
                    index += 1;
                }
            }
            b't' => {
                // An optional tlang, then tfields (a tkey of alpha digit and one or more values).
                let mut tlang = index;
                if parts
                    .get(index)
                    .is_some_and(|p| alpha(p) && matches!(p.len(), 2 | 3 | 5..=8))
                {
                    if !language_id(&mut tlang, true) {
                        return false;
                    }
                    index = tlang;
                }
                while let Some(key) = parts.get(index) {
                    let bytes = key.as_bytes();
                    if !(key.len() == 2
                        && bytes[0].is_ascii_alphabetic()
                        && bytes[1].is_ascii_digit())
                    {
                        break;
                    }
                    index += 1;
                    let values = index;
                    while parts
                        .get(index)
                        .is_some_and(|p| alnum(p) && (3..=8).contains(&p.len()))
                    {
                        index += 1;
                    }
                    if index == values {
                        return false;
                    }
                }
            }
            _ => {
                while parts
                    .get(index)
                    .is_some_and(|p| alnum(p) && (2..=8).contains(&p.len()))
                {
                    index += 1;
                }
            }
        }
        if index == start {
            return false;
        }
    }
    true
}

/// `CanonicalizeUnicodeLocaleId(tag)` after checking it is structurally valid: the tag in its
/// canonical form, aliases replaced (`cmn` → `zh`, `DD` → `DE`), or `None` when it is not a valid
/// tag.
pub(super) fn canonicalize_tag(tag: &str) -> Option<String> {
    if !tag.is_ascii() || !is_structurally_valid(tag) {
        return None;
    }
    let (mut locale, long) = parse(tag)?;
    LocaleCanonicalizer::new_extended().canonicalize(&mut locale);
    Some(canonicalize_extension_values(&render(
        &locale,
        long.as_deref(),
    )))
}

/// What stands in for a five-to-eight-letter language subtag while ICU4X handles a tag: ICU4X's
/// `Language` holds two or three letters, but `unicode_language_subtag` also allows `alpha{5,8}`
/// (`posix`, `abcdefgh`). No such language has CLDR alias or likely-subtags data, and neither
/// does the private-use `qaa`, so ICU4X treats the stand-in exactly as it would the real one.
const LONG_LANGUAGE_STAND_IN: &str = "qaa";

/// `tag` parsed by ICU4X, with a long language subtag (lowercased) set aside for [`render`].
fn parse(tag: &str) -> Option<(Locale, Option<String>)> {
    let first = tag.split('-').next()?;
    if (5..=8).contains(&first.len()) && first.bytes().all(|b| b.is_ascii_alphabetic()) {
        let rest = &tag[first.len()..];
        let locale = Locale::try_from_str(&format!("{LONG_LANGUAGE_STAND_IN}{rest}")).ok()?;
        return Some((locale, Some(first.to_ascii_lowercase())));
    }
    Locale::try_from_str(tag).ok().map(|locale| (locale, None))
}

/// `text` (a tag or identifier ICU4X wrote) with the long language [`parse`] set aside put back.
fn restore(text: String, long: Option<&str>) -> String {
    match long {
        Some(language) if text.starts_with(LONG_LANGUAGE_STAND_IN) => {
            format!("{language}{}", &text[LONG_LANGUAGE_STAND_IN.len()..])
        }
        _ => text,
    }
}

/// `locale` as a tag, with its long language put back.
fn render(locale: &Locale, long: Option<&str>) -> String {
    restore(locale.to_string(), long)
}

/// The CLDR `bcp47` value aliases ICU4X's canonicalizer leaves (its alias data has only the
/// language ones), applied to the `-u-` and `-t-` extensions of an otherwise canonical tag.
fn canonicalize_extension_values(tag: &str) -> String {
    let parts: Vec<&str> = tag.split('-').collect();
    let mut out: Vec<String> = Vec::with_capacity(parts.len());
    let mut singleton = ' ';
    let mut key = String::new();
    let mut index = 0;
    while index < parts.len() {
        let part = parts[index];
        index += 1;
        if part.len() == 1 {
            singleton = part.chars().next().unwrap_or(' ');
            key.clear();
            out.push(part.to_owned());
            continue;
        }
        if (singleton == 'u' || singleton == 't') && part.len() == 2 {
            key = part.to_owned();
            out.push(part.to_owned());
            continue;
        }
        if singleton == 'u' && !key.is_empty() {
            // Gather the whole value: a multi-subtag value aliases as a unit.
            let mut value = vec![part];
            while index < parts.len() && parts[index].len() > 2 {
                value.push(parts[index]);
                index += 1;
            }
            let joined = value.join("-");
            let replaced = unicode_value_alias(&key, &joined).unwrap_or(&joined);
            if replaced != "true" {
                out.push(replaced.to_owned());
            }
            continue;
        }
        if singleton == 't' && !key.is_empty() {
            let mut value = vec![part];
            while index < parts.len() && parts[index].len() > 2 {
                value.push(parts[index]);
                index += 1;
            }
            let joined = value.join("-");
            let replaced = match (key.as_str(), joined.as_str()) {
                ("m0", "names") => "prprname",
                ("d0", "name") => "charname",
                _ => &joined,
            };
            out.push(replaced.to_owned());
            continue;
        }
        out.push(part.to_owned());
    }
    out.join("-")
}

/// The canonical replacement of a `-u-` keyword value, where CLDR has one.
fn unicode_value_alias(key: &str, value: &str) -> Option<&'static str> {
    Some(match (key, value) {
        ("ca", "ethiopic-amete-alem") => "ethioaa",
        ("ca", "islamicc") => "islamic-civil",
        ("ks", "primary") => "level1",
        ("ks", "tertiary") => "level3",
        ("ms", "imperial") => "uksystem",
        ("kb" | "kc" | "kh" | "kk" | "kn", "yes") => "true",
        ("rg" | "sd", "no23") => "no50",
        ("rg" | "sd", "cn11") => "cnbj",
        ("rg" | "sd", "cz10a") => "cz110",
        ("rg" | "sd", "fra") => "frges",
        ("rg" | "sd", "frg") => "frges",
        ("rg" | "sd", "lud") => "lucl",
        ("tz", "cnckg") => "cnsha",
        ("tz", "eire") => "iedub",
        ("tz", "est") => "papty",
        ("tz", "gmt0") => "gmt",
        ("tz", "uct" | "zulu") => "utc",
        _ => return None,
    })
}

/// The tag's `language[-script][-region][-variants]`, canonical.
pub(super) fn base_name(tag: &str) -> String {
    parse(tag).map_or_else(
        || tag.to_owned(),
        |(locale, long)| restore(locale.id.to_string(), long.as_deref()),
    )
}

/// The parts of a canonical tag's language identifier: language, script, region, variants.
pub(super) fn subtags(tag: &str) -> (String, Option<String>, Option<String>, Vec<String>) {
    match parse(tag) {
        Some((locale, long)) => (
            long.unwrap_or_else(|| locale.id.language.to_string()),
            locale.id.script.map(|script| script.to_string()),
            locale.id.region.map(|region| region.to_string()),
            locale.id.variants.iter().map(ToString::to_string).collect(),
        ),
        None => (tag.to_owned(), None, None, Vec::new()),
    }
}

/// `tag` with its language identifier replaced by `base` and everything after kept.
fn with_base(tag: &str, base: &str) -> String {
    let rest = tag
        .split('-')
        .position(|part| part.len() == 1)
        .map(|position| tag.split('-').skip(position).collect::<Vec<_>>().join("-"));
    match rest {
        Some(rest) => format!("{base}-{rest}"),
        None => base.to_owned(),
    }
}

/// Add Likely Subtags (UTS #35 §4.3) on a language identifier, in place. ICU4X's expander leaves an
/// identifier whose language is `und` alone when nothing more specific matched (`und-150`,
/// `und-AQ`); the algorithm's last lookup, `und` itself (`en-Latn-US`), then supplies what is still
/// missing. A language without data (`posix`, `tlh`) is left as it is.
fn add_likely_subtags(id: &mut icu_locale_core::LanguageIdentifier) {
    LocaleExpander::new_extended().maximize(id);
    if id.language.is_unknown() {
        id.language = icu_locale_core::subtags::language!("en");
        if id.script.is_none() {
            id.script = Some(icu_locale_core::subtags::script!("Latn"));
        }
        if id.region.is_none() {
            id.region = Some(icu_locale_core::subtags::region!("US"));
        }
    }
}

/// Add Likely Subtags (`maximize`).
pub(super) fn maximize(tag: &str) -> String {
    let Some((mut locale, long)) = parse(tag) else {
        return tag.to_owned();
    };
    add_likely_subtags(&mut locale.id);
    with_base(tag, &restore(locale.id.to_string(), long.as_deref()))
}

/// Remove Likely Subtags (`minimize`, UTS #35 §4.3, favouring the region): the shortest of the
/// language, language-region and language-script that maximizes to what the tag maximizes to.
pub(super) fn minimize(tag: &str) -> String {
    let Some((locale, long)) = parse(tag) else {
        return tag.to_owned();
    };
    let mut max = locale.id.clone();
    max.variants = icu_locale_core::subtags::Variants::new();
    add_likely_subtags(&mut max);
    let mut result = max.clone();
    for (script, region) in [(false, false), (false, true), (true, false)] {
        let mut trial = icu_locale_core::LanguageIdentifier::UNKNOWN;
        trial.language = max.language;
        trial.script = if script { max.script } else { None };
        trial.region = if region { max.region } else { None };
        let mut expanded = trial.clone();
        add_likely_subtags(&mut expanded);
        if expanded == max {
            result = trial;
            break;
        }
    }
    result.variants = locale.id.variants.clone();
    with_base(tag, &restore(result.to_string(), long.as_deref()))
}

/// The likely region of `tag`, when it names none itself.
pub(super) fn likely_region(tag: &str) -> Option<String> {
    let (mut locale, _) = parse(tag)?;
    add_likely_subtags(&mut locale.id);
    locale.id.region.map(|region| region.to_string())
}

/// The likely script of `tag`.
pub(super) fn likely_script(tag: &str) -> Option<String> {
    let (mut locale, _) = parse(tag)?;
    add_likely_subtags(&mut locale.id);
    locale.id.script.map(|script| script.to_string())
}

/// The writing direction of `script` as CLDR's script metadata records it: `Some(true)` for
/// right-to-left, `Some(false)` for left-to-right, `None` where it is unknown (`Zyyy`, `Brai`) or
/// the script is not registered (`Aaaa`, `Qaaq`).
pub(super) fn script_is_rtl(script: &str) -> Option<bool> {
    let script = icu_locale_core::subtags::Script::try_from_str(script).ok()?;
    let id = icu_locale_core::LanguageIdentifier::from(Some(script));
    icu_locale::LocaleDirectionality::new_common()
        .get(&id)
        .map(|direction| direction == icu_locale::Direction::RightToLeft)
}

/// The languages with locale data — the specification's `[[AvailableLocales]]`, by language. A
/// tag is available when its language is listed; regions and scripts fall back as ICU4X does.
const AVAILABLE_LANGUAGES: &[&str] = &[
    "af", "agq", "ak", "am", "ar", "as", "asa", "ast", "az", "bas", "be", "bem", "bez", "bg", "bm",
    "bn", "bo", "br", "brx", "bs", "ca", "ccp", "ce", "ceb", "cgg", "chr", "ckb", "cs", "cy", "da",
    "dav", "de", "dje", "doi", "dsb", "dua", "dyo", "dz", "ebu", "ee", "el", "en", "eo", "es",
    "et", "eu", "ewo", "fa", "ff", "fi", "fil", "fo", "fr", "fur", "fy", "ga", "gd", "gl", "gsw",
    "gu", "guz", "gv", "ha", "haw", "he", "hi", "hr", "hsb", "hu", "hy", "ia", "id", "ig", "ii",
    "is", "it", "ja", "jgo", "jmc", "jv", "ka", "kab", "kam", "kde", "kea", "kgp", "khq", "ki",
    "kk", "kkj", "kl", "kln", "km", "kn", "ko", "kok", "ks", "ksb", "ksf", "ksh", "ku", "kw", "ky",
    "lag", "lb", "lg", "lkt", "ln", "lo", "lrc", "lt", "lu", "luo", "luy", "lv", "mai", "mas",
    "mer", "mfe", "mg", "mgh", "mgo", "mi", "mk", "ml", "mn", "mni", "mr", "ms", "mt", "mua", "my",
    "mzn", "naq", "nb", "nd", "nds", "ne", "nl", "nmg", "nn", "nnh", "no", "nus", "nyn", "om",
    "or", "os", "pa", "pcm", "pl", "ps", "pt", "qu", "rm", "rn", "ro", "rof", "ru", "rw", "rwk",
    "sa", "sah", "saq", "sat", "sbp", "sc", "sd", "se", "seh", "ses", "sg", "shi", "si", "sk",
    "sl", "smn", "sn", "so", "sq", "sr", "su", "sv", "sw", "ta", "te", "teo", "tg", "th", "ti",
    "tk", "to", "tr", "tt", "twq", "tzm", "ug", "uk", "ur", "uz", "vai", "vi", "vun", "wae", "wo",
    "xh", "xog", "yav", "yi", "yo", "yrl", "yue", "zgh", "zh", "zu",
];

/// Whether `tag` (no extensions) is an available locale.
pub(super) fn is_available(tag: &str) -> bool {
    let Some((locale, _)) = parse(tag) else {
        return false;
    };
    let language = locale.id.language.to_string();
    AVAILABLE_LANGUAGES.contains(&language.as_str())
}

/// Every primary IANA time zone identifier, sorted (`Intl.supportedValuesOf("timeZone")`).
pub(super) fn time_zones() -> Vec<String> {
    let parser = icu_time::zone::iana::IanaParserExtended::new();
    let mut zones: Vec<String> = parser
        .iter()
        .map(|zone| zone.canonical.to_owned())
        .filter(|name| name.contains('/') || name == "UTC")
        .filter(|name| {
            !name.starts_with("Etc/")
                || name == "Etc/UTC"
                || (name.starts_with("Etc/GMT") && name.len() > "Etc/GMT".len())
        })
        .map(|name| {
            if name == "Etc/UTC" {
                "UTC".to_owned()
            } else {
                name
            }
        })
        .collect();
    zones.sort();
    zones.dedup();
    zones
}

/// The primary identifier of an IANA time zone name and its case-normalized spelling, or `None`
/// when ICU4X does not know it.
pub(super) fn time_zone(name: &str) -> Option<(String, String)> {
    let parser = icu_time::zone::iana::IanaParserExtended::new();
    let found = parser.parse(name);
    if found.time_zone.is_unknown() {
        return None;
    }
    Some((found.canonical.to_owned(), found.normalized.to_owned()))
}

/// The time zones of `region`, sorted.
pub(super) fn time_zones_for_region(region: &str) -> Vec<String> {
    let parser = icu_time::zone::iana::IanaParserExtended::new();
    let prefix = region.to_ascii_lowercase();
    let mut zones: Vec<String> = parser
        .iter()
        .filter(|zone| zone.time_zone.0.as_str().starts_with(&prefix))
        .map(|zone| zone.canonical.to_owned())
        .collect();
    zones.sort();
    zones.dedup();
    zones
}

/// The regions whose clocks run on a 12-hour cycle.
const TWELVE_HOUR_REGIONS: &[&str] = &[
    "AS", "AU", "BD", "BN", "BT", "CA", "CO", "DJ", "EG", "ER", "FJ", "FM", "GU", "IN", "JO", "KI",
    "KR", "LY", "MH", "MP", "MY", "NZ", "OM", "PH", "PK", "PR", "SA", "SD", "SO", "TW", "UM", "US",
    "VI", "WS", "YE",
];

/// The preferred hour cycle of `region`.
pub(super) fn hour_cycle_for_region(region: &str) -> &'static str {
    if TWELVE_HOUR_REGIONS.contains(&region) {
        "h12"
    } else {
        "h23"
    }
}

/// The hour cycle of `locale`'s own hour-and-minute time pattern, or `None` without data for it.
pub(super) fn locale_hour_cycle(locale: &str) -> Option<&'static str> {
    use icu_datetime::NoCalendarFormatter;
    use icu_datetime::fieldsets::T;
    let (locale, _) = parse(locale)?;
    let formatter = NoCalendarFormatter::try_new((&locale).into(), T::hm()).ok()?;
    let time = icu_time::Time::try_new(13, 0, 0, 0).ok()?;
    let pattern = formatter.format(&time).pattern().to_string();
    let mut quoted = false;
    for c in pattern.chars() {
        match c {
            '\'' => quoted = !quoted,
            'h' if !quoted => return Some("h12"),
            'H' if !quoted => return Some("h23"),
            'K' if !quoted => return Some("h11"),
            'k' if !quoted => return Some("h24"),
            _ => {}
        }
    }
    None
}

/// The default numbering system of a locale: the system whose digits ICU4X's decimal data writes
/// for it (`ar` → `latn`, `ar-SA` → `arab`, CLDR's `defaultNumberingSystem`).
pub(super) fn default_numbering_system(base: &str) -> &'static str {
    let zero = zero_digit(base);
    super::locale::NUMBERING_SYSTEMS
        .iter()
        .find(|system| transliterate_digits("0", system) == zero)
        .copied()
        .unwrap_or("latn")
}

/// The native numbering system of a script, where it has one of its own (CLDR's `native`).
pub(super) fn native_numbering_system(script: &str) -> Option<&'static str> {
    let lower = script.to_ascii_lowercase();
    let name = match lower.as_str() {
        "hans" | "hant" | "hani" => "hanidec",
        "taml" => "tamldec",
        other => other,
    };
    super::locale::NUMBERING_SYSTEMS
        .iter()
        .find(|system| **system == name)
        .copied()
}

/// The regions whose week needs four days in the new year to be its first week (ISO 8601).
const ISO_WEEK_REGIONS: &[&str] = &[
    "AD", "AN", "AT", "AX", "BE", "BG", "CH", "CZ", "DE", "DK", "EE", "ES", "FI", "FJ", "FO", "FR",
    "GB", "GF", "GG", "GI", "GP", "GR", "HU", "IE", "IM", "IS", "IT", "JE", "LI", "LT", "LU", "MC",
    "MQ", "NL", "NO", "PL", "PT", "RE", "RU", "SE", "SJ", "SK", "SM", "VA",
];

/// A locale's week: its first day and weekend (1 = Monday … 7 = Sunday) and the minimal days of
/// a first week.
pub(super) fn week_info(tag: &str) -> (u8, Vec<u8>, u8) {
    let Ok(locale) = Locale::try_from_str(tag) else {
        return (1, vec![6, 7], 1);
    };
    let region = locale
        .id
        .region
        .map(|region| region.to_string())
        .or_else(|| likely_region(tag))
        .unwrap_or_default();
    let minimal = if ISO_WEEK_REGIONS.contains(&region.as_str()) {
        4
    } else {
        1
    };
    match icu_calendar::week::WeekInformation::try_new((&locale).into()) {
        Ok(info) => {
            let mut weekend: Vec<u8> = info.weekend().map(|day| day as u8).collect();
            weekend.sort_unstable();
            (info.first_weekday as u8, weekend, minimal)
        }
        Err(_) => (1, vec![6, 7], minimal),
    }
}

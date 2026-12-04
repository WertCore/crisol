//! The ICU4X half of `Intl` (D-426): plain Rust in, plain Rust out.
//!
//! **The narrow interface a from-scratch implementation replaces.** Nothing here touches a
//! JavaScript value; nothing outside here names an ICU4X type.

use icu_locale::{LocaleCanonicalizer, LocaleExpander};
use icu_locale_core::Locale;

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
    let mut locale = Locale::try_from_str(tag).ok()?;
    LocaleCanonicalizer::new_extended().canonicalize(&mut locale);
    Some(canonicalize_extension_values(&locale.to_string()))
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
    Locale::try_from_str(tag).map_or_else(|_| tag.to_owned(), |locale| locale.id.to_string())
}

/// The parts of a canonical tag's language identifier: language, script, region, variants.
pub(super) fn subtags(tag: &str) -> (String, Option<String>, Option<String>, Vec<String>) {
    match Locale::try_from_str(tag) {
        Ok(locale) => (
            locale.id.language.to_string(),
            locale.id.script.map(|script| script.to_string()),
            locale.id.region.map(|region| region.to_string()),
            locale.id.variants.iter().map(ToString::to_string).collect(),
        ),
        Err(_) => (tag.to_owned(), None, None, Vec::new()),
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

/// Add Likely Subtags (`maximize`).
pub(super) fn maximize(tag: &str) -> String {
    let Ok(mut locale) = Locale::try_from_str(tag) else {
        return tag.to_owned();
    };
    if locale.id.language.is_unknown() && locale.id.script.is_none() && locale.id.region.is_none() {
        locale.id.language = icu_locale_core::subtags::language!("en");
    }
    LocaleExpander::new_extended().maximize(&mut locale.id);
    with_base(tag, &locale.id.to_string())
}

/// Remove Likely Subtags (`minimize`).
pub(super) fn minimize(tag: &str) -> String {
    let Ok(mut locale) = Locale::try_from_str(tag) else {
        return tag.to_owned();
    };
    if locale.id.language.is_unknown() && locale.id.script.is_none() && locale.id.region.is_none() {
        locale.id.language = icu_locale_core::subtags::language!("en");
    }
    LocaleExpander::new_extended().minimize(&mut locale.id);
    with_base(tag, &locale.id.to_string())
}

/// The likely region of `tag`, when it names none itself.
pub(super) fn likely_region(tag: &str) -> Option<String> {
    let mut locale = Locale::try_from_str(tag).ok()?;
    LocaleExpander::new_extended().maximize(&mut locale.id);
    locale.id.region.map(|region| region.to_string())
}

/// The likely script of `tag`.
pub(super) fn likely_script(tag: &str) -> Option<String> {
    let mut locale = Locale::try_from_str(tag).ok()?;
    LocaleExpander::new_extended().maximize(&mut locale.id);
    locale.id.script.map(|script| script.to_string())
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
    let Ok(locale) = Locale::try_from_str(tag) else {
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

/// The default numbering system of a locale.
pub(super) fn default_numbering_system(base: &str) -> &'static str {
    let Ok(locale) = Locale::try_from_str(base) else {
        return "latn";
    };
    match locale.id.language.as_str() {
        "ar" => match locale.id.region.map(|region| region.to_string()).as_deref() {
            None
            | Some(
                "EG" | "SA" | "IQ" | "JO" | "KW" | "LB" | "OM" | "QA" | "SD" | "SY" | "YE" | "AE"
                | "BH" | "DJ" | "ER" | "KM" | "PS" | "SO" | "SS" | "TD",
            ) => "arab",
            _ => "latn",
        },
        "fa" | "ps" => "arabext",
        "bn" | "as" | "mni" => "beng",
        "mr" | "ne" | "sa" => "deva",
        "my" => "mymr",
        "dz" => "tibt",
        "sat" => "olck",
        _ => "latn",
    }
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

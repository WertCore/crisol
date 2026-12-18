//! `Intl.getCanonicalLocales`, `Intl.supportedValuesOf` and `Intl.Locale` (D-426).

use super::*;

/// An `Intl.Locale`'s internal slots: its canonical tag, keywords included.
pub(in crate::intl) struct LocaleRecord {
    pub tag: String,
}

/// Builds `Intl.Locale`.
pub(super) fn install(builder: &Builder<'_>, intl: GcRef) {
    let (_, prototype) = builder.constructor(intl, "Locale", N::Locale, 1, None);
    for (name, native) in [
        ("maximize", N::Locale_maximize),
        ("minimize", N::Locale_minimize),
        ("toString", N::Locale_toString),
        ("getCalendars", N::Locale_getCalendars),
        ("getCollations", N::Locale_getCollations),
        ("getHourCycles", N::Locale_getHourCycles),
        ("getNumberingSystems", N::Locale_getNumberingSystems),
        ("getTimeZones", N::Locale_getTimeZones),
        ("getTextInfo", N::Locale_getTextInfo),
        ("getWeekInfo", N::Locale_getWeekInfo),
    ] {
        builder.method(prototype, name, native, 0);
    }
    for (name, native) in [
        ("baseName", N::Locale_baseName),
        ("calendar", N::Locale_calendar),
        ("caseFirst", N::Locale_caseFirst),
        ("collation", N::Locale_collation),
        ("firstDayOfWeek", N::Locale_firstDayOfWeek),
        ("hourCycle", N::Locale_hourCycle),
        ("numeric", N::Locale_numeric),
        ("numberingSystem", N::Locale_numberingSystem),
        ("language", N::Locale_language),
        ("script", N::Locale_script),
        ("region", N::Locale_region),
        ("variants", N::Locale_variants),
    ] {
        builder.getter(prototype, name, native);
    }
}

/// `Intl.getCanonicalLocales(locales)`.
pub(super) extern "C" fn get_canonical_locales(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let locales = arguments(argc, argv, 1)[0];
    with_rooted(&[locales], || {
        done(canonicalize_locale_list(locales).map(|list| string_array(&list)))
    })
}

/// `Intl.supportedValuesOf(key)`.
pub(super) extern "C" fn supported_values_of(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let key = arguments(argc, argv, 1)[0];
    done((|| {
        let key = string_of(key)?;
        let list: Vec<String> = match key.as_str() {
            "calendar" => CALENDARS.iter().map(|s| (*s).to_owned()).collect(),
            "collation" => COLLATIONS.iter().map(|s| (*s).to_owned()).collect(),
            "currency" => CURRENCIES.iter().map(|s| (*s).to_owned()).collect(),
            "numberingSystem" => NUMBERING_SYSTEMS.iter().map(|s| (*s).to_owned()).collect(),
            "timeZone" => icu::time_zones(),
            "unit" => SIMPLE_UNITS.iter().map(|s| (*s).to_owned()).collect(),
            _ => return Err(range_error(&format!("{key} is not a supported key"))),
        };
        Ok(string_array(&list))
    })())
}

/// The calendars `Intl` supports, sorted.
pub(in crate::intl) const CALENDARS: &[&str] = &[
    "buddhist",
    "chinese",
    "coptic",
    "dangi",
    "ethioaa",
    "ethiopic",
    "gregory",
    "hebrew",
    "indian",
    "islamic-civil",
    "islamic-tbla",
    "islamic-umalqura",
    "iso8601",
    "japanese",
    "persian",
    "roc",
];

/// The collations `Intl.Collator` supports, sorted.
pub(in crate::intl) const COLLATIONS: &[&str] = &[
    "compat", "emoji", "eor", "phonebk", "pinyin", "searchjl", "stroke", "trad", "unihan", "zhuyin",
];

/// The numbering systems with simple digit mappings (§ Table 30), sorted.
pub(in crate::intl) const NUMBERING_SYSTEMS: &[&str] = &[
    "adlm", "ahom", "arab", "arabext", "bali", "beng", "bhks", "brah", "cakm", "cham", "deva",
    "diak", "fullwide", "gara", "gong", "gonm", "gujr", "gukh", "guru", "hanidec", "hmng", "hmnp",
    "java", "kali", "kawi", "khmr", "knda", "krai", "lana", "lanatham", "laoo", "latn", "lepc",
    "limb", "mathbold", "mathdbl", "mathmono", "mathsanb", "mathsans", "mlym", "modi", "mong",
    "mroo", "mtei", "mymr", "mymrepka", "mymrpao", "mymrshan", "mymrtlng", "nagm", "newa", "nkoo",
    "olck", "onao", "orya", "osma", "outlined", "rohg", "saur", "segment", "shrd", "sind", "sinh",
    "sora", "sund", "sunu", "takr", "talu", "tamldec", "telu", "thai", "tibt", "tirh", "tnsa",
    "tols", "vaii", "wara", "wcho",
];

/// The sanctioned single units (§6.6.2, Table 2), sorted.
pub(in crate::intl) const SIMPLE_UNITS: &[&str] = &[
    "acre",
    "bit",
    "byte",
    "celsius",
    "centimeter",
    "day",
    "degree",
    "fahrenheit",
    "fluid-ounce",
    "foot",
    "gallon",
    "gigabit",
    "gigabyte",
    "gram",
    "hectare",
    "hour",
    "inch",
    "kilobit",
    "kilobyte",
    "kilogram",
    "kilometer",
    "liter",
    "megabit",
    "megabyte",
    "meter",
    "microsecond",
    "mile",
    "mile-scandinavian",
    "milliliter",
    "millimeter",
    "millisecond",
    "minute",
    "month",
    "nanosecond",
    "ounce",
    "percent",
    "petabyte",
    "pound",
    "second",
    "stone",
    "terabit",
    "terabyte",
    "week",
    "yard",
    "year",
];

/// ISO 4217 currency codes in current use, sorted.
pub(in crate::intl) const CURRENCIES: &[&str] = &[
    "AED", "AFN", "ALL", "AMD", "ANG", "AOA", "ARS", "AUD", "AWG", "AZN", "BAM", "BBD", "BDT",
    "BGN", "BHD", "BIF", "BMD", "BND", "BOB", "BRL", "BSD", "BTN", "BWP", "BYN", "BZD", "CAD",
    "CDF", "CHF", "CLP", "CNY", "COP", "CRC", "CUC", "CUP", "CVE", "CZK", "DJF", "DKK", "DOP",
    "DZD", "EGP", "ERN", "ETB", "EUR", "FJD", "FKP", "GBP", "GEL", "GHS", "GIP", "GMD", "GNF",
    "GTQ", "GYD", "HKD", "HNL", "HTG", "HUF", "IDR", "ILS", "INR", "IQD", "IRR", "ISK", "JMD",
    "JOD", "JPY", "KES", "KGS", "KHR", "KMF", "KPW", "KRW", "KWD", "KYD", "KZT", "LAK", "LBP",
    "LKR", "LRD", "LSL", "LYD", "MAD", "MDL", "MGA", "MKD", "MMK", "MNT", "MOP", "MRU", "MUR",
    "MVR", "MWK", "MXN", "MYR", "MZN", "NAD", "NGN", "NIO", "NOK", "NPR", "NZD", "OMR", "PAB",
    "PEN", "PGK", "PHP", "PKR", "PLN", "PYG", "QAR", "RON", "RSD", "RUB", "RWF", "SAR", "SBD",
    "SCR", "SDG", "SEK", "SGD", "SHP", "SLE", "SLL", "SOS", "SRD", "SSP", "STN", "SVC", "SYP",
    "SZL", "THB", "TJS", "TMT", "TND", "TOP", "TRY", "TTD", "TWD", "TZS", "UAH", "UGX", "USD",
    "UYU", "UZS", "VES", "VND", "VUV", "WST", "XAF", "XCD", "XCG", "XOF", "XPF", "YER", "ZAR",
    "ZMW", "ZWG", "ZWL",
];

/// The `Intl.Locale` slots of `this`, or the `TypeError` a method on anything else is.
fn this_locale(this_value: u64) -> Result<Rc<LocaleRecord>, u64> {
    match slots_of(this_value) {
        Some(Slots::Locale(record)) => Ok(record),
        _ => Err(type_error("this is not an Intl.Locale")),
    }
}

/// Whether `text` is a `unicode_language_subtag` (and not the 4-letter form).
fn is_language_subtag(text: &str) -> bool {
    matches!(text.len(), 2 | 3 | 5..=8) && text.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Whether `text` is a `unicode_script_subtag`.
fn is_script_subtag(text: &str) -> bool {
    text.len() == 4 && text.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Whether `text` is a `unicode_region_subtag`.
fn is_region_subtag(text: &str) -> bool {
    (text.len() == 2 && text.bytes().all(|b| b.is_ascii_alphabetic()))
        || (text.len() == 3 && text.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `text` is a `unicode_variant_subtag`.
fn is_variant_subtag(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_alphanumeric())
        && ((5..=8).contains(&text.len())
            || (text.len() == 4 && text.as_bytes()[0].is_ascii_digit()))
}

/// The relevant extension keys of `Intl.Locale`, in the order its options are read.
const LOCALE_KEYS: [&str; 7] = ["ca", "co", "fw", "hc", "kf", "kn", "nu"];

/// `new Intl.Locale(tag, options)`.
pub(super) extern "C" fn construct(
    _closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    if is_undefined(new_target) {
        return type_error("Intl.Locale must be called with new");
    }
    let args = arguments(argc, argv, 2);
    let (tag, options) = (args[0], args[1]);
    with_rooted(&[this_value, tag, options], || {
        let object = constructed(this_value, new_target, "Locale");
        with_rooted(&[object], || {
            done((|| {
                let kind = Value::from_bits(tag).kind();
                if kind != crisol_value::Kind::String && kind != crisol_value::Kind::Object {
                    return Err(type_error("a locale tag must be a string or an object"));
                }
                let tag = match slots_of(tag) {
                    Some(Slots::Locale(record)) => record.tag.clone(),
                    _ => string_of(tag)?,
                };
                let options = coerce_options(options)?;
                let tag = match options {
                    Some(options) => with_rooted(&[options], || build_tag(&tag, Some(options)))?,
                    None => build_tag(&tag, None)?,
                };
                set_slots(object, Slots::Locale(Rc::new(LocaleRecord { tag })));
                Ok(object)
            })())
        })
    })
}

/// `UpdateLanguageId`, the canonicalization and `MakeLocaleRecord`: the tag `new Intl.Locale(tag,
/// options)` ends up with.
fn build_tag(tag: &str, options: Option<u64>) -> Result<String, u64> {
    if !icu::is_structurally_valid(tag) {
        return Err(range_error(&format!(
            "{tag} is not a structurally valid language tag"
        )));
    }
    let invalid = |name: &str| range_error(&format!("the {name} option is invalid"));
    // The tag is canonicalized before the options apply, and the result again after: `und-Armn-SU`
    // with `language: "ru"` is `ru-Armn-AM`, its region replaced in the tag's own context, and
    // `cel-gaulish` becomes `xtg` before a `language` option replaces that.
    let tag = icu::canonicalize_tag(tag).ok_or_else(|| invalid("language"))?;
    let (base, extensions) = split_base(&tag);
    let (language, script, region, variants) = icu::subtags(&base);
    let language = string_option(options, "language", &[], Some(&language))?.unwrap_or_default();
    if !is_language_subtag(&language) {
        return Err(invalid("language"));
    }
    let script = string_option(options, "script", &[], script.as_deref())?;
    if script.as_deref().is_some_and(|s| !is_script_subtag(s)) {
        return Err(invalid("script"));
    }
    let region = string_option(options, "region", &[], region.as_deref())?;
    if region.as_deref().is_some_and(|s| !is_region_subtag(s)) {
        return Err(invalid("region"));
    }
    let default_variants = (!variants.is_empty()).then(|| variants.join("-"));
    let variants = string_option(options, "variants", &[], default_variants.as_deref())?;
    if let Some(variants) = &variants {
        let lower = variants.to_ascii_lowercase();
        let parts: Vec<&str> = lower.split('-').collect();
        if parts.iter().any(|part| !is_variant_subtag(part))
            || (1..parts.len()).any(|i| parts[..i].contains(&parts[i]))
        {
            return Err(invalid("variants"));
        }
    }
    let mut rebuilt = language;
    for part in [script, region, variants].into_iter().flatten() {
        rebuilt.push('-');
        rebuilt.push_str(&part);
    }
    if !extensions.is_empty() {
        rebuilt.push('-');
        rebuilt.push_str(&extensions);
    }
    let canonical = icu::canonicalize_tag(&rebuilt).ok_or_else(|| invalid("language"))?;

    // The keyword options, each validated as it is read.
    let mut keywords: Vec<(&str, Option<String>)> = Vec::new();
    let calendar = string_option(options, "calendar", &[], None)?;
    if calendar.as_deref().is_some_and(|c| !is_type_sequence(c)) {
        return Err(invalid("calendar"));
    }
    keywords.push(("ca", calendar));
    let collation = string_option(options, "collation", &[], None)?;
    if collation.as_deref().is_some_and(|c| !is_type_sequence(c)) {
        return Err(invalid("collation"));
    }
    keywords.push(("co", collation));
    let first_day =
        string_option(options, "firstDayOfWeek", &[], None)?.map(|day| weekday_to_string(&day));
    if first_day.as_deref().is_some_and(|d| !is_type_sequence(d)) {
        return Err(invalid("firstDayOfWeek"));
    }
    keywords.push(("fw", first_day));
    let hour_cycle = string_option(options, "hourCycle", &["h11", "h12", "h23", "h24"], None)?;
    keywords.push(("hc", hour_cycle));
    let case_first = string_option(options, "caseFirst", &["upper", "lower", "false"], None)?;
    keywords.push(("kf", case_first));
    let numeric = boolean_option(options, "numeric")?.map(|n| n.to_string());
    keywords.push(("kn", numeric));
    let numbering = string_option(options, "numberingSystem", &[], None)?;
    if numbering.as_deref().is_some_and(|n| !is_type_sequence(n)) {
        return Err(invalid("numberingSystem"));
    }
    keywords.push(("nu", numbering));
    debug_assert!(keywords.iter().map(|(k, _)| *k).eq(LOCALE_KEYS));
    if keywords.iter().all(|(_, value)| value.is_none()) {
        return Ok(canonical);
    }
    let updated = set_keywords(&canonical, &keywords);
    icu::canonicalize_tag(&updated).ok_or_else(|| invalid("calendar"))
}

/// `WeekdayToString(fw)`: the digit names of the days become their keyword values.
fn weekday_to_string(day: &str) -> String {
    match day {
        "0" | "7" => "sun",
        "1" => "mon",
        "2" => "tue",
        "3" => "wed",
        "4" => "thu",
        "5" => "fri",
        "6" => "sat",
        other => other,
    }
    .to_owned()
}

/// A tag split into its language identifier and everything after it.
fn split_base(tag: &str) -> (String, String) {
    let parts: Vec<&str> = tag.split('-').collect();
    let position = parts
        .iter()
        .position(|part| part.len() == 1)
        .unwrap_or(parts.len());
    (parts[..position].join("-"), parts[position..].join("-"))
}

/// `tag` with each given keyword set in its Unicode extension (the attributes and other keywords
/// kept).
fn set_keywords(tag: &str, keywords: &[(&str, Option<String>)]) -> String {
    let (base, extensions) = split_base(tag);
    let parts: Vec<&str> = if extensions.is_empty() {
        Vec::new()
    } else {
        extensions.split('-').collect()
    };
    let mut others: Vec<String> = Vec::new();
    let mut attributes: Vec<String> = Vec::new();
    let mut existing: Vec<(String, String)> = Vec::new();
    let mut index = 0;
    let mut private = String::new();
    while index < parts.len() {
        let singleton = parts[index];
        index += 1;
        let start = index;
        if singleton == "x" {
            private = parts[index..].join("-");
            break;
        }
        while index < parts.len() && parts[index].len() != 1 {
            index += 1;
        }
        if singleton == "u" {
            let body = &parts[start..index];
            let mut cursor = 0;
            while cursor < body.len() && body[cursor].len() != 2 {
                attributes.push(body[cursor].to_owned());
                cursor += 1;
            }
            while cursor < body.len() {
                let key = body[cursor];
                cursor += 1;
                let value_start = cursor;
                while cursor < body.len() && body[cursor].len() != 2 {
                    cursor += 1;
                }
                existing.push((key.to_owned(), body[value_start..cursor].join("-")));
            }
        } else {
            others.push(parts[start - 1..index].join("-"));
        }
    }
    for (key, value) in keywords {
        if let Some(value) = value {
            existing.retain(|(existing_key, _)| existing_key != key);
            existing.push(((*key).to_owned(), value.clone()));
        }
    }
    existing.sort();
    let mut unicode = String::from("u");
    for attribute in &attributes {
        unicode.push('-');
        unicode.push_str(attribute);
    }
    for (key, value) in &existing {
        unicode.push('-');
        unicode.push_str(key);
        if !value.is_empty() && value != "true" {
            unicode.push('-');
            unicode.push_str(value);
        }
    }
    let mut out = base;
    for other in others {
        out.push('-');
        out.push_str(&other);
    }
    out.push('-');
    out.push_str(&unicode);
    if !private.is_empty() {
        out.push_str("-x-");
        out.push_str(&private);
    }
    out
}

/// The value of `key` in the locale's Unicode extension.
fn keyword(record: &LocaleRecord, key: &str) -> Option<String> {
    split_unicode_extension(&record.tag)
        .1
        .and_then(|extension| unicode_keyword(&extension, key))
}

/// A getter over the locale's slots.
fn getter(this_value: u64, read: impl FnOnce(&LocaleRecord) -> u64) -> u64 {
    match this_locale(this_value) {
        Ok(record) => read(&record),
        Err(thrown) => thrown,
    }
}

/// A string, or `undefined` for `None`.
fn optional_string(text: Option<String>) -> u64 {
    text.map_or(undefined(), |text| string(&text))
}

/// Generates the keyword getters.
macro_rules! keyword_getter {
    ($name:ident, $key:literal) => {
        pub(super) extern "C" fn $name(
            _closure: u64,
            this_value: u64,
            _new_target: u64,
            _argc: u64,
            _argv: *const u64,
        ) -> u64 {
            getter(this_value, |record| optional_string(keyword(record, $key)))
        }
    };
}

keyword_getter!(calendar, "ca");
keyword_getter!(case_first, "kf");
keyword_getter!(collation, "co");
keyword_getter!(hour_cycle, "hc");
keyword_getter!(numbering_system, "nu");
keyword_getter!(first_day_of_week, "fw");

/// `get Intl.Locale.prototype.numeric`.
pub(super) extern "C" fn numeric(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| {
        let value = keyword(record, "kn");
        boolean(matches!(value.as_deref(), Some("" | "true"))).to_bits()
    })
}

/// `get Intl.Locale.prototype.baseName`.
pub(super) extern "C" fn base_name(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| string(&icu::base_name(&record.tag)))
}

/// `get Intl.Locale.prototype.language`.
pub(super) extern "C" fn language(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| string(&icu::subtags(&record.tag).0))
}

/// `get Intl.Locale.prototype.script`.
pub(super) extern "C" fn script(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| {
        optional_string(icu::subtags(&record.tag).1)
    })
}

/// `get Intl.Locale.prototype.region`.
pub(super) extern "C" fn region(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| {
        optional_string(icu::subtags(&record.tag).2)
    })
}

/// `get Intl.Locale.prototype.variants`.
pub(super) extern "C" fn variants(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| {
        let variants = icu::subtags(&record.tag).3;
        optional_string((!variants.is_empty()).then(|| variants.join("-")))
    })
}

/// `Intl.Locale.prototype.toString()`.
pub(super) extern "C" fn to_string(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| string(&record.tag))
}

/// A new `Intl.Locale` holding `tag`.
fn new_locale(tag: String) -> u64 {
    let object = new_object_of("Locale");
    set_slots(object, Slots::Locale(Rc::new(LocaleRecord { tag })));
    object
}

/// `Intl.Locale.prototype.maximize()`.
pub(super) extern "C" fn maximize(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| new_locale(icu::maximize(&record.tag)))
}

/// `Intl.Locale.prototype.minimize()`.
pub(super) extern "C" fn minimize(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| new_locale(icu::minimize(&record.tag)))
}

/// The region a locale's preferences come from: its `rg` keyword, its region, or its likely one.
fn preference_region(record: &LocaleRecord) -> Option<String> {
    if let Some(rg) = keyword(record, "rg")
        && rg.len() >= 3
    {
        return Some(rg[..2].to_ascii_uppercase());
    }
    if let Some(region) = icu::subtags(&record.tag).2 {
        return Some(region);
    }
    if let Some(sd) = keyword(record, "sd")
        && sd.len() >= 3
    {
        return Some(sd[..2].to_ascii_uppercase());
    }
    icu::likely_region(&record.tag)
}

/// `Intl.Locale.prototype.getCalendars()`.
pub(super) extern "C" fn get_calendars(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| {
        if let Some(calendar) = keyword(record, "ca") {
            return string_array(&[calendar]);
        }
        let region = preference_region(record).unwrap_or_default();
        let list: &[&str] = match region.as_str() {
            "TH" => &["buddhist", "gregory"],
            "JP" => &["gregory", "japanese"],
            "TW" => &["gregory", "roc", "chinese"],
            "IR" | "AF" => &[
                "persian",
                "gregory",
                "islamic",
                "islamic-civil",
                "islamic-tbla",
            ],
            "SA" => &["islamic-umalqura", "gregory", "islamic", "islamic-rgsa"],
            "IL" => &[
                "gregory",
                "hebrew",
                "islamic",
                "islamic-civil",
                "islamic-tbla",
            ],
            "CN" | "CX" | "HK" | "MO" | "SG" => &["gregory", "chinese"],
            "KR" => &["gregory", "dangi"],
            "IN" => &["gregory", "indian"],
            "EG" | "DZ" | "IQ" | "JO" | "KW" | "LB" | "LY" | "MA" | "OM" | "QA" | "SY" | "TN"
            | "YE" | "AE" | "BH" => &[
                "gregory",
                "coptic",
                "islamic",
                "islamic-civil",
                "islamic-tbla",
            ],
            "ET" => &["gregory", "ethiopic"],
            _ => &["gregory"],
        };
        string_array(list)
    })
}

/// `Intl.Locale.prototype.getCollations()`.
pub(super) extern "C" fn get_collations(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| {
        if let Some(collation) = keyword(record, "co") {
            return string_array(&[collation]);
        }
        let language = icu::subtags(&record.tag).0;
        let list = collator::collations_for(&language);
        string_array(list)
    })
}

/// `Intl.Locale.prototype.getHourCycles()`.
pub(super) extern "C" fn get_hour_cycles(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| {
        if let Some(cycle) = keyword(record, "hc") {
            return string_array(&[cycle]);
        }
        string_array(&[preferred_hour_cycle(record)])
    })
}

/// The hour cycle a locale prefers. Its region — an `rg` override, its own, an `sd` subdivision's or
/// the likely one — is paired with its language and read from that locale's own time pattern
/// (CLDR's language-and-region data, so `fr-CA` and `en-CA` differ, and `en-US-u-rg-gbzzzz` reads
/// as `en-GB`); a locale without a language (`und-CA`) or with a macro-region (`ko-001`) takes the
/// region's preference.
fn preferred_hour_cycle(record: &LocaleRecord) -> &'static str {
    let region = preference_region(record).unwrap_or_default();
    let language = icu::subtags(&record.tag).0;
    if language == "und" || region.is_empty() || region.bytes().all(|b| b.is_ascii_digit()) {
        return icu::hour_cycle_for_region(&region);
    }
    icu::locale_hour_cycle(&format!("{language}-{region}"))
        .unwrap_or_else(|| icu::hour_cycle_for_region(&region))
}

/// `Intl.Locale.prototype.getNumberingSystems()`: the locale's default system, then its script's
/// native one where that differs (`ar` → `latn`, `arab`; `ar-SA` → `arab`).
pub(super) extern "C" fn get_numbering_systems(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| {
        if let Some(system) = keyword(record, "nu") {
            return string_array(&[system]);
        }
        let base = icu::base_name(&record.tag);
        // `NumberingSystemsOfLocale` matches `%Intl.NumberFormat%`'s available locales by prefix,
        // without adding likely subtags: no match (`und-BD`) is « "latn" » (D-434).
        if best_available_locale(&base).is_none() {
            return string_array(&["latn"]);
        }
        let default = icu::default_numbering_system(&base);
        let mut list = vec![default];
        if let Some(native) = icu::likely_script(&base)
            .as_deref()
            .and_then(icu::native_numbering_system)
            && native != default
        {
            list.push(native);
        }
        string_array(&list)
    })
}

/// `Intl.Locale.prototype.getTimeZones()`.
pub(super) extern "C" fn get_time_zones(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| match icu::subtags(&record.tag).2 {
        Some(region) => string_array(&icu::time_zones_for_region(&region)),
        None => undefined(),
    })
}

/// `Intl.Locale.prototype.getTextInfo()`: the direction of the locale's script — its own, or the
/// one Add Likely Subtags gives it — and no `direction` at all where the script is unknown or its
/// direction is (`Zyyy`, `Brai`, an unregistered code, a language without likely-subtags data).
pub(super) extern "C" fn get_text_info(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| {
        let script = icu::subtags(&record.tag)
            .1
            .or_else(|| icu::subtags(&icu::maximize(&record.tag)).1);
        let direction = script.as_deref().and_then(icu::script_is_rtl);
        let object = new_object();
        with_rooted(&[object], || match direction {
            Some(true) => put_string(object, "direction", "rtl"),
            Some(false) => put_string(object, "direction", "ltr"),
            None => {}
        });
        object
    })
}

/// `Intl.Locale.prototype.getWeekInfo()`.
pub(super) extern "C" fn get_week_info(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    getter(this_value, |record| {
        let (mut first, weekend, _minimal) = icu::week_info(&record.tag);
        if let Some(fw) = keyword(record, "fw") {
            let days = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
            if let Some(position) = days.iter().position(|day| *day == fw) {
                first = u8::try_from(position + 1).unwrap_or(first);
            }
        }
        let object = new_object();
        with_rooted(&[object], || {
            put(object, "firstDay", number(f64::from(first)));
            let days: Vec<u64> = weekend.iter().map(|day| number(f64::from(*day))).collect();
            let array = array_of_values(&days);
            put(object, "weekend", array);
        });
        object
    })
}

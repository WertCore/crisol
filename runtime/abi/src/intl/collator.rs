//! `Intl.Collator` and `String.prototype.localeCompare` (D-426).

use super::*;
use icu::Comparator;

/// An `Intl.Collator`'s internal slots.
#[derive(Debug)]
pub(in crate::intl) struct CollatorRecord {
    pub locale: String,
    pub usage: String,
    pub sensitivity: String,
    pub ignore_punctuation: bool,
    pub collation: String,
    pub numeric: bool,
    pub case_first: String,
    comparator: Option<Comparator>,
}

impl CollatorRecord {
    /// `CompareStrings(collator, x, y)`.
    fn compare(&self, x: &str, y: &str) -> i32 {
        match &self.comparator {
            Some(comparator) => comparator.compare(x, y),
            None => x.cmp(y) as i32,
        }
    }
}

/// Builds `Intl.Collator`.
pub(super) fn install(builder: &Builder<'_>, intl: GcRef) {
    let (_, prototype) = builder.constructor(
        intl,
        "Collator",
        N::Collator,
        0,
        Some(N::Collator_supportedLocalesOf),
    );
    builder.getter(prototype, "compare", N::Collator_compare);
    builder.method(prototype, "resolvedOptions", N::Collator_resolvedOptions, 0);
}

/// The collations a language tailors (beyond the standard one).
pub(in crate::intl) fn collations_for(language: &str) -> &'static [&'static str] {
    match language {
        "zh" => &["emoji", "eor", "pinyin", "stroke", "unihan", "zhuyin"],
        "de" => &["emoji", "eor", "phonebk"],
        "es" => &["emoji", "eor", "trad"],
        "ja" => &["emoji", "eor", "unihan"],
        "ko" => &["emoji", "eor", "searchjl", "unihan"],
        "ar" => &["compat", "emoji", "eor"],
        _ => &["emoji", "eor"],
    }
}

/// `InitializeCollator(collator, locales, options)`.
fn initialize_collator(locales: u64, options: u64) -> Result<CollatorRecord, u64> {
    let requested = canonicalize_locale_list(locales)?;
    let options = coerce_options(options)?;
    let roots: Vec<u64> = options.into_iter().collect();
    with_rooted(&roots, || {
        let usage =
            string_option(options, "usage", &["sort", "search"], Some("sort"))?.unwrap_or_default();
        matcher_option(options)?;
        let collation = string_option(options, "collation", &[], None)?;
        if collation.as_deref().is_some_and(|c| !is_type_sequence(c)) {
            return Err(range_error("collation is invalid"));
        }
        let numeric = boolean_option(options, "numeric")?.map(|n| n.to_string());
        let case_first = string_option(options, "caseFirst", &["upper", "lower", "false"], None)?;
        let resolved = resolve_locale(
            &requested,
            &[
                ("co", collation.map(|c| c.to_ascii_lowercase())),
                ("kf", case_first),
                ("kn", numeric),
            ],
            &|locale, key, value| match key {
                "co" => collations_for(icu::language_of(locale)).contains(&value),
                "kf" => ["upper", "lower", "false"].contains(&value),
                "kn" => ["true", "false"].contains(&value),
                _ => false,
            },
            &|_, key| match key {
                "kf" => Some("false".to_owned()),
                "kn" => Some("false".to_owned()),
                _ => None,
            },
        );
        let collation = resolved.keywords[0]
            .clone()
            .unwrap_or_else(|| "default".to_owned());
        let case_first = resolved.keywords[1]
            .clone()
            .unwrap_or_else(|| "false".to_owned());
        let numeric = resolved.keywords[2].as_deref() == Some("true");
        let sensitivity = string_option(
            options,
            "sensitivity",
            &["base", "accent", "case", "variant"],
            None,
        )?
        .unwrap_or_else(|| "variant".to_owned());
        let default_ignore = icu::language_of(&resolved.data_locale) == "th";
        let ignore_punctuation =
            boolean_option(options, "ignorePunctuation")?.unwrap_or(default_ignore);
        // The data locale with the keywords the comparison honours.
        let mut keywords: Vec<(String, String)> = Vec::new();
        if usage == "search" {
            // `usage: "search"` is the locale's `search` collation (UTS #35's `co=search`, which
            // the `collation` option itself may not name); a locale without one sorts.
            keywords.push(("co".to_owned(), "search".to_owned()));
        } else if collation != "default" {
            keywords.push(("co".to_owned(), collation.clone()));
        }
        if case_first != "false" {
            keywords.push(("kf".to_owned(), case_first.clone()));
        }
        if numeric {
            keywords.push(("kn".to_owned(), "true".to_owned()));
        }
        let data = if keywords.is_empty() {
            resolved.data_locale.clone()
        } else {
            insert_unicode_keywords(&resolved.data_locale, &keywords)
        };
        let comparator = Comparator::new(&data, &sensitivity, ignore_punctuation);
        Ok(CollatorRecord {
            locale: resolved.locale,
            usage,
            sensitivity,
            ignore_punctuation,
            collation,
            numeric,
            case_first,
            comparator,
        })
    })
}

/// The `Intl.Collator` slots of `value`.
fn collator_of(value: u64) -> Option<Rc<CollatorRecord>> {
    match slots_of(value) {
        Some(Slots::Collator(record)) => Some(record),
        _ => None,
    }
}

/// `new Intl.Collator(locales, options)` / `Intl.Collator(…)`.
pub(super) extern "C" fn construct(
    _closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    with_rooted(&[this_value, args[0], args[1]], || {
        let object = constructed(this_value, new_target, "Collator");
        with_rooted(&[object], || {
            done(initialize_collator(args[0], args[1]).map(|record| {
                set_slots(object, Slots::Collator(Rc::new(record)));
                object
            }))
        })
    })
}

/// `Intl.Collator.supportedLocalesOf`.
pub(super) extern "C" fn supported(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    supported_locales(args[0], args[1])
}

/// `get Intl.Collator.prototype.compare`.
pub(super) extern "C" fn compare_getter(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    match collator_of(this_value) {
        Some(_) => bound_function(this_value, N::Collator_bound, 2),
        None => type_error("this is not an Intl.Collator"),
    }
}

/// The function `compare` answers.
pub(super) extern "C" fn bound_compare(
    closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 2);
    let Some(record) = collator_of(bound_target(closure)) else {
        return type_error("not an Intl.Collator");
    };
    with_rooted(&[args[0], args[1]], || {
        done((|| {
            let x = string_of(args[0])?;
            let y = string_of(args[1])?;
            Ok(number(f64::from(record.compare(&x, &y))))
        })())
    })
}

/// `Intl.Collator.prototype.resolvedOptions()`.
pub(super) extern "C" fn resolved(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let Some(record) = collator_of(this_value) else {
        return type_error("this is not an Intl.Collator");
    };
    let object = new_object();
    with_rooted(&[object], || {
        put_string(object, "locale", &record.locale);
        put_string(object, "usage", &record.usage);
        put_string(object, "sensitivity", &record.sensitivity);
        put(
            object,
            "ignorePunctuation",
            boolean(record.ignore_punctuation).to_bits(),
        );
        put_string(object, "collation", &record.collation);
        put(object, "numeric", boolean(record.numeric).to_bits());
        put_string(object, "caseFirst", &record.case_first);
        object
    })
}

/// `String.prototype.localeCompare(that, locales, options)`.
pub(super) extern "C" fn string_locale_compare(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let args = arguments(argc, argv, 3);
    with_rooted(&[this_value, args[0], args[1], args[2]], || {
        done((|| {
            let s = coercible_text(this_value)?;
            let that = string_of(args[0])?;
            let record = initialize_collator(args[1], args[2])?;
            Ok(number(f64::from(record.compare(&s, &that))))
        })())
    })
}

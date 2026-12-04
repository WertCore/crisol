//! `Intl` — ECMA-402 — through ICU4X (D-426).
//!
//! **Two layers.** This module and its siblings are the JavaScript-facing half: the constructors,
//! the option reading in the order the specification fixes, the resolved options, the brands. They
//! know nothing of ICU4X. [`icu`] is the other half, a narrow set of functions over plain Rust
//! values (locale tags, digit strings, options) that answer from ICU4X's compiled data. A
//! from-scratch implementation replaces [`icu`] and nothing else (D-424).
//!
//! **Linked only when used.** Nothing in the runtime names this module except
//! [`crate::crisol_enable_intl`], which a program's entry point calls only when the program can
//! reach `Intl`; every other program dead-strips all of it, ICU4X data included.

use super::*;

mod collator;
mod datetime;
mod icu;
mod icu_date;
mod icu_number;
mod icu_text;
mod locale;
mod misc;
mod number;

use std::rc::Rc;

/// Declares the `Intl` natives: an index per native, in table order, and the table itself.
macro_rules! natives {
    ($($name:ident = $function:path),* $(,)?) => {
        /// The index of each `Intl` native within [`TABLE`].
        #[derive(Clone, Copy)]
        #[expect(non_camel_case_types, reason = "named after the JavaScript members")]
        #[repr(usize)]
        pub(super) enum N {
            $($name),*
        }
        /// Every `Intl` native, addressed from [`INTL_NATIVES_BASE`].
        static TABLE: &[Native] = &[$($function),*];
    };
}

natives! {
    Intl_getCanonicalLocales = locale::get_canonical_locales,
    Intl_supportedValuesOf = locale::supported_values_of,
    Locale = locale::construct,
    Locale_toString = locale::to_string,
    Locale_maximize = locale::maximize,
    Locale_minimize = locale::minimize,
    Locale_baseName = locale::base_name,
    Locale_calendar = locale::calendar,
    Locale_caseFirst = locale::case_first,
    Locale_collation = locale::collation,
    Locale_hourCycle = locale::hour_cycle,
    Locale_numeric = locale::numeric,
    Locale_numberingSystem = locale::numbering_system,
    Locale_language = locale::language,
    Locale_script = locale::script,
    Locale_region = locale::region,
    Locale_variants = locale::variants,
    Locale_firstDayOfWeek = locale::first_day_of_week,
    Locale_getCalendars = locale::get_calendars,
    Locale_getCollations = locale::get_collations,
    Locale_getHourCycles = locale::get_hour_cycles,
    Locale_getNumberingSystems = locale::get_numbering_systems,
    Locale_getTimeZones = locale::get_time_zones,
    Locale_getTextInfo = locale::get_text_info,
    Locale_getWeekInfo = locale::get_week_info,
    NumberFormat = number::construct_number_format,
    NumberFormat_supportedLocalesOf = number::number_format_supported,
    NumberFormat_format = number::format_getter,
    NumberFormat_formatToParts = number::format_to_parts,
    NumberFormat_formatRange = number::format_range,
    NumberFormat_formatRangeToParts = number::format_range_to_parts,
    NumberFormat_resolvedOptions = number::number_format_resolved,
    NumberFormat_bound = number::bound_format,
    PluralRules = number::construct_plural_rules,
    PluralRules_supportedLocalesOf = number::plural_rules_supported,
    PluralRules_select = number::plural_select,
    PluralRules_selectRange = number::plural_select_range,
    PluralRules_resolvedOptions = number::plural_rules_resolved,
    Collator = collator::construct,
    Collator_supportedLocalesOf = collator::supported,
    Collator_compare = collator::compare_getter,
    Collator_resolvedOptions = collator::resolved,
    Collator_bound = collator::bound_compare,
    DateTimeFormat = datetime::construct,
    DateTimeFormat_supportedLocalesOf = datetime::supported,
    DateTimeFormat_format = datetime::format_getter,
    DateTimeFormat_formatToParts = datetime::format_to_parts,
    DateTimeFormat_formatRange = datetime::format_range,
    DateTimeFormat_formatRangeToParts = datetime::format_range_to_parts,
    DateTimeFormat_resolvedOptions = datetime::resolved,
    DateTimeFormat_bound = datetime::bound_format,
    ListFormat = misc::construct_list_format,
    ListFormat_supportedLocalesOf = misc::list_format_supported,
    ListFormat_format = misc::list_format,
    ListFormat_formatToParts = misc::list_format_to_parts,
    ListFormat_resolvedOptions = misc::list_format_resolved,
    RelativeTimeFormat = misc::construct_relative_time_format,
    RelativeTimeFormat_supportedLocalesOf = misc::relative_time_format_supported,
    RelativeTimeFormat_format = misc::relative_time_format,
    RelativeTimeFormat_formatToParts = misc::relative_time_format_to_parts,
    RelativeTimeFormat_resolvedOptions = misc::relative_time_format_resolved,
    Segmenter = misc::construct_segmenter,
    Segmenter_supportedLocalesOf = misc::segmenter_supported,
    Segmenter_segment = misc::segmenter_segment,
    Segmenter_resolvedOptions = misc::segmenter_resolved,
    Segments_containing = misc::segments_containing,
    Segments_iterator = misc::segments_iterator,
    SegmentIterator_next = misc::segment_iterator_next,
    DisplayNames = misc::construct_display_names,
    DisplayNames_supportedLocalesOf = misc::display_names_supported,
    DisplayNames_of = misc::display_names_of,
    DisplayNames_resolvedOptions = misc::display_names_resolved,
    DurationFormat = misc::construct_duration_format,
    DurationFormat_supportedLocalesOf = misc::duration_format_supported,
    DurationFormat_format = misc::duration_format,
    DurationFormat_formatToParts = misc::duration_format_to_parts,
    DurationFormat_resolvedOptions = misc::duration_format_resolved,
    String_localeCompare = collator::string_locale_compare,
    String_toLocaleUpperCase = misc::string_to_locale_upper,
    String_toLocaleLowerCase = misc::string_to_locale_lower,
    Number_toLocaleString = number::number_to_locale_string,
    BigInt_toLocaleString = number::bigint_to_locale_string,
    Date_toLocaleString = datetime::date_to_locale_string,
    Date_toLocaleDateString = datetime::date_to_locale_date_string,
    Date_toLocaleTimeString = datetime::date_to_locale_time_string,
    Array_toLocaleString = misc::array_to_locale_string,
    TypedArray_toLocaleString = misc::typed_array_to_locale_string,
}

/// The constructors among [`TABLE`].
static CONSTRUCTORS: &[usize] = &[
    N::Locale as usize,
    N::NumberFormat as usize,
    N::PluralRules as usize,
    N::Collator as usize,
    N::DateTimeFormat as usize,
    N::ListFormat as usize,
    N::RelativeTimeFormat as usize,
    N::Segmenter as usize,
    N::DisplayNames as usize,
    N::DurationFormat as usize,
];

/// The hook table [`crate::crisol_enable_intl`] installs.
pub(super) fn hooks() -> IntlHooks {
    IntlHooks {
        natives: TABLE,
        constructors: CONSTRUCTORS,
        install,
        temporal_to_locale: datetime::temporal_to_locale,
        prototype_in_realm: constructor_prototype_in_realm,
    }
}

/// The prototype realm `realm`'s `Intl` built for the constructor at `native` in [`TABLE`].
fn constructor_prototype_in_realm(realm: u32, native: usize) -> Option<GcRef> {
    let kind = [
        (N::Locale, "Locale"),
        (N::NumberFormat, "NumberFormat"),
        (N::PluralRules, "PluralRules"),
        (N::Collator, "Collator"),
        (N::DateTimeFormat, "DateTimeFormat"),
        (N::ListFormat, "ListFormat"),
        (N::RelativeTimeFormat, "RelativeTimeFormat"),
        (N::Segmenter, "Segmenter"),
        (N::DisplayNames, "DisplayNames"),
        (N::DurationFormat, "DurationFormat"),
    ]
    .into_iter()
    .find(|(constructor, _)| *constructor as usize == native)?
    .1;
    prototype_in_realm(realm, kind)
}

// ---- internal slots -------------------------------------------------------------------------------

/// What an `Intl` object holds in its internal slots, keyed by the object.
///
/// **Not on the object**: a property — even a hidden one — is something `Object.defineProperty`
/// can forge, and every `Intl` method's first step is a brand check. A `GcRef` carries its
/// generation, so a collected object's reused slot never inherits an entry.
pub(in crate::intl) enum Slots {
    Locale(Rc<locale::LocaleRecord>),
    NumberFormat(Rc<number::NumberFormatRecord>),
    PluralRules(Rc<number::PluralRulesRecord>),
    Collator(Rc<collator::CollatorRecord>),
    DateTimeFormat(Rc<datetime::DateTimeFormatRecord>),
    ListFormat(Rc<misc::ListFormatRecord>),
    RelativeTimeFormat(Rc<misc::RelativeTimeFormatRecord>),
    Segmenter(Rc<misc::SegmenterRecord>),
    Segments(Rc<misc::SegmentsRecord>),
    SegmentIterator(Rc<misc::SegmentIteratorRecord>),
    DisplayNames(Rc<misc::DisplayNamesRecord>),
    DurationFormat(Rc<misc::DurationFormatRecord>),
}

impl Clone for Slots {
    fn clone(&self) -> Self {
        match self {
            Self::Locale(record) => Self::Locale(Rc::clone(record)),
            Self::NumberFormat(record) => Self::NumberFormat(Rc::clone(record)),
            Self::PluralRules(record) => Self::PluralRules(Rc::clone(record)),
            Self::Collator(record) => Self::Collator(Rc::clone(record)),
            Self::DateTimeFormat(record) => Self::DateTimeFormat(Rc::clone(record)),
            Self::ListFormat(record) => Self::ListFormat(Rc::clone(record)),
            Self::RelativeTimeFormat(record) => Self::RelativeTimeFormat(Rc::clone(record)),
            Self::Segmenter(record) => Self::Segmenter(Rc::clone(record)),
            Self::Segments(record) => Self::Segments(Rc::clone(record)),
            Self::SegmentIterator(record) => Self::SegmentIterator(Rc::clone(record)),
            Self::DisplayNames(record) => Self::DisplayNames(Rc::clone(record)),
            Self::DurationFormat(record) => Self::DurationFormat(Rc::clone(record)),
        }
    }
}

thread_local! {
    static SLOTS: RefCell<std::collections::HashMap<GcRef, Slots>> =
        RefCell::new(std::collections::HashMap::new());
    /// The prototypes `Intl` built, by constructor name, for a constructor called without `new`
    /// and for the objects the runtime makes itself (segments, their iterators).
    ///
    /// Keyed by realm too: a `$262.createRealm()` realm builds its own `Intl`, and a constructor
    /// whose `new.target.prototype` is not an object takes **`new.target`'s realm's** prototype.
    static PROTOTYPES: RefCell<std::collections::HashMap<(u32, &'static str), GcRef>> =
        RefCell::new(std::collections::HashMap::new());
}

/// Gives `object` its internal slots.
pub(in crate::intl) fn set_slots(object: u64, slots: Slots) {
    if let Some(handle) = handle_of(object) {
        SLOTS.with(|map| map.borrow_mut().insert(handle, slots));
    }
}

/// The internal slots of `object`, if it is an `Intl` object.
pub(in crate::intl) fn slots_of(object: u64) -> Option<Slots> {
    if Value::from_bits(object).kind() != crisol_value::Kind::Object {
        return None;
    }
    let handle = handle_of(object)?;
    SLOTS.with(|map| map.borrow().get(&handle).cloned())
}

/// Whether `object` already has `Intl` internal slots — a constructor called on an initialized
/// receiver must not overwrite them.
pub(super) fn has_slots(object: u64) -> bool {
    slots_of(object).is_some()
}

/// The prototype `Intl` built for `name`.
pub(super) fn prototype_of_kind(name: &str) -> Option<GcRef> {
    prototype_in_realm(current_realm(), name)
}

/// The prototype realm `realm`'s `Intl` built for `name`.
fn prototype_in_realm(realm: u32, name: &str) -> Option<GcRef> {
    PROTOTYPES.with(|map| {
        map.borrow()
            .iter()
            .find(|((owner, kind), _)| *owner == realm && *kind == name)
            .map(|(_, prototype)| *prototype)
    })
}

// ---- building -------------------------------------------------------------------------------------

/// Builds `Intl` into the realm being built, and the locale-sensitive methods onto the prototypes.
fn install(runtime: &Runtime) {
    let Some(globals) = GLOBALS.with(std::cell::Cell::get) else {
        return;
    };
    let shape = runtime.shapes.borrow().root();
    let scope = runtime.heap.scope();
    let intl = scope.alloc(shape, 0).handle();
    runtime.inherit_from_object(intl);
    runtime.define_linking(globals, "Intl", intl.to_value());
    let builder = Builder { runtime };
    make_fallback_symbol(runtime);
    builder.tag(intl, "Intl");
    builder.method(intl, "getCanonicalLocales", N::Intl_getCanonicalLocales, 1);
    builder.method(intl, "supportedValuesOf", N::Intl_supportedValuesOf, 1);
    locale::install(&builder, intl);
    collator::install(&builder, intl);
    datetime::install(&builder, intl);
    number::install(&builder, intl);
    misc::install(&builder, intl);
    // The locale-sensitive methods ECMA-402 replaces.
    for (cell, name, native, length) in LOCALE_METHODS {
        if let Some(prototype) = cell.with(std::cell::Cell::get) {
            builder.method(prototype, name, *native, *length);
        }
    }
}

/// The locale-sensitive methods ECMA-402 replaces on the language's prototypes.
static LOCALE_METHODS: &[(&IntrinsicCell, &str, N, u32)] = &[
    (
        &NUMBER_PROTOTYPE,
        "toLocaleString",
        N::Number_toLocaleString,
        0,
    ),
    (
        &BIGINT_PROTOTYPE,
        "toLocaleString",
        N::BigInt_toLocaleString,
        0,
    ),
    (
        &STRING_PROTOTYPE,
        "localeCompare",
        N::String_localeCompare,
        1,
    ),
    (&DATE_PROTOTYPE, "toLocaleString", N::Date_toLocaleString, 0),
    (
        &DATE_PROTOTYPE,
        "toLocaleDateString",
        N::Date_toLocaleDateString,
        0,
    ),
    (
        &DATE_PROTOTYPE,
        "toLocaleTimeString",
        N::Date_toLocaleTimeString,
        0,
    ),
    (
        &STRING_PROTOTYPE,
        "toLocaleUpperCase",
        N::String_toLocaleUpperCase,
        0,
    ),
    (
        &STRING_PROTOTYPE,
        "toLocaleLowerCase",
        N::String_toLocaleLowerCase,
        0,
    ),
    (
        &ARRAY_PROTOTYPE,
        "toLocaleString",
        N::Array_toLocaleString,
        0,
    ),
    (
        &TYPED_ARRAY_PROTOTYPE,
        "toLocaleString",
        N::TypedArray_toLocaleString,
        0,
    ),
];

/// The building operations the `Intl` members share, over the runtime being built.
pub(super) struct Builder<'a> {
    runtime: &'a Runtime,
}

impl Builder<'_> {
    /// A built-in method `object[name]`, with its `length` and `name`.
    pub(super) fn method(&self, object: GcRef, name: &str, native: N, length: u32) -> GcRef {
        let function = self
            .runtime
            .native_function(INTL_NATIVES_BASE + native as usize);
        // Stored before anything else allocates: `native_function` answers an unrooted handle.
        self.runtime
            .define_linking(object, name, function.to_value());
        self.name(function, name, length);
        function
    }

    /// A method under a well-known symbol key (`[Symbol.iterator]`).
    pub(super) fn symbol_method(&self, object: GcRef, symbol: &str, native: N, name: &str) {
        let Some(key) = self.symbol_key(symbol) else {
            return;
        };
        let function = self
            .runtime
            .native_function(INTL_NATIVES_BASE + native as usize);
        self.runtime.define_keyed(object, &key, function.to_value());
        self.name(function, name, 0);
    }

    /// A function's `length` then `name`, in the order the specification lists them.
    fn name(&self, function: GcRef, name: &str, length: u32) {
        self.runtime
            .define_named(function, "length", Value::number(f64::from(length)));
        let text = self.runtime.string(name);
        self.runtime.define_named(function, "name", text);
    }

    /// An accessor `object[name]` whose getter is `native`.
    pub(super) fn getter(&self, object: GcRef, name: &str, native: N) {
        let getter = self
            .runtime
            .native_function(INTL_NATIVES_BASE + native as usize);
        self.runtime.install_named_getter(object, name, getter);
    }

    /// `object[Symbol.toStringTag]`, `{ writable: false, enumerable: false, configurable: true }`.
    pub(super) fn tag(&self, object: GcRef, tag: &str) {
        let Some(key) = self.symbol_key("toStringTag") else {
            return;
        };
        let text = self.runtime.string(tag);
        self.runtime.define_keyed(object, &key, text);
        if let Some(slot) = self
            .runtime
            .heap
            .shape_of(object)
            .and_then(|shape| self.runtime.shapes.borrow().lookup(shape, &key))
        {
            self.runtime.heap.set_attributes(
                object,
                slot.index(),
                crisol_value::Attributes {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    accessor: false,
                },
            );
        }
    }

    /// The key of the well-known symbol `Symbol[name]`, read through the runtime being built.
    fn symbol_key(&self, name: &str) -> Option<PropertyKey> {
        let runtime = self.runtime;
        let globals = GLOBALS.with(std::cell::Cell::get)?;
        let symbol = runtime.global_object(globals, "Symbol")?;
        let named = PropertyKey::new(name);
        let address = runtime
            .heap
            .shape_of(symbol)
            .and_then(|shape| runtime.shapes.borrow().lookup(shape, &named))
            .and_then(|slot| runtime.heap.get(symbol, slot.index()))
            .filter(|value| value.kind() == crisol_value::Kind::Symbol)
            .and_then(|value| value.as_address())?;
        KEY_SYMBOLS.with(|symbols| {
            if let Ok(mut entries) = symbols.try_borrow_mut() {
                entries.insert(Value::symbol(address).to_bits());
            }
        });
        Some(PropertyKey::symbol(address, &format!("Symbol.{name}")))
    }

    /// A plain object inheriting `%Object.prototype%`.
    pub(super) fn object(&self) -> GcRef {
        let shape = self.runtime.shapes.borrow().root();
        let scope = self.runtime.heap.scope();
        let object = scope.alloc(shape, 0).handle();
        self.runtime.inherit_from_object(object);
        object
    }

    /// A constructor `holder[name]` with its prototype (tagged `tag`) and `supportedLocalesOf`.
    /// Answers the prototype, rooted by the constructor that is rooted by `holder`.
    pub(super) fn constructor(
        &self,
        holder: GcRef,
        name: &'static str,
        native: N,
        length: u32,
        supported: Option<N>,
    ) -> (GcRef, GcRef) {
        let constructor = self.method(holder, name, native, length);
        let prototype = self.object();
        self.runtime
            .define_frozen(constructor, "prototype", prototype.to_value());
        self.runtime
            .define_linking(prototype, "constructor", constructor.to_value());
        self.tag(prototype, &format!("Intl.{name}"));
        if let Some(supported) = supported {
            self.method(constructor, "supportedLocalesOf", supported, 1);
        }
        PROTOTYPES.with(|map| map.borrow_mut().insert((current_realm(), name), prototype));
        (constructor, prototype)
    }

    /// A prototype for an object the runtime makes itself (no constructor), rooted under the
    /// hidden `holder[slot]` so the collector keeps it.
    pub(super) fn hidden_prototype(
        &self,
        holder: GcRef,
        slot: &'static str,
        name: &'static str,
    ) -> GcRef {
        let prototype = self.object();
        self.runtime
            .define_internal(holder, slot, prototype.to_value());
        PROTOTYPES.with(|map| map.borrow_mut().insert((current_realm(), name), prototype));
        prototype
    }

    /// Defines the `[[Prototype]]` link of `object`.
    pub(super) fn set_prototype(&self, object: GcRef, prototype: GcRef) {
        self.runtime.heap.set_prototype(object, Some(prototype));
    }
}

// ---- calling convention ---------------------------------------------------------------------------

/// The arguments of a native call, as a slice of at least `count` values.
pub(super) fn arguments(argc: u64, argv: *const u64, count: usize) -> Vec<u64> {
    (0..count)
        // SAFETY: the convention guarantees `argc` readable values at `argv`.
        .map(|index| unsafe { argument(argc, argv, index) })
        .collect()
}

/// Folds a `Result` whose error is an already-raised exception back into a return value.
pub(super) fn done(result: Result<u64, u64>) -> u64 {
    result.unwrap_or_else(|thrown| thrown)
}

/// `TypeError`.
pub(super) fn type_error(message: &str) -> u64 {
    raise(message, "TypeError")
}

/// `RangeError`.
pub(super) fn range_error(message: &str) -> u64 {
    raise(message, "RangeError")
}

/// `Get(object, name)`, abrupt when a getter throws.
pub(super) fn get(object: u64, name: &str) -> Result<u64, u64> {
    let value = with_rooted(&[object], || property_of(object, name));
    if Value::from_bits(value).is_exception() {
        Err(value)
    } else {
        Ok(value)
    }
}

/// `ToString`, abrupt for a symbol or a throwing conversion.
pub(super) fn string_of(value: u64) -> Result<String, u64> {
    if Value::from_bits(value).kind() == crisol_value::Kind::Symbol {
        return Err(type_error("cannot convert a symbol to a string"));
    }
    with_rooted(&[value], || string_argument(value))
}

/// `ToNumber`.
pub(super) fn to_number_value(value: u64) -> Result<f64, u64> {
    with_rooted(&[value], || coerce_number_strict(value))
}

/// `ToBoolean`.
pub(super) fn to_boolean(value: u64) -> bool {
    is_truthy(Value::from_bits(value))
}

/// Whether `value` is `undefined`.
pub(super) fn is_undefined(value: u64) -> bool {
    Value::from_bits(value).is_undefined()
}

/// Whether `value` is an object.
pub(super) fn is_object(value: u64) -> bool {
    Value::from_bits(value).kind() == crisol_value::Kind::Object
}

/// A string value.
pub(super) fn string(text: &str) -> u64 {
    new_string(text)
}

/// A number value.
pub(super) fn number(value: f64) -> u64 {
    Value::number(value).to_bits()
}

/// `undefined`.
pub(super) const fn undefined() -> u64 {
    Value::UNDEFINED.to_bits()
}

/// `CreateDataPropertyOrThrow(object, name, value)` on an object the runtime just made.
pub(super) fn put(object: u64, name: &str, value: u64) {
    with_rooted(&[object, value], || {
        let _ = create_data_property_keyed(object, &PropertyKey::new(name), value, object);
    });
}

/// `put` of a string.
pub(super) fn put_string(object: u64, name: &str, text: &str) {
    with_rooted(&[object], || {
        let value = new_string(text);
        put(object, name, value);
    });
}

/// A fresh ordinary object.
pub(super) fn new_object() -> u64 {
    crisol_create_object()
}

/// A fresh object inheriting the prototype `Intl` built for `kind`.
pub(super) fn new_object_of(kind: &str) -> u64 {
    let object = crisol_create_object();
    if let (Some(handle), Some(prototype)) = (handle_of(object), prototype_of_kind(kind)) {
        with_runtime(|runtime| runtime.heap.set_prototype(handle, Some(prototype)));
    }
    object
}

/// An array of strings.
pub(super) fn string_array<S: AsRef<str>>(items: &[S]) -> u64 {
    let array = array_of_values(&vec![undefined(); items.len()]);
    with_rooted(&[array], || {
        for (index, item) in items.iter().enumerate() {
            let value = new_string(item.as_ref());
            with_rooted(&[value], || {
                let _ = create_data_property(array, index_value(index), value);
            });
        }
        array
    })
}

/// Appends `value` to the array `array`, at `index`.
pub(super) fn set_index(array: u64, index: usize, value: u64) {
    with_rooted(&[array, value], || {
        let _ = create_data_property(array, index_value(index), value);
    });
}

/// A fresh empty array.
pub(super) fn new_array() -> u64 {
    array_of_values(&[])
}

/// The receiver of a constructor: `new.target`'s object (made by `new` from its `prototype`), or
/// — called as a function — a fresh object inheriting `kind`'s prototype.
pub(super) fn constructed(this_value: u64, new_target: u64, kind: &str) -> u64 {
    if !is_undefined(new_target) && is_object(this_value) && !has_slots(this_value) {
        // `new.target.prototype` was not an object: the receiver came out unlinked and takes the
        // constructor's own — `new.target`'s realm's (`GetPrototypeFromConstructor`, §10.1.14).
        if let Some(handle) = handle_of(this_value)
            && with_runtime(|runtime| runtime.heap.prototype_of(handle)).is_none()
        {
            let realm = function_realm(new_target).unwrap_or_else(|_| current_realm());
            if let Some(prototype) =
                prototype_in_realm(realm, kind).or_else(|| prototype_of_kind(kind))
            {
                with_runtime(|runtime| runtime.heap.set_prototype(handle, Some(prototype)));
            }
        }
        return this_value;
    }
    new_object_of(kind)
}

// ---- ECMA-402 abstract operations -----------------------------------------------------------------

/// The locale an implementation uses when none is asked for.
pub(super) const DEFAULT_LOCALE: &str = "en-US";

/// `CanonicalizeLocaleList(locales)` (§9.2.1).
pub(super) fn canonicalize_locale_list(locales: u64) -> Result<Vec<String>, u64> {
    if is_undefined(locales) {
        return Ok(Vec::new());
    }
    let mut seen: Vec<String> = Vec::new();
    // A string or an `Intl.Locale` is a list of one.
    if Value::from_bits(locales).kind() == crisol_value::Kind::String
        || matches!(slots_of(locales), Some(Slots::Locale(_)))
    {
        let tag = locale_tag_of(locales)?;
        return Ok(vec![tag]);
    }
    let Some(object) = to_object(locales) else {
        return Err(type_error("locales must not be null"));
    };
    with_rooted(&[object], || {
        let length = get(object, "length")?;
        let length = with_rooted(&[length], || to_length_bits(length))?;
        for index in 0..length {
            if !has_index(object, index)? {
                continue;
            }
            let value = indexed_get_checked(object, index)?;
            let kind = Value::from_bits(value).kind();
            if kind != crisol_value::Kind::String && kind != crisol_value::Kind::Object {
                return Err(type_error("a locale must be a string or an object"));
            }
            let tag = with_rooted(&[value], || locale_tag_of(value))?;
            if !seen.contains(&tag) {
                seen.push(tag);
            }
        }
        Ok(seen)
    })
}

/// One element of a locale list as a canonical tag: an `Intl.Locale`'s own, or the string's,
/// checked and canonicalized.
fn locale_tag_of(value: u64) -> Result<String, u64> {
    if let Some(Slots::Locale(record)) = slots_of(value) {
        return Ok(record.tag.clone());
    }
    let text = string_of(value)?;
    icu::canonicalize_tag(&text)
        .ok_or_else(|| range_error(&format!("{text} is not a structurally valid language tag")))
}

/// `CoerceOptionsToObject(options)`: `undefined` is no options; anything else is `ToObject`.
pub(super) fn coerce_options(options: u64) -> Result<Option<u64>, u64> {
    if is_undefined(options) {
        return Ok(None);
    }
    to_object(options)
        .map(Some)
        .ok_or_else(|| type_error("options must not be null"))
}

/// `GetOptionsObject(options)`: `undefined` is no options; an object is itself; anything else is a
/// `TypeError`.
pub(super) fn options_object(options: u64) -> Result<Option<u64>, u64> {
    if is_undefined(options) {
        return Ok(None);
    }
    if is_object(options) {
        return Ok(Some(options));
    }
    Err(type_error("options must be an object"))
}

/// `GetOption(options, name, "string", values, default)`.
pub(super) fn string_option(
    options: Option<u64>,
    name: &str,
    values: &[&str],
    default: Option<&str>,
) -> Result<Option<String>, u64> {
    let Some(options) = options else {
        return Ok(default.map(ToOwned::to_owned));
    };
    let value = get(options, name)?;
    if is_undefined(value) {
        return Ok(default.map(ToOwned::to_owned));
    }
    let text = string_of(value)?;
    if !values.is_empty() && !values.contains(&text.as_str()) {
        return Err(range_error(&format!(
            "{text} is not a valid value for {name}"
        )));
    }
    Ok(Some(text))
}

/// `GetOption(options, name, "boolean", empty, default)`.
pub(super) fn boolean_option(options: Option<u64>, name: &str) -> Result<Option<bool>, u64> {
    let Some(options) = options else {
        return Ok(None);
    };
    let value = get(options, name)?;
    if is_undefined(value) {
        return Ok(None);
    }
    Ok(Some(to_boolean(value)))
}

/// `DefaultNumberOption(value, minimum, maximum, fallback)`.
pub(super) fn default_number_option(
    value: u64,
    minimum: i32,
    maximum: i32,
    fallback: Option<i32>,
    name: &str,
) -> Result<Option<i32>, u64> {
    if is_undefined(value) {
        return Ok(fallback);
    }
    let number = to_number_value(value)?;
    if number.is_nan() || number < f64::from(minimum) || number > f64::from(maximum) {
        return Err(range_error(&format!("{name} is out of range")));
    }
    #[expect(clippy::cast_possible_truncation, reason = "checked in range above")]
    Ok(Some(number.floor() as i32))
}

/// `GetNumberOption(options, name, minimum, maximum, fallback)`.
pub(super) fn number_option(
    options: Option<u64>,
    name: &str,
    minimum: i32,
    maximum: i32,
    fallback: Option<i32>,
) -> Result<Option<i32>, u64> {
    let Some(options) = options else {
        return Ok(fallback);
    };
    let value = get(options, name)?;
    default_number_option(value, minimum, maximum, fallback, name)
}

/// The locale-matcher option every constructor reads first.
pub(super) fn matcher_option(options: Option<u64>) -> Result<(), u64> {
    string_option(
        options,
        "localeMatcher",
        &["lookup", "best fit"],
        Some("best fit"),
    )
    .map(|_| ())
}

/// Whether `text` is a Unicode `type` sequence (`(3*8alphanum) *("-" (3*8alphanum))`) — what a
/// `calendar`, `collation` or `numberingSystem` option must be.
pub(super) fn is_type_sequence(text: &str) -> bool {
    !text.is_empty()
        && text.split('-').all(|part| {
            (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

/// What [`resolve_locale`] answers.
pub(super) struct Resolved {
    /// The resolved locale tag, with the Unicode extension keywords that were honoured.
    pub locale: String,
    /// The locale's language/script/region and variants, without extensions — what data is
    /// looked up under.
    pub data_locale: String,
    /// The value resolved for each relevant key, in the order the keys were given.
    pub keywords: Vec<Option<String>>,
}

/// `ResolveLocale` (§9.2.7), with the lookup matcher for both matchers.
///
/// `relevant` lists each relevant extension key with the value the options supplied (already
/// validated, `None` when absent) and a predicate over a locale and a candidate value, answering
/// whether the locale supports it — the specification's `[[LocaleData]]`. `defaults` answers the
/// default value for a key in a locale.
pub(super) fn resolve_locale(
    requested: &[String],
    relevant: &[(&str, Option<String>)],
    supported: &dyn Fn(&str, &str, &str) -> bool,
    defaults: &dyn Fn(&str, &str) -> Option<String>,
) -> Resolved {
    let (found, extension) = lookup_matcher(requested);
    let data_locale = found;
    let mut supported_keywords: Vec<(String, String)> = Vec::new();
    let mut keywords = Vec::new();
    for (key, option) in relevant {
        let mut value = defaults(&data_locale, key);
        let mut from_extension = None;
        if let Some(extension) = &extension
            && let Some(requested_value) = unicode_keyword(extension, key)
        {
            // `kn` with no value means `true`.
            let candidate = if requested_value.is_empty() {
                "true".to_owned()
            } else {
                requested_value
            };
            if supported(&data_locale, key, &candidate) {
                value = Some(candidate.clone());
                from_extension = Some(candidate);
            }
        }
        if let Some(option) = option
            && supported(&data_locale, key, option)
        {
            if value.as_deref() != Some(option.as_str()) {
                from_extension = None;
            }
            value = Some(option.clone());
        }
        if let Some(keyword) = from_extension {
            supported_keywords.push(((*key).to_owned(), keyword));
        }
        keywords.push(value);
    }
    let mut locale = data_locale.clone();
    if !supported_keywords.is_empty() {
        locale = insert_unicode_keywords(&locale, &supported_keywords);
    }
    Resolved {
        locale,
        data_locale,
        keywords,
    }
}

/// `LookupMatcher`: the first requested locale (without extensions) that is available — or its
/// nearest available parent — and that locale's Unicode extension, if any.
fn lookup_matcher(requested: &[String]) -> (String, Option<String>) {
    for locale in requested {
        let (base, extension) = split_unicode_extension(locale);
        if let Some(available) = best_available_locale(&base) {
            return (available, extension);
        }
    }
    (DEFAULT_LOCALE.to_owned(), None)
}

/// `BestAvailableLocale`: `locale` or the longest of its prefixes that is available.
pub(super) fn best_available_locale(locale: &str) -> Option<String> {
    let mut candidate = locale.to_owned();
    loop {
        if icu::is_available(&candidate) {
            return Some(candidate);
        }
        let mut position = candidate.rfind('-')?;
        if position >= 2 && candidate.as_bytes()[position - 2] == b'-' {
            position -= 2;
        }
        candidate.truncate(position);
    }
}

/// A tag without its extensions and private use, and its Unicode (`-u-`) extension sequence.
pub(super) fn split_unicode_extension(tag: &str) -> (String, Option<String>) {
    let parts: Vec<&str> = tag.split('-').collect();
    let mut base = Vec::new();
    let mut unicode: Option<Vec<&str>> = None;
    let mut index = 0;
    while index < parts.len() {
        let part = parts[index];
        if part.len() == 1 {
            break;
        }
        base.push(part);
        index += 1;
    }
    while index < parts.len() {
        let singleton = parts[index];
        index += 1;
        let start = index;
        while index < parts.len() && parts[index].len() != 1 {
            index += 1;
        }
        if singleton.eq_ignore_ascii_case("x") {
            break;
        }
        if singleton.eq_ignore_ascii_case("u") {
            unicode = Some(parts[start..index].to_vec());
        }
    }
    (base.join("-"), unicode.map(|parts| parts.join("-")))
}

/// The value of `key` in a Unicode extension sequence (`ca-gregory-nu-latn`), `Some("")` for a key
/// present without a value.
pub(super) fn unicode_keyword(extension: &str, key: &str) -> Option<String> {
    let parts: Vec<&str> = extension.split('-').collect();
    let mut index = 0;
    // Attributes come first.
    while index < parts.len() && parts[index].len() != 2 {
        index += 1;
    }
    while index < parts.len() {
        let current = parts[index];
        index += 1;
        let start = index;
        while index < parts.len() && parts[index].len() != 2 {
            index += 1;
        }
        if current == key {
            return Some(parts[start..index].join("-"));
        }
    }
    None
}

/// `locale` (without extensions) with a Unicode extension holding `keywords`.
pub(super) fn insert_unicode_keywords(locale: &str, keywords: &[(String, String)]) -> String {
    let mut sorted = keywords.to_vec();
    sorted.sort();
    let mut out = locale.to_owned();
    out.push_str("-u");
    for (key, value) in sorted {
        out.push('-');
        out.push_str(&key);
        if value != "true" && !value.is_empty() {
            out.push('-');
            out.push_str(&value);
        }
    }
    out
}

/// `SupportedLocales(availableLocales, requestedLocales, options)` as an array.
pub(super) fn supported_locales(locales: u64, options: u64) -> u64 {
    with_rooted(&[locales, options], || {
        done((|| {
            let requested = canonicalize_locale_list(locales)?;
            let options = coerce_options(options)?;
            if let Some(options) = options {
                with_rooted(&[options], || matcher_option(Some(options)))?;
            }
            let supported: Vec<String> = requested
                .into_iter()
                .filter(|locale| {
                    best_available_locale(&split_unicode_extension(locale).0).is_some()
                })
                .collect();
            Ok(string_array(&supported))
        })())
    })
}

/// The bound function `object` caches for its `format`/`compare` getter, made on first read.
pub(super) fn bound_function(object: u64, native: N, length: u32) -> u64 {
    if let Some((_, bound)) = own_property(object, INTL_BOUND) {
        return bound.to_bits();
    }
    let Some(handle) = handle_of(object) else {
        return undefined();
    };
    with_rooted(&[object], || {
        let function = with_runtime(|runtime| {
            let function = runtime.native_function(INTL_NATIVES_BASE + native as usize);
            runtime.define_internal(handle, INTL_BOUND, function.to_value());
            runtime.define_internal(function, INTL_TARGET, handle.to_value());
            runtime.define_named(function, "length", Value::number(f64::from(length)));
            function
        });
        let name = new_string("");
        with_rooted(&[name], || {
            with_runtime(|runtime| runtime.define_named(function, "name", Value::from_bits(name)));
        });
        function.to_value().to_bits()
    })
}

/// The `Intl` object a bound function closes over.
pub(super) fn bound_target(closure: u64) -> u64 {
    own_property(closure, INTL_TARGET).map_or(undefined(), |(_, value)| value.to_bits())
}

// ---- the legacy constructed symbol ---------------------------------------------------------------

thread_local! {
    /// `%Intl%.[[FallbackSymbol]]`: where `Intl.NumberFormat.call(obj)` and
    /// `Intl.DateTimeFormat.call(obj)` leave the formatter they make for an `obj` that inherits
    /// their prototype (ECMA-402 Annex B-style legacy behaviour, normative optional).
    static FALLBACK_SYMBOL: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Makes this realm's `[[FallbackSymbol]]`, rooted for the life of the program as a key symbol.
fn make_fallback_symbol(runtime: &Runtime) {
    let symbol = runtime.symbol(Some("IntlLegacyConstructedSymbol"));
    let bits = symbol.to_bits();
    KEY_SYMBOLS.with(|symbols| {
        if let Ok(mut entries) = symbols.try_borrow_mut() {
            entries.insert(bits);
        }
    });
    FALLBACK_SYMBOL.with(|cell| cell.set(bits));
}

/// Whether `value` has `kind`'s prototype on its chain (`OrdinaryHasInstance`), asking a proxy's
/// `getPrototypeOf` trap on the way. `Err` is what a trap threw.
fn inherits(value: u64, kind: &str) -> Result<bool, u64> {
    let Some(target) = prototype_of_kind(kind) else {
        return Ok(false);
    };
    if !is_object(value) {
        return Ok(false);
    }
    let mut current = value;
    for _ in 0..10_000 {
        // Through `Object.getPrototypeOf`'s native, which asks a proxy's trap: calling the trap
        // helper directly would give it a second call site and change how the always-linked
        // runtime inlines it.
        let parent = if proxy_parts(current).is_some() {
            let arguments = [current];
            let reported = with_rooted(&arguments, || {
                object_get_prototype(0, 0, 0, 1, arguments.as_ptr())
            });
            if Value::from_bits(reported).is_exception() {
                return Err(reported);
            }
            handle_of(reported).filter(|_| is_object(reported))
        } else {
            match handle_of(current) {
                Some(handle) => with_runtime(|runtime| runtime.heap.prototype_of(handle)),
                None => None,
            }
        };
        match parent {
            Some(parent) if parent == target => return Ok(true),
            Some(parent) => current = parent.to_value().to_bits(),
            None => return Ok(false),
        }
    }
    Ok(false)
}

/// `ChainNumberFormat`/`ChainDateTimeFormat`: called without `new` on an object inheriting the
/// prototype, the formatter is hung off it under the fallback symbol and it is answered instead.
pub(super) fn legacy_chain(this_value: u64, new_target: u64, kind: &str, made: u64) -> u64 {
    if !is_undefined(new_target) {
        return made;
    }
    match inherits(this_value, kind) {
        Ok(true) => {}
        Ok(false) => return made,
        Err(thrown) => return thrown,
    }
    let symbol = FALLBACK_SYMBOL.with(std::cell::Cell::get);
    with_rooted(&[this_value, made], || {
        let key = match to_property_key(symbol) {
            Ok(Some(key)) => key,
            _ => return made,
        };
        let descriptor = crisol_builtins::PartialDescriptor {
            value: Some(Value::from_bits(made)),
            writable: Some(false),
            enumerable: Some(false),
            configurable: Some(false),
            ..crisol_builtins::PartialDescriptor::default()
        };
        match define_property_or_throw(this_value, &key, &descriptor, this_value) {
            Ok(()) => this_value,
            Err(thrown) => thrown,
        }
    })
}

/// `UnwrapNumberFormat`/`UnwrapDateTimeFormat`: an object without the slots that inherits the
/// prototype answers what its fallback symbol holds.
pub(super) fn legacy_unwrap(value: u64, kind: &str) -> u64 {
    if has_slots(value) {
        return value;
    }
    match inherits(value, kind) {
        Ok(true) => {}
        Ok(false) => return value,
        Err(thrown) => return thrown,
    }
    let symbol = FALLBACK_SYMBOL.with(std::cell::Cell::get);
    with_rooted(&[value], || crisol_computed_load(value, symbol))
}

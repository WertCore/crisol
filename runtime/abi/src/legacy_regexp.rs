//! Legacy `RegExp` features (Annex B, the legacy-regexp proposal, D-433): the static match
//! accessors `RegExp.$1`–`$9`, `input`/`$_`, `lastMatch`/`$&`, `lastParen`/`$+`,
//! `leftContext`/`` $` `` and `rightContext`/`$'`, and `RegExp.prototype.compile`.
//!
//! **The statics live in Rust, not on the heap.** A successful `RegExpBuiltinExec` hands over the
//! subject text it already owns and the match offsets; the accessors slice strings out of them only
//! when read, so a program that never reads one pays a move and a small copy per match and nothing
//! else, and nothing here needs rooting. Each realm's `%RegExp%` has its own record, indexed by realm.

use super::*;

/// One realm's `%RegExp%` legacy slots.
struct Statics {
    /// `[[RegExpInput]]`, `None` once invalidated. Shared with the match that set it, so recording
    /// a match copies no text (D-444).
    input: Option<Input>,
    /// Whether the match-derived slots hold values; `false` once invalidated.
    valid: bool,
    /// The last legacy-enabled match: its subject, and where it and its groups were (in code units).
    last: Option<(std::rc::Rc<MatchSubject>, crisol_builtins::Captured)>,
}

/// `[[RegExpInput]]` while valid.
enum Input {
    /// The empty string a realm starts with.
    Empty,
    /// The subject of the last match, shared with it.
    Matched(std::rc::Rc<MatchSubject>),
    /// A string assigned to `RegExp.input`.
    Assigned(Contents),
}

impl Statics {
    /// Every slot the empty string, as a realm starts.
    const fn initial() -> Self {
        Self {
            input: Some(Input::Empty),
            valid: true,
            last: None,
        }
    }
}

thread_local! {
    static STATICS: RefCell<Vec<Statics>> = const { RefCell::new(Vec::new()) };
}

/// Runs `body` over the current realm's record, making it first.
fn with_statics<R>(body: impl FnOnce(&mut Statics) -> R) -> R {
    let realm = current_realm() as usize;
    STATICS.with(|all| {
        let mut all = all.borrow_mut();
        while all.len() <= realm {
            all.push(Statics::initial());
        }
        body(&mut all[realm])
    })
}

/// Marks a RegExp made by something other than the current realm's `%RegExp%` itself — a subclass,
/// or `Reflect.construct` with another `new.target` — whose matches invalidate the statics rather
/// than update them (`[[LegacyFeaturesEnabled]]` false).
pub(super) const LEGACY_DISABLED: Slot = Slot("[[LegacyFeaturesDisabled]]");
/// The realm a RegExp was made in, recorded only outside the first realm.
pub(super) const REGEXP_REALM: Slot = Slot("[[RegExpRealm]]");
/// `%RegExp%` itself, kept on `%RegExp.prototype%` where a program cannot replace it.
pub(super) const REGEXP_CONSTRUCTOR: Slot = Slot("[[RegExpConstructor]]");

/// Marks a new RegExp: not made by `%RegExp%` itself (`legacy` false), and its realm outside the
/// first. Reached from the RegExp constructor and `RegExpInitialize` through the extension hook.
pub(super) fn mark(regexp: GcRef, legacy: bool) {
    let realm = current_realm();
    with_runtime(|runtime| {
        if !legacy {
            runtime.define_slot(regexp, LEGACY_DISABLED, Value::TRUE);
        }
        if realm != 0 {
            runtime.define_slot(regexp, REGEXP_REALM, Value::number(f64::from(realm)));
        }
    });
}

/// The realm `regexp` was made in.
fn realm_of(regexp: u64) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a realm number this module wrote"
    )]
    own_slot(regexp, REGEXP_REALM)
        .and_then(|(_, value)| value.as_number())
        .map_or(0, |realm| realm as u32)
}

/// Whether `regexp` updates the statics: legacy features enabled, and made in the current realm.
fn legacy_enabled(regexp: u64) -> bool {
    own_slot(regexp, LEGACY_DISABLED).is_none()
        && (!multi_realm() || realm_of(regexp) == current_realm())
}

/// `UpdateLegacyRegExpStaticProperties` or `InvalidateLegacyRegExpStaticProperties` after a
/// successful match of `regexp` against `subject`.
pub(super) fn record_match(
    regexp: u64,
    subject: std::rc::Rc<MatchSubject>,
    found: crisol_builtins::Captured,
) {
    let enabled = legacy_enabled(regexp);
    with_statics(|statics| {
        if enabled {
            statics.input = Some(Input::Matched(std::rc::Rc::clone(&subject)));
            statics.valid = true;
            statics.last = Some((subject, found));
        } else {
            statics.input = None;
            statics.valid = false;
            statics.last = None;
        }
    });
}

/// Which slot an accessor reads.
#[derive(Clone, Copy)]
enum Static {
    Input,
    LastMatch,
    LastParen,
    LeftContext,
    RightContext,
    Paren(usize),
}

/// A slot's value, sliced out of the record before any JavaScript string is made.
enum Piece {
    Contents(Contents),
    Units(Vec<u16>),
}

/// `GetLegacyRegExpStaticProperty(%RegExp%, this, slot)`.
fn get_static(this_value: u64, slot: Static) -> u64 {
    if let Err(thrown) = require_regexp_constructor(this_value) {
        return thrown;
    }
    // The value is sliced out while the record is borrowed, as a Rust string; the JavaScript string
    // is made after, since making it allocates.
    let text = with_statics(|statics| -> Option<Piece> {
        if let Static::Input = slot {
            return statics.input.as_ref().map(|input| match input {
                Input::Empty => Piece::Contents(Contents::default()),
                Input::Matched(subject) => Piece::Contents(subject.contents.clone()),
                Input::Assigned(text) => Piece::Contents(text.clone()),
            });
        }
        if !statics.valid {
            return None;
        }
        let Some((subject, found)) = &statics.last else {
            return Some(Piece::Contents(Contents::Text(String::new())));
        };
        let (start, end) = match slot {
            Static::LastMatch => Some((found.start, found.end)),
            Static::LeftContext => Some((0, found.start)),
            Static::RightContext => Some((
                found.end,
                subject
                    .units
                    .as_ref()
                    .map_or_else(|| subject.contents.as_text().map_or(0, str::len), Vec::len),
            )),
            Static::LastParen => found.groups.last().copied().flatten(),
            Static::Paren(index) => found.groups.get(index - 1).copied().flatten(),
            Static::Input => None,
        }
        .unwrap_or((0, 0));
        Some(match &subject.units {
            Some(units) => Piece::Units(units.get(start..end).unwrap_or_default().to_vec()),
            None => Piece::Contents(Contents::Text(
                subject
                    .contents
                    .as_text()
                    .and_then(|text| text.get(start..end))
                    .unwrap_or_default()
                    .to_owned(),
            )),
        })
    });
    match text {
        Some(Piece::Contents(contents)) => contents.into_value(),
        Some(Piece::Units(units)) => new_string_units(&units),
        None => raise(
            "the legacy RegExp static properties were invalidated by a match of a RegExp \
             without legacy features",
            "TypeError",
        ),
    }
}

/// The `SameValue(C, thisValue)` check every accessor starts with: `this` must be the current
/// realm's `%RegExp%` itself — not a subclass, not another realm's.
fn require_regexp_constructor(this_value: u64) -> Result<(), u64> {
    let constructor = REGEXP_PROTOTYPE
        .with(std::cell::Cell::get)
        .and_then(|prototype| own_slot(prototype.to_value().to_bits(), REGEXP_CONSTRUCTOR))
        .map(|(_, value)| value.to_bits());
    if constructor.is_some_and(|constructor| constructor == this_value) {
        Ok(())
    } else {
        Err(raise(
            "a legacy RegExp static property is only available on RegExp itself",
            "TypeError",
        ))
    }
}

/// `set RegExp.input` / `set RegExp.$_`.
extern "C" fn set_input(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    if let Err(thrown) = require_regexp_constructor(this_value) {
        return thrown;
    }
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    match argument_contents(unsafe { argument(argc, argv, 0) }) {
        Ok(text) => {
            with_statics(|statics| statics.input = Some(Input::Assigned(text)));
            Value::UNDEFINED.to_bits()
        }
        Err(thrown) => thrown,
    }
}

/// Defines one getter native per slot.
macro_rules! getters {
    ($($name:ident => $slot:expr),* $(,)?) => {
        $(
            extern "C" fn $name(
                _closure: u64,
                this_value: u64,
                _new_target: u64,
                _argc: u64,
                _argv: *const u64,
            ) -> u64 {
                get_static(this_value, $slot)
            }
        )*
    };
}

getters! {
    get_input => Static::Input,
    get_last_match => Static::LastMatch,
    get_last_paren => Static::LastParen,
    get_left_context => Static::LeftContext,
    get_right_context => Static::RightContext,
    get_paren_1 => Static::Paren(1),
    get_paren_2 => Static::Paren(2),
    get_paren_3 => Static::Paren(3),
    get_paren_4 => Static::Paren(4),
    get_paren_5 => Static::Paren(5),
    get_paren_6 => Static::Paren(6),
    get_paren_7 => Static::Paren(7),
    get_paren_8 => Static::Paren(8),
    get_paren_9 => Static::Paren(9),
}

/// The natives, addressed from the extension's base: the setter, then one getter per accessor in
/// [`ACCESSORS`] order, then `compile`.
pub(super) static NATIVES: &[Native] = &[
    set_input,
    get_input,
    get_last_match,
    get_last_paren,
    get_left_context,
    get_right_context,
    get_paren_1,
    get_paren_2,
    get_paren_3,
    get_paren_4,
    get_paren_5,
    get_paren_6,
    get_paren_7,
    get_paren_8,
    get_paren_9,
    compile,
];

/// The index of `compile` in [`NATIVES`].
const COMPILE: usize = 15;

/// The accessors on `%RegExp%`: each name, its alias, and its getter's index in [`NATIVES`].
const ACCESSORS: &[(&str, Option<&str>, usize)] = &[
    ("input", Some("$_"), 1),
    ("lastMatch", Some("$&"), 2),
    ("lastParen", Some("$+"), 3),
    ("leftContext", Some("$`"), 4),
    ("rightContext", Some("$'"), 5),
    ("$1", None, 6),
    ("$2", None, 7),
    ("$3", None, 8),
    ("$4", None, 9),
    ("$5", None, 10),
    ("$6", None, 11),
    ("$7", None, 12),
    ("$8", None, 13),
    ("$9", None, 14),
];

/// Builds the legacy features into the realm being built: the accessors on `%RegExp%`, recorded on
/// `%RegExp.prototype%` for the `SameValue` checks, and `RegExp.prototype.compile`.
pub(super) fn install_into(runtime: &Runtime) {
    let (Some(constructor), Some(prototype)) = (
        GLOBALS
            .with(std::cell::Cell::get)
            .and_then(|globals| runtime.global_object(globals, "RegExp")),
        REGEXP_PROTOTYPE.with(std::cell::Cell::get),
    ) else {
        return;
    };
    runtime.define_slot(prototype, REGEXP_CONSTRUCTOR, constructor.to_value());
    let base = extensions::extension_base(extensions::LEGACY_REGEXP);
    let method = runtime.native_function(base + COMPILE);
    runtime.define_method(prototype, "RegExp.prototype", "compile", method.to_value());
    STATICS.with(|all| {
        let mut all = all.borrow_mut();
        let realm = current_realm() as usize;
        while all.len() <= realm {
            all.push(Statics::initial());
        }
        all[realm] = Statics::initial();
    });
    for &(name, alias, getter) in ACCESSORS {
        for key in std::iter::once(name).chain(alias) {
            if getter == 1 {
                runtime.install_named_accessor_pair(
                    constructor,
                    &PropertyKey::new(key),
                    base + getter,
                    base,
                    key,
                );
            } else {
                let function = runtime.native_function(base + getter);
                runtime.install_named_getter(constructor, key, function);
            }
        }
    }
}

/// `RegExp.prototype.compile(pattern, flags)` (Annex B): reinitializes the receiver in place, from
/// another RegExp's source and flags or from `pattern`/`flags` coerced, then resets `lastIndex`
/// with a throwing `Set`. Only a RegExp of the current realm with legacy features enabled may be
/// recompiled.
pub(super) extern "C" fn compile(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    if Value::from_bits(this_value).kind() != crisol_value::Kind::Object
        || own_slot(this_value, REGEXP_ORIGINAL_SOURCE).is_none()
    {
        return raise(
            "RegExp.prototype.compile needs a RegExp receiver",
            "TypeError",
        );
    }
    if multi_realm() && realm_of(this_value) != current_realm() {
        return raise("cannot compile a RegExp of another realm", "TypeError");
    }
    if own_slot(this_value, LEGACY_DISABLED).is_some() {
        return raise(
            "cannot compile a RegExp without legacy features (a subclass instance)",
            "TypeError",
        );
    }
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (pattern, flags) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    settle(with_rooted(&[this_value, pattern, flags], || {
        let (source, flags_text) = if Value::from_bits(pattern).kind() == crisol_value::Kind::Object
            && own_slot(pattern, REGEXP_ORIGINAL_SOURCE).is_some()
        {
            if !Value::from_bits(flags).is_undefined() {
                return Err(raise(
                    "RegExp.prototype.compile: flags must be undefined with a RegExp pattern",
                    "TypeError",
                ));
            }
            (
                slot_pattern(pattern, REGEXP_ORIGINAL_SOURCE).unwrap_or_default(),
                slot_text(pattern, REGEXP_ORIGINAL_FLAGS).unwrap_or_default(),
            )
        } else {
            let source = if Value::from_bits(pattern).is_undefined() {
                String::new()
            } else {
                pattern_argument(pattern)?
            };
            let flags_text = if Value::from_bits(flags).is_undefined() {
                String::new()
            } else {
                string_argument(flags)?
            };
            (source, flags_text)
        };
        let compiled = reinitialize_regexp(this_value, source, flags_text);
        if Value::from_bits(compiled).is_exception() {
            return Err(compiled);
        }
        if let Some(thrown) = set_honoring(this_value, "lastIndex", Value::number(0.0).to_bits()) {
            return Err(thrown);
        }
        Ok(this_value)
    }))
}

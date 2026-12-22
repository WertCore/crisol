//! Built-ins linked only into a program that can reach them (D-433).
//!
//! Every built-in in the static native tables is referenced from [`crate::crisol_closure_code`], so
//! all of them are in every binary — a hello world included. The members here are not: each has an
//! enable function the program's entry point calls only when the build sees the program name it
//! (or when it can compile code at run time, which may name anything). Nothing else references the
//! tables an enable function installs, so a program that never calls it dead-strips the natives,
//! their helpers and their installers, exactly as `Intl`, `Temporal` and the realm machinery are.
//!
//! The natives of extension `slot` live at [`extension_base`]`(slot)` in the built-in index space,
//! so [`crate::crisol_closure_code`] reaches all of them with one range check and one table read.

use super::*;

/// What an enable function installs: the natives, which of them construct, and the builder that
/// hangs them off the realm being built (run for every realm, a later one included).
pub(super) struct ExtensionHooks {
    /// The natives, addressed from [`extension_base`] of the extension's slot.
    pub(super) natives: &'static [Native],
    /// The indices in `natives` that are constructors.
    pub(super) constructors: &'static [usize],
    /// Builds the extension into the realm being built.
    pub(super) install: fn(&Runtime),
    /// `Date.parse`'s implementation-defined fallback, for the one extension that is one (D-451).
    pub(super) date_parse: Option<fn(&str) -> f64>,
}

/// The extension slots.
pub(super) const SHADOW_REALM: usize = 0;
pub(super) const LEGACY_REGEXP: usize = 1;
pub(super) const SUM_PRECISE: usize = 2;
pub(super) const WEAK_COLLECTIONS: usize = 3;
pub(super) const ABSTRACT_MODULE_SOURCE: usize = 4;
pub(super) const HOST_GC: usize = 5;
pub(super) const ASYNC_FROM_SYNC: usize = 6;
pub(super) const JSON_METHODS: usize = 7;
pub(super) const FUNCTION_BIND: usize = 8;
pub(super) const HAS_INSTANCE: usize = 9;
/// `f.caller`/`f.arguments` (D-450): its two entries are hooks, never installed as functions.
pub(super) const CALL_REFLECTION: usize = 10;
/// `Date.parse`'s implementation-defined fallback (D-451).
pub(super) const DATE_HEURISTICS: usize = 11;
/// The timers, `queueMicrotask` and the event loop (D-461): five globals, then hooks.
pub(super) const TIMERS: usize = 12;
/// `requestAnimationFrame` and `cancelAnimationFrame` (D-465): two globals, then hooks the timers'
/// event loop reaches. Never linked without [`TIMERS`].
pub(super) const ANIMATION_FRAMES: usize = 13;
/// The DOM's native half (D-468): the operation the prelude calls, then hooks the animation frames
/// reach. Never linked without [`ANIMATION_FRAMES`].
pub(super) const DOM: usize = 14;

/// Every extension, by slot; empty until its enable function runs.
pub(super) static EXTENSIONS: [std::sync::OnceLock<ExtensionHooks>; 15] =
    [const { std::sync::OnceLock::new() }; 15];

/// Native `index` of extension `slot`, when that extension is installed: how always-linked code
/// reaches an extension's hooks without referencing them (D-461).
#[inline(always)]
pub(super) fn hook(slot: usize, index: usize) -> Option<Native> {
    EXTENSIONS[slot]
        .get()
        .and_then(|hooks| hooks.natives.get(index).copied())
}

/// Where the extensions' natives begin: past `Temporal`'s range.
pub(super) const EXTENSIONS_BASE: usize = 1 << 22;
/// How many indices each extension owns.
const EXTENSION_SPAN: usize = 1 << 12;

/// The first built-in index of extension `slot`.
pub(super) const fn extension_base(slot: usize) -> usize {
    EXTENSIONS_BASE + slot * EXTENSION_SPAN
}

/// The extension slot and table index a built-in index past [`EXTENSIONS_BASE`] names.
pub(super) const fn extension_of(native: usize) -> (usize, usize) {
    let offset = native - EXTENSIONS_BASE;
    (offset / EXTENSION_SPAN, offset % EXTENSION_SPAN)
}

/// The code of the extension native at `native`, if its extension is installed.
pub(super) fn extension_native(native: usize) -> Option<Native> {
    let (slot, index) = extension_of(native);
    EXTENSIONS.get(slot)?.get()?.natives.get(index).copied()
}

/// Whether the extension native at `native` is a constructor.
pub(super) fn extension_constructs(native: usize) -> bool {
    let (slot, index) = extension_of(native);
    EXTENSIONS
        .get(slot)
        .and_then(std::sync::OnceLock::get)
        .is_some_and(|hooks| hooks.constructors.contains(&index))
}

/// Builds every installed extension into the realm being built.
pub(super) fn install_all(runtime: &Runtime) {
    for extension in &EXTENSIONS {
        if let Some(hooks) = extension.get() {
            (hooks.install)(runtime);
        }
    }
}

/// A fresh built-in function for native `index` of extension `slot`.
pub(super) fn function(runtime: &Runtime, slot: usize, index: usize) -> GcRef {
    runtime.native_function(extension_base(slot) + index)
}

// ---- legacy RegExp ------------------------------------------------------------------------------

/// The two places ordinary RegExp code reaches the legacy features: recording a match, and marking a
/// new RegExp with whether `%RegExp%` itself made it and its realm.
pub(super) struct LegacyRegExpHooks {
    /// `legacy_regexp::record_match`.
    pub(super) record: fn(u64, std::rc::Rc<MatchSubject>, crisol_builtins::Captured),
    /// `legacy_regexp::mark`.
    pub(super) mark: fn(GcRef, bool),
}

pub(super) static LEGACY_REGEXP_HOOKS: std::sync::OnceLock<LegacyRegExpHooks> =
    std::sync::OnceLock::new();

/// Installs the legacy RegExp statics and `RegExp.prototype.compile` (Annex B). Called by the entry
/// point of a program that names one of them; idempotent.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_legacy_regexp() {
    let _ = LEGACY_REGEXP_HOOKS.set(LegacyRegExpHooks {
        record: legacy_regexp::record_match,
        mark: legacy_regexp::mark,
    });
    let _ = EXTENSIONS[LEGACY_REGEXP].set(ExtensionHooks {
        natives: legacy_regexp::NATIVES,
        constructors: &[],
        install: legacy_regexp::install_into,
        date_parse: None,
    });
}

// ---- Math.sumPrecise ----------------------------------------------------------------------------

/// Installs `Math.sumPrecise`. Called by the entry point of a program that names it; idempotent.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_sum_precise() {
    let _ = EXTENSIONS[SUM_PRECISE].set(ExtensionHooks {
        natives: &[math_sum_precise],
        constructors: &[],
        install: install_sum_precise,
        date_parse: None,
    });
}

fn install_sum_precise(runtime: &Runtime) {
    let Some(math) = GLOBALS
        .with(std::cell::Cell::get)
        .and_then(|globals| runtime.global_object(globals, "Math"))
    else {
        return;
    };
    let method = function(runtime, SUM_PRECISE, 0);
    runtime.define_method(math, "Math", "sumPrecise", method.to_value());
}

// ---- WeakMap / WeakSet / WeakRef / FinalizationRegistry -----------------------------------------

/// One weak prototype's cell, its owner name for arities, and its methods' names and indices.
type WeakPrototypeMethods = (
    &'static IntrinsicCell,
    &'static str,
    &'static [(&'static str, usize)],
);

/// The weak collections' prototype methods, by prototype: the methods' names and their natives'
/// indices in [`WEAK_NATIVES`]. The constructors and the empty prototypes are always built; their
/// methods — and the hash table behind them — only for a program that names a weak collection.
const WEAK_METHODS: &[WeakPrototypeMethods] = &[
    (
        &WEAKMAP_PROTOTYPE,
        "WeakMap.prototype",
        &[
            ("get", 0),
            ("set", 1),
            ("has", 2),
            ("delete", 3),
            ("getOrInsert", 10),
            ("getOrInsertComputed", 11),
        ],
    ),
    (
        &WEAKSET_PROTOTYPE,
        "WeakSet.prototype",
        &[("add", 4), ("has", 5), ("delete", 6)],
    ),
    (&WEAKREF_PROTOTYPE, "WeakRef.prototype", &[("deref", 7)]),
    (
        &FINALIZATION_REGISTRY_PROTOTYPE,
        "FinalizationRegistry.prototype",
        &[("register", 8), ("unregister", 9)],
    ),
];

/// The natives behind [`WEAK_METHODS`].
static WEAK_NATIVES: &[Native] = &[
    weakmap_get,
    weakmap_set,
    weakmap_has,
    weakmap_delete,
    weakset_add,
    weakset_has,
    weakset_delete,
    weakref_deref,
    finreg_register,
    finreg_unregister,
    weakmap_get_or_insert,
    weakmap_get_or_insert_computed,
];

/// Installs the weak collections' methods. Called by the entry point of a program that names one
/// of them; idempotent.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_weak_collections() {
    let _ = EXTENSIONS[WEAK_COLLECTIONS].set(ExtensionHooks {
        natives: WEAK_NATIVES,
        constructors: &[],
        install: install_weak_methods,
        date_parse: None,
    });
}

fn install_weak_methods(runtime: &Runtime) {
    for &(cell, owner, methods) in WEAK_METHODS {
        let Some(prototype) = cell.with(std::cell::Cell::get) else {
            continue;
        };
        for &(name, index) in methods {
            let method = function(runtime, WEAK_COLLECTIONS, index);
            runtime.define_method(prototype, owner, name, method.to_value());
        }
    }
}

// ---- %AbstractModuleSource% ---------------------------------------------------------------------

/// Installs `$262.AbstractModuleSource`. Called by the entry point of a program that names it;
/// idempotent.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_abstract_module_source() {
    let _ = EXTENSIONS[ABSTRACT_MODULE_SOURCE].set(ExtensionHooks {
        natives: &[abstract_module_source, abstract_module_source_tag],
        constructors: &[0],
        install: install_abstract_module_source,
        date_parse: None,
    });
}

/// `%AbstractModuleSource%` (source-phase imports): an abstract constructor, so calling or
/// constructing it is always a `TypeError`. Reached as `$262.AbstractModuleSource`.
extern "C" fn abstract_module_source(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    raise(
        "Abstract class AbstractModuleSource not directly constructable",
        "TypeError",
    )
}

/// `get %AbstractModuleSource%.prototype[@@toStringTag]` — a module source's
/// `[[ModuleSourceClassName]]`. No object here has that slot, so the answer is always `undefined`.
extern "C" fn abstract_module_source_tag(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    Value::UNDEFINED.to_bits()
}

/// `$262.AbstractModuleSource`: `%AbstractModuleSource%`, its prototype and the prototype's
/// `@@toStringTag` getter.
fn install_abstract_module_source(runtime: &Runtime) {
    let Some(globals) = GLOBALS.with(std::cell::Cell::get) else {
        return;
    };
    let Some(host) = runtime.global_object(globals, "$262") else {
        return;
    };
    let constructor = function(runtime, ABSTRACT_MODULE_SOURCE, 0);
    // Stored first: `native_function` answers an unrooted handle.
    runtime.define_linking(host, "AbstractModuleSource", constructor.to_value());
    runtime.define_named(constructor, "length", Value::number(0.0));
    let name = runtime.string("AbstractModuleSource");
    runtime.define_named(constructor, "name", name);
    let shape = runtime.shapes.borrow().root();
    let scope = runtime.heap.scope();
    let prototype = scope.alloc(shape, 0).handle();
    runtime.inherit_from_object(prototype);
    runtime.define_frozen(constructor, "prototype", prototype.to_value());
    runtime.define_linking(prototype, "constructor", constructor.to_value());
    if let Some(key) = runtime_symbol_key(runtime, globals, "toStringTag") {
        let getter = function(runtime, ABSTRACT_MODULE_SOURCE, 1);
        runtime.install_accessor_keyed(prototype, &key, getter);
        runtime.define_named(getter, "length", Value::number(0.0));
        let name = runtime.string("get [Symbol.toStringTag]");
        runtime.define_named(getter, "name", name);
    }
}

/// The key of the well-known symbol `Symbol[name]`, read through the runtime being built (which
/// `with_runtime` cannot reach while it is still being constructed).
pub(super) fn runtime_symbol_key(
    runtime: &Runtime,
    globals: GcRef,
    name: &str,
) -> Option<PropertyKey> {
    let symbol = runtime.global_object(globals, "Symbol")?;
    let named = PropertyKey::new(name);
    let shape = runtime.heap.shape_of(symbol)?;
    let slot = runtime.shapes.borrow().lookup(shape, &named)?;
    let address = runtime
        .heap
        .get(symbol, slot.index())
        .filter(|value| value.kind() == crisol_value::Kind::Symbol)
        .and_then(|value| value.as_address())?;
    Some(PropertyKey::symbol(address, &format!("Symbol.{name}")))
}

// ---- $262.gc -------------------------------------------------------------------------------------

/// Installs `$262.gc` (`host-gc-required`). Called by the entry point of a program that names it;
/// idempotent.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_host_gc() {
    let _ = EXTENSIONS[HOST_GC].set(ExtensionHooks {
        natives: &[host_gc],
        constructors: &[],
        install: install_host_gc,
        date_parse: None,
    });
}

fn install_host_gc(runtime: &Runtime) {
    let Some(host) = GLOBALS
        .with(std::cell::Cell::get)
        .and_then(|globals| runtime.global_object(globals, "$262"))
    else {
        return;
    };
    let method = function(runtime, HOST_GC, 0);
    runtime.define_method(host, "$262", "gc", method.to_value());
}

// ---- JSON (D-439) ---------------------------------------------------------------------------------

/// `JSON`'s methods, in the order they are defined.
const JSON_NAMES: [&str; 4] = ["parse", "stringify", "rawJSON", "isRawJSON"];

/// Installs `JSON.parse`/`stringify`/`rawJSON`/`isRawJSON` — the parser, the serializer and their
/// helpers. Called by the entry point of a program that names `JSON` or one of them; idempotent. The
/// `JSON` object itself, with its `@@toStringTag`, is always there.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_json() {
    let _ = EXTENSIONS[JSON_METHODS].set(ExtensionHooks {
        natives: &[json_parse, json_stringify, json_raw_json, json_is_raw_json],
        constructors: &[],
        install: install_json,
        date_parse: None,
    });
}

fn install_json(runtime: &Runtime) {
    let Some(json) = GLOBALS
        .with(std::cell::Cell::get)
        .and_then(|globals| runtime.global_object(globals, "JSON"))
    else {
        return;
    };
    for (index, name) in JSON_NAMES.into_iter().enumerate() {
        let method = function(runtime, JSON_METHODS, index);
        runtime.define_method(json, "JSON", name, method.to_value());
    }
}

// ---- Function.prototype.bind (D-439) --------------------------------------------------------------

/// Installs `Function.prototype.bind`. Called by the entry point of a program that names `bind`;
/// idempotent. Bound functions themselves — calling, constructing, `instanceof` — are always linked:
/// only `bind` makes one.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_function_bind() {
    let _ = EXTENSIONS[FUNCTION_BIND].set(ExtensionHooks {
        natives: &[function_bind],
        constructors: &[],
        install: install_function_bind,
        date_parse: None,
    });
}

fn install_function_bind(runtime: &Runtime) {
    let Some(prototype) = FUNCTION_PROTOTYPE.with(std::cell::Cell::get) else {
        return;
    };
    let method = function(runtime, FUNCTION_BIND, 0);
    runtime.define_method(prototype, "Function.prototype", "bind", method.to_value());
}

// ---- Function.prototype[Symbol.hasInstance] (D-439) -----------------------------------------------

/// Installs `Function.prototype[Symbol.hasInstance]`. Called by the entry point of a program that names
/// `hasInstance`; idempotent. Without it `instanceof` finds no `@@hasInstance` on a function and runs
/// `OrdinaryHasInstance` itself — the very algorithm the method would run — so only the property's
/// existence differs, and that is observable only by naming it.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_has_instance() {
    let _ = EXTENSIONS[HAS_INSTANCE].set(ExtensionHooks {
        natives: &[function_has_instance],
        constructors: &[],
        install: install_has_instance,
        date_parse: None,
    });
}

/// `Function.prototype[Symbol.hasInstance]`: not writable, enumerable or configurable.
fn install_has_instance(runtime: &Runtime) {
    let (Some(functions), Some(globals)) = (
        FUNCTION_PROTOTYPE.with(std::cell::Cell::get),
        GLOBALS.with(std::cell::Cell::get),
    ) else {
        return;
    };
    let Some(key) = runtime_symbol_key(runtime, globals, "hasInstance") else {
        return;
    };
    let method = function(runtime, HAS_INSTANCE, 0);
    runtime.define_keyed(functions, &key, method.to_value());
    runtime.define_named(method, "length", Value::number(1.0));
    let text = runtime.string("[Symbol.hasInstance]");
    runtime.define_named(method, "name", text);
    let slot = runtime
        .heap
        .shape_of(functions)
        .and_then(|shape| runtime.shapes.borrow().lookup(shape, &key));
    if let Some(slot) = slot {
        runtime.heap.set_attributes(
            functions,
            slot.index(),
            crisol_value::Attributes {
                writable: false,
                enumerable: false,
                configurable: false,
                accessor: false,
            },
        );
    }
}

// ---- RegExp pattern rewrite (D-437) --------------------------------------------------------------

/// Installs the engine-pattern decoder (`crisol_builtins::engine_pattern`: pattern text holding a
/// lone surrogate, D-437/D-440) for a program that can make a regular expression; idempotent. Every other program
/// leaves it unreferenced, and the linker drops it.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_regexp_rewrite() {
    let _ = crisol_builtins::PATTERN_REWRITE.set(crisol_builtins::engine_pattern);
}

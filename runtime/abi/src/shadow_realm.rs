//! `ShadowRealm` and wrapped function exotic objects (D-433).
//!
//! **A shadow realm is a realm** — the same [`RealmRecord`] `$262.createRealm()` makes (D-400), built
//! by [`Runtime::build_realm_with`] — held by a `ShadowRealm` object as its realm number. Code crosses
//! the boundary only as primitives and *wrapped functions*: `evaluate` compiles its text with the
//! run-time compiler while the shadow realm is current, and [`get_wrapped_value`] turns whatever comes
//! back into something of the caller's realm — a primitive as it is, a callable as a fresh wrapper,
//! anything else a `TypeError`. A throw from the other side is never passed through; it becomes a
//! `TypeError` of the realm that asked.
//!
//! **Linked only when used.** Nothing in the runtime names this module except
//! [`crate::crisol_enable_shadow_realm`], which a program's entry point calls only when the program can
//! reach `ShadowRealm`; every other program dead-strips it.

use super::*;

/// The natives, addressed from the extension base.
pub(super) static NATIVES: &[Native] = &[construct, evaluate, import_value, wrapped_call];

const CONSTRUCT: usize = 0;
const EVALUATE: usize = 1;
const IMPORT_VALUE: usize = 2;
const WRAPPED_CALL: usize = 3;

/// A `ShadowRealm`'s `[[ShadowRealm]]`: the number of the realm it evaluates in.
pub(super) const SHADOW_REALM_SLOT: Slot = Slot("__shadowRealm");
/// A wrapped function's `[[WrappedTargetFunction]]`.
pub(super) const WRAPPED_TARGET: Slot = Slot("__wrappedTarget");

/// Builds `ShadowRealm` and its prototype into the realm being built.
pub(super) fn install(runtime: &Runtime) {
    let Some(globals) = GLOBALS.with(std::cell::Cell::get) else {
        return;
    };
    let constructor = function(runtime, CONSTRUCT);
    // Stored first: `native_function` answers an unrooted handle.
    runtime.define_linking(globals, "ShadowRealm", constructor.to_value());
    name_function(runtime, constructor, "ShadowRealm", 0);
    let shape = runtime.shapes.borrow().root();
    let scope = runtime.heap.scope();
    let prototype = scope.alloc(shape, 0).handle();
    runtime.inherit_from_object(prototype);
    runtime.define_frozen(constructor, "prototype", prototype.to_value());
    runtime.define_linking(prototype, "constructor", constructor.to_value());
    for (name, native, length) in [("evaluate", EVALUATE, 1), ("importValue", IMPORT_VALUE, 2)] {
        let method = function(runtime, native);
        runtime.define_linking(prototype, name, method.to_value());
        name_function(runtime, method, name, length);
    }
    // Read through the runtime being built, not `well_known_symbol`: this runs while the runtime is
    // still being constructed, so it cannot be reached through `with_runtime` yet.
    let tag = runtime.global_object(globals, "Symbol").and_then(|symbol| {
        let named = PropertyKey::new("toStringTag");
        let shape = runtime.heap.shape_of(symbol)?;
        let slot = runtime.shapes.borrow().lookup(shape, &named)?;
        runtime
            .heap
            .get(symbol, slot.index())
            .filter(|value| value.kind() == crisol_value::Kind::Symbol)
            .and_then(|value| value.as_address())
    });
    if let Some(address) = tag {
        let key = PropertyKey::symbol(address, "Symbol.toStringTag");
        let text = runtime.string("ShadowRealm");
        runtime.define_keyed(prototype, &key, text);
        if let Some(slot) = runtime
            .heap
            .shape_of(prototype)
            .and_then(|shape| runtime.shapes.borrow().lookup(shape, &key))
        {
            runtime.heap.set_attributes(
                prototype,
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
}

/// A fresh built-in function for the native at `native` in [`NATIVES`].
fn function(runtime: &Runtime, native: usize) -> GcRef {
    runtime.native_function(extensions::extension_base(extensions::SHADOW_REALM) + native)
}

/// A function's `length` then `name`, in the order the specification lists them.
fn name_function(runtime: &Runtime, function: GcRef, name: &str, length: u32) {
    runtime.define_named(function, "length", Value::number(f64::from(length)));
    let text = runtime.string(name);
    runtime.define_named(function, "name", text);
}

/// `ValidateShadowRealmObject(O)` — its realm number, or the `TypeError`.
fn shadow_realm_of(object: u64) -> Result<u32, u64> {
    if Value::from_bits(object).kind() != crisol_value::Kind::Object {
        return Err(raise("this is not a ShadowRealm", "TypeError"));
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a realm number this module wrote"
    )]
    own_slot(object, SHADOW_REALM_SLOT)
        .and_then(|(_, value)| value.as_number())
        .map(|realm| realm as u32)
        .ok_or_else(|| raise("this is not a ShadowRealm", "TypeError"))
}

/// `new ShadowRealm()` — a fresh realm with the default global bindings.
extern "C" fn construct(
    _closure: u64,
    this_value: u64,
    new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    if Value::from_bits(new_target).is_undefined() {
        return raise("Constructor ShadowRealm requires 'new'", "TypeError");
    }
    let Some(handle) = handle_of(this_value) else {
        return raise("ShadowRealm: no receiver", "TypeError");
    };
    with_rooted(&[this_value, new_target], || {
        let Some((realm, ())) = with_runtime(|runtime| runtime.build_realm_with(|_| ())) else {
            return raise("cannot create a realm", "TypeError");
        };
        with_runtime(|runtime| {
            runtime.define_slot(handle, SHADOW_REALM_SLOT, Value::number(f64::from(realm)));
        });
        this_value
    })
}

/// `ShadowRealm.prototype.evaluate(sourceText)` — `PerformShadowRealmEval`: the text is parsed and
/// run as a script in the shadow realm's global scope, and its completion value crosses back
/// through [`get_wrapped_value`]. Text that does not parse is the caller's `SyntaxError`; a throw
/// while it runs is the caller's `TypeError`.
extern "C" fn evaluate(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let realm = match shadow_realm_of(this_value) {
        Ok(realm) => realm,
        Err(thrown) => return thrown,
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let source = unsafe { argument(argc, argv, 0) };
    if Value::from_bits(source).kind() != crisol_value::Kind::String {
        return raise("ShadowRealm.prototype.evaluate needs a string", "TypeError");
    }
    let text = text_of(source).unwrap_or_default();
    let caller = current_realm();
    let previous = enter_realm(realm);
    let outcome = dynamic_eval(&text);
    enter_realm(previous);
    match outcome {
        Ok(value) if Value::from_bits(value).is_exception() => {
            let _ = crisol_pending_exception();
            raise(
                "ShadowRealm.prototype.evaluate: the evaluated code threw",
                "TypeError",
            )
        }
        Ok(value) => settle(with_rooted(&[value], || get_wrapped_value(caller, value))),
        Err(refusal) => completed(Err(refusal)),
    }
}

/// `ShadowRealm.prototype.importValue(specifier, exportName)` — the argument checks, in order, then
/// the promise (D-438). The specifier is resolved against the program's source directory (which a
/// program naming `ShadowRealm` registers, `crisol_shadow_realm_module_base`), and the module graph
/// it names — a module of the program's own graph or any file the run-time compiler can load — is
/// compiled and evaluated **in the shadow realm**, so its globals are that realm's. The promise
/// resolves with the export crossed through [`get_wrapped_value`]; a module that cannot be loaded,
/// does not parse, throws, awaits at top level, or lacks the export rejects it with a `TypeError`
/// of the caller's realm.
extern "C" fn import_value(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let realm = match shadow_realm_of(this_value) {
        Ok(realm) => realm,
        Err(thrown) => return thrown,
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (specifier, export_name) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    let specifier = match with_rooted(&[export_name], || string_argument(specifier)) {
        Ok(text) => text,
        Err(thrown) => return thrown,
    };
    if Value::from_bits(export_name).kind() != crisol_value::Kind::String {
        return raise("importValue: the export name must be a string", "TypeError");
    }
    let export = text_of(export_name).unwrap_or_default();
    let Some(path) = module_path(&specifier) else {
        return rejected_promise(
            &format!("importValue: cannot find module '{specifier}'"),
            "TypeError",
        );
    };
    let Some(code) = DYNAMIC_CODE.get() else {
        return rejected_promise("importValue: modules cannot be compiled here", "TypeError");
    };
    let caller = current_realm();
    let previous = enter_realm(realm);
    let loaded = match (code.module)(&path) {
        Ok(pair) if !Value::from_bits(pair).is_exception() => with_rooted(&[pair], || {
            let Some((array, 2)) = elements_of(pair) else {
                return Err("the module graph did not evaluate".to_owned());
            };
            if !Value::from_bits(element_at(array, 0)).is_undefined() {
                return Err("a module that awaits at top level cannot be imported here".to_owned());
            }
            let namespace = element_at(array, 1);
            with_rooted(&[namespace], || {
                let key = new_string(&export);
                let has = with_rooted(&[key], || crisol_in(key, namespace));
                if has != Value::TRUE.to_bits() {
                    if Value::from_bits(has).is_exception() {
                        let _ = crisol_pending_exception();
                    }
                    return Err(format!("the module has no export named '{export}'"));
                }
                let value = property_of(namespace, &export);
                if Value::from_bits(value).is_exception() {
                    let _ = crisol_pending_exception();
                    return Err(format!("reading the export '{export}' threw"));
                }
                Ok(value)
            })
        }),
        Ok(_) => {
            let _ = crisol_pending_exception();
            Err("the module threw while it was evaluated".to_owned())
        }
        Err(jit::Refusal::Syntax(message) | jit::Refusal::Unsupported(message)) => Err(message),
    };
    enter_realm(previous);
    match loaded {
        Ok(value) => with_rooted(&[value], || {
            let promise = new_promise_object();
            with_rooted(&[promise], || match get_wrapped_value(caller, value) {
                Ok(wrapped) => {
                    with_rooted(&[wrapped], || settle_promise(promise, wrapped, false));
                }
                Err(_) => reject_with_pending(promise),
            });
            promise
        }),
        Err(message) => rejected_promise(&format!("importValue: {message}"), "TypeError"),
    }
}

/// Where the program's source lives, for resolving `importValue` specifiers (D-438).
static MODULE_BASE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Records the directory `importValue` resolves relative specifiers against — the program's source
/// directory. The entry point of a program that names `ShadowRealm` calls it.
///
/// # Safety
///
/// `path` must point at `length` readable bytes of UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crisol_shadow_realm_module_base(path: *const u8, length: u64) {
    // SAFETY: the caller's promise.
    let bytes = unsafe { std::slice::from_raw_parts(path, length as usize) };
    if let Ok(text) = std::str::from_utf8(bytes) {
        let _ = MODULE_BASE.set(std::path::PathBuf::from(text));
    }
}

/// The file `specifier` names: a relative one (`./`, `../`) against the program's source
/// directory, an absolute one as it is; `None` for a bare specifier or a file that is not there.
fn module_path(specifier: &str) -> Option<std::path::PathBuf> {
    let path = if specifier.starts_with("./") || specifier.starts_with("../") {
        // The program's source directory, or — for a binary built without one — the directory
        // the binary is in.
        MODULE_BASE
            .get()
            .cloned()
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
            })?
            .join(specifier)
    } else if specifier.starts_with('/') {
        std::path::PathBuf::from(specifier)
    } else {
        return None;
    };
    path.is_file().then_some(path)
}

/// `GetWrappedValue(callerRealm, value)`: a primitive as it is, a callable wrapped for `caller`,
/// any other object a `TypeError`.
pub(super) fn get_wrapped_value(caller: u32, value: u64) -> Result<u64, u64> {
    if Value::from_bits(value).kind() != crisol_value::Kind::Object {
        return Ok(value);
    }
    if !is_callable(value) {
        return Err(raise(
            "only primitives and callables cross a ShadowRealm boundary",
            "TypeError",
        ));
    }
    wrapped_function_create(caller, value)
}

/// `WrappedFunctionCreate(callerRealm, Target)` — a function of `caller`'s realm that calls `target`
/// across the boundary, with `target`'s `length` and `name` copied (`CopyNameAndLength`); a throw
/// while reading them is a `TypeError`.
fn wrapped_function_create(caller: u32, target: u64) -> Result<u64, u64> {
    with_rooted(&[target], || {
        let previous = enter_realm(caller);
        let wrapper = with_runtime(|runtime| {
            let wrapper = runtime.native_function(
                extensions::extension_base(extensions::SHADOW_REALM) + WRAPPED_CALL,
            );
            runtime.define_slot(wrapper, WRAPPED_TARGET, Value::from_bits(target));
            wrapper.to_value().to_bits()
        });
        let copied = with_rooted(&[wrapper], || copy_name_and_length(wrapper, target));
        enter_realm(previous);
        match copied {
            Ok(()) => Ok(wrapper),
            Err(_) => {
                let _ = crisol_pending_exception();
                Err(raise(
                    "cannot wrap a function whose length or name throws",
                    "TypeError",
                ))
            }
        }
    })
}

/// `CopyNameAndLength(F, Target)`: `length` from an own numeric `length` (clamped at zero, `+∞`
/// kept), and `name` from a string `name`, else `""`.
fn copy_name_and_length(wrapper: u64, target: u64) -> Result<(), u64> {
    let mut length = 0.0;
    if has_own_property(target, &PropertyKey::new("length"))? {
        let held = property_of(target, "length");
        if Value::from_bits(held).is_exception() {
            return Err(held);
        }
        if let Some(number) = Value::from_bits(held).as_number() {
            length = if number == f64::INFINITY {
                f64::INFINITY
            } else if number == f64::NEG_INFINITY || number.is_nan() {
                0.0
            } else {
                number.trunc().max(0.0) + 0.0
            };
        }
    }
    let name = property_of(target, "name");
    if Value::from_bits(name).is_exception() {
        return Err(name);
    }
    let name = if Value::from_bits(name).kind() == crisol_value::Kind::String {
        name
    } else {
        new_string("")
    };
    if let Some(handle) = handle_of(wrapper) {
        with_rooted(&[name], || {
            with_runtime(|runtime| {
                runtime.define_named(handle, "length", Value::number(length));
                runtime.define_named(handle, "name", Value::from_bits(name));
            });
        });
    }
    Ok(())
}

/// A wrapped function's `[[Call]]`: the receiver and arguments wrapped into the target's realm, the
/// target called, and its result wrapped back into the wrapper's — a throw on the way a `TypeError`
/// of the wrapper's realm, which is current here (a call switches to the callee's realm).
extern "C" fn wrapped_call(
    closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let target = slot_of(closure, WRAPPED_TARGET);
    let caller = current_realm();
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let mut live = unsafe { live_values(this_value, argc, argv) };
    live.push(closure);
    live.push(target);
    settle(with_rooted(&live, || {
        let target_realm = function_realm(target)?;
        let mut wrapped = Vec::with_capacity(argc as usize + 1);
        for &value in std::iter::once(&this_value).chain(&live[1..=argc as usize]) {
            let crossed = with_rooted(&wrapped, || get_wrapped_value(target_realm, value))?;
            wrapped.push(crossed);
        }
        let result = with_rooted(&wrapped, || call_value(target, wrapped[0], &wrapped[1..]));
        if Value::from_bits(result).is_exception() {
            let _ = crisol_pending_exception();
            return Err(raise(
                "a function across a ShadowRealm boundary threw",
                "TypeError",
            ));
        }
        with_rooted(&[result], || get_wrapped_value(caller, result))
    }))
}

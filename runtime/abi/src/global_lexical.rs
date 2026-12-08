//! The global lexical environment (D-438): the `let`, `const` and `class` declarations scripts make at
//! their top level, which are bindings of the realm but not properties of its global object.
//!
//! **It is an object of accessors**, kept in an internal slot of the realm's global object, so each
//! realm has its own and the collector traces it with the realm. A script that may compile code at
//! run time registers its top-level lexical declarations here (`crisol_precompiled_dynamic` kind 6),
//! each as a getter and a setter the frontend generated over the binding — a dead zone throws, a
//! `const` refuses the write — non-configurable, so `delete` leaves them. Run-time code (indirect
//! `eval`, `Function`, a direct eval, a script run by `$262.evalScript`) takes the object as a
//! parameter and asks it, as a declarative `with` scope, for every name it does not bind before the
//! global object; a script that runs scripts asks it too (kind 7).
//!
//! **Linked only when used**: only `crisol_precompiled_dynamic` and the run-time compiler name this
//! module, and only a program that compiles code at run time links either.

use super::*;

/// The global object's slot holding its realm's global lexical environment.
const GLOBAL_LEXICAL: Slot = Slot("[[GlobalLexical]]");

/// The current realm's global lexical environment, made empty (with no prototype) on first use.
pub(super) fn object() -> u64 {
    let global = crisol_global_object();
    let Some(global_handle) = handle_of(global) else {
        return Value::UNDEFINED.to_bits();
    };
    let held = slot_of(global, GLOBAL_LEXICAL);
    if handle_of(held).is_some() {
        return held;
    }
    with_rooted(&[global], || {
        let object = crisol_create_object();
        let Some(handle) = handle_of(object) else {
            return object;
        };
        with_runtime(|runtime| {
            runtime.heap.set_prototype(handle, None);
            runtime.define_slot(global_handle, GLOBAL_LEXICAL, Value::from_bits(object));
        });
        object
    })
}

/// The names the current realm's global lexical environment binds.
pub(super) fn names() -> Vec<String> {
    let global = crisol_global_object();
    let held = slot_of(global, GLOBAL_LEXICAL);
    if handle_of(held).is_none() {
        return Vec::new();
    }
    own_keys(held)
}

/// `GlobalDeclarationInstantiation`'s lexical half (kind 6): `accessors` holds a getter and a setter
/// per name of the array `names`. Each name is checked first — already declared here, or a
/// non-configurable property of the global object (`HasRestrictedGlobalProperty`), is a
/// `SyntaxError` that binds nothing — then each accessor pair is copied in, non-configurable.
pub(super) fn declare(accessors: u64, names: u64) -> u64 {
    let names: Vec<String> = match elements_of(names) {
        Some((array, length)) => (0..length)
            .filter_map(|index| text_of(element_at(array, index)))
            .collect(),
        None => Vec::new(),
    };
    let lexical = object();
    let global = crisol_global_object();
    let Some(lexical_handle) = handle_of(lexical) else {
        return Value::UNDEFINED.to_bits();
    };
    with_rooted(&[accessors, lexical, global], || {
        for name in &names {
            let key = PropertyKey::new(name);
            let restricted = handle_of(global).is_some()
                && matches!(
                    crisol_builtins::Target::own_property(&HeapTarget(global), &key),
                    Some(
                        crisol_builtins::Property::Data {
                            configurable: false,
                            ..
                        } | crisol_builtins::Property::Accessor {
                            configurable: false,
                            ..
                        }
                    )
                );
            if own_property(lexical, name).is_some() || restricted {
                return raise(
                    &format!("Identifier '{name}' has already been declared"),
                    "SyntaxError",
                );
            }
        }
        for name in &names {
            let key = PropertyKey::new(name);
            let Some((_, pair)) = own_property(accessors, name) else {
                continue;
            };
            let _ = define_keyed_ignoring_writability(lexical_handle, &key, pair.to_bits());
            if let Some((slot, _)) = own_property_keyed(lexical, &key) {
                with_runtime(|runtime| {
                    runtime.heap.set_attributes(
                        lexical_handle,
                        slot,
                        crisol_value::Attributes {
                            writable: false,
                            enumerable: false,
                            configurable: false,
                            accessor: true,
                        },
                    );
                });
            }
        }
        Value::UNDEFINED.to_bits()
    })
}

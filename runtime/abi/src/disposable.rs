//! Explicit resource management (D-419): `DisposableStack`, `AsyncDisposableStack`, and the runtime
//! half of `using` / `await using`.
//!
//! **One resource stack serves all four.** A `using` scope's `[[DisposeCapability]]` and a stack
//! object's are the same thing: a JavaScript array of `(value, method, flags)` triples, appended in
//! declaration order and disposed from the end. A scope's array is made on its first resource (a
//! block whose `using` never runs allocates nothing) and lives in a compiler temporary; a stack
//! object keeps its array in a hidden slot.
//!
//! **The async disposal is a resumable loop.** `DisposeResources` awaits each async disposal in
//! turn; here that is a state array the loop works down, suspending on a promise reaction that
//! resumes it. When nothing needs awaiting it finishes synchronously and no promise is made — which
//! is how a block whose `await using` never ran is left without a tick, as the specification
//! requires.

use super::*;

/// The mark every `DisposableStack` carries.
pub(super) const DISPOSABLE_BRAND: &str = "__disposableStack";
/// The mark every `AsyncDisposableStack` carries.
pub(super) const ASYNC_DISPOSABLE_BRAND: &str = "__asyncDisposableStack";
/// A stack object's resource array (`undefined` while empty).
pub(super) const DISPOSABLE_RESOURCES: &str = "__disposableResources";
/// Whether a stack object has been disposed (`[[DisposableState]]`).
pub(super) const DISPOSABLE_DISPOSED: &str = "__disposableDisposed";
/// On each `move` method: the realm's own `%DisposableStack.prototype%` (or the async one), which
/// the moved-to stack takes whatever the global constructor now says.
pub(super) const DISPOSABLE_PROTOTYPE_SLOT: &str = "[[DisposablePrototype]]";
/// On an async disposal's two reactions: the state array they resume.
const DISPOSE_STATE: &str = "[[DisposeState]]";

/// A resource's hint is `async-dispose`.
const HINT_ASYNC: u32 = 1;
/// `adopt`: the method is called with the value as its argument and `undefined` as `this`.
const CALL_WITH_VALUE: u32 = 2;
/// `await using` found only `[Symbol.dispose]`: its result is ignored and `undefined` awaited.
const SYNC_FALLBACK: u32 = 4;

/// The natives this module adds, addressed by the constants below. Chained last in
/// [`crisol_closure_code`], after [`COLLECTION_GETTER_NATIVES`].
pub(super) const DISPOSABLE_NATIVES: &[Native] = &[
    disposable_dispose,
    disposable_adopt,
    disposable_defer,
    disposable_move,
    disposable_use,
    disposable_disposed,
    async_disposable_dispose,
    async_disposable_adopt,
    async_disposable_defer,
    async_disposable_move,
    async_disposable_use,
    async_disposable_disposed,
    dispose_fulfilled,
    dispose_rejected,
];
const DS_DISPOSE: usize = 0;
const DS_ADOPT: usize = 1;
const DS_DEFER: usize = 2;
const DS_MOVE: usize = 3;
const DS_USE: usize = 4;
const DS_DISPOSED: usize = 5;
/// The async stack's members sit at the same offsets from here.
const ASYNC_OFFSET: usize = 6;
const DISPOSE_FULFILLED: usize = 12;
const DISPOSE_REJECTED: usize = 13;

/// The global index at which [`DISPOSABLE_NATIVES`] begins — right after
/// [`COLLECTION_GETTER_NATIVES`], so no earlier index moves.
pub(super) fn disposable_natives_base() -> usize {
    collection_getter_natives_base() + COLLECTION_GETTER_NATIVES.len()
}

// ---- the resource stack ----------------------------------------------------------------------

/// Appends a resource to `stack`, making the array when `stack` is not one yet. Answers the array.
fn push_resource(stack: u64, value: u64, method: u64, flags: u32) -> u64 {
    with_rooted(&[stack, value, method], || {
        let stack = if elements_of(stack).is_some() {
            stack
        } else {
            crisol_create_array(0)
        };
        if let Some(handle) = handle_of(stack) {
            with_runtime(|runtime| {
                let at = runtime.heap.element_count(handle).unwrap_or(0);
                runtime
                    .heap
                    .set_element(handle, at, Value::from_bits(value));
                runtime
                    .heap
                    .set_element(handle, at + 1, Value::from_bits(method));
                runtime
                    .heap
                    .set_element(handle, at + 2, Value::number(f64::from(flags)));
            });
        }
        stack
    })
}

/// The `index`th resource of `stack`: its value, method and flags.
fn resource_at(stack: GcRef, index: usize) -> (u64, u64, u32) {
    let value = element_at(stack, index * 3);
    let method = element_at(stack, index * 3 + 1);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a flag word this module wrote"
    )]
    let flags = Value::from_bits(element_at(stack, index * 3 + 2))
        .as_number()
        .unwrap_or(0.0) as u32;
    (value, method, flags)
}

/// How many resources `stack` holds.
fn resource_count(stack: u64) -> usize {
    elements_of(stack).map_or(0, |(_, length)| length / 3)
}

/// `GetMethod(value, Symbol[name])`: `undefined` when absent or nullish, a `TypeError` when
/// present but not callable.
fn dispose_method_of(value: u64, name: &str) -> Result<u64, u64> {
    let Some(key) = well_known_symbol(name).and_then(|symbol| key_of(Value::from_bits(symbol)))
    else {
        return Ok(Value::UNDEFINED.to_bits());
    };
    let method = with_rooted(&[value], || symbol_property_load(value, &key));
    if Value::from_bits(method).is_exception() {
        return Err(method);
    }
    if Value::from_bits(method).is_nullish() {
        return Ok(Value::UNDEFINED.to_bits());
    }
    if !is_callable(method) {
        return Err(raise(
            &format!("the resource's [Symbol.{name}] is not a function"),
            "TypeError",
        ));
    }
    Ok(method)
}

/// `AddDisposableResource(stack, value, hint)` without a method: answers the (possibly new) stack,
/// or the exception signal.
fn add_resource(stack: u64, value: u64, is_async: bool) -> u64 {
    let hint = if is_async { HINT_ASYNC } else { 0 };
    if Value::from_bits(value).is_nullish() {
        // A nullish `using` is skipped; a nullish `await using` is still a resource, whose
        // disposal awaits `undefined`.
        if !is_async {
            return stack;
        }
        let none = Value::UNDEFINED.to_bits();
        return push_resource(stack, none, none, hint);
    }
    if Value::from_bits(value).kind() != crisol_value::Kind::Object {
        return raise("a disposable resource must be an object", "TypeError");
    }
    let found = with_rooted(&[stack, value], || {
        if is_async {
            let method = dispose_method_of(value, "asyncDispose")?;
            if !Value::from_bits(method).is_undefined() {
                return Ok((method, hint));
            }
            let method = dispose_method_of(value, "dispose")?;
            return Ok((method, hint | SYNC_FALLBACK));
        }
        Ok((dispose_method_of(value, "dispose")?, hint))
    });
    let (method, flags) = match found {
        Ok(found) => found,
        Err(thrown) => return thrown,
    };
    if Value::from_bits(method).is_undefined() {
        let name = if is_async {
            "[Symbol.asyncDispose] or [Symbol.dispose]"
        } else {
            "[Symbol.dispose]"
        };
        return raise(
            &format!("a disposable resource needs a {name} method"),
            "TypeError",
        );
    }
    push_resource(stack, value, method, flags)
}

/// `using x = value` (`BinaryOp::UsingAdd`).
#[unsafe(no_mangle)]
#[must_use]
pub extern "C" fn crisol_using_add(stack: u64, value: u64) -> u64 {
    add_resource(stack, value, false)
}

/// `await using x = value` (`BinaryOp::AwaitUsingAdd`).
#[unsafe(no_mangle)]
#[must_use]
pub extern "C" fn crisol_await_using_add(stack: u64, value: u64) -> u64 {
    add_resource(stack, value, true)
}

/// `Dispose(value, hint, method)`'s call: the method's result, or the exception signal.
fn call_resource(value: u64, method: u64, flags: u32) -> u64 {
    with_rooted(&[value, method], || {
        if flags & CALL_WITH_VALUE == 0 {
            call_value(method, value, &[])
        } else {
            call_value(method, Value::UNDEFINED.to_bits(), &[value])
        }
    })
}

/// A new `SuppressedError` recording `error`, thrown while `suppressed` was in flight.
fn new_suppressed_error(error: u64, suppressed: u64) -> u64 {
    with_rooted(&[error, suppressed], || {
        let object = crisol_create_object();
        if let Some(handle) = handle_of(object) {
            let prototype = error_prototype("SuppressedError");
            with_runtime(|runtime| {
                if let Some(prototype) = prototype {
                    runtime.heap.set_prototype(handle, Some(prototype));
                }
                runtime.define_hidden(handle, ERROR_DATA, Value::number(1.0));
                runtime.define_linking(handle, "error", Value::from_bits(error));
                runtime.define_linking(handle, "suppressed", Value::from_bits(suppressed));
            });
        }
        object
    })
}

/// The completion after a disposal threw `error`: `error` itself when nothing was in flight (the
/// hole marker), else `error` suppressing what was.
fn combine_errors(previous: u64, error: u64) -> u64 {
    if Value::from_bits(previous).is_empty() {
        error
    } else {
        new_suppressed_error(error, previous)
    }
}

/// The synchronous `DisposeResources(stack, completion)`: `error` is the throw in flight or the
/// hole marker. Answers `undefined`, or the exception signal with the final error.
fn dispose_sync(stack: u64, error: u64) -> u64 {
    let mut error = error;
    let count = resource_count(stack);
    with_rooted(&[stack], || {
        for index in (0..count).rev() {
            let Some(handle) = handle_of(stack) else {
                break;
            };
            let (value, method, flags) = resource_at(handle, index);
            if Value::from_bits(method).is_undefined() {
                continue;
            }
            let outcome = with_rooted(&[error], || call_resource(value, method, flags));
            if Value::from_bits(outcome).is_exception() {
                let thrown = crisol_pending_exception();
                error = with_rooted(&[error, thrown], || combine_errors(error, thrown));
            }
        }
    });
    if Value::from_bits(error).is_empty() {
        Value::UNDEFINED.to_bits()
    } else {
        crisol_throw(error)
    }
}

/// Leaving a `using` scope (`BinaryOp::Dispose`).
#[unsafe(no_mangle)]
#[must_use]
pub extern "C" fn crisol_dispose(stack: u64, error: u64) -> u64 {
    dispose_sync(stack, error)
}

// ---- the async disposal loop -----------------------------------------------------------------

/// The state array's fields: the stack, how many resources are left, the error in flight,
/// `needsAwait`, `hasAwaited`, the promise the disposal settles (`undefined` until the loop first
/// suspends, unless the caller supplied one), and whether an error is in flight — a flag, since an
/// array element cannot hold the hole marker (it reads back as `undefined`, which can be thrown).
const STATE_STACK: usize = 0;
const STATE_LEFT: usize = 1;
const STATE_ERROR: usize = 2;
const STATE_NEEDS_AWAIT: usize = 3;
const STATE_HAS_AWAITED: usize = 4;
const STATE_PROMISE: usize = 5;
const STATE_HAS_ERROR: usize = 6;

fn state_get(state: u64, field: usize) -> u64 {
    handle_of(state).map_or(Value::UNDEFINED.to_bits(), |handle| {
        element_at(handle, field)
    })
}

fn state_set(state: u64, field: usize, value: u64) {
    if let Some(handle) = handle_of(state) {
        with_runtime(|runtime| {
            runtime
                .heap
                .set_element(handle, field, Value::from_bits(value));
        });
    }
}

fn state_flag(state: u64, field: usize) -> bool {
    Value::from_bits(state_get(state, field))
        .as_boolean()
        .unwrap_or(false)
}

/// A fresh state for disposing `stack` with `error` in flight, settling `promise` when given.
fn new_dispose_state(stack: u64, error: u64, promise: u64) -> u64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a resource count is far below 2^53"
    )]
    let left = Value::number(resource_count(stack) as f64).to_bits();
    let has_error = !Value::from_bits(error).is_empty();
    let error = if has_error {
        error
    } else {
        Value::UNDEFINED.to_bits()
    };
    with_rooted(&[stack, error, promise], || {
        array_of_values(&[
            stack,
            left,
            error,
            Value::FALSE.to_bits(),
            Value::FALSE.to_bits(),
            promise,
            boolean(has_error).to_bits(),
        ])
    })
}

/// The error in flight, or the hole marker.
fn state_error(state: u64) -> u64 {
    if state_flag(state, STATE_HAS_ERROR) {
        state_get(state, STATE_ERROR)
    } else {
        Value::EMPTY.to_bits()
    }
}

/// Records `thrown` as the completion, suppressing whatever was in flight.
fn record_error(state: u64, thrown: u64) {
    let previous = state_error(state);
    let combined = with_rooted(&[state, thrown, previous], || {
        combine_errors(previous, thrown)
    });
    state_set(state, STATE_ERROR, combined);
    state_set(state, STATE_HAS_ERROR, Value::TRUE.to_bits());
}

/// A reaction resuming `state` — [`DISPOSE_FULFILLED`] or [`DISPOSE_REJECTED`].
fn dispose_reaction(index: usize, state: u64) -> u64 {
    let function = with_rooted(&[state], || {
        with_runtime(|runtime| {
            runtime
                .native_function(disposable_natives_base() + index)
                .to_value()
                .to_bits()
        })
    });
    with_rooted(&[function, state], || {
        if let Some(handle) = handle_of(function) {
            with_runtime(|runtime| {
                runtime.define_internal(handle, DISPOSE_STATE, Value::from_bits(state));
            });
        }
    });
    function
}

/// `Await(value)` inside the loop: chains the two reactions on `PromiseResolve(%Promise%, value)`
/// and answers `true`. A `PromiseResolve` that throws is the await throwing: the error is recorded
/// and the loop carries on synchronously (`false`).
fn await_in_loop(state: u64, value: u64) -> bool {
    let resolved = with_rooted(&[state, value], || {
        promise_resolve_with(promise_intrinsic(), value)
    });
    let promise = match resolved {
        Ok(promise) => promise,
        Err(_) => {
            let thrown = crisol_pending_exception();
            record_error(state, thrown);
            return false;
        }
    };
    with_rooted(&[state, promise], || {
        if Value::from_bits(state_get(state, STATE_PROMISE)).is_undefined() {
            let made = new_promise_object();
            state_set(state, STATE_PROMISE, made);
        }
        let fulfilled = dispose_reaction(DISPOSE_FULFILLED, state);
        let rejected = with_rooted(&[fulfilled], || dispose_reaction(DISPOSE_REJECTED, state));
        with_rooted(&[fulfilled, rejected], || {
            promise_then(promise, fulfilled, rejected, false);
        });
    });
    true
}

/// [`await_in_loop`] of a promise already rejected with `reason`.
fn await_rejection(state: u64, reason: u64) -> bool {
    let promise = with_rooted(&[state, reason], new_promise_object);
    with_rooted(&[state, promise], || {
        settle_promise(promise, reason, true);
        await_in_loop(state, promise)
    })
}

/// Runs the async `DisposeResources` on from where `state` stopped. `true` when it has finished;
/// `false` when it suspended on an await, whose reaction resumes it.
fn dispose_async_run(state: u64) -> bool {
    with_rooted(&[state], || {
        loop {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a count this module wrote"
            )]
            let left = Value::from_bits(state_get(state, STATE_LEFT))
                .as_number()
                .unwrap_or(0.0) as usize;
            let needs_await = state_flag(state, STATE_NEEDS_AWAIT);
            let has_awaited = state_flag(state, STATE_HAS_AWAITED);
            if left == 0 {
                // A nullish `await using` still costs one await, unless something else awaited.
                if needs_await && !has_awaited {
                    state_set(state, STATE_NEEDS_AWAIT, Value::FALSE.to_bits());
                    if await_in_loop(state, Value::UNDEFINED.to_bits()) {
                        return false;
                    }
                }
                return true;
            }
            let stack = state_get(state, STATE_STACK);
            let Some(handle) = handle_of(stack) else {
                return true;
            };
            let (value, method, flags) = resource_at(handle, left - 1);
            let is_async = flags & HINT_ASYNC != 0;
            if !is_async && needs_await && !has_awaited {
                state_set(state, STATE_NEEDS_AWAIT, Value::FALSE.to_bits());
                if await_in_loop(state, Value::UNDEFINED.to_bits()) {
                    return false;
                }
                continue;
            }
            #[expect(
                clippy::cast_precision_loss,
                reason = "a resource count is far below 2^53"
            )]
            let remaining = Value::number((left - 1) as f64).to_bits();
            state_set(state, STATE_LEFT, remaining);
            if Value::from_bits(method).is_undefined() {
                state_set(state, STATE_NEEDS_AWAIT, Value::TRUE.to_bits());
                continue;
            }
            let outcome = call_resource(value, method, flags);
            if Value::from_bits(outcome).is_exception() {
                let thrown = crisol_pending_exception();
                if flags & SYNC_FALLBACK != 0 {
                    // The fallback's wrapper answers a promise rejected with the error, which the
                    // await then throws.
                    state_set(state, STATE_HAS_AWAITED, Value::TRUE.to_bits());
                    if await_rejection(state, thrown) {
                        return false;
                    }
                } else {
                    record_error(state, thrown);
                }
                continue;
            }
            if is_async {
                let awaited = if flags & SYNC_FALLBACK == 0 {
                    outcome
                } else {
                    Value::UNDEFINED.to_bits()
                };
                state_set(state, STATE_HAS_AWAITED, Value::TRUE.to_bits());
                if await_in_loop(state, awaited) {
                    return false;
                }
            }
        }
    })
}

/// Settles the promise of a disposal that has finished.
fn finish_async(state: u64) {
    let promise = state_get(state, STATE_PROMISE);
    let error = state_error(state);
    with_rooted(&[promise, error], || {
        if Value::from_bits(error).is_empty() {
            settle_promise(promise, Value::UNDEFINED.to_bits(), false);
        } else {
            settle_promise(promise, error, true);
        }
    });
}

/// Resumes the loop after an await and settles its promise once it finishes.
fn resume_async(closure: u64) -> u64 {
    let Some((_, state)) = own_property(closure, DISPOSE_STATE) else {
        return Value::UNDEFINED.to_bits();
    };
    let state = state.to_bits();
    if dispose_async_run(state) {
        finish_async(state);
    }
    Value::UNDEFINED.to_bits()
}

/// An awaited disposal fulfilled: carry on.
extern "C" fn dispose_fulfilled(
    closure: u64,
    _this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    resume_async(closure)
}

/// An awaited disposal rejected: record its error, then carry on.
extern "C" fn dispose_rejected(
    closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let reason = unsafe { argument(argc, argv, 0) };
    if let Some((_, state)) = own_property(closure, DISPOSE_STATE) {
        let state = state.to_bits();
        with_rooted(&[closure, reason, state], || record_error(state, reason));
    }
    resume_async(closure)
}

/// Leaving a scope holding an `await using` (`BinaryOp::DisposeAsync`): the hole marker when the
/// disposal finished without awaiting (or the exception signal with its error), else the promise
/// the scope awaits.
#[unsafe(no_mangle)]
#[must_use]
pub extern "C" fn crisol_dispose_async(stack: u64, error: u64) -> u64 {
    if resource_count(stack) == 0 {
        if Value::from_bits(error).is_empty() {
            return Value::EMPTY.to_bits();
        }
        return crisol_throw(error);
    }
    let state = new_dispose_state(stack, error, Value::UNDEFINED.to_bits());
    with_rooted(&[state], || {
        if !dispose_async_run(state) {
            return state_get(state, STATE_PROMISE);
        }
        let error = state_error(state);
        if Value::from_bits(error).is_empty() {
            Value::EMPTY.to_bits()
        } else {
            crisol_throw(error)
        }
    })
}

// ---- DisposableStack and AsyncDisposableStack ---------------------------------------------------

/// The brand of the stack kind.
const fn brand_of(is_async: bool) -> &'static str {
    if is_async {
        ASYNC_DISPOSABLE_BRAND
    } else {
        DISPOSABLE_BRAND
    }
}

/// The class name, for messages.
const fn class_of(is_async: bool) -> &'static str {
    if is_async {
        "AsyncDisposableStack"
    } else {
        "DisposableStack"
    }
}

/// Makes `object` a pending stack of the kind holding `resources`.
fn initialize_stack(object: u64, is_async: bool, resources: u64) {
    if let Some(handle) = handle_of(object) {
        with_runtime(|runtime| {
            runtime.define_hidden(handle, brand_of(is_async), Value::TRUE);
            runtime.define_hidden(handle, DISPOSABLE_RESOURCES, Value::from_bits(resources));
            runtime.define_hidden(handle, DISPOSABLE_DISPOSED, Value::FALSE);
        });
    }
}

/// `new DisposableStack()` / `new AsyncDisposableStack()`.
fn construct_stack(closure: u64, this_value: u64, new_target: u64, is_async: bool) -> u64 {
    if Value::from_bits(new_target).is_undefined() {
        return raise(
            &format!("{} must be called with `new`", class_of(is_async)),
            "TypeError",
        );
    }
    let object = with_rooted(&[this_value], || {
        constructed_receiver(this_value, new_target, brand_of(is_async))
            .unwrap_or_else(|| crisol_create_object())
    });
    with_rooted(&[object, closure], || {
        // `GetPrototypeFromConstructor`: a `new.target` whose `prototype` is not an object left the
        // receiver without one; it takes the constructor's own — frozen on it, so reading it back is
        // the intrinsic.
        if let Some(handle) = handle_of(object)
            && with_runtime(|runtime| runtime.heap.prototype_of(handle)).is_none()
            && let Some((_, own)) = own_property(closure, "prototype")
            && let Some(prototype) = own.as_address().map(GcRef::from_address)
        {
            with_runtime(|runtime| runtime.heap.set_prototype(handle, Some(prototype)));
        }
        initialize_stack(object, is_async, Value::UNDEFINED.to_bits());
        object
    })
}

pub(super) extern "C" fn make_disposable_stack(
    closure: u64,
    this_value: u64,
    new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    construct_stack(closure, this_value, new_target, false)
}

pub(super) extern "C" fn make_async_disposable_stack(
    closure: u64,
    this_value: u64,
    new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    construct_stack(closure, this_value, new_target, true)
}

/// `RequireInternalSlot(this, [[DisposableState]])`, and with `pending` also that it is not yet
/// disposed (a `ReferenceError`). `Ok` carries the resource array.
fn checked_stack(this_value: u64, is_async: bool, pending: bool) -> Result<u64, u64> {
    if !own_flag(this_value, brand_of(is_async)) {
        return Err(raise(
            &format!("this is not a {}", class_of(is_async)),
            "TypeError",
        ));
    }
    if pending && is_disposed(this_value) {
        return Err(raise(
            &format!("the {} is already disposed", class_of(is_async)),
            "ReferenceError",
        ));
    }
    Ok(own_property(this_value, DISPOSABLE_RESOURCES)
        .map_or(Value::UNDEFINED.to_bits(), |(_, value)| value.to_bits()))
}

fn is_disposed(stack: u64) -> bool {
    own_property(stack, DISPOSABLE_DISPOSED)
        .and_then(|(_, value)| value.as_boolean())
        .unwrap_or(false)
}

/// Replaces a stack object's resource array.
fn set_resources(object: u64, resources: u64) {
    if let Some(handle) = handle_of(object) {
        with_runtime(|runtime| {
            runtime.define_hidden(handle, DISPOSABLE_RESOURCES, Value::from_bits(resources));
        });
    }
}

/// Marks a stack object disposed and empties it, answering what it held.
fn take_for_disposal(object: u64) -> u64 {
    let resources = own_property(object, DISPOSABLE_RESOURCES)
        .map_or(Value::UNDEFINED.to_bits(), |(_, value)| value.to_bits());
    if let Some(handle) = handle_of(object) {
        with_runtime(|runtime| {
            runtime.define_hidden(handle, DISPOSABLE_DISPOSED, Value::TRUE);
            runtime.define_hidden(handle, DISPOSABLE_RESOURCES, Value::UNDEFINED);
        });
    }
    resources
}

/// `use(value)`.
fn stack_use(this_value: u64, value: u64, is_async: bool) -> u64 {
    with_rooted(&[this_value, value], || {
        let resources = match checked_stack(this_value, is_async, true) {
            Ok(resources) => resources,
            Err(thrown) => return thrown,
        };
        let grown = add_resource(resources, value, is_async);
        if Value::from_bits(grown).is_exception() {
            return grown;
        }
        set_resources(this_value, grown);
        value
    })
}

/// `adopt(value, onDispose)`.
fn stack_adopt(this_value: u64, value: u64, on_dispose: u64, is_async: bool) -> u64 {
    with_rooted(&[this_value, value, on_dispose], || {
        let resources = match checked_stack(this_value, is_async, true) {
            Ok(resources) => resources,
            Err(thrown) => return thrown,
        };
        if !is_callable(on_dispose) {
            return raise("onDispose is not a function", "TypeError");
        }
        let hint = if is_async { HINT_ASYNC } else { 0 };
        let grown = push_resource(resources, value, on_dispose, hint | CALL_WITH_VALUE);
        set_resources(this_value, grown);
        value
    })
}

/// `defer(onDispose)`.
fn stack_defer(this_value: u64, on_dispose: u64, is_async: bool) -> u64 {
    with_rooted(&[this_value, on_dispose], || {
        let resources = match checked_stack(this_value, is_async, true) {
            Ok(resources) => resources,
            Err(thrown) => return thrown,
        };
        if !is_callable(on_dispose) {
            return raise("onDispose is not a function", "TypeError");
        }
        let hint = if is_async { HINT_ASYNC } else { 0 };
        let grown = push_resource(resources, Value::UNDEFINED.to_bits(), on_dispose, hint);
        set_resources(this_value, grown);
        Value::UNDEFINED.to_bits()
    })
}

/// `move()`: a new stack of the realm's own prototype takes the resources; this one is disposed.
fn stack_move(closure: u64, this_value: u64, is_async: bool) -> u64 {
    with_rooted(&[this_value], || {
        if let Err(thrown) = checked_stack(this_value, is_async, true) {
            return thrown;
        }
        let prototype = own_property(closure, DISPOSABLE_PROTOTYPE_SLOT)
            .and_then(|(_, value)| value.as_address())
            .map(GcRef::from_address);
        let moved = crisol_create_object();
        with_rooted(&[moved], || {
            if let (Some(handle), Some(prototype)) = (handle_of(moved), prototype) {
                with_runtime(|runtime| runtime.heap.set_prototype(handle, Some(prototype)));
            }
            let resources = take_for_disposal(this_value);
            with_rooted(&[resources], || {
                initialize_stack(moved, is_async, resources)
            });
        });
        moved
    })
}

/// `get disposed`.
fn stack_disposed(this_value: u64, is_async: bool) -> u64 {
    match checked_stack(this_value, is_async, false) {
        Ok(_) => boolean(is_disposed(this_value)).to_bits(),
        Err(thrown) => thrown,
    }
}

/// `DisposableStack.prototype.dispose()` (also `[Symbol.dispose]`).
extern "C" fn disposable_dispose(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    if let Err(thrown) = checked_stack(this_value, false, false) {
        return thrown;
    }
    if is_disposed(this_value) {
        return Value::UNDEFINED.to_bits();
    }
    let resources = take_for_disposal(this_value);
    with_rooted(&[this_value, resources], || {
        dispose_sync(resources, Value::EMPTY.to_bits())
    })
}

/// `AsyncDisposableStack.prototype.disposeAsync()` (also `[Symbol.asyncDispose]`): always a
/// promise, rejected rather than thrown.
extern "C" fn async_disposable_dispose(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let promise = with_rooted(&[this_value], new_promise_object);
    with_rooted(&[this_value, promise], || {
        if let Err(thrown) = checked_stack(this_value, true, false) {
            debug_assert!(Value::from_bits(thrown).is_exception());
            let reason = crisol_pending_exception();
            with_rooted(&[reason], || settle_promise(promise, reason, true));
            return promise;
        }
        if is_disposed(this_value) {
            settle_promise(promise, Value::UNDEFINED.to_bits(), false);
            return promise;
        }
        let resources = take_for_disposal(this_value);
        let state = with_rooted(&[resources], || {
            new_dispose_state(resources, Value::EMPTY.to_bits(), promise)
        });
        with_rooted(&[state], || {
            if dispose_async_run(state) {
                finish_async(state);
            }
        });
        promise
    })
}

/// Generates the `extern "C"` members shared by both stack kinds.
macro_rules! stack_members {
    ($is_async:expr, $adopt:ident, $defer:ident, $move:ident, $use:ident, $disposed:ident) => {
        extern "C" fn $adopt(
            _closure: u64,
            this_value: u64,
            _new_target: u64,
            argc: u64,
            argv: *const u64,
        ) -> u64 {
            // SAFETY: the convention guarantees `argc` readable values at `argv`.
            let value = unsafe { argument(argc, argv, 0) };
            // SAFETY: as above.
            let on_dispose = unsafe { argument(argc, argv, 1) };
            stack_adopt(this_value, value, on_dispose, $is_async)
        }

        extern "C" fn $defer(
            _closure: u64,
            this_value: u64,
            _new_target: u64,
            argc: u64,
            argv: *const u64,
        ) -> u64 {
            // SAFETY: the convention guarantees `argc` readable values at `argv`.
            let on_dispose = unsafe { argument(argc, argv, 0) };
            stack_defer(this_value, on_dispose, $is_async)
        }

        extern "C" fn $move(
            closure: u64,
            this_value: u64,
            _new_target: u64,
            _argc: u64,
            _argv: *const u64,
        ) -> u64 {
            stack_move(closure, this_value, $is_async)
        }

        extern "C" fn $use(
            _closure: u64,
            this_value: u64,
            _new_target: u64,
            argc: u64,
            argv: *const u64,
        ) -> u64 {
            // SAFETY: the convention guarantees `argc` readable values at `argv`.
            let value = unsafe { argument(argc, argv, 0) };
            stack_use(this_value, value, $is_async)
        }

        extern "C" fn $disposed(
            _closure: u64,
            this_value: u64,
            _new_target: u64,
            _argc: u64,
            _argv: *const u64,
        ) -> u64 {
            stack_disposed(this_value, $is_async)
        }
    };
}

stack_members!(
    false,
    disposable_adopt,
    disposable_defer,
    disposable_move,
    disposable_use,
    disposable_disposed
);
stack_members!(
    true,
    async_disposable_adopt,
    async_disposable_defer,
    async_disposable_move,
    async_disposable_use,
    async_disposable_disposed
);

impl Runtime {
    /// Builds `DisposableStack.prototype` and `AsyncDisposableStack.prototype` (D-419) onto the
    /// global constructors. No intrinsic cell: each `move` carries its realm's prototype, and the
    /// constructors reach theirs through `new.target`.
    pub(super) fn build_disposable_stacks(&self) {
        let Some(globals) = GLOBALS.with(std::cell::Cell::get) else {
            return;
        };
        // Read off `Symbol` through `self`: the runtime is still being built, so nothing here may
        // go through `with_runtime` (as `well_known_symbol` does).
        let symbol_global = self.global_object(globals, "Symbol");
        let key = |name: &str| {
            let symbol = symbol_global?;
            let named = PropertyKey::new(name);
            let address = self
                .heap
                .shape_of(symbol)
                .and_then(|shape| self.shapes.borrow().lookup(shape, &named))
                .and_then(|slot| self.heap.get(symbol, slot.index()))
                .filter(|value| value.kind() == crisol_value::Kind::Symbol)
                .and_then(|value| value.as_address())?;
            KEY_SYMBOLS.with(|symbols| {
                if let Ok(mut entries) = symbols.try_borrow_mut() {
                    entries.insert(Value::symbol(address).to_bits());
                }
            });
            Some(PropertyKey::symbol(address, &format!("Symbol.{name}")))
        };
        let tag_key = key("toStringTag");
        let base = disposable_natives_base();
        for (is_async, dispose_name, dispose_symbol) in [
            (false, "dispose", "dispose"),
            (true, "disposeAsync", "asyncDispose"),
        ] {
            let name = class_of(is_async);
            let Some(constructor) = self.global_object(globals, name) else {
                continue;
            };
            let owner = format!("{name}.prototype");
            let offset = if is_async { ASYNC_OFFSET } else { 0 };
            let shape = self.shapes.borrow().root();
            let scope = self.heap.scope();
            let prototype = scope.alloc(shape, 0).handle();
            self.define_frozen(constructor, "prototype", prototype.to_value());
            self.inherit_from_object(prototype);
            self.define_linking(prototype, "constructor", constructor.to_value());
            for (member, index) in [
                ("adopt", DS_ADOPT),
                ("defer", DS_DEFER),
                (dispose_name, DS_DISPOSE),
                ("move", DS_MOVE),
                ("use", DS_USE),
            ] {
                let method = self.native_function(base + offset + index);
                self.define_method(prototype, &owner, member, method.to_value());
                if index == DS_MOVE {
                    self.define_internal(method, DISPOSABLE_PROTOTYPE_SLOT, prototype.to_value());
                }
                if index == DS_DISPOSE
                    && let Some(symbol_key) = key(dispose_symbol)
                {
                    self.define_keyed(prototype, &symbol_key, method.to_value());
                }
            }
            let getter = self.native_function(base + offset + DS_DISPOSED);
            self.install_named_getter(prototype, "disposed", getter);
            if let Some(tag_key) = &tag_key {
                let text = self.string(name);
                self.define_keyed(prototype, tag_key, text);
                if let Some(slot) = self
                    .heap
                    .shape_of(prototype)
                    .and_then(|shape| self.shapes.borrow().lookup(shape, tag_key))
                {
                    self.heap.set_attributes(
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
    }
}

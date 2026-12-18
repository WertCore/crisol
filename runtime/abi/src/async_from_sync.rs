//! `CreateAsyncFromSyncIterator` and `%AsyncFromSyncIteratorPrototype%` (D-433).
//!
//! `for await` over a sync iterable and an async generator's `yield*` of one reach a sync iterator
//! through this wrapper: its `next`/`return`/`throw` call the sync iterator's, await the value of
//! what it answered (`AsyncFromSyncIteratorContinuation`, shared with `Array.fromAsync`), and close
//! the sync iterator when that value rejects and it is not done.
//!
//! **Linked on use**: [`crisol_async_from_sync_iterator`] is called only by generated code that
//! needs it, and it registers the wrapper's natives as an extension on first use — nothing else
//! references them, so every other program dead-strips them.

use super::*;

/// The wrapped sync iterator.
const SYNC_ITERATOR: Slot = Slot("[[SyncIterator]]");
/// Its `next` method, read once when the wrapper is made.
const SYNC_NEXT: Slot = Slot("[[SyncNextMethod]]");

/// The wrapper's methods, in [`METHODS`] order.
static NATIVES: &[Native] = &[afs_next, afs_return, afs_throw];
const METHODS: [&str; 3] = ["next", "return", "throw"];

/// `CreateAsyncFromSyncIterator(syncIteratorRecord)`: `iterator.next` is read here, once; a throw
/// reading it is the answer.
#[unsafe(no_mangle)]
#[must_use]
pub extern "C" fn crisol_async_from_sync_iterator(iterator: u64) -> u64 {
    let _ = extensions::EXTENSIONS[extensions::ASYNC_FROM_SYNC].set(extensions::ExtensionHooks {
        natives: NATIVES,
        constructors: &[],
        install: |_| {},
        date_parse: None,
    });
    if !is_object(iterator) {
        return raise("an iterator must be an object", "TypeError");
    }
    let next = with_rooted(&[iterator], || property_of(iterator, "next"));
    if Value::from_bits(next).is_exception() {
        return next;
    }
    with_rooted(&[iterator, next], || {
        let wrapper = crisol_create_object();
        with_rooted(&[wrapper], || {
            let Some(handle) = handle_of(wrapper) else {
                return;
            };
            with_runtime(|runtime| {
                runtime.define_slot(handle, SYNC_ITERATOR, Value::from_bits(iterator));
                runtime.define_slot(handle, SYNC_NEXT, Value::from_bits(next));
                for (index, name) in METHODS.iter().enumerate() {
                    let method = extensions::function(runtime, extensions::ASYNC_FROM_SYNC, index);
                    runtime.define_hidden(handle, name, method.to_value());
                }
            });
        });
        wrapper
    })
}

/// A fresh promise rejected with the exception just raised.
fn rejected_with_pending(capability: u64) -> u64 {
    reject_with_pending(capability);
    capability
}

/// `%AsyncFromSyncIteratorPrototype%.next(value)`.
extern "C" fn afs_next(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let iterator = slot_of(this_value, SYNC_ITERATOR);
    let next = slot_of(this_value, SYNC_NEXT);
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let value = unsafe { argument(argc, argv, 0) };
    with_rooted(&[iterator, next, value], || {
        let capability = new_promise_object();
        with_rooted(&[capability], || {
            let arguments: &[u64] = if argc > 0 { &[value] } else { &[] };
            let result = if is_callable(next) {
                call_value(next, iterator, arguments)
            } else {
                raise("an iterator needs a `next` method", "TypeError")
            };
            if Value::from_bits(result).is_exception() {
                return rejected_with_pending(capability);
            }
            with_rooted(&[result], || {
                async_from_sync_continuation(iterator, result, capability, true);
            });
            capability
        })
    })
}

/// `%AsyncFromSyncIteratorPrototype%.return(value)`.
extern "C" fn afs_return(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    afs_resume(this_value, argc, argv, "return")
}

/// `%AsyncFromSyncIteratorPrototype%.throw(value)`.
extern "C" fn afs_throw(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    afs_resume(this_value, argc, argv, "throw")
}

/// `return`/`throw`: the sync iterator's method of that name called with `value`, its result
/// continued without closing on rejection for `return` and with it for `throw`. A missing `return`
/// answers `{ value, done: true }`; a missing `throw` closes the iterator and rejects with a
/// `TypeError`.
fn afs_resume(this_value: u64, argc: u64, argv: *const u64, name: &str) -> u64 {
    let iterator = slot_of(this_value, SYNC_ITERATOR);
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let value = unsafe { argument(argc, argv, 0) };
    with_rooted(&[iterator, value], || {
        let capability = new_promise_object();
        with_rooted(&[capability], || {
            let method = property_of(iterator, name);
            if Value::from_bits(method).is_exception() {
                return rejected_with_pending(capability);
            }
            if Value::from_bits(method).is_nullish() {
                if name == "return" {
                    let done = iterator_result(value, true);
                    with_rooted(&[done], || settle_promise(capability, done, false));
                    return capability;
                }
                // The protocol was violated: close the iterator — a throw from its `return` is
                // the rejection — then reject with the `TypeError`.
                // `IteratorClose` with a normal completion: a throwing `return` getter, a
                // non-callable `return`, its throw, or a non-object result is the rejection.
                let ret = property_of(iterator, "return");
                if Value::from_bits(ret).is_exception() {
                    return rejected_with_pending(capability);
                }
                if !Value::from_bits(ret).is_nullish() {
                    let closed = if is_callable(ret) {
                        with_rooted(&[ret], || call_value(ret, iterator, &[]))
                    } else {
                        raise("an iterator's `return` is not a function", "TypeError")
                    };
                    if Value::from_bits(closed).is_exception() {
                        return rejected_with_pending(capability);
                    }
                    if !is_object(closed) {
                        let _ = raise("an iterator result must be an object", "TypeError");
                        return rejected_with_pending(capability);
                    }
                }
                let _ = raise("the iterator does not have a throw method", "TypeError");
                return rejected_with_pending(capability);
            }
            let result = with_rooted(&[method], || {
                let arguments: &[u64] = if argc > 0 { &[value] } else { &[] };
                if is_callable(method) {
                    call_value(method, iterator, arguments)
                } else {
                    raise("an iterator method is not a function", "TypeError")
                }
            });
            if Value::from_bits(result).is_exception() {
                return rejected_with_pending(capability);
            }
            if !is_object(result) {
                let _ = raise("an iterator result must be an object", "TypeError");
                return rejected_with_pending(capability);
            }
            with_rooted(&[result], || {
                async_from_sync_continuation(iterator, result, capability, name == "throw");
            });
            capability
        })
    })
}

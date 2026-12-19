//! `SharedArrayBuffer` and `Atomics` (D-415).
//!
//! A `SharedArrayBuffer` is the `ArrayBuffer` byte store under a different brand: crisol runs one
//! agent per process, so nothing is ever shared with another thread, and the memory model's
//! orderings are all satisfied by plain reads and writes. The brand is what the specification
//! observes — `ArrayBuffer.prototype` methods reject a shared buffer and the other way about, a
//! shared buffer never detaches, and it only ever grows.
//!
//! `Atomics` follows: the read-modify-write operations are the arithmetic on the element's raw
//! bits, `wait` may block (this agent's `[[CanBlock]]` is true) but can only time out, since no
//! other agent exists to `notify` it, and `waitAsync` keeps a waiter list that `notify` settles and
//! the microtask drain times out.

use super::*;

/// The mark every `SharedArrayBuffer` carries in place of [`ARRAY_BUFFER_BRAND`].
pub(super) const SHARED_ARRAY_BUFFER_BRAND: Slot = Slot("__sharedArrayBuffer");

/// Whether `object` is a `SharedArrayBuffer`.
pub(super) fn is_shared_array_buffer(object: u64) -> bool {
    has_slot(object, SHARED_ARRAY_BUFFER_BRAND)
}

/// Whether `object` is either kind of buffer — what a view may be built over.
pub(super) fn is_buffer(object: u64) -> bool {
    is_array_buffer(object) || is_shared_array_buffer(object)
}

/// `AllocateSharedArrayBuffer`, onto `target` (the receiver `new` allocated, rooted by the caller)
/// when given: `length` zeroed bytes, growable up to `max` when one is given.
pub(super) fn allocate_shared_array_buffer(
    target: Option<u64>,
    length: usize,
    max: Option<usize>,
) -> Result<u64, u64> {
    if let Some(max) = max {
        if length > max {
            return Err(raise(
                "the length exceeds the maximum byte length",
                "RangeError",
            ));
        }
        checked_byte_length(max, 1)?;
    }
    let length = checked_byte_length(length, 1)?;
    let object = target.unwrap_or_else(|| crisol_create_object());
    let fresh = target.is_none();
    with_rooted(&[object], || {
        if let Some(handle) = handle_of(object) {
            with_runtime(|runtime| {
                runtime.heap.attach_bytes(handle, length);
                runtime.define_slot(handle, SHARED_ARRAY_BUFFER_BRAND, Value::TRUE);
                if let Some(max) = max {
                    runtime.define_slot(handle, ARRAY_BUFFER_MAX, Value::number(index_number(max)));
                }
                if (fresh || runtime.heap.prototype_of(handle).is_none())
                    && let Some(prototype) =
                        SHARED_ARRAY_BUFFER_PROTOTYPE.with(std::cell::Cell::get)
                {
                    runtime.heap.set_prototype(handle, Some(prototype));
                }
            });
        }
    });
    Ok(object)
}

/// `new SharedArrayBuffer(length, options)`.
pub(super) extern "C" fn make_shared_array_buffer(
    closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    if Value::from_bits(new_target).is_undefined() {
        return raise("Constructor SharedArrayBuffer requires 'new'", "TypeError");
    }
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let live = unsafe { live_values(this_value, argc, argv) };
    settle(with_rooted(&live, || {
        // SAFETY: as above.
        let length = to_index(unsafe { argument(argc, argv, 0) })?;
        // SAFETY: as above.
        let max = max_byte_length_option(unsafe { argument(argc, argv, 1) })?;
        if max.is_some_and(|max| length > max) {
            return Err(raise(
                "the length exceeds the maximum byte length",
                "RangeError",
            ));
        }
        let target = constructed_receiver(this_value, new_target, SHARED_ARRAY_BUFFER_BRAND);
        with_rooted(&[closure, new_target], || {
            link_receiver_prototype(closure, target, new_target)
        })?;
        allocate_shared_array_buffer(target, length, max)
    }))
}

/// The receiver of a `SharedArrayBuffer.prototype` member, or the `TypeError` for anything else —
/// an `ArrayBuffer` included.
fn this_shared(this_value: u64) -> Result<GcRef, u64> {
    if !is_shared_array_buffer(this_value) {
        return Err(raise("this is not a SharedArrayBuffer", "TypeError"));
    }
    handle_of(this_value).ok_or_else(|| raise("this is not a SharedArrayBuffer", "TypeError"))
}

/// `get SharedArrayBuffer.prototype.byteLength`.
pub(super) extern "C" fn shared_array_buffer_byte_length(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    match this_shared(this_value) {
        Ok(_) => Value::number(index_number(buffer_byte_length(this_value))).to_bits(),
        Err(thrown) => thrown,
    }
}

/// `get SharedArrayBuffer.prototype.growable`.
pub(super) extern "C" fn shared_array_buffer_growable(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    match this_shared(this_value) {
        Ok(_) => boolean(buffer_max_byte_length(this_value).is_some()).to_bits(),
        Err(thrown) => thrown,
    }
}

/// `get SharedArrayBuffer.prototype.maxByteLength`.
pub(super) extern "C" fn shared_array_buffer_max_byte_length(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    match this_shared(this_value) {
        Ok(_) => {
            let max = buffer_max_byte_length(this_value)
                .unwrap_or_else(|| buffer_byte_length(this_value));
            Value::number(index_number(max)).to_bits()
        }
        Err(thrown) => thrown,
    }
}

/// `SharedArrayBuffer.prototype.grow(newLength)` — only ever larger, never past the maximum.
pub(super) extern "C" fn shared_array_buffer_grow(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let handle = match this_shared(this_value) {
        Ok(handle) => handle,
        Err(thrown) => return thrown,
    };
    let Some(max) = buffer_max_byte_length(this_value) else {
        return raise("the SharedArrayBuffer is not growable", "TypeError");
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let requested = unsafe { argument(argc, argv, 0) };
    let wanted = match with_rooted(&[this_value], || to_index(requested)) {
        Ok(wanted) => wanted,
        Err(thrown) => return thrown,
    };
    if wanted > max {
        return raise("the length exceeds the maximum byte length", "RangeError");
    }
    if wanted < buffer_byte_length(this_value) {
        return raise("a SharedArrayBuffer cannot shrink", "RangeError");
    }
    with_runtime(|runtime| runtime.heap.resize_bytes(handle, wanted));
    Value::UNDEFINED.to_bits()
}

/// `SharedArrayBuffer.prototype.slice(start, end)` — through the species constructor.
pub(super) extern "C" fn shared_array_buffer_slice(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let handle = match this_shared(this_value) {
        Ok(handle) => handle,
        Err(thrown) => return thrown,
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (start, end) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    settle(with_rooted(&[this_value, end], || {
        let total = buffer_byte_length(this_value);
        let first = relative_index(start, total, 0)?;
        let last = relative_index(end, total, total)?;
        let count = last.saturating_sub(first);
        let made = buffer_species_create(this_value, true, count)?;
        let bytes = with_runtime(|runtime| runtime.heap.read_bytes(handle, first, count))
            .unwrap_or_default();
        if let Some(into) = handle_of(made) {
            with_runtime(|runtime| runtime.heap.write_bytes(into, 0, &bytes));
        }
        Ok(made)
    }))
}

/// The buffer a `slice` copies into: `SpeciesConstructor(O, default)` constructed with the count,
/// then checked to be a buffer of the same sharedness, not `O` itself, and long enough. The
/// intrinsic species builds directly.
pub(super) fn buffer_species_create(original: u64, shared: bool, count: usize) -> Result<u64, u64> {
    let constructor = with_rooted(&[original], || property_of(original, "constructor"));
    if Value::from_bits(constructor).is_exception() {
        return Err(constructor);
    }
    let mut species = Value::UNDEFINED.to_bits();
    if !Value::from_bits(constructor).is_undefined() {
        if Value::from_bits(constructor).kind() != crisol_value::Kind::Object {
            return Err(raise("the constructor is not an object", "TypeError"));
        }
        if let Some(symbol) = well_known_symbol("species") {
            species = with_rooted(&[original, constructor], || {
                crisol_computed_load(constructor, symbol)
            });
            if Value::from_bits(species).is_exception() {
                return Err(species);
            }
        }
    }
    let intrinsic = if shared {
        "SharedArrayBuffer"
    } else {
        "ArrayBuffer"
    };
    let default = GLOBALS
        .with(std::cell::Cell::get)
        .and_then(|globals| with_runtime(|runtime| runtime.global_object(globals, intrinsic)))
        .map(|found| found.to_value().to_bits());
    if Value::from_bits(species).is_nullish() || Some(species) == default {
        return if shared {
            allocate_shared_array_buffer(None, count, None)
        } else {
            allocate_array_buffer(count, None)
        };
    }
    if !is_constructor(species) {
        return Err(raise("the species is not a constructor", "TypeError"));
    }
    let args = [index_value(count)];
    let made = with_rooted(&[original, species], || {
        // SAFETY: `args` holds one readable value and outlives the call.
        unsafe { construct_with(species, species, 1, args.as_ptr()) }
    });
    if Value::from_bits(made).is_exception() {
        return Err(made);
    }
    let right_kind = if shared {
        is_shared_array_buffer(made)
    } else {
        is_array_buffer(made)
    };
    if !right_kind {
        return Err(raise("the species did not build a buffer", "TypeError"));
    }
    if !shared && is_detached(made) {
        return Err(raise("the species built a detached buffer", "TypeError"));
    }
    if !shared && is_immutable_buffer(made) {
        return Err(raise("the species built an immutable buffer", "TypeError"));
    }
    if made == original {
        return Err(raise("the species answered the same buffer", "TypeError"));
    }
    if buffer_byte_length(made) < count {
        return Err(raise("the species built a buffer too short", "TypeError"));
    }
    if !shared && is_detached(original) {
        return Err(raise("the ArrayBuffer is detached", "TypeError"));
    }
    Ok(made)
}

// ============================== Atomics ==============================

/// `ValidateIntegerTypedArray`: the kind and current length, or the `TypeError` for a receiver
/// that is not an integer typed array (only `Int32Array` and `BigInt64Array` when `waitable`).
fn integer_typed_array(array: u64, waitable: bool) -> Result<(ElementKind, usize), u64> {
    let (_, _, length, kind) = validate_typed_array(array)?;
    let allowed = if waitable {
        matches!(kind, ElementKind::I32 | ElementKind::I64)
    } else {
        !matches!(
            kind,
            ElementKind::U8Clamped | ElementKind::F16 | ElementKind::F32 | ElementKind::F64
        )
    };
    if !allowed {
        return Err(raise(
            "Atomics operations need an integer typed array",
            "TypeError",
        ));
    }
    Ok((kind, length))
}

/// The `TypeError` `ValidateIntegerTypedArray(typedArray, waitable, ~write~)` raises for a view
/// over an immutable buffer, before any argument is coerced (D-422).
fn refuse_immutable(array: u64) -> Result<(), u64> {
    if typed_array_is_immutable(array) {
        return Err(raise("the typed array's buffer is immutable", "TypeError"));
    }
    Ok(())
}

/// `ValidateAtomicAccess`: the element index, or the `RangeError` for one out of range.
fn access_index(array: u64, index: u64, length: usize) -> Result<usize, u64> {
    let access = with_rooted(&[array], || to_index(index))?;
    if access >= length {
        return Err(raise("the index is out of range", "RangeError"));
    }
    Ok(access)
}

/// `ValidateIntegerTypedArray` then `ValidateAtomicAccess`.
fn atomic_access(array: u64, index: u64, waitable: bool) -> Result<(ElementKind, usize), u64> {
    let (kind, length) = integer_typed_array(array, waitable)?;
    Ok((kind, access_index(array, index, length)?))
}

/// `RevalidateAtomicAccess`: after a coercion that may have run user code, the array must still be
/// in bounds and cover the element. Answers the byte position and the buffer.
fn revalidate(array: u64, access: usize) -> Result<(GcRef, usize, ElementKind), u64> {
    let (buffer, offset, length, kind) = validate_typed_array(array)?;
    if access >= length {
        return Err(raise("the index is out of range", "RangeError"));
    }
    let handle =
        handle_of(buffer).ok_or_else(|| raise("the typed array has no buffer", "TypeError"))?;
    Ok((handle, offset + access * kind.bytes(), kind))
}

/// An operand coerced for `kind` — `ToBigInt` for the BigInt kinds, `ToIntegerOrInfinity`
/// otherwise — as the raw little-endian bits the element would store, and as the value
/// `Atomics.store` hands back.
fn operand(kind: ElementKind, value: u64) -> Result<(u64, u64), u64> {
    if kind.is_bigint() {
        let big = to_bigint(value);
        if Value::from_bits(big).is_exception() {
            return Err(big);
        }
        let magnitude = bigint_of(big).unwrap_or_default();
        Ok((u64::from_le_bytes(kind.bigint_to_bytes(&magnitude)), big))
    } else {
        let integer = to_integer_or_infinity(value)?;
        let bytes = kind.to_bytes(integer);
        Ok((
            u64::from_le_bytes(bytes),
            Value::number(integer + 0.0).to_bits(),
        ))
    }
}

/// The store another agent may share `handle`'s bytes through, if they have been shared (D-422).
fn shared_store(handle: GcRef) -> Option<std::sync::Arc<crisol_gc::SharedBytes>> {
    with_runtime(|runtime| runtime.heap.shared_store(handle))
}

/// Replaces the element at `at` with `change(old)` as one indivisible step, answering `old` — an
/// atomic read-modify-write on memory another agent shares, a plain read then write otherwise.
fn modify_raw(handle: GcRef, at: usize, kind: ElementKind, change: impl Fn(u64) -> u64) -> u64 {
    if let Some(store) = shared_store(handle)
        && let Some(old) = store.update(at, kind.bytes(), &change)
    {
        return old;
    }
    let old = read_raw(handle, at, kind);
    write_raw(handle, at, kind, change(old));
    old
}

/// The element at `at` as raw bits, zero-extended.
fn read_raw(handle: GcRef, at: usize, kind: ElementKind) -> u64 {
    if let Some(store) = shared_store(handle)
        && let Some(bits) = store.load(at, kind.bytes())
    {
        return bits;
    }
    let bytes = with_runtime(|runtime| runtime.heap.read_bytes(handle, at, kind.bytes()))
        .unwrap_or_default();
    let mut wide = [0u8; 8];
    wide[..bytes.len()].copy_from_slice(&bytes);
    u64::from_le_bytes(wide)
}

/// Writes the low bytes of `raw` as the element at `at`.
fn write_raw(handle: GcRef, at: usize, kind: ElementKind, raw: u64) {
    if let Some(store) = shared_store(handle)
        && store.store(at, kind.bytes(), raw)
    {
        return;
    }
    let bytes = raw.to_le_bytes();
    with_runtime(|runtime| runtime.heap.write_bytes(handle, at, &bytes[..kind.bytes()]));
}

/// Raw element bits as the JavaScript value a read answers.
fn raw_value(kind: ElementKind, raw: u64) -> u64 {
    let bytes = raw.to_le_bytes();
    if kind.is_bigint() {
        new_bigint(&kind.read_bigint(&bytes))
    } else {
        Value::number(kind.read(&bytes[..kind.bytes()])).to_bits()
    }
}

/// The read-modify-write operations.
#[derive(Clone, Copy)]
enum Modify {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Exchange,
}

/// `AtomicReadModifyWrite(typedArray, index, value, op)`.
///
/// # Safety
///
/// `argv` must point to `argc` readable values.
unsafe fn read_modify_write(argc: u64, argv: *const u64, op: Modify) -> u64 {
    // SAFETY: the caller promises `argc` readable values at `argv`.
    let (array, index, value) = unsafe {
        (
            argument(argc, argv, 0),
            argument(argc, argv, 1),
            argument(argc, argv, 2),
        )
    };
    settle(with_rooted(&[array, index, value], || {
        refuse_immutable(array)?;
        let (kind, access) = atomic_access(array, index, false)?;
        let (bits, _) = operand(kind, value)?;
        let (handle, at, _) = revalidate(array, access)?;
        let old = modify_raw(handle, at, kind, |old| match op {
            Modify::Add => old.wrapping_add(bits),
            Modify::Sub => old.wrapping_sub(bits),
            Modify::And => old & bits,
            Modify::Or => old | bits,
            Modify::Xor => old ^ bits,
            Modify::Exchange => bits,
        });
        Ok(raw_value(kind, old))
    }))
}

macro_rules! atomics_rmw {
    ($name:ident, $op:expr) => {
        pub(super) extern "C" fn $name(
            _closure: u64,
            _this_value: u64,
            _new_target: u64,
            argc: u64,
            argv: *const u64,
        ) -> u64 {
            // SAFETY: the convention guarantees `argc` readable values at `argv`.
            unsafe { read_modify_write(argc, argv, $op) }
        }
    };
}

atomics_rmw!(atomics_add, Modify::Add);
atomics_rmw!(atomics_sub, Modify::Sub);
atomics_rmw!(atomics_and, Modify::And);
atomics_rmw!(atomics_or, Modify::Or);
atomics_rmw!(atomics_xor, Modify::Xor);
atomics_rmw!(atomics_exchange, Modify::Exchange);

/// `Atomics.load(typedArray, index)`.
pub(super) extern "C" fn atomics_load(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (array, index) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    settle(with_rooted(&[array, index], || {
        let (kind, access) = atomic_access(array, index, false)?;
        let (handle, at, _) = revalidate(array, access)?;
        Ok(raw_value(kind, read_raw(handle, at, kind)))
    }))
}

/// `Atomics.store(typedArray, index, value)` — answers the coerced value, not the stored bits.
pub(super) extern "C" fn atomics_store(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (array, index, value) = unsafe {
        (
            argument(argc, argv, 0),
            argument(argc, argv, 1),
            argument(argc, argv, 2),
        )
    };
    settle(with_rooted(&[array, index, value], || {
        refuse_immutable(array)?;
        let (kind, access) = atomic_access(array, index, false)?;
        let (bits, coerced) = operand(kind, value)?;
        with_rooted(&[coerced], || {
            let (handle, at, _) = revalidate(array, access)?;
            write_raw(handle, at, kind, bits);
            Ok(coerced)
        })
    }))
}

/// `Atomics.compareExchange(typedArray, index, expected, replacement)`.
pub(super) extern "C" fn atomics_compare_exchange(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let live = unsafe { live_values(Value::UNDEFINED.to_bits(), argc, argv) };
    let [array, index, expected, replacement] = [1, 2, 3, 4].map(|slot| {
        live.get(slot)
            .copied()
            .unwrap_or(Value::UNDEFINED.to_bits())
    });
    settle(with_rooted(&live, || {
        refuse_immutable(array)?;
        let (kind, access) = atomic_access(array, index, false)?;
        let (expected_bits, _) = operand(kind, expected)?;
        let (replacement_bits, _) = operand(kind, replacement)?;
        let (handle, at, _) = revalidate(array, access)?;
        let mask = element_mask(kind);
        let old = modify_raw(handle, at, kind, |old| {
            if old & mask == expected_bits & mask {
                replacement_bits
            } else {
                old
            }
        });
        Ok(raw_value(kind, old))
    }))
}

/// `Atomics.isLockFree(size)` — every size crisol's elements come in (1, 2, 4, 8) is.
pub(super) extern "C" fn atomics_is_lock_free(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    match to_integer_or_infinity(unsafe { argument(argc, argv, 0) }) {
        Ok(size) => boolean([1.0, 2.0, 4.0, 8.0].contains(&size)).to_bits(),
        Err(thrown) => thrown,
    }
}

/// `Atomics.pause(N)` — a spin-wait hint; `N`, when given, must be an integral Number.
pub(super) extern "C" fn atomics_pause(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let hint = Value::from_bits(unsafe { argument(argc, argv, 0) });
    if !hint.is_undefined() {
        match hint.as_number() {
            Some(number) if number.is_finite() && number.trunc() == number => {}
            _ => return raise("Atomics.pause needs an integral Number", "TypeError"),
        }
    }
    std::hint::spin_loop();
    Value::UNDEFINED.to_bits()
}

/// The bits of an element of `kind`, as a mask over the zero-extended raw value.
fn element_mask(kind: ElementKind) -> u64 {
    if kind.bytes() == 8 {
        u64::MAX
    } else {
        (1u64 << (kind.bytes() * 8)) - 1
    }
}

// ============================== Waiter lists ==============================
//
// **One list for the whole process** (D-422). `Atomics.wait` in one agent is woken by
// `Atomics.notify` in another, and agents are threads, so the waiter list — the specification's
// `WaiterList` per location, all guarded by one critical section — is a mutex-guarded vector every
// thread sees, and a condition variable wakes whoever was notified. A location is the shared store
// and a byte index: every buffer that is waited on or notified moves its bytes into a
// [`crisol_gc::SharedBytes`] first, so the same memory has the same identity in every agent.
//
// A synchronous waiter sleeps on the condition variable until its entry is marked notified or its
// timeout passes. An asynchronous one (`waitAsync`) is an entry plus a promise in its own agent's
// [`ASYNC_WAITERS`]; `notify` from another agent marks the entry, and the owner settles the promise
// from its microtask drain, the only place its heap can be touched.

/// One waiter on one location.
struct Registered {
    store: std::sync::Arc<crisol_gc::SharedBytes>,
    at: usize,
    token: u64,
    /// The agent that waits — whose drain settles an asynchronous waiter's promise.
    agent: u64,
    asynchronous: bool,
    notified: bool,
}

/// Every waiter of every agent, in arrival order — `notify` wakes first come, first served.
static WAITER_LIST: std::sync::Mutex<Vec<Registered>> = std::sync::Mutex::new(Vec::new());
/// Signalled whenever a waiter is notified, so whoever sleeps on [`WAITER_LIST`] re-checks.
static WAKE: std::sync::Condvar = std::sync::Condvar::new();
/// The next waiter's token.
static NEXT_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The waiter list, even if a thread panicked holding it — the list itself is always consistent.
fn waiter_list() -> std::sync::MutexGuard<'static, Vec<Registered>> {
    WAITER_LIST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Wakes every agent sleeping on the waiter list to look again — an agent has finished, and one
/// waiting for a `notify` that only it could have sent may now give up.
pub(super) fn wake_waiters() {
    let _list = waiter_list();
    WAKE.notify_all();
}

/// One `Atomics.waitAsync` waiter of this agent: its entry's token, the promise `notify` or the
/// timeout settles, and when it times out (`None` for never).
struct AsyncWaiter {
    token: u64,
    promise: u64,
    deadline: Option<std::time::Instant>,
}

thread_local! {
    /// This agent's asynchronous waiters. Rooted by [`waiter_roots`].
    static ASYNC_WAITERS: RefCell<Vec<AsyncWaiter>> = const { RefCell::new(Vec::new()) };
}

/// Every heap value the waiter lists hold, for the collector.
pub(super) fn waiter_roots(roots: &mut Vec<GcRef>) {
    ASYNC_WAITERS.with(|waiters| {
        if let Ok(waiters) = waiters.try_borrow() {
            for waiter in waiters.iter() {
                roots.extend(
                    Value::from_bits(waiter.promise)
                        .as_address()
                        .map(GcRef::from_address),
                );
            }
        }
    });
}

/// Settles each of `promises` with `outcome` (`"ok"` or `"timed-out"`).
fn settle_waiters(promises: &[u64], outcome: &str) {
    if promises.is_empty() {
        return;
    }
    with_rooted(promises, || {
        let outcome = new_string(outcome);
        with_rooted(&[outcome], || {
            for promise in promises {
                settle_promise(*promise, outcome, false);
            }
        });
    });
}

/// Takes out of this agent's waiters each one that `notify` woke or whose timeout has passed, and
/// answers their promises: `(woken, timed_out)`. The list is consulted only when this agent has an
/// asynchronous waiter at all.
///
/// Inlined into both callers, as it always was: the timers' bound in [`settle_next_timeout`]
/// (D-461) grew that caller past the point where it would be otherwise, and an outlined copy is a
/// symbol in every binary.
#[inline(always)]
fn take_settled_waiters(list: &mut Vec<Registered>) -> (Vec<u64>, Vec<u64>) {
    let now = std::time::Instant::now();
    let mut woken = Vec::new();
    let mut timed_out = Vec::new();
    ASYNC_WAITERS.with(|waiters| {
        waiters.borrow_mut().retain(|waiter| {
            let Some(position) = list.iter().position(|entry| entry.token == waiter.token) else {
                // Its entry is gone — taken by a `notify` in this agent, which settles directly.
                return false;
            };
            if list[position].notified {
                list.remove(position);
                woken.push(waiter.promise);
                return false;
            }
            if waiter.deadline.is_some_and(|deadline| deadline <= now) {
                list.remove(position);
                timed_out.push(waiter.promise);
                return false;
            }
            true
        });
    });
    (woken, timed_out)
}

/// Settles every waiter of this agent that was notified or whose timeout has passed, without
/// waiting. Free when this agent has no asynchronous waiter, which is every program that never
/// calls `waitAsync`.
pub(super) fn settle_expired_timeouts() {
    if ASYNC_WAITERS.with(|waiters| waiters.borrow().is_empty()) {
        return;
    }
    let (woken, timed_out) = take_settled_waiters(&mut waiter_list());
    settle_waiters(&woken, "ok");
    settle_waiters(&timed_out, "timed-out");
}

/// With the microtask queue empty, waits for the next of this agent's asynchronous waiters to be
/// notified or to time out, settles it, and answers `true` so the drain runs what that queued.
/// `false` when nothing can ever settle one: no waiter, or none with a timeout while no other agent
/// is left to `notify` it.
pub(super) fn settle_next_timeout() -> bool {
    if ASYNC_WAITERS.with(|waiters| waiters.borrow().is_empty()) {
        return false;
    }
    let mut list = waiter_list();
    loop {
        let (woken, timed_out) = take_settled_waiters(&mut list);
        if !woken.is_empty() || !timed_out.is_empty() {
            drop(list);
            settle_waiters(&woken, "ok");
            settle_waiters(&timed_out, "timed-out");
            return true;
        }
        let next = ASYNC_WAITERS.with(|waiters| {
            waiters
                .borrow()
                .iter()
                .filter_map(|waiter| waiter.deadline)
                .min()
        });
        let others = other_agents_running();
        let pause = match next {
            Some(deadline) => deadline.saturating_duration_since(std::time::Instant::now()),
            // Another agent may still `notify`; look again now and then in case it never does.
            None if others => std::time::Duration::from_millis(50),
            None => return false,
        };
        // A timer due sooner ends the wait (D-461): the event loop runs it, then drains again.
        let pause = match timers::timer_wait() {
            Some(left) if left.is_zero() => return false,
            Some(left) => pause.min(left),
            None => pause,
        };
        list = WAKE
            .wait_timeout(list, pause)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
    }
}

/// What `Atomics.wait`/`waitAsync` share up to blocking: the shared location, the element's kind,
/// the coerced value as raw bits, and the timeout in milliseconds.
struct WaitRequest {
    store: std::sync::Arc<crisol_gc::SharedBytes>,
    at: usize,
    kind: ElementKind,
    bits: u64,
    timeout: f64,
}

impl WaitRequest {
    /// Whether the location holds the value now. Asked inside the critical section, so a `notify`
    /// cannot slip between the comparison and the waiter joining the list.
    fn holds_value(&self) -> bool {
        let mask = element_mask(self.kind);
        self.store
            .load(self.at, self.kind.bytes())
            .is_some_and(|now| now & mask == self.bits & mask)
    }

    /// A new waiter on this location, for this agent.
    fn register(&self, asynchronous: bool) -> Registered {
        Registered {
            store: std::sync::Arc::clone(&self.store),
            at: self.at,
            token: NEXT_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            agent: current_agent(),
            asynchronous,
            notified: false,
        }
    }

    /// When a wait begun now times out, `None` for never.
    fn deadline(&self) -> Option<std::time::Instant> {
        self.timeout.is_finite().then(|| {
            std::time::Instant::now() + std::time::Duration::from_secs_f64(self.timeout / 1000.0)
        })
    }
}

/// The shared store of the `SharedArrayBuffer` `buffer`, its bytes moved into one if they were not
/// yet — able to grow to the buffer's maximum.
fn location_store(buffer: u64) -> Result<std::sync::Arc<crisol_gc::SharedBytes>, u64> {
    let handle =
        handle_of(buffer).ok_or_else(|| raise("the typed array has no buffer", "TypeError"))?;
    let capacity = buffer_max_byte_length(buffer).unwrap_or(0);
    with_runtime(|runtime| runtime.heap.share_bytes(handle, capacity))
        .ok_or_else(|| raise("the typed array has no buffer", "TypeError"))
}

/// `DoWait` up to the point the two modes part.
///
/// # Safety
///
/// `argv` must point to `argc` readable values.
unsafe fn wait_request(argc: u64, argv: *const u64, sync: bool) -> Result<WaitRequest, u64> {
    // SAFETY: the caller promises `argc` readable values at `argv`.
    let live = unsafe { live_values(Value::UNDEFINED.to_bits(), argc, argv) };
    let [array, index, value, timeout] = [1, 2, 3, 4].map(|slot| {
        live.get(slot)
            .copied()
            .unwrap_or(Value::UNDEFINED.to_bits())
    });
    with_rooted(&live, || {
        let (kind, length) = integer_typed_array(array, true)?;
        let (buffer, offset, _, _) = validate_typed_array(array)?;
        if !is_shared_array_buffer(buffer) {
            return Err(raise(
                "Atomics.wait needs a typed array over a SharedArrayBuffer",
                "TypeError",
            ));
        }
        let access = access_index(array, index, length)?;
        let (bits, _) = if kind.is_bigint() {
            operand(kind, value)?
        } else {
            // `ToInt32`, not `ToIntegerOrInfinity`: the value is compared as the element's type.
            let number = coerce_number_strict(value)?;
            (u64::from_le_bytes(kind.to_bytes(number)), 0)
        };
        let number = coerce_number_strict(timeout)?;
        let timeout = if number.is_nan() {
            f64::INFINITY
        } else {
            number.trunc().max(0.0) + 0.0
        };
        if sync && !agent_can_suspend() {
            return Err(raise("this agent cannot suspend", "TypeError"));
        }
        Ok(WaitRequest {
            store: location_store(buffer)?,
            at: offset + access * kind.bytes(),
            kind,
            bits,
            timeout,
        })
    })
}

/// `[[CanBlock]]` of this agent. A started agent may always block; the main one may too, as a
/// shell's does — unless the host says otherwise by setting `CRISOL_CAN_BLOCK=0` in the
/// environment, as a test262 runner does for a `CanBlockIsFalse` case (D-422).
fn agent_can_suspend() -> bool {
    current_agent() != 0 || std::env::var_os("CRISOL_CAN_BLOCK").is_none_or(|value| value != "0")
}

/// `Atomics.wait(typedArray, index, value, timeout)`: sleeps until another agent's `notify` wakes
/// it (`"ok"`) or the timeout passes (`"timed-out"`), unless the location no longer holds the value
/// (`"not-equal"`). An infinite wait nothing ever notifies never returns, as the specification has it.
pub(super) extern "C" fn atomics_wait(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let request = match unsafe { wait_request(argc, argv, true) } {
        Ok(request) => request,
        Err(thrown) => return thrown,
    };
    let mut list = waiter_list();
    if !request.holds_value() {
        drop(list);
        return new_string("not-equal");
    }
    let deadline = request.deadline();
    let waiter = request.register(false);
    let token = waiter.token;
    list.push(waiter);
    let woken = loop {
        let position = list.iter().position(|entry| entry.token == token);
        if let Some(position) = position
            && list[position].notified
        {
            list.remove(position);
            break true;
        }
        let now = std::time::Instant::now();
        match deadline {
            Some(deadline) if deadline <= now => {
                if let Some(position) = position {
                    list.remove(position);
                }
                break false;
            }
            Some(deadline) => {
                list = WAKE
                    .wait_timeout(list, deadline - now)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
            None => {
                list = WAKE
                    .wait(list)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
    };
    drop(list);
    new_string(if woken { "ok" } else { "timed-out" })
}

/// `Atomics.waitAsync(typedArray, index, value, timeout)` — `{ async, value }`, with a promise for
/// the value when the wait is real.
pub(super) extern "C" fn atomics_wait_async(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let request = match unsafe { wait_request(argc, argv, false) } {
        Ok(request) => request,
        Err(thrown) => return thrown,
    };
    let result = crisol_create_object();
    with_rooted(&[result], || {
        let Some(handle) = handle_of(result) else {
            return result;
        };
        // Made before the critical section, so nothing allocates while the list is held; unused
        // when the wait turns out not to be one.
        let promise = if request.timeout == 0.0 {
            Value::UNDEFINED.to_bits()
        } else {
            new_promise_object()
        };
        with_rooted(&[promise], || {
            let mut list = waiter_list();
            let immediate = if !request.holds_value() {
                Some("not-equal")
            } else if request.timeout == 0.0 {
                Some("timed-out")
            } else {
                let waiter = request.register(true);
                ASYNC_WAITERS.with(|waiters| {
                    waiters.borrow_mut().push(AsyncWaiter {
                        token: waiter.token,
                        promise,
                        deadline: request.deadline(),
                    });
                });
                list.push(waiter);
                None
            };
            drop(list);
            let (is_async, value) = match immediate {
                Some(text) => (false, new_string(text)),
                None => (true, promise),
            };
            with_rooted(&[value], || {
                with_runtime(|runtime| {
                    runtime.define(handle, "async", boolean(is_async));
                    runtime.define(handle, "value", Value::from_bits(value));
                });
            });
            result
        })
    })
}

/// `Atomics.notify(typedArray, index, count)` — wakes up to `count` waiters on the location, of any
/// agent, first come first served, and answers how many.
pub(super) extern "C" fn atomics_notify(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (array, index, count) = unsafe {
        (
            argument(argc, argv, 0),
            argument(argc, argv, 1),
            argument(argc, argv, 2),
        )
    };
    settle(with_rooted(&[array, index, count], || {
        let (kind, access) = atomic_access(array, index, true)?;
        let limit = if Value::from_bits(count).is_undefined() {
            f64::INFINITY
        } else {
            to_integer_or_infinity(count)?.max(0.0)
        };
        let (buffer, offset, _, _) = typed_array_parts(array)
            .ok_or_else(|| raise("this is not a typed array", "TypeError"))?;
        if !is_shared_array_buffer(buffer) {
            return Ok(Value::number(0.0).to_bits());
        }
        let store = location_store(buffer)?;
        let at = offset + access * kind.bytes();
        let me = current_agent();
        let mut total = 0usize;
        // This agent's own asynchronous waiters are settled here and now; every other waiter is
        // marked, and its agent wakes to it.
        let mut own = Vec::new();
        {
            let mut list = waiter_list();
            let mut position = 0;
            while position < list.len() && index_number(total) < limit {
                let entry = &mut list[position];
                if entry.notified || entry.at != at || !std::sync::Arc::ptr_eq(&entry.store, &store)
                {
                    position += 1;
                    continue;
                }
                total += 1;
                if entry.asynchronous && entry.agent == me {
                    own.push(list.remove(position).token);
                } else {
                    entry.notified = true;
                    position += 1;
                }
            }
            if total > own.len() {
                WAKE.notify_all();
            }
        }
        let promises: Vec<u64> = ASYNC_WAITERS.with(|waiters| {
            let mut waiters = waiters.borrow_mut();
            own.iter()
                .filter_map(|token| {
                    let position = waiters.iter().position(|waiter| waiter.token == *token)?;
                    Some(waiters.remove(position).promise)
                })
                .collect()
        });
        settle_waiters(&promises, "ok");
        Ok(Value::number(index_number(total)).to_bits())
    }))
}

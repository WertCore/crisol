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
pub(super) const SHARED_ARRAY_BUFFER_BRAND: &str = "__sharedArrayBuffer";

/// Whether `object` is a `SharedArrayBuffer`.
pub(super) fn is_shared_array_buffer(object: u64) -> bool {
    own_flag(object, SHARED_ARRAY_BUFFER_BRAND)
}

/// Whether `object` is either kind of buffer — what a view may be built over.
pub(super) fn is_buffer(object: u64) -> bool {
    is_array_buffer(object) || is_shared_array_buffer(object)
}

/// `AllocateSharedArrayBuffer`, onto `target` (the receiver `new` allocated, rooted by the caller)
/// when given: `length` zeroed bytes, growable up to `max` when one is given.
fn allocate_shared_array_buffer(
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
                runtime.define_hidden(handle, SHARED_ARRAY_BUFFER_BRAND, Value::TRUE);
                if let Some(max) = max {
                    runtime.define_hidden(
                        handle,
                        ARRAY_BUFFER_MAX,
                        Value::number(index_number(max)),
                    );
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
            ElementKind::U8Clamped | ElementKind::F32 | ElementKind::F64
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

/// The element at `at` as raw bits, zero-extended.
fn read_raw(handle: GcRef, at: usize, kind: ElementKind) -> u64 {
    let bytes = with_runtime(|runtime| runtime.heap.read_bytes(handle, at, kind.bytes()))
        .unwrap_or_default();
    let mut wide = [0u8; 8];
    wide[..bytes.len()].copy_from_slice(&bytes);
    u64::from_le_bytes(wide)
}

/// Writes the low bytes of `raw` as the element at `at`.
fn write_raw(handle: GcRef, at: usize, kind: ElementKind, raw: u64) {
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
        let old = read_raw(handle, at, kind);
        let new = match op {
            Modify::Add => old.wrapping_add(bits),
            Modify::Sub => old.wrapping_sub(bits),
            Modify::And => old & bits,
            Modify::Or => old | bits,
            Modify::Xor => old ^ bits,
            Modify::Exchange => bits,
        };
        write_raw(handle, at, kind, new);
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
        let old = read_raw(handle, at, kind);
        let mask = if kind.bytes() == 8 {
            u64::MAX
        } else {
            (1u64 << (kind.bytes() * 8)) - 1
        };
        if old & mask == expected_bits & mask {
            write_raw(handle, at, kind, replacement_bits);
        }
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

/// One `Atomics.waitAsync` waiter: the buffer and byte it waits on, the promise `notify` or the
/// timeout settles, and when it times out (`None` for never).
struct Waiter {
    buffer: u64,
    at: usize,
    promise: u64,
    deadline: Option<std::time::Instant>,
}

thread_local! {
    /// The waiter lists of every location, in the order the waiters arrived — `notify` wakes them
    /// first-come first-served. Rooted by [`waiter_roots`].
    static WAITERS: RefCell<Vec<Waiter>> = const { RefCell::new(Vec::new()) };
}

/// Every heap value the waiter lists hold, for the collector.
pub(super) fn waiter_roots(roots: &mut Vec<GcRef>) {
    WAITERS.with(|waiters| {
        if let Ok(waiters) = waiters.try_borrow() {
            for waiter in waiters.iter() {
                for held in [waiter.buffer, waiter.promise] {
                    roots.extend(Value::from_bits(held).as_address().map(GcRef::from_address));
                }
            }
        }
    });
}

/// Settles every waiter whose timeout has already passed, with `"timed-out"`, without waiting.
/// Cheap when there are no waiters, which is every program that never calls `waitAsync`.
pub(super) fn settle_expired_timeouts() {
    if WAITERS.with(|waiters| waiters.borrow().is_empty()) {
        return;
    }
    let now = std::time::Instant::now();
    let expired: Vec<u64> = WAITERS.with(|waiters| {
        let mut waiters = waiters.borrow_mut();
        let mut out = Vec::new();
        let mut position = 0;
        while position < waiters.len() {
            if waiters[position]
                .deadline
                .is_some_and(|deadline| deadline <= now)
            {
                out.push(waiters.remove(position).promise);
            } else {
                position += 1;
            }
        }
        out
    });
    if expired.is_empty() {
        return;
    }
    with_rooted(&expired, || {
        let outcome = new_string("timed-out");
        with_rooted(&[outcome], || {
            for promise in &expired {
                settle_promise(*promise, outcome, false);
            }
        });
    });
}

/// Settles the waiter whose timeout comes first, after sleeping until it is due, so a
/// `waitAsync` with a finite timeout resolves `"timed-out"` once the microtask queue has emptied.
/// `false` when no waiter has a timeout — the drain is then finished, and any waiter left is one
/// nothing can wake.
pub(super) fn settle_next_timeout() -> bool {
    let due = WAITERS.with(|waiters| {
        let waiters = waiters.borrow();
        waiters
            .iter()
            .enumerate()
            .filter_map(|(position, waiter)| waiter.deadline.map(|deadline| (deadline, position)))
            .min()
    });
    let Some((deadline, position)) = due else {
        return false;
    };
    let now = std::time::Instant::now();
    if deadline > now {
        std::thread::sleep(deadline - now);
    }
    let waiter = WAITERS.with(|waiters| waiters.borrow_mut().remove(position));
    with_rooted(&[waiter.promise], || {
        let outcome = new_string("timed-out");
        with_rooted(&[outcome], || {
            settle_promise(waiter.promise, outcome, false)
        });
    });
    true
}

/// What `Atomics.wait`/`waitAsync` share up to blocking: the validated receiver and location, the
/// coerced value and timeout, and whether the element currently holds the value.
struct WaitRequest {
    buffer: u64,
    at: usize,
    equal: bool,
    timeout: f64,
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
        let at = offset + access * kind.bytes();
        let handle =
            handle_of(buffer).ok_or_else(|| raise("the typed array has no buffer", "TypeError"))?;
        let mask = if kind.bytes() == 8 {
            u64::MAX
        } else {
            (1u64 << (kind.bytes() * 8)) - 1
        };
        let equal = read_raw(handle, at, kind) & mask == bits & mask;
        Ok(WaitRequest {
            buffer,
            at,
            equal,
            timeout,
        })
    })
}

/// `[[CanBlock]]` of the one agent a compiled program runs: a command-line program's main thread
/// may block, as a shell's does — unless the host says otherwise by setting `CRISOL_CAN_BLOCK=0`
/// in the environment, as a test262 runner does for a `CanBlockIsFalse` case (D-422).
fn agent_can_suspend() -> bool {
    std::env::var_os("CRISOL_CAN_BLOCK").is_none_or(|value| value != "0")
}

/// `Atomics.wait(typedArray, index, value, timeout)`. Nothing can `notify` this agent while it is
/// suspended — there is no other — so a wait on an equal value sleeps out its timeout and answers
/// `"timed-out"`; an infinite one never returns, as the specification has it.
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
    if !request.equal {
        return new_string("not-equal");
    }
    if request.timeout.is_finite() {
        std::thread::sleep(std::time::Duration::from_secs_f64(request.timeout / 1000.0));
    } else {
        loop {
            std::thread::park();
        }
    }
    new_string("timed-out")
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
    with_rooted(&[result, request.buffer], || {
        let Some(handle) = handle_of(result) else {
            return result;
        };
        let immediate = if !request.equal {
            Some("not-equal")
        } else if request.timeout == 0.0 {
            Some("timed-out")
        } else {
            None
        };
        let (is_async, value) = match immediate {
            Some(text) => (false, new_string(text)),
            None => {
                let promise = new_promise_object();
                let deadline = request.timeout.is_finite().then(|| {
                    std::time::Instant::now()
                        + std::time::Duration::from_secs_f64(request.timeout / 1000.0)
                });
                WAITERS.with(|waiters| {
                    waiters.borrow_mut().push(Waiter {
                        buffer: request.buffer,
                        at: request.at,
                        promise,
                        deadline,
                    });
                });
                (true, promise)
            }
        };
        with_rooted(&[value], || {
            with_runtime(|runtime| {
                runtime.define(handle, "async", boolean(is_async));
                runtime.define(handle, "value", Value::from_bits(value));
            });
        });
        result
    })
}

/// `Atomics.notify(typedArray, index, count)` — wakes up to `count` `waitAsync` waiters on the
/// location, first come first served, and answers how many.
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
        let at = offset + access * kind.bytes();
        let mut woken = Vec::new();
        WAITERS.with(|waiters| {
            let mut waiters = waiters.borrow_mut();
            let mut position = 0;
            while position < waiters.len() && index_number(woken.len()) < limit {
                if waiters[position].buffer == buffer && waiters[position].at == at {
                    woken.push(waiters.remove(position).promise);
                } else {
                    position += 1;
                }
            }
        });
        let total = woken.len();
        with_rooted(&woken, || {
            let outcome = new_string("ok");
            with_rooted(&[outcome], || {
                for promise in &woken {
                    settle_promise(*promise, outcome, false);
                }
            });
        });
        Ok(Value::number(index_number(total)).to_bits())
    }))
}

//! The runtime half of allocation in generated code (D-480): the slow paths a site calls when it
//! cannot allocate inline, which allocate the general way and then fill the site's record.
//!
//! A site's record is two words: the header an object made there carries apart from its generation
//! (zero until the runtime fills it) and its prototype word. Generated code allocates inline only
//! when the record is filled, the process has one runtime (`crisol_sole_runtime`) and the run of
//! free cells (`crisol_alloc_free`, see `crisol_gc::inline`) is not empty. The record is filled
//! from an object the runtime just made at the site, so an inline allocation writes exactly the
//! header and prototype the runtime would have: the shape the site always resolves to, its fixed
//! attributes' summary flags, its slot count, and `%Object.prototype%` (or no prototype).
//!
//! Filled only while the process has one runtime and one realm: the shape numbers are then this
//! runtime's alone, and `%Object.prototype%` is the program realm's. A second realm takes the run
//! away from the heap first (`Heap::release_inline_allocation`), so no site's prototype can be
//! another realm's afterwards; a second runtime clears the gate generated code checks.

use crisol_gc::cell::raw;
use crisol_value::Value;

use super::{multi_realm, sole_runtime, with_runtime};

/// A site's record, as generated code reads it.
#[repr(C)]
pub struct AllocSite {
    /// The header of an object made here, without its generation; zero until filled.
    template: u64,
    /// The prototype word of an object made here.
    prototype: u64,
    /// Unused: the record is as long as a [`ConstructSite`].
    unused: u64,
}

/// A `new` site's record (D-480): the receiver's header, the constructor it was filled for, and
/// the byte offset of that constructor's `prototype` slot in its body.
#[repr(C)]
pub struct ConstructSite {
    /// The header of a receiver made here, without its generation; zero until filled.
    template: u64,
    /// The constructor's value.
    callee: u64,
    /// Where in the constructor's cell its `prototype` is.
    offset: u64,
}

/// Asserts, in debug builds, that `object` is young (D-480): generated code fills what the literal
/// and cell slow paths answer with plain stores, no write barrier, which is sound only because the
/// object was those paths' last allocation and so no collection has promoted it.
fn debug_assert_young(object: u64) {
    if cfg!(debug_assertions)
        && let Some(packed) = Value::from_bits(object).as_address().map(|a| a.get())
    {
        // SAFETY: a value this thread's heap just made.
        let old = unsafe { raw::is_old(packed) };
        debug_assert!(
            !old,
            "a fresh object generated code fills without a barrier is old"
        );
    }
}

/// Fills `site` from `object`, just made at it, when inline allocation may use it.
///
/// # Safety
///
/// `site` must be null or point to a site record of the compiled program, and `object` a value of
/// this thread's heap.
unsafe fn fill(site: *mut AllocSite, object: u64) {
    if site.is_null() || !sole_runtime() || multi_realm() {
        return;
    }
    // SAFETY: the caller's promise.
    if unsafe { (*site).template } != 0 {
        return;
    }
    if !with_runtime(|runtime| runtime.heap.allocates_inline()) {
        return;
    }
    let Some(packed) = Value::from_bits(object).as_address().map(|a| a.get()) else {
        return;
    };
    // SAFETY: a value this thread's heap just made.
    let (Some(template), Some(prototype)) = (unsafe { raw::cache_word(packed) }, unsafe {
        raw::prototype_word(packed)
    }) else {
        return;
    };
    // An object whose layout needs anything out of line is not one generated code can make.
    if template & (crisol_gc::cell::INTERNALS_OUT | crisol_gc::cell::TEXT) != 0
        // SAFETY: as above.
        || unsafe { raw::has_ext(packed) } != Some(false)
    {
        return;
    }
    // SAFETY: the caller's promise; only this thread — the sole runtime's — writes records.
    unsafe {
        (*site).prototype = prototype;
        (*site).template = template;
    }
}

/// The receiver of `new callee(…)` when generated code could not make it (D-480): D-476's short
/// way when it applies — and then `site` is filled for `callee`, so the next `new` of it here is
/// inline — or the general path.
///
/// # Safety
///
/// `site` must be null or point to the site's record.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_construct_this_at(callee: u64, site: *mut ConstructSite) -> u64 {
    let Some(receiver) = super::fastpath::construct_receiver(callee) else {
        return super::crisol_construct_this(callee);
    };
    if site.is_null() || !sole_runtime() || multi_realm() {
        return receiver;
    }
    // SAFETY: the caller's promise.
    let site = unsafe { &mut *site };
    if site.template != 0 && site.callee == callee {
        return receiver;
    }
    let (Some(callee_packed), Some(packed)) = (
        Value::from_bits(callee).as_address().map(|a| a.get()),
        Value::from_bits(receiver).as_address().map(|a| a.get()),
    ) else {
        return receiver;
    };
    // SAFETY: values of this thread's heap.
    let (Some(template), Some(word), Some(false)) = (
        unsafe { raw::cache_word(packed) },
        unsafe { raw::cache_word(callee_packed) },
        unsafe { raw::has_ext(packed) },
    ) else {
        return receiver;
    };
    let offset = with_runtime(|runtime| {
        if !runtime.heap.allocates_inline() {
            return None;
        }
        let handle = crisol_gc::GcRef::from_address(crisol_value::Address::new(callee_packed)?);
        let slot = super::fastpath::prototype_slot(runtime, handle, word)?;
        runtime.heap.inline_slot_offset(handle, slot)
    });
    if let Some(offset) = offset
        && template & (crisol_gc::cell::INTERNALS_OUT | crisol_gc::cell::TEXT) == 0
    {
        site.template = 0;
        site.callee = callee;
        site.offset = u64::from(offset);
        site.template = template;
    }
    receiver
}

/// `{ k1: …, kN: … }` (N ≤ 5) when it cannot be made inline: [`super::crisol_create_literal`], then
/// `site` filled so the next one can (D-480).
///
/// # Safety
///
/// As [`super::crisol_create_literal`], and `site` must be null or point to the site's record.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_create_literal_at(
    table: *const u8,
    length: u64,
    site: *mut AllocSite,
) -> u64 {
    // SAFETY: the caller's promise.
    let object = unsafe { super::crisol_create_literal(table, length) };
    debug_assert_young(object);
    // SAFETY: the caller's promise, and a value just made on this thread.
    unsafe { fill(site, object) };
    object
}

/// A captured variable's cell when it cannot be made inline: [`super::crisol_create_cell`], then
/// `site` filled (D-480).
///
/// # Safety
///
/// `site` must be null or point to the site's record.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_create_cell_at(site: *mut AllocSite) -> u64 {
    let object = super::crisol_create_cell();
    debug_assert_young(object);
    // SAFETY: the caller's promise, and a value just made on this thread.
    unsafe { fill(site, object) };
    object
}

/// `[e0, …, eN]` with every element evaluated (D-480): an array holding exactly them, inheriting
/// from `%Array.prototype%`. One call for what was `crisol_create_array` and an
/// `crisol_array_initialize` per element; the hole marker's bits make a hole, as there.
///
/// The elements arrive in the caller's frame, which no stack map describes, so every reference
/// among them is rooted before the array is allocated.
///
/// # Safety
///
/// `values` must point to `count` readable words.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_create_array_of(values: *const u64, count: u64) -> u64 {
    // SAFETY: the caller's promise.
    let values = unsafe { std::slice::from_raw_parts(values, usize::try_from(count).unwrap_or(0)) };
    with_runtime(|runtime| {
        let scope = runtime.heap.scope();
        for value in values {
            if let Some(address) = Value::from_bits(*value).as_address() {
                scope.root(crisol_gc::GcRef::from_address(address));
            }
        }
        let shape = runtime.shapes.borrow().root();
        let array = scope.alloc(shape, 0);
        runtime.heap.make_array_of(array.handle(), values);
        if let Some(prototype) = super::ARRAY_PROTOTYPE.with(std::cell::Cell::get) {
            runtime.heap.set_prototype(array.handle(), Some(prototype));
        }
        array.to_value().to_bits()
    })
}

/// The write barrier after a store of `value` into the cell `packed` names, made without `Heap`'s
/// methods (D-480): when the cell is old and `value` names a young cell, the heap remembers the
/// cell, so a young collection traces it.
///
/// # Safety
///
/// `packed` must name a cell of this thread's heap, or none.
pub(super) unsafe fn store_barrier(packed: u64, value: Value) {
    // SAFETY: the caller's promise.
    if unsafe { raw::needs_barrier(packed, value) }
        && let Some(address) = crisol_value::Address::new(packed)
    {
        with_runtime(|runtime| {
            runtime
                .heap
                .write_barrier(crisol_gc::GcRef::from_address(address), value);
        });
    }
}

/// The write barrier generated code calls after it stores `value` into `object`'s cell, when the
/// cell is marked — old — and `value` names a cell (D-480).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_write_barrier(object: u64, value: u64) {
    if let Some(address) = Value::from_bits(object).as_address() {
        // SAFETY: a value the program holds names a cell of this thread's heap, or none.
        unsafe { store_barrier(address.get(), Value::from_bits(value)) };
    }
}

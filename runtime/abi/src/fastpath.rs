//! Allocation and element fast paths generated code calls (D-476).
//!
//! - **Object literals at their final shape.** `{ l: a, r: b }` made only of plain data properties
//!   is one call that allocates the object already at the shape `{l, r}` with every slot present;
//!   generated code then writes the values straight into the body. Before, it was an empty object
//!   and one `crisol_property_define` per property, each a lookup and a transition.
//! - **Plain arrays answered by header.** Whether an array is one whose elements a built-in may read
//!   and write raw (no element rules, extensible, no pinned or recorded length) depends only on its
//!   shape and flags, so it is remembered per masked header word; and whether nothing up a chain
//!   holds an index is remembered per prototype and prototype epoch.

use std::cell::{Cell, RefCell};

use crisol_gc::GcRef;
use crisol_gc::cell::{ACCESSOR, CLOSURE, DELETED, EXOTIC, PROTO_EPOCH, READONLY, raw};
use crisol_value::{ShapeId, Value};

use super::{
    ELEMENT_RULES, FIXED_LENGTH, NOT_EXTENSIBLE, Runtime, SPARSE_LENGTH, as_index, handle_of,
    named_key, with_runtime,
};

/// How many literal shapes a runtime remembers (a power of two).
const LITERAL_SHAPES: usize = 64;

/// How many array headers a runtime remembers the plainness of (a power of two).
const PLAIN_HEADERS: usize = 64;

/// The array is plain: no element rules, extensible, no fixed or recorded length (see
/// `plain_array`).
const PLAIN: u8 = 1;
/// Its shape names no index-like key.
const NO_INDEX_KEYS: u8 = 2;
/// The entry holds an answer.
const KNOWN: u8 = 4;

/// The per-runtime memos of this module (D-476). Per runtime, not per thread, because shape numbers
/// are per runtime (D-469) and a thread may outlive one.
#[derive(Debug, Default)]
pub(super) struct FastCaches {
    /// By the address of a literal's key table (interned text in the program's data, never freed),
    /// the shape the literal ends at.
    literal: RefCell<Vec<(usize, Option<ShapeId>)>>,
    /// By masked header word, what [`PLAIN`] and [`NO_INDEX_KEYS`] say of an object with it.
    plain: RefCell<Vec<(u64, u8)>>,
    /// The last prototype found to have no index anywhere up its chain, and the epoch then.
    chain: Cell<(u64, u64)>,
    /// By a closure's masked header word, the slot of its `prototype` ([`NO_SLOT`]: none).
    prototype_slots: RefCell<Vec<(u64, u32)>>,
    /// By a string key's value bits and a receiver's masked header word, the receiver's own data
    /// slot under that key and whether it is writable — the keyed cache of `o[k]` (D-476).
    keyed: RefCell<Vec<KeyedSlot>>,
}

/// One [`FastCaches::keyed`] entry.
#[derive(Clone, Copy, Debug, Default)]
struct KeyedSlot {
    key: u64,
    word: u64,
    slot: u32,
    writable: bool,
}

/// How many keyed entries [`FastCaches::keyed`] holds (a power of two).
const KEYED_SLOTS: usize = 256;

/// How many closure headers [`FastCaches::prototype_slots`] remembers (a power of two).
const PROTOTYPE_SLOTS: usize = 64;
/// A remembered shape without a `prototype`.
const NO_SLOT: u32 = u32::MAX;

/// The names a literal's key table spells: `<length>:<bytes>` per key, in order (D-476). `None` for a
/// malformed table, which the compiler never makes.
fn literal_keys(table: &[u8]) -> Option<Vec<&str>> {
    let mut keys = Vec::new();
    let mut rest = table;
    while !rest.is_empty() {
        let colon = rest.iter().position(|byte| *byte == b':')?;
        let length: usize = std::str::from_utf8(&rest[..colon]).ok()?.parse().ok()?;
        let start = colon + 1;
        let key = rest.get(start..start + length)?;
        keys.push(std::str::from_utf8(key).ok()?);
        rest = &rest[start + length..];
    }
    Some(keys)
}

impl Runtime {
    /// The shape an object literal with the keys `table` spells ends at — `{}`'s root with each key
    /// added in order — remembered by the table's address.
    fn literal_shape(&self, table: &'static [u8]) -> Option<ShapeId> {
        let address = table.as_ptr() as usize;
        let at = (address.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) & (LITERAL_SHAPES - 1);
        if let Ok(memo) = self.fast.literal.try_borrow()
            && let Some((seen, Some(shape))) = memo.get(at)
            && *seen == address
        {
            return Some(*shape);
        }
        let keys = literal_keys(table)?;
        let shape = {
            let mut shapes = self.shapes.try_borrow_mut().ok()?;
            let mut shape = shapes.root();
            for (slot, name) in keys.iter().enumerate() {
                let key = named_key(name);
                shape = shapes.add(shape, &key);
                // Distinct plain names, so each lands in the next slot. Anything else is a table
                // the compiler did not make: refuse rather than write the wrong slots.
                if shapes
                    .lookup(shape, &key)
                    .map(|found| found.index() as usize)
                    != Some(slot)
                {
                    return None;
                }
            }
            if shapes.len(shape) as usize != keys.len() {
                return None;
            }
            shape
        };
        if let Ok(mut memo) = self.fast.literal.try_borrow_mut() {
            if memo.is_empty() {
                memo.resize(LITERAL_SHAPES, (0, None));
            }
            memo[at] = (address, Some(shape));
        }
        Some(shape)
    }
}

/// What the header cache knows of `handle`, whose masked header is `word`: [`PLAIN`] and
/// [`NO_INDEX_KEYS`]. Computed on a miss from the same questions `plain_array` asks.
fn header_flags(runtime: &Runtime, handle: GcRef, word: u64) -> u8 {
    let at = (word.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize & (PLAIN_HEADERS - 1);
    if let Ok(memo) = runtime.fast.plain.try_borrow()
        && let Some((seen, flags)) = memo.get(at)
        && *seen == word
        && flags & KNOWN != 0
    {
        return *flags;
    }
    // A tombstone makes a slot's presence a per-object question; a proxy is never plain.
    if word & (DELETED | EXOTIC) != 0 {
        return KNOWN;
    }
    let Some(shape) = runtime.heap.shape_of(handle) else {
        return KNOWN;
    };
    let mut flags = KNOWN;
    if [ELEMENT_RULES, NOT_EXTENSIBLE, FIXED_LENGTH, SPARSE_LENGTH]
        .into_iter()
        .all(|slot| runtime.hidden_slot(shape, slot).is_none())
    {
        flags |= PLAIN;
    }
    if super::shape_free_of_indices(runtime, shape) {
        flags |= NO_INDEX_KEYS;
    }
    if let Ok(mut memo) = runtime.fast.plain.try_borrow_mut() {
        if memo.is_empty() {
            memo.resize(PLAIN_HEADERS, (0, 0));
        }
        memo[at] = (word, flags);
    }
    flags
}

/// `plain_array`'s answer when the header cache can give it (D-476): the array and its element
/// count when `object` is an array whose shape and flags make it plain. `None` means "ask the long
/// way", not "not plain".
pub(super) fn plain_array_by_header(object: u64) -> Option<(GcRef, usize)> {
    let packed = Value::from_bits(object).as_address()?.get();
    // SAFETY: a value the program holds names a cell of this thread's heap, or none.
    let word = unsafe { raw::cache_word(packed) }?;
    // SAFETY: as above.
    let count = unsafe { raw::element_count(packed) }?;
    let handle = handle_of(object)?;
    with_runtime(|runtime| header_flags(runtime, handle, word) & PLAIN != 0)
        .then_some((handle, count))
}

/// Whether `handle`'s shape names no index-like key, answered through the header cache.
pub(super) fn free_of_index_keys(handle: GcRef) -> Option<bool> {
    let packed = handle.to_address().get();
    // SAFETY: a handle the runtime holds names a cell of this thread's heap, or none.
    let word = unsafe { raw::cache_word(packed) }?;
    Some(with_runtime(|runtime| {
        header_flags(runtime, handle, word) & NO_INDEX_KEYS != 0
    }))
}

/// `chain_free_of_indices` remembered (D-476): a chain found free of indices stays so until the
/// prototype epoch moves — every object on a chain past the receiver is a prototype, and anything
/// that could put an index on one (a property, an element, a new prototype, becoming exotic) moves
/// the epoch.
pub(super) fn chain_free_of_indices_cached(object: u64) -> bool {
    let Some(packed) = Value::from_bits(object)
        .as_address()
        .map(|address| address.get())
    else {
        return false;
    };
    // SAFETY: a value the program holds names a cell of this thread's heap, or none.
    let Some(prototype) = (unsafe { raw::prototype_word(packed) }) else {
        return false;
    };
    let epoch = PROTO_EPOCH.load(std::sync::atomic::Ordering::Relaxed);
    let known = with_runtime(|runtime| runtime.fast.chain.get() == (prototype, epoch));
    if known {
        return true;
    }
    let free = super::chain_free_of_indices(object);
    if free {
        with_runtime(|runtime| runtime.fast.chain.set((prototype, epoch)));
    }
    free
}

/// The element at `index` of `object` when it is present in its own element store — the whole of
/// `HasProperty` and `Get` for it, as `indexed_get` reads it. `None` for a hole, an index past the
/// store, or anything without one: the caller takes the general path.
#[inline]
pub(super) fn present_element(object: u64, index: usize) -> Option<u64> {
    if Value::from_bits(object).kind() != crisol_value::Kind::Object {
        return None;
    }
    let packed = Value::from_bits(object).as_address()?.get();
    // SAFETY: a value the program holds names a cell of this thread's heap, or none.
    let element = unsafe { raw::element(packed, index) }?;
    (!element.is_empty()).then(|| element.to_bits())
}

/// `{ k1: …, kN: … }` of plain data properties (D-476): a fresh ordinary object inheriting from
/// `%Object.prototype%`, already at the shape its keys end at, every slot `undefined`. Generated code
/// writes the values next — into the body itself for the first five, through
/// [`crisol_literal_fill`] past that — before anything else can see the object.
///
/// # Safety
///
/// `table` must point to `length` readable bytes of a key table the compiler interned, which live as
/// long as the program.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_create_literal(table: *const u8, length: u64) -> u64 {
    // SAFETY: the caller's promise; the table is in the program's data, never freed.
    let table: &'static [u8] =
        unsafe { std::slice::from_raw_parts(table, usize::try_from(length).unwrap_or(0)) };
    with_runtime(|runtime| {
        // Generated code writes the slots next, so a shape that did not name them would lose them:
        // the compiler only makes tables of distinct plain names, which always resolve.
        let shape = runtime
            .literal_shape(table)
            .expect("an object literal's key table names distinct plain keys");
        let count = runtime.shapes.borrow().len(shape) as usize;
        let scope = runtime.heap.scope();
        let object = scope.alloc(shape, count);
        runtime.inherit_from_object(object.handle());
        object.to_value().to_bits()
    })
}

/// Writes `count` values from `values` into slots `0..count` of a literal [`crisol_create_literal`]
/// just made (D-476). Allocates nothing, so it is no safepoint.
///
/// # Safety
///
/// `values` must point to `count` readable words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crisol_literal_fill(object: u64, values: *const u64, count: u64) {
    let Some(handle) = handle_of(object) else {
        return;
    };
    // SAFETY: the caller's promise.
    let values = unsafe { std::slice::from_raw_parts(values, usize::try_from(count).unwrap_or(0)) };
    with_runtime(|runtime| {
        for (slot, value) in values.iter().enumerate() {
            runtime.heap.set(
                handle,
                u32::try_from(slot).unwrap_or(u32::MAX),
                Value::from_bits(*value),
            );
        }
    });
}

/// The masked header to put in an element store's site before `object[key] = …` runs, when the
/// store is one generated code may make itself next time (D-476): `key` names a present element
/// of `object`, and every object with that header has its elements writable — no element rules,
/// no tombstones, not a proxy, not a typed array. Then `crisol_computed_store` itself takes the
/// element path and writes the run in place, and the inline store does nothing else.
fn element_site_word(object: u64, key: u64) -> Option<u64> {
    let index = as_index(Value::from_bits(key))?;
    present_element(object, index)?;
    let packed = Value::from_bits(object).as_address()?.get();
    // SAFETY: a value the program holds names a cell of this thread's heap, or none.
    let word = unsafe { raw::cache_word(packed) }?;
    let handle = handle_of(object)?;
    let plain = with_runtime(|runtime| header_flags(runtime, handle, word) & PLAIN != 0);
    (plain && !super::is_typed_array(object)).then_some(word)
}

/// The miss of an inline element store: the general store, then the site filled when the store
/// overwrote a present element of an object whose header allows doing that inline.
fn element_store_ic<const STRICT: bool>(
    object: u64,
    key: u64,
    value: u64,
    site: *const super::ic::Site,
) -> u64 {
    let word = element_site_word(object, key);
    let result = super::computed_store::<STRICT>(object, key, value);
    if let Some(word) = word
        && result == Value::UNDEFINED.to_bits()
        && let Some(packed) = Value::from_bits(object).as_address()
        // SAFETY: as in `element_site_word`; the store kept the header, or the site is not filled.
        && unsafe { raw::cache_word(packed.get()) } == Some(word)
    {
        // SAFETY: `site` is the record generated code passed in.
        unsafe { super::ic::fill_element(site, word) };
    }
    result
}

/// `object[key] = value` in sloppy code, from a site that overwrites present elements inline
/// (D-476).
///
/// # Safety
///
/// `site` must be null or point to an inline-cache site record of the compiled program.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_computed_store_ic(
    object: u64,
    key: u64,
    value: u64,
    site: *const super::ic::Site,
) -> u64 {
    element_store_ic::<false>(object, key, value, site)
}

/// `object[key] = value` in strict code, from a site that overwrites present elements inline
/// (D-476).
///
/// # Safety
///
/// As [`crisol_computed_store_ic`].
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_computed_store_strict_ic(
    object: u64,
    key: u64,
    value: u64,
    site: *const super::ic::Site,
) -> u64 {
    element_store_ic::<true>(object, key, value, site)
}

/// A function about to be called many times by a built-in — `map`'s callback, `sort`'s comparator
/// — with its machine code looked up once (D-476). The code a closure runs never changes, so
/// looking it up per element only repeated the same answer.
pub(super) struct Callee {
    value: u64,
    /// Null only if a realm hook answered none, which calls nothing, as before.
    code: Option<super::Native>,
}

impl Callee {
    /// `value`'s code, through the same lookup a compiled call site makes.
    pub(super) fn new(value: u64) -> Self {
        let code = super::crisol_closure_code(value);
        // SAFETY: `crisol_closure_code` answers a compiled function or a native, and every one of
        // them has exactly this signature.
        let code = (!code.is_null())
            .then(|| unsafe { std::mem::transmute::<*const u8, super::Native>(code) });
        Self { value, code }
    }

    /// Calls the function with `this` and `args`, through the uniform convention.
    ///
    /// Every call the runtime makes on the program's behalf — a callback, a getter, a trap, a bound
    /// function's target, a generator's body — so a native recursion through calls is bounded as
    /// compiled recursion is (D-435).
    #[inline]
    pub(super) fn call(&self, this_value: u64, args: &[u64]) -> u64 {
        if super::stack::exhausted() {
            return super::stack::overflow();
        }
        let Some(code) = self.code else {
            return Value::UNDEFINED.to_bits();
        };
        // The convention requires at least one readable slot even for no arguments, and nothing
        // more: a callee reads only below `argc` (or slot zero, discarded) and never writes. So
        // the caller's own slice is the vector (D-487) — copying it into a padded array first
        // was a `memset_pattern16` per callback, 12% of a comparator `sort`.
        const NONE: [u64; 1] = [Value::UNDEFINED.to_bits()];
        let slots: &[u64] = if args.is_empty() { &NONE } else { args };
        code(
            self.value,
            this_value,
            Value::UNDEFINED.to_bits(),
            args.len() as u64,
            slots.as_ptr(),
        )
    }
}

/// `Array.prototype.push` on a plain array (D-476): the values appended to its element run and the
/// new length answered, or `None` for anything the general path has to decide — not a plain array,
/// an index somewhere up its chain (a setter there receives the write), or growth past the dense
/// limit. A plain array's `length` is its element count, so `count + argc` is what `push` answers.
pub(super) fn push_plain(this_value: u64, argc: u64, argv: *const u64) -> Option<u64> {
    let (array, count) = plain_array_by_header(this_value)?;
    let added = usize::try_from(argc).ok()?;
    let total = count.checked_add(added)?;
    if total > super::DENSE_ELEMENT_LIMIT || !chain_free_of_indices_cached(this_value) {
        return None;
    }
    with_runtime(|runtime| {
        for position in 0..added {
            // SAFETY: the convention guarantees `argc` readable values at `argv`.
            let value = unsafe { super::argument(argc, argv, position) };
            runtime
                .heap
                .set_element(array, count + position, Value::from_bits(value));
        }
    });
    Some(super::index_value(total))
}

/// The slot of `prototype` in the shape of `handle`, whose masked header is `word`: remembered by
/// the word, since a shape's keys never change (adding one makes a new shape).
pub(super) fn prototype_slot(runtime: &Runtime, handle: GcRef, word: u64) -> Option<u32> {
    let at = (word.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize & (PROTOTYPE_SLOTS - 1);
    if let Ok(memo) = runtime.fast.prototype_slots.try_borrow()
        && let Some((seen, slot)) = memo.get(at)
        && *seen == word
    {
        return (*slot != NO_SLOT).then_some(*slot);
    }
    let shape = runtime.heap.shape_of(handle)?;
    let slot = runtime
        .shapes
        .try_borrow()
        .ok()?
        .lookup(shape, &named_key("prototype"))
        .map(|slot| slot.index());
    if let Ok(mut memo) = runtime.fast.prototype_slots.try_borrow_mut() {
        if memo.is_empty() {
            memo.resize(PROTOTYPE_SLOTS, (0, NO_SLOT));
        }
        memo[at] = (word, slot.unwrap_or(NO_SLOT));
    }
    slot
}

/// The receiver `new callee(…)` makes when `callee` is a compiled constructor whose `prototype` is
/// an own data property holding an object (D-476): a fresh ordinary object inheriting from it.
/// `None` sends everything else — a built-in, a proxy, a bound function, an accessor or primitive
/// `prototype` — down the general path, which this answers exactly as for the case it takes.
pub(super) fn construct_receiver(callee: u64) -> Option<u64> {
    if Value::from_bits(callee).kind() != crisol_value::Kind::Object {
        return None;
    }
    let packed = Value::from_bits(callee).as_address()?.get();
    // SAFETY: a value the program holds names a cell of this thread's heap, or none.
    let word = unsafe { raw::cache_word(packed) }?;
    // Only a compiled closure (never a proxy, a bound function or a built-in), with no tombstone
    // and no accessor anywhere among its own properties, so its `prototype` is plain data.
    if word & CLOSURE == 0 || word & (DELETED | EXOTIC | ACCESSOR) != 0 {
        return None;
    }
    if !super::is_constructor_itself(callee) {
        return None;
    }
    let handle = handle_of(callee)?;
    with_runtime(|runtime| {
        let slot = prototype_slot(runtime, handle, word)?;
        let prototype = runtime.heap.get(handle, slot)?;
        if prototype.kind() != crisol_value::Kind::Object {
            return None;
        }
        let parent = GcRef::from_address(prototype.as_address()?);
        let shape = runtime.shapes.try_borrow().ok()?.root();
        let scope = runtime.heap.scope();
        // **The prototype is rooted across the allocation** (D-486): the constructor holds it,
        // but an inlined `new` need not keep the constructor live past this call — `new F()`
        // whose `F` is never used again left `F.prototype` reachable only from this local, and a
        // collection in the allocation freed it under the receiver's feet.
        let _parent = scope.root(parent);
        let object = scope.alloc(shape, 0);
        runtime.heap.set_prototype(object.handle(), Some(parent));
        Some(object.to_value().to_bits())
    })
}

/// The own data slot `object[key]` names when `key` is a string and `object` an ordinary object
/// with the property in its shape (D-476) — the question every `o[k]` with a string `k` asked by
/// spelling `k` out, making a key of it and walking the shape. Remembered by the string's value
/// bits (a string never changes, and a freed one's bits are not reused while the generation
/// differs) and the receiver's masked header (its shape and flags). Answers what the named inline
/// cache answers for `o.k`: only for a header with no tombstone, accessor or exotic flag, and only
/// for an own property the shape has — never `length`, an index or a typed array's numeric key.
fn keyed_slot(object: u64, key: u64) -> Option<(u64, KeyedSlot)> {
    if Value::from_bits(key).kind() != crisol_value::Kind::String
        || Value::from_bits(object).kind() != crisol_value::Kind::Object
    {
        return None;
    }
    let packed = Value::from_bits(object).as_address()?.get();
    // SAFETY: a value the program holds names a cell of this thread's heap, or none.
    let word = unsafe { raw::cache_word(packed) }?;
    if word & (DELETED | ACCESSOR | EXOTIC) != 0 {
        return None;
    }
    let at = ((key ^ word.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize
        & (KEYED_SLOTS - 1);
    with_runtime(|runtime| {
        if let Ok(memo) = runtime.fast.keyed.try_borrow()
            && let Some(entry) = memo.get(at)
            && entry.key == key
            && entry.word == word
        {
            return Some((packed, *entry));
        }
        let handle = handle_of(object)?;
        // The key as the general path spells it: a string beginning with the marker U+FDD0, or
        // holding a lone surrogate, names a property under an escaped spelling (D-395).
        let name = super::key_of(Value::from_bits(key))?;
        if name.is_symbol() {
            return None;
        }
        let slot = match super::own_data(runtime, handle, name.as_str().as_bytes()) {
            Some(super::Own::Slot(slot)) => slot,
            _ => return None,
        };
        // `own_data` answers `Slot` for an accessor too; the header flag rules every one out.
        let attributes = runtime.heap.attributes_of(handle, slot);
        if attributes.accessor {
            return None;
        }
        let entry = KeyedSlot {
            key,
            word,
            slot,
            writable: attributes.writable && word & READONLY == 0,
        };
        if let Ok(mut memo) = runtime.fast.keyed.try_borrow_mut() {
            if memo.is_empty() {
                memo.resize(KEYED_SLOTS, KeyedSlot::default());
            }
            memo[at] = entry;
        }
        Some((packed, entry))
    })
}

/// `object[key]` for a string `key` naming an own data property of an ordinary object (D-476), or
/// `None` for the general path.
pub(super) fn keyed_load(object: u64, key: u64) -> Option<u64> {
    let (packed, entry) = keyed_slot(object, key)?;
    // SAFETY: `packed` names a live cell of this thread's heap — `keyed_slot` read its header.
    unsafe { raw::load_slot(packed, entry.slot) }.map(Value::to_bits)
}

/// `object[key] = value` for a string `key` naming an own writable data property of an ordinary
/// object (D-476): whether it was stored. `false` leaves the whole store to the general path.
pub(super) fn keyed_store(object: u64, key: u64, value: u64) -> bool {
    let Some((packed, entry)) = keyed_slot(object, key) else {
        return false;
    };
    // SAFETY: as in `keyed_load`; no `Heap::with_*` body is running here.
    let stored =
        entry.writable && unsafe { raw::store_slot(packed, entry.slot, Value::from_bits(value)) };
    if stored {
        // SAFETY: as above (D-480).
        unsafe { super::inline_alloc::store_barrier(packed, Value::from_bits(value)) };
    }
    stored
}

#[cfg(test)]
mod tests {
    use super::literal_keys;

    #[test]
    fn key_tables_spell_their_keys() {
        assert_eq!(literal_keys(b"1:l1:r"), Some(vec!["l", "r"]));
        assert_eq!(literal_keys(b"3:a:b2:cd"), Some(vec!["a:b", "cd"]));
        assert_eq!(literal_keys(b""), Some(vec![]));
        assert_eq!(literal_keys(b"5:ab"), None);
        assert_eq!(literal_keys(b"x:ab"), None);
    }
}

//! `Map` and `Set` storage: the hash table kept beside a backing array's entries, and the
//! one-visit paths `get`, `set`, `has`, `add` and `delete` take (D-455, D-477, D-484).
//!
//! **The table is V8's `OrderedHashTable` with the entries left where they were.** A collection's
//! entries live in its backing array (D-386) — `[key, value]` pairs for a map, keys for a set, in
//! insertion order, a deleted entry a tombstone (`EMPTY`). Once the array holds
//! [`INDEX_MIN_ENTRIES`] entries its otherwise unused byte store holds a chained hash table of
//! `capacity` slots (a power of two), little-endian `u32`s:
//!
//! - `heads[capacity]`: per bucket, the ordinal plus one of the last entry appended to that bucket,
//!   `0` for none;
//! - then per entry ordinal two words side by side, so a chain step touches one cache line: the
//!   low 32 bits of the key's hash, and the ordinal plus one of the entry appended to the same
//!   bucket before it.
//!
//! A lookup walks one bucket's chain and compares a key only where the cached hash matches, so a
//! miss costs about one load per entry in the bucket (at most one on average, since there are as
//! many buckets as slots) and no key reads. An append writes three words. A deleted entry stays on
//! its chain — its key is `EMPTY`, which matches nothing — until the table is rebuilt. When the
//! entries fill the capacity the table is rebuilt at twice it **from the cached hashes**: no key is
//! hashed again, which for string keys means no text is reread. Compaction carries the survivors'
//! hashes into the fresh array's table the same way. (An open-addressed table of `(hash, ordinal)`
//! slots was measured slower: a miss walks a probe run instead of stopping at an empty bucket.)
//!
//! The table holds numbers, not references: the collector traces nothing new and a key is kept
//! alive only by its entry. The collector never moves a cell (D-433), so an object's bits stay its
//! hash.

use crisol_gc::{GcRef, Heap};
use crisol_value::Value;

use super::{
    COMPACT_MIN_ENTRIES, Runtime, canonical_key, compact_entries, handle_of, with_runtime,
};

/// How many entries (live or tombstoned) a backing array holds before it carries a hash table
/// (D-455). Below this a lookup scans, which for a handful of entries is as fast as hashing the
/// key and costs no memory.
pub(super) const INDEX_MIN_ENTRIES: usize = 8;

/// Bytes per table word.
const WORD: usize = 4;

/// Table words per slot of capacity: a bucket head, a chain link and a cached hash.
const SLOT_WORDS: usize = 3;

/// The smallest table capacity.
const MIN_CAPACITY: usize = 16;

/// The murmur3 finalizer: spreads every input bit over every output bit, so a bucket taken from
/// the low bits of a handle, whose low bits are a slot number, still lands uniformly.
const fn mix_hash(mut bits: u64) -> u64 {
    bits ^= bits >> 33;
    bits = bits.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    bits ^= bits >> 33;
    bits = bits.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    bits ^ (bits >> 33)
}

/// A content hash of a byte run — a string's WTF-8, a BigInt's digits — eight bytes a step.
fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hash = bytes.len() as u64;
    let (words, rest) = bytes.as_chunks::<8>();
    for word in words {
        hash =
            (hash.rotate_left(5) ^ u64::from_le_bytes(*word)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    let tail = rest
        .iter()
        .rev()
        .fold(0u64, |tail, byte| (tail << 8) | u64::from(*byte));
    mix_hash(hash.rotate_left(5) ^ tail)
}

/// A BigInt's two's-complement little-endian digits with redundant sign-extension bytes dropped,
/// and zero as the empty run — one spelling per value, so equal BigInts compare and hash alike
/// however their cells were filled.
pub(super) fn bigint_digits(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 1 {
        let (last, before) = (bytes[end - 1], bytes[end - 2]);
        if (last == 0 && before & 0x80 == 0) || (last == 0xFF && before & 0x80 != 0) {
            end -= 1;
        } else {
            break;
        }
    }
    if end == 1 && bytes[0] == 0 {
        end = 0;
    }
    &bytes[..end]
}

/// The hash of a number key, consistent with SameValueZero: both zeros alike, every NaN alike.
#[inline]
fn number_hash(number: f64) -> u64 {
    let bits = if number == 0.0 {
        0
    } else if number.is_nan() {
        f64::NAN.to_bits()
    } else {
        number.to_bits()
    };
    mix_hash(bits)
}

/// The hash of a collection key, consistent with SameValueZero (D-455): a number by its value
/// (both zeros alike, every NaN alike), a string by its stored WTF-8 (D-395), a BigInt by its
/// digits, and anything else — an object, a symbol, a boolean, `undefined`, `null` — by its bits,
/// which are its identity because the collector never moves a cell (D-433).
pub(super) fn key_hash(heap: &Heap, key: Value) -> u64 {
    if let Some(number) = key.as_number() {
        return number_hash(number);
    }
    let handle = key.as_address().map(GcRef::from_address);
    match (key.kind(), handle) {
        (crisol_value::Kind::String, Some(handle)) => heap
            .with_wtf8(handle, |bytes, _| hash_bytes(bytes))
            .unwrap_or(0),
        (crisol_value::Kind::BigInt, Some(handle)) => heap
            .with_bytes(handle, |bytes| hash_bytes(bigint_digits(bytes)))
            .unwrap_or(0),
        _ => mix_hash(key.to_bits()),
    }
}

/// A key being looked up, with what SameValueZero needs of it worked out once per lookup.
pub(super) struct KeyProbe {
    wanted: Value,
    number: Option<f64>,
    /// The cell of a string or BigInt key, compared by content.
    cell: Option<GcRef>,
}

impl KeyProbe {
    pub(super) fn new(wanted: Value) -> Self {
        let cell = matches!(
            wanted.kind(),
            crisol_value::Kind::String | crisol_value::Kind::BigInt
        )
        .then(|| wanted.as_address().map(GcRef::from_address))
        .flatten();
        Self {
            wanted,
            number: wanted.as_number(),
            cell,
        }
    }

    /// The key's hash (see [`key_hash`]).
    #[inline]
    fn hash(&self, heap: &Heap) -> u64 {
        match self.number {
            Some(number) => number_hash(number),
            None if self.cell.is_none() => mix_hash(self.wanted.to_bits()),
            None => key_hash(heap, self.wanted),
        }
    }

    /// Whether `held`, an element of a backing array, is this key by SameValueZero. A tombstone
    /// (`EMPTY`) is never a number, a string, a BigInt, or any key a program can pass.
    #[inline]
    pub(super) fn matches(&self, heap: &Heap, held: Value) -> bool {
        if held == self.wanted {
            return !held.is_empty();
        }
        if let Some(wanted) = self.number {
            return held
                .as_number()
                .is_some_and(|held| held == wanted || (held.is_nan() && wanted.is_nan()));
        }
        let Some(cell) = self.cell else {
            return false;
        };
        self.matches_content(heap, cell, held)
    }

    /// [`KeyProbe::matches`] for a string or BigInt key held in another cell.
    #[inline(never)]
    fn matches_content(&self, heap: &Heap, cell: GcRef, held: Value) -> bool {
        if held.kind() != self.wanted.kind() {
            return false;
        }
        let Some(other) = held.as_address().map(GcRef::from_address) else {
            return false;
        };
        if held.kind() == crisol_value::Kind::String {
            // Compared as stored — WTF-8 and whether it is well-formed — so a lone surrogate is a
            // key of its own rather than the U+FFFD a `String` copy would make of it (D-395).
            return heap.same_string(other, cell) == Some(true);
        }
        heap.with_bytes(other, |held| {
            heap.with_bytes(cell, |wanted| bigint_digits(held) == bigint_digits(wanted))
        })
        .flatten()
            == Some(true)
    }
}

/// The slot capacity of a table's bytes, `0` for none.
#[inline]
const fn capacity_of(table: Option<&[u8]>) -> usize {
    match table {
        Some(bytes) => bytes.len() / (WORD * SLOT_WORDS),
        None => 0,
    }
}

/// Word `at` of a table.
#[inline]
fn word(table: &[u8], at: usize) -> u32 {
    let start = at * WORD;
    table
        .get(start..start + WORD)
        .and_then(|bytes| <[u8; WORD]>::try_from(bytes).ok())
        .map_or(0, u32::from_le_bytes)
}

/// Writes word `at` of a table.
#[inline]
fn put_word(table: &mut [u8], at: usize, value: u32) {
    let start = at * WORD;
    if let Some(bytes) = table
        .get_mut(start..start + WORD)
        .and_then(|bytes| <&mut [u8; WORD]>::try_from(bytes).ok())
    {
        *bytes = value.to_le_bytes();
    }
}

/// The bucket `hash` falls in, in a table of `capacity` buckets (a power of two). Only the low 32
/// bits count, so the cached hash finds the same bucket at any capacity.
#[inline]
const fn bucket_of(hash: u32, capacity: usize) -> usize {
    hash as usize & (capacity - 1)
}

/// The cached hash of entry `ordinal`, which must be below the table's capacity.
#[inline]
fn cached_hash(table: &[u8], capacity: usize, ordinal: usize) -> u32 {
    word(table, capacity + 2 * ordinal)
}

/// The chain link of entry `ordinal`: the ordinal plus one of the entry before it in its bucket.
#[inline]
fn chain_link(table: &[u8], capacity: usize, ordinal: usize) -> u32 {
    word(table, capacity + 2 * ordinal + 1)
}

/// Links entry `ordinal` with hash `hash` at the head of its bucket.
#[inline]
fn link(table: &mut [u8], capacity: usize, ordinal: usize, hash: u32) {
    let bucket = bucket_of(hash, capacity);
    let head = word(table, bucket);
    // Ordinals stay below `capacity`, which fits a `u32` (see `capacity_for`).
    #[expect(
        clippy::cast_possible_truncation,
        reason = "below the table's capacity"
    )]
    let named = ordinal as u32 + 1;
    put_word(table, capacity + 2 * ordinal, hash);
    put_word(table, capacity + 2 * ordinal + 1, head);
    put_word(table, bucket, named);
}

/// The capacity a table needs to index `entries` entries, or `None` when it would not fit `u32`
/// ordinals.
fn capacity_for(entries: usize) -> Option<usize> {
    let capacity = entries.checked_next_power_of_two()?.max(MIN_CAPACITY);
    u32::try_from(capacity).ok().map(|_| capacity)
}

/// A table indexing the first `entries` entries of `elements`, with room for at least one more.
/// The hash of entry `ordinal` is `known(ordinal)` when that answers, otherwise the key is hashed.
/// Tombstones are left out: no lookup can match them. `None` when there are too few entries to
/// want a table or too many for one.
fn build_table(
    heap: &Heap,
    elements: &[Value],
    stride: usize,
    entries: usize,
    known: impl Fn(usize) -> Option<u32>,
) -> Option<Box<[u8]>> {
    if entries < INDEX_MIN_ENTRIES {
        return None;
    }
    let capacity = capacity_for(entries + 1)?;
    let mut table = vec![0u8; capacity * WORD * SLOT_WORDS].into_boxed_slice();
    for (ordinal, entry) in elements.chunks(stride).take(entries).enumerate() {
        if entry[0].is_empty() {
            continue;
        }
        let hash = known(ordinal).unwrap_or_else(|| {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the low bits are the hash kept"
            )]
            let hash = key_hash(heap, entry[0]) as u32;
            hash
        });
        link(&mut table, capacity, ordinal, hash);
    }
    Some(table)
}

/// The cached hashes of a backing array's live entries, in order — what compaction hands the fresh
/// array's table. `None` for an array without a table.
pub(super) fn live_hashes(
    elements: &[Value],
    table: Option<&[u8]>,
    stride: usize,
) -> Option<Vec<u32>> {
    let table = table?;
    let capacity = capacity_of(Some(table));
    if capacity == 0 {
        return None;
    }
    // Every entry of an array with a table is below its capacity (the table grows before an
    // append passes it); `None` from one that is not makes the fresh table hash every key.
    elements
        .chunks(stride)
        .enumerate()
        .filter(|(_, entry)| !entry[0].is_empty())
        .map(|(ordinal, _)| (ordinal < capacity).then(|| cached_hash(table, capacity, ordinal)))
        .collect()
}

/// Gives a freshly compacted backing array a table over all its entries, if it is large enough to
/// want one, taking each entry's hash from `hashes` (the old array's, in order) where given.
pub(super) fn reindex_entries(array: GcRef, stride: usize, hashes: Option<&[u32]>) {
    with_runtime(|runtime| {
        let heap = &runtime.heap;
        let table = heap
            .with_elements(array, |elements| {
                build_table(heap, elements, stride, elements.len() / stride, |ordinal| {
                    hashes.and_then(|hashes| hashes.get(ordinal).copied())
                })
            })
            .flatten();
        heap.set_bytes(array, table);
    });
}

/// Rebuilds a backing array's table to index its first `entries` entries, reusing the hashes the
/// old table cached. For an append that filled the old one, or the first one to need a table.
fn grow_table(heap: &Heap, array: GcRef, stride: usize, entries: usize) {
    let table = heap
        .with_elements_and_bytes(array, |elements, old| {
            let capacity = capacity_of(old);
            build_table(heap, elements, stride, entries, |ordinal| {
                old.filter(|_| ordinal < capacity)
                    .map(|old| cached_hash(old, capacity, ordinal))
            })
        })
        .flatten();
    heap.set_bytes(array, table);
}

/// What an append left the table needing.
enum Indexed {
    /// Nothing more: linked, or still too small for a table.
    Done,
    /// A rebuild over this many entries.
    Grow(usize),
}

/// Links the entry just appended at `ordinal` into the table, or says the table must grow first.
fn index_new_entry(
    heap: &Heap,
    elements: &[Value],
    table: Option<&mut [u8]>,
    stride: usize,
    ordinal: usize,
    hash: Option<u64>,
) -> Indexed {
    let entries = ordinal + 1;
    let capacity = capacity_of(table.as_deref());
    let Some(table) = table.filter(|_| ordinal < capacity) else {
        return if capacity == 0 && entries < INDEX_MIN_ENTRIES {
            Indexed::Done
        } else {
            Indexed::Grow(entries)
        };
    };
    let hash = hash.unwrap_or_else(|| {
        elements.get(ordinal * stride).map_or(0, |key| {
            // `append_in` wrote a string key out before borrowing the array, so hashing it here
            // reads text and never flattens a rope inside `Heap::append_elements`.
            debug_assert!(
                key.kind() != crisol_value::Kind::String
                    || !key
                        .as_address()
                        .is_some_and(|address| heap.is_rope(GcRef::from_address(address))),
                "a rope key reached the table inside an append"
            );
            key_hash(heap, *key)
        })
    });
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the low bits are the hash kept"
    )]
    link(table, capacity, ordinal, hash as u32);
    Indexed::Done
}

/// Where `probe`'s key sits in `elements`, stepping by `stride` — never at a tombstone (D-386) —
/// and, when there is a table, the key's hash, for an append that follows.
#[inline]
fn lookup(
    heap: &Heap,
    elements: &[Value],
    table: Option<&[u8]>,
    stride: usize,
    probe: &KeyProbe,
) -> (Option<usize>, Option<u64>) {
    let capacity = capacity_of(table);
    let Some(table) = table.filter(|_| capacity > 0) else {
        let found = elements
            .iter()
            .step_by(stride)
            .position(|element| probe.matches(heap, *element))
            .map(|position| position * stride);
        return (found, None);
    };
    let hash = probe.hash(heap);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the low bits are the hash kept"
    )]
    let short = hash as u32;
    let mut link = word(table, bucket_of(short, capacity));
    while link != 0 {
        let ordinal = link as usize - 1;
        if ordinal >= capacity {
            break;
        }
        if cached_hash(table, capacity, ordinal) == short {
            let at = ordinal * stride;
            if elements
                .get(at)
                .is_some_and(|held| probe.matches(heap, *held))
            {
                return (Some(at), Some(hash));
            }
        }
        link = chain_link(table, capacity, ordinal);
    }
    (None, Some(hash))
}

/// Where `key` sits in the backing array, stepping by `stride` — never at a tombstone (D-386) —
/// and, when the array has a table, the key's hash, for an append that follows. One heap visit; a
/// string or BigInt key is compared in place, and only against entries whose cached hash matches.
pub(super) fn locate_entry(array: GcRef, stride: usize, key: u64) -> (Option<usize>, Option<u64>) {
    let wanted = Value::from_bits(key);
    if wanted.is_empty() {
        return (None, None);
    }
    let probe = KeyProbe::new(wanted);
    with_runtime(|runtime| {
        let heap = &runtime.heap;
        heap.with_elements_and_bytes(array, |elements, table| {
            lookup(heap, elements, table, stride, &probe)
        })
    })
    .unwrap_or((None, None))
}

/// Where `key` sits in the backing array (see [`locate_entry`]).
pub(super) fn find_entry(array: GcRef, stride: usize, key: u64) -> Option<usize> {
    locate_entry(array, stride, key).0
}

/// What a Map or Set method needs of its receiver, found in one visit (D-477): the collection, its
/// current backing array and that array's length, and where its size is kept.
#[derive(Clone, Copy)]
pub(super) struct CollectionView {
    pub(super) handle: GcRef,
    pub(super) array: GcRef,
    pub(super) length: usize,
    pub(super) size: u32,
}

/// [`collection_view`] inside a runtime visit.
#[inline]
fn view_in(runtime: &Runtime, this_value: u64, map: bool) -> Option<CollectionView> {
    if Value::from_bits(this_value).kind() != crisol_value::Kind::Object {
        return None;
    }
    let handle = handle_of(this_value)?;
    let heap = &runtime.heap;
    let (entries, size) = runtime.collection_slots(heap.shape_of(handle)?, map)?;
    let held = heap.get(handle, entries)?;
    if held.kind() != crisol_value::Kind::Object {
        return None;
    }
    let array = GcRef::from_address(held.as_address()?);
    // The array's length is filled in by the lookup that reads its elements anyway.
    Some(CollectionView {
        handle,
        array,
        length: 0,
        size,
    })
}

/// Adds `delta` to the size a [`CollectionView`] names, inside a runtime visit.
#[inline]
fn add_to_size_in(runtime: &Runtime, view: CollectionView, delta: f64) -> f64 {
    let count = runtime
        .heap
        .get(view.handle, view.size)
        .and_then(Value::as_number)
        .unwrap_or(0.0)
        + delta;
    runtime
        .heap
        .set(view.handle, view.size, Value::number(count));
    count
}

/// Appends a `stride`-wide entry at element `length` (the array's end) of a backing array and
/// links it into the table, grown first when the append fills it — one heap visit in the common
/// case. `hash` is the key's hash when the lookup that found it absent computed one. Allocates
/// nothing on the collector's heap.
pub(super) fn append_in(
    heap: &Heap,
    array: GcRef,
    length: usize,
    key: u64,
    value: u64,
    stride: usize,
    hash: Option<u64>,
) {
    let ordinal = length / stride;
    let pair = [Value::from_bits(key), Value::from_bits(value)];
    // A rope key is written out first (D-477): the table may hash it below, while the array's
    // cell is borrowed, and the stored key is then flat for every later rebuild.
    if hash.is_none()
        && pair[0].kind() == crisol_value::Kind::String
        && let Some(address) = pair[0].as_address()
    {
        heap.flatten(GcRef::from_address(address));
    }
    let indexed = heap.append_elements(array, &pair[..stride], |elements, table| {
        index_new_entry(heap, elements, table, stride, ordinal, hash)
    });
    if let Some(Indexed::Grow(entries)) = indexed {
        grow_table(heap, array, stride, entries);
    }
}

/// Appends an entry through a view inside a runtime visit (see [`append_in`]) and counts it.
fn append_entry_in(
    runtime: &Runtime,
    view: CollectionView,
    key: u64,
    value: u64,
    stride: usize,
    hash: Option<u64>,
) {
    append_in(
        &runtime.heap,
        view.array,
        view.length,
        key,
        value,
        stride,
        hash,
    );
    add_to_size_in(runtime, view, 1.0);
}

/// Tombstones entry `at` through a view and counts it gone, inside a runtime visit; whether the
/// array now wants compacting (tombstones outnumber live entries).
fn remove_entry_in(runtime: &Runtime, view: CollectionView, at: usize, stride: usize) -> bool {
    runtime.heap.set_element(view.array, at, Value::EMPTY);
    if stride == 2 {
        runtime.heap.set_element(view.array, at + 1, Value::EMPTY);
    }
    let live = add_to_size_in(runtime, view, -1.0);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a count this code wrote, always a non-negative whole number"
    )]
    let live = live as usize;
    let entries = view.length / stride;
    entries >= COMPACT_MIN_ENTRIES && entries - live > live
}

/// Looks `key` up in the receiver's entries in one runtime visit: `None` when the receiver is not
/// a collection of the kind asked (the caller takes its general path), else the entry's index in
/// the view's array, if present, with the view and the key's hash.
#[inline]
fn view_lookup(
    runtime: &Runtime,
    this_value: u64,
    map: bool,
    key: u64,
) -> Option<(CollectionView, Option<usize>, Option<u64>)> {
    let mut view = view_in(runtime, this_value, map)?;
    let wanted = Value::from_bits(key);
    let probe = KeyProbe::new(wanted);
    let heap = &runtime.heap;
    let stride = if map { 2 } else { 1 };
    let (length, at, hash) = heap
        .with_elements_and_bytes(view.array, |elements, table| {
            if wanted.is_empty() {
                return (elements.len(), None, None);
            }
            let (at, hash) = lookup(heap, elements, table, stride, &probe);
            (elements.len(), at, hash)
        })
        .unwrap_or((0, None, None));
    view.length = length;
    Some((view, at, hash))
}

/// `Map.prototype.get` on a map, in one runtime visit; `None` for any other receiver.
pub(super) fn map_get_fast(this_value: u64, key: u64) -> Option<u64> {
    with_runtime(|runtime| {
        let view = view_in(runtime, this_value, true)?;
        let wanted = Value::from_bits(key);
        let probe = KeyProbe::new(wanted);
        let heap = &runtime.heap;
        let found = heap
            .with_elements_and_bytes(view.array, |elements, table| {
                if wanted.is_empty() {
                    return None;
                }
                let (at, _) = lookup(heap, elements, table, 2, &probe);
                at.and_then(|at| elements.get(at + 1).copied())
            })
            .flatten();
        // A live entry's value is a program value, never the hole marker.
        Some(found.map_or(Value::UNDEFINED.to_bits(), Value::to_bits))
    })
}

/// `Map.prototype.has` / `Set.prototype.has` on a collection of that kind; `None` for any other
/// receiver.
pub(super) fn has_fast(this_value: u64, key: u64, map: bool) -> Option<bool> {
    with_runtime(|runtime| {
        view_lookup(runtime, this_value, map, key).map(|(_, at, _)| at.is_some())
    })
}

/// `Map.prototype.set` on a map: the value replaced in place for a present key (which keeps its
/// position), the entry appended otherwise. `None` for any other receiver.
pub(super) fn map_set_fast(this_value: u64, key: u64, value: u64) -> Option<()> {
    let key = canonical_key(key);
    with_runtime(|runtime| {
        let (view, at, hash) = view_lookup(runtime, this_value, true, key)?;
        match at {
            Some(at) => {
                runtime
                    .heap
                    .set_element(view.array, at + 1, Value::from_bits(value));
            }
            None => append_entry_in(runtime, view, key, value, 2, hash),
        }
        Some(())
    })
}

/// `Set.prototype.add` on a set: appended unless present. `None` for any other receiver.
pub(super) fn set_add_fast(this_value: u64, value: u64) -> Option<()> {
    let value = canonical_key(value);
    with_runtime(|runtime| {
        let (view, at, hash) = view_lookup(runtime, this_value, false, value)?;
        if at.is_none() {
            append_entry_in(runtime, view, value, value, 1, hash);
        }
        Some(())
    })
}

/// `Map.prototype.delete` / `Set.prototype.delete` on a collection of that kind: whether the key
/// was there. `None` for any other receiver.
pub(super) fn delete_fast(this_value: u64, key: u64, map: bool) -> Option<bool> {
    let stride = if map { 2 } else { 1 };
    let (view, found, compact) = with_runtime(|runtime| {
        let (view, at, _) = view_lookup(runtime, this_value, map, key)?;
        let compact = at.is_some_and(|at| remove_entry_in(runtime, view, at, stride));
        Some((view, at.is_some(), compact))
    })?;
    if compact {
        // Allocates the fresh array; the collection is rooted there.
        compact_entries(view.handle.to_value().to_bits(), view.array, stride);
    }
    Some(found)
}

/// The `Map` and `Set` methods a call site may call directly (D-484), in the order of
/// `crisol_collection_ids` and of `crisol-codegen`'s table: the owner (`true` for `Map`) and the
/// method's name.
pub const DIRECT_METHODS: [(bool, &str); 7] = [
    (true, "get"),
    (true, "set"),
    (true, "has"),
    (true, "delete"),
    (false, "add"),
    (false, "has"),
    (false, "delete"),
];

/// The index among every native of `Map.prototype[name]` (`map`) or `Set.prototype[name]`, in
/// the order [`super::flat_natives`] lays them out.
const fn collection_native_index(map: bool, name: &str) -> usize {
    let base = super::NATIVES.len()
        + super::GLOBAL_NATIVES.len()
        + super::NAMESPACE_NATIVES.len()
        + super::ANONYMOUS_NATIVES.len()
        + super::FUNCTION_NATIVES.len()
        + super::STRING_NATIVES.len()
        + super::REGEXP_NATIVES.len()
        + super::DATE_NATIVES.len()
        + super::OBJECT_NATIVES.len()
        + super::PROMISE_NATIVES.len();
    let (table, base) = if map {
        (super::MAP_NATIVES, base)
    } else {
        (super::SET_NATIVES, base + super::MAP_NATIVES.len())
    };
    let mut at = 0;
    while at < table.len() {
        if super::same_text(table[at].0, name) {
            return base + at;
        }
        at += 1;
    }
    panic!("not a Map or Set method");
}

/// The internal-0 word of each method in `DIRECT_METHODS` (D-484): a call whose callee carries
/// it runs that built-in — whichever object holds it, in whichever realm — so generated code
/// compares the callee's word against this table and, on a match, calls the method's entry
/// (`crisol_map_get` and the rest) with the receiver and arguments in registers, skipping the
/// arguments array and `crisol_closure_code`.
#[unsafe(export_name = "crisol_collection_ids")]
pub static COLLECTION_IDS: [u64; 7] = {
    let mut ids = [0; 7];
    let mut at = 0;
    while at < DIRECT_METHODS.len() {
        let (map, name) = DIRECT_METHODS[at];
        #[expect(clippy::cast_precision_loss, reason = "a few hundred natives")]
        let encoded = -(collection_native_index(map, name) as f64 + 1.0);
        ids[at] = encoded.to_bits();
        at += 1;
    }
    ids
};

/// Calls `native` the uniform way, for a receiver the one-visit path does not serve: the brand
/// check, a subclass instance's general path, the error.
fn call_native(native: super::Native, this_value: u64, args: &[u64]) -> u64 {
    let undefined = Value::UNDEFINED.to_bits();
    native(
        undefined,
        this_value,
        undefined,
        args.len() as u64,
        args.as_ptr(),
    )
}

/// `Map.prototype.get`, called directly (D-484).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_map_get(this_value: u64, key: u64) -> u64 {
    map_get_fast(this_value, key).unwrap_or_else(|| call_native(super::map_get, this_value, &[key]))
}

/// `Map.prototype.set`, called directly (D-484).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_map_set(this_value: u64, key: u64, value: u64) -> u64 {
    match map_set_fast(this_value, key, value) {
        Some(()) => this_value,
        None => call_native(super::map_set, this_value, &[key, value]),
    }
}

/// `Map.prototype.has`, called directly (D-484).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_map_has(this_value: u64, key: u64) -> u64 {
    has_fast(this_value, key, true).map_or_else(
        || call_native(super::map_has, this_value, &[key]),
        |found| super::boolean(found).to_bits(),
    )
}

/// `Map.prototype.delete`, called directly (D-484).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_map_delete(this_value: u64, key: u64) -> u64 {
    delete_fast(this_value, key, true).map_or_else(
        || call_native(super::map_delete, this_value, &[key]),
        |found| super::boolean(found).to_bits(),
    )
}

/// `Set.prototype.add`, called directly (D-484).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_set_add(this_value: u64, value: u64) -> u64 {
    match set_add_fast(this_value, value) {
        Some(()) => this_value,
        None => call_native(super::set_add, this_value, &[value]),
    }
}

/// `Set.prototype.has`, called directly (D-484).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_set_has(this_value: u64, value: u64) -> u64 {
    has_fast(this_value, value, false).map_or_else(
        || call_native(super::set_has, this_value, &[value]),
        |found| super::boolean(found).to_bits(),
    )
}

/// `Set.prototype.delete`, called directly (D-484).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_set_delete(this_value: u64, value: u64) -> u64 {
    delete_fast(this_value, value, false).map_or_else(
        || call_native(super::set_delete, this_value, &[value]),
        |found| super::boolean(found).to_bits(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_direct_ids_name_the_methods_they_call() {
        let natives = super::super::flat_natives();
        let expected: [super::super::Native; 7] = [
            super::super::map_get,
            super::super::map_set,
            super::super::map_has,
            super::super::map_delete,
            super::super::set_add,
            super::super::set_has,
            super::super::set_delete,
        ];
        for (id, native) in super::COLLECTION_IDS.iter().zip(expected) {
            let index = -f64::from_bits(*id) - 1.0;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "test"
            )]
            let index = index as usize;
            assert!(std::ptr::fn_addr_eq(natives[index], native));
        }
    }
}

//! Inline caches for named property loads and stores (D-463).
//!
//! Generated code gives every `o.x` and `o.x = v` a site record in its data and checks the first
//! two words itself: the receiver's masked header against `own`, then a load or store at `offset`
//! bytes into the cell — no call at all. Everything else reaches here, through
//! [`crisol_property_load_ic`] and the two store entry points, which check the site's other
//! channel — an own slot past the body, a property on the prototype chain, or the transition that
//! adds a property — without looking up the thread's runtime, and only on a miss take the general
//! path and fill the site from what it found.
//!
//! **A site only ever describes what the runtime's own fast paths decide (D-443).** It is filled
//! from [`own_data`]'s answer and the same attribute tests the general load and store make, and a
//! hit requires the receiver's header — shape, and the flags summarising deletion, accessors,
//! read-only slots and exotic objects — to equal the one seen when it was filled. For the chain,
//! the receiver's prototype and the process-wide prototype epoch must also be unchanged, and the
//! epoch moves whenever an object serving as a prototype changes in a way a lookup could see.

use crisol_gc::GcRef;
use crisol_gc::cell::{
    ACCESSOR, CLOSURE, DELETED, EXOTIC, GETTER_GIVE_UP, IC_CHAIN_OFFSET, IC_SITE_BYTES,
    PROTO_EPOCH, READONLY, WATCH_EPOCH, raw,
};
use crisol_value::{Address, ShapeId, Value};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    Own, PROTOTYPE_CHAIN_LIMIT, SPARSE_LENGTH, call_value, chain_lacks, crisol_property_load,
    is_callable, multi_realm, named_key, own_data, property_store, reflection, with_runtime,
};

/// An entry holds nothing.
const NONE: u32 = 0;
/// An own data property of the receiver, in the slot named — one the generated-code channel does
/// not describe: past the body, or a second (third, fourth) receiver shape at the site.
const OWN: u32 = 1;
/// A data property of an object up the prototype chain.
const CHAIN: u32 = 2;
/// A store that adds the property: the transition to take.
const ADD: u32 = 3;
/// `length` of an object with an element store and no recorded sparse length: its element count.
const LENGTH: u32 = 4;
/// An accessor up the prototype chain: call its getter with the receiver (D-470).
const GETTER: u32 = 5;

/// How many receiver shapes a site's runtime channel remembers (D-470).
const WAYS: usize = 4;

/// One remembered receiver shape and what to do for it. Every field is atomic; the site's sequence
/// lock makes a set of them consistent.
#[repr(C)]
#[derive(Debug)]
struct Entry {
    expect: AtomicU64,
    kind_slot: AtomicU64,
    prototype: AtomicU64,
    holder: AtomicU64,
    epoch: AtomicU64,
    shape: AtomicU64,
}

/// One site's record (D-463, D-469, D-470). The first word is generated code's: the masked header
/// of a receiver whose property is in a body slot, with that slot's byte offset in the top sixteen
/// bits (zero: none). One word, so a thread never reads one fill's header with another's offset.
///
/// **Shared by every thread running the code**, so every field is atomic. Which runtime filled it
/// is in the shapes themselves — no two live runtimes share a shape number (D-469) — so a fill
/// from another thread simply never matches. The rest is the runtime channel: up to [`WAYS`]
/// entries, one per receiver header (D-470), published under a sequence lock — `seq` is odd while
/// one writer fills an entry, and a reader that sees it move discards what it read.
#[repr(C)]
#[derive(Debug)]
pub struct Site {
    own: AtomicU64,
    seq: AtomicU64,
    /// [`REGISTERED`], and in the bits above it the next entry to replace when all are in use.
    meta: AtomicU64,
    entries: [Entry; WAYS],
    /// The chain record generated code reads (D-476): see `crisol_gc::cell::IC_CHAIN_OFFSET`.
    chain: [AtomicU64; 5],
}

/// One entry, read out of a [`Site`] consistently.
#[derive(Clone, Copy, Debug, Default)]
struct Channel {
    /// The masked header the entry describes.
    expect: u64,
    /// One of the constants above.
    kind: u32,
    /// The property's slot: the receiver's (`OWN`, `ADD`) or the holder's (`CHAIN`).
    slot: u32,
    /// The receiver's prototype word when the site was filled (`CHAIN`, `ADD`).
    prototype: u64,
    /// The object holding the property (`CHAIN`), packed.
    holder: u64,
    /// The prototype epoch when the site was filled (`CHAIN`, `ADD`).
    epoch: u64,
    /// The shape the receiver moves to (`ADD`).
    shape: u64,
}

impl Channel {
    /// Whether the entry describes the receiver's prototype chain, and so holds only for the
    /// prototype it was filled with.
    const fn reads_chain(&self) -> bool {
        matches!(self.kind, CHAIN | GETTER | ADD)
    }
}

/// Set in a site's `meta` once its address is in [`SITES`].
const REGISTERED: u64 = 1;

/// Every site the runtime has filled, by address (D-469): what [`forget_all`] clears when a dropped
/// runtime's shape numbers are handed to a new one. A site is added the first time it is filled,
/// so a program pays one lock per site, not per miss.
static SITES: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// Empties every filled site: both channels, as a miss would find them (D-469).
///
/// Called when a runtime starts with recycled shape numbers, before it has made any object. Other
/// runtimes may be using the sites meanwhile; they lose only what they cached.
pub(super) fn forget_all() {
    let Ok(sites) = SITES.lock() else {
        return;
    };
    for address in sites.iter() {
        // SAFETY: an address `register` recorded: a site record in a program's data or in code the
        // run-time compiler made, neither of which is ever freed; every access is atomic.
        let site = unsafe { &*std::ptr::with_exposed_provenance::<Site>(*address) };
        site.clear();
    }
}

/// Fills an element store's site (D-476), whose only word generated code reads is the first: the
/// masked header of receivers whose present elements may be overwritten in place. Registered first,
/// so [`forget_all`] clears it once the header's shape number is handed to another runtime.
///
/// # Safety
///
/// `site` must be null or point to a site record generated code passed in.
pub(super) unsafe fn fill_element(site: *const Site, word: u64) {
    // SAFETY: the caller's contract.
    let Some(site) = (unsafe { site.as_ref() }) else {
        return;
    };
    site.register();
    site.own.store(word, Ordering::Relaxed);
}

impl Site {
    /// Records this site in [`SITES`] the first time it is filled.
    fn register(&self) {
        if self.meta.load(Ordering::Relaxed) & REGISTERED != 0 {
            return;
        }
        if let Ok(mut sites) = SITES.lock()
            && self.meta.fetch_or(REGISTERED, Ordering::Relaxed) & REGISTERED == 0
        {
            sites.push(std::ptr::from_ref(self).expose_provenance());
        }
    }

    /// Takes the sequence lock: `seq` from even to odd. `None` when another writer holds it and
    /// `wait` is false.
    fn lock(&self, wait: bool) -> Option<u64> {
        loop {
            let before = self.seq.load(Ordering::Relaxed);
            if before & 1 == 0
                && self
                    .seq
                    .compare_exchange(before, before + 1, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
            {
                // The writes that follow must not become visible before the odd mark.
                std::sync::atomic::fence(Ordering::Release);
                return Some(before);
            }
            if !wait {
                return None;
            }
            std::hint::spin_loop();
        }
    }

    /// Empties both channels, waiting out a writer midway rather than skipping as `publish` does.
    fn clear(&self) {
        self.own.store(0, Ordering::Relaxed);
        self.chain[0].store(0, Ordering::Relaxed);
        let Some(before) = self.lock(true) else {
            return;
        };
        for entry in &self.entries {
            entry.kind_slot.store(0, Ordering::Relaxed);
            entry.expect.store(0, Ordering::Relaxed);
        }
        self.seq.store(before + 2, Ordering::Release);
    }

    /// Fills the chain record generated code reads (D-476) — only while this is the one runtime
    /// the process has made, so the five words are never read while another thread writes them.
    /// The receiver's header goes last: until it is written no receiver matches.
    fn set_chain(&self, word: u64, prototype: u64, epoch: u64, holder: u64, holder_word: u64) {
        if !super::sole_runtime() {
            return;
        }
        self.register();
        self.chain[0].store(0, Ordering::Relaxed);
        self.chain[1].store(prototype, Ordering::Relaxed);
        self.chain[2].store(epoch, Ordering::Relaxed);
        self.chain[3].store(holder, Ordering::Relaxed);
        self.chain[4].store(holder_word, Ordering::Relaxed);
        self.chain[0].store(word, Ordering::Relaxed);
    }

    /// The generated-code channel's word: the header it expects, or zero.
    fn own_word(&self) -> u64 {
        self.own.load(Ordering::Relaxed) & 0xFFFF_FFFF_FFFF
    }

    /// Records an own body-slot hit for generated code.
    fn set_own(&self, word: u64, offset: u32) {
        self.register();
        self.own
            .store(word | u64::from(offset) << 48, Ordering::Relaxed);
    }

    /// The entry for a receiver whose masked header is `word` and whose prototype word is
    /// `prototype`, if there is one and no writer is midway.
    ///
    /// **An entry that depends on the chain also matches on the prototype** (D-476): instances of
    /// `Rect` and of `Square extends Rect` built by the same constructor share a header but not a
    /// prototype, and keyed by the header alone their `area` entries replaced each other on every
    /// call of a polymorphic `this.area()`. Own and `length` entries do not look at the chain.
    ///
    /// A sequence-lock read: `seq` with acquire, the entry's fields, an acquire fence, `seq` again
    /// — so on a weakly ordered CPU (aarch64) it either sees one whole fill or discards what it read.
    fn channel(&self, word: u64, prototype: u64) -> Option<Channel> {
        let before = self.seq.load(Ordering::Acquire);
        if before & 1 != 0 {
            return None;
        }
        let channel = self.entries.iter().find_map(|entry| {
            if entry.expect.load(Ordering::Relaxed) != word {
                return None;
            }
            let kind_slot = entry.kind_slot.load(Ordering::Relaxed);
            let channel = Channel {
                expect: word,
                kind: (kind_slot & 0xFFFF) as u32,
                slot: (kind_slot >> 32) as u32,
                prototype: entry.prototype.load(Ordering::Relaxed),
                holder: entry.holder.load(Ordering::Relaxed),
                epoch: entry.epoch.load(Ordering::Relaxed),
                shape: entry.shape.load(Ordering::Relaxed),
            };
            (!channel.reads_chain() || channel.prototype == prototype).then_some(channel)
        })?;
        std::sync::atomic::fence(Ordering::Acquire);
        (channel.kind != NONE && self.seq.load(Ordering::Relaxed) == before).then_some(channel)
    }

    /// Publishes `channel` into the entry for its header — or an empty one, or the next in turn
    /// when all are in use — unless another thread is publishing into this site right now.
    fn publish(&self, channel: Channel) {
        self.register();
        let Some(before) = self.lock(false) else {
            return;
        };
        // The entry for the same receiver header — and, for a chain entry, the same prototype.
        let way = self
            .entries
            .iter()
            .position(|entry| {
                entry.expect.load(Ordering::Relaxed) == channel.expect
                    && (!channel.reads_chain()
                        || entry.prototype.load(Ordering::Relaxed) == channel.prototype)
            })
            .or_else(|| {
                self.entries
                    .iter()
                    .position(|entry| entry.kind_slot.load(Ordering::Relaxed) & 0xFFFF == 0)
            })
            .unwrap_or_else(|| {
                let meta = self.meta.fetch_add(2, Ordering::Relaxed);
                (meta >> 1) as usize % WAYS
            });
        let entry = &self.entries[way];
        entry.expect.store(channel.expect, Ordering::Relaxed);
        entry.kind_slot.store(
            u64::from(channel.kind) | u64::from(channel.slot) << 32,
            Ordering::Relaxed,
        );
        entry.prototype.store(channel.prototype, Ordering::Relaxed);
        entry.holder.store(channel.holder, Ordering::Relaxed);
        entry.epoch.store(channel.epoch, Ordering::Relaxed);
        entry.shape.store(channel.shape, Ordering::Relaxed);
        self.seq.store(before + 2, Ordering::Release);
    }

    /// Records an own data property in `slot` (byte `offset` when it is in the body) for a receiver
    /// whose header is `word`: in the generated-code channel when that is free or already this
    /// receiver's, else as a runtime entry (D-470).
    fn record_own(&self, word: u64, slot: u32, offset: Option<u32>) {
        let current = self.own_word();
        match offset {
            Some(offset) if current == 0 || current == word => self.set_own(word, offset),
            // The body offset rides in the entry's last word, which generated code reads for a
            // receiver its own word does not describe (D-486).
            _ => self.publish(Channel {
                expect: word,
                kind: OWN,
                slot,
                shape: offset.map_or(0, u64::from),
                ..Channel::default()
            }),
        }
    }
}

const _: () = assert!(size_of::<Site>() == IC_SITE_BYTES);
const _: () = assert!(std::mem::offset_of!(Site, entries) == crisol_gc::cell::IC_ENTRIES_OFFSET);
const _: () = assert!(size_of::<Entry>() == crisol_gc::cell::IC_ENTRY_BYTES);
const _: () = assert!(std::mem::offset_of!(Site, seq) == crisol_gc::cell::IC_SEQUENCE_OFFSET);
const _: () = assert!(WAYS == crisol_gc::cell::IC_WAYS);
const _: () = assert!(std::mem::offset_of!(Entry, shape) == crisol_gc::cell::IC_ENTRY_PLACE_OFFSET);
const _: () = assert!(OWN as u64 == crisol_gc::cell::IC_KIND_OWN);
const _: () = assert!(CHAIN as u64 == crisol_gc::cell::IC_KIND_CHAIN);
const _: () = assert!(std::mem::offset_of!(Site, chain) == IC_CHAIN_OFFSET);

/// Fills a store site's add record, which generated code reads to add the property inline
/// (D-480, `crisol-codegen`'s `add_store`), after the runtime added property `slot` to the receiver
/// `handle` whose masked header was `word` — when the transition was one generated code can
/// repeat: only the shape and the body's slot count changed, the new slot is the next body word,
/// the receiver is no prototype (whose change would have moved the epoch), and nothing unusual is
/// flagged before or after. The record has the chain record's layout and the same gate.
fn record_add(
    site: &Site,
    heap: &crisol_gc::Heap,
    handle: GcRef,
    word: u64,
    slot: u32,
    prototype: u64,
    epoch: u64,
) {
    const UNUSUAL: u64 =
        crisol_gc::cell::PROTO | crisol_gc::cell::TEXT | DELETED | ACCESSOR | READONLY | EXOTIC;
    /// What a plain transition changes: the shape and the body's slot count.
    const MOVES: u64 = crisol_gc::cell::SHAPE_MASK | 0b111 << 44;
    let (Some(after), Some(offset)) = (
        heap.cache_word(handle),
        heap.inline_slot_offset(handle, slot),
    ) else {
        return;
    };
    if word & UNUSUAL != 0 || after & UNUSUAL != 0 || (word ^ after) & !MOVES != 0 {
        return;
    }
    site.set_chain(word, prototype, epoch, after, u64::from(offset));
}

/// The packed handle of an object-tagged value.
#[inline]
fn object_handle(object: u64) -> Option<u64> {
    let value = Value::from_bits(object);
    if value.kind() != crisol_value::Kind::Object {
        return None;
    }
    value.as_address().map(Address::get)
}

/// The packed handle of a load's receiver that the runtime channel may describe: an object, or a
/// primitive string while there is one realm (D-474).
///
/// A string is a cell whose prototype word is `%String.prototype%`. Its header does **not** set it
/// apart from every object: a flat string's carries `TEXT`, but a rope (D-477: `TEXT` clear, two
/// internals) or a lone-surrogate string (`TEXT` clear, text in the byte store) has the root shape
/// and flags an object can have too. What makes a shared entry sound is the keys:
///
/// * A string's only own properties are `length` and its indices. [`fill_load`] records nothing for
///   either: `length` only as `LENGTH` (an element store, which no string has, so `load_hit` misses)
///   or as a function's own slot (the header's `CLOSURE`, which no string has), and an index never
///   (`own_data` refuses keys starting with a digit, and `length`).
/// * So any entry a string can hit is for a key it lacks. An `OWN` entry's header names a shape
///   holding that key, never the root shape a string has. A `CHAIN` or `GETTER` entry says "not own;
///   found on the chain starting at this prototype word" — and for a string that is exactly the
///   general load: the walk from its prototype, a getter called with the primitive as receiver.
///
/// Generated code's inline paths keep to the same split: `s.length` on a primitive reads the cell's
/// lengths word (or misses), and only other keys reach the chain record. With several realms a
/// primitive's prototype is the current realm's, not the cell's, so strings keep the general path.
#[inline]
fn load_receiver(object: u64) -> Option<u64> {
    let value = Value::from_bits(object);
    match value.kind() {
        crisol_value::Kind::Object => value.as_address().map(Address::get),
        crisol_value::Kind::String if !multi_realm() => value.as_address().map(Address::get),
        _ => None,
    }
}

/// What the runtime channel answers for a load, if it describes this receiver.
///
/// # Safety
///
/// `packed` names an object of this thread's heap.
#[inline]
unsafe fn load_hit(site: &Channel, packed: u64) -> Option<Value> {
    // SAFETY: the caller's promise, for each raw read.
    unsafe {
        match site.kind {
            OWN => raw::load_slot(packed, site.slot),
            LENGTH => {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "an element store this long cannot be allocated"
                )]
                let length = raw::element_count(packed)? as f64;
                Some(Value::number(length))
            }
            CHAIN => {
                if raw::prototype_word(packed)? != site.prototype
                    || PROTO_EPOCH.load(Ordering::Relaxed) != site.epoch
                {
                    return None;
                }
                // The receiver's chain is the one the site saw, so the holder is still on it and
                // live. Read now, so a write to the holder's slot needs no epoch.
                raw::load_slot(site.holder, site.slot)
            }
            _ => None,
        }
    }
}

/// Calls the getter a `GETTER` entry describes, if the receiver's chain is still the one it saw
/// (D-470): what the general load does once it has walked to the accessor, without the walk.
/// `None` sends the load the general way — the reflection hook is linked (it answers some getters
/// itself), or the pair holds no callable getter.
fn getter_hit(site: &Channel, packed: u64, object: u64) -> Option<u64> {
    // SAFETY: `packed` names an object of this thread's heap; the holder is on its chain, which the
    // prototype word and the epoch say is unchanged.
    let getter = unsafe {
        if raw::prototype_word(packed)? != site.prototype
            || PROTO_EPOCH.load(Ordering::Relaxed) != site.epoch
        {
            return None;
        }
        let pair = raw::load_slot(site.holder, site.slot)?;
        raw::element(pair.as_address()?.get(), 0)?
    };
    if reflection::hook(reflection::ANSWER).is_some() || !is_callable(getter.to_bits()) {
        return None;
    }
    Some(call_value(getter.to_bits(), object, &[]))
}

/// `object.key`, through `site` (D-463): what generated code calls when its own check missed.
///
/// # Safety
///
/// `key` must point to `length` readable bytes of UTF-8, and `site` to this site's record.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_property_load_ic(
    object: u64,
    key: *const u8,
    length: u64,
    site: *mut Site,
) -> u64 {
    // SAFETY: generated code passes the record it reserved for this site, which lives as long as
    // the program; every access to it is atomic.
    let site = unsafe { &*site };
    let receiver = load_receiver(object);
    if let Some(packed) = receiver
        // SAFETY: an object or string value in a compiled frame names a cell of this thread's heap.
        && let Some(word) = unsafe { raw::cache_word(packed) }
        // SAFETY: as above.
        && let Some(prototype) = unsafe { raw::prototype_word(packed) }
        && let Some(channel) = site.channel(word, prototype)
    {
        if channel.kind == GETTER {
            if let Some(result) = getter_hit(&channel, packed, object) {
                return result;
            }
        // SAFETY: as above.
        } else if let Some(value) = unsafe { load_hit(&channel, packed) } {
            return value.to_bits();
        }
    }
    // A string's `length`, the one property of a primitive a hot loop reads (D-470): the general
    // path spells the key out, looks for proxies and realms first, and borrows the runtime.
    if length == 6
        && !key.is_null()
        // SAFETY: the caller promises `length` readable bytes at `key`.
        && unsafe { std::slice::from_raw_parts(key, 6) } == b"length"
        && Value::from_bits(object).kind() == crisol_value::Kind::String
        && let Some(address) = Value::from_bits(object).as_address()
        // SAFETY: a string value in a compiled frame names a cell of this thread's heap.
        && let Some(units) = unsafe { raw::string_length(address.get()) }
    {
        #[expect(
            clippy::cast_precision_loss,
            reason = "a string this long cannot be allocated"
        )]
        return Value::number(units as f64).to_bits();
    }
    // SAFETY: forwarded unchanged.
    let result = unsafe { crisol_property_load(object, key, length) };
    if let Some(packed) = receiver
        && !Value::from_bits(result).is_exception()
        && let Ok(width) = usize::try_from(length)
        && !key.is_null()
    {
        // SAFETY: the caller promises `length` readable bytes at `key`.
        let bytes = unsafe { std::slice::from_raw_parts(key, width) };
        fill_load(site, packed, bytes);
    }
    result
}

/// Records in `site` where a load of `bytes` from `packed` finds its value, when that is a data
/// property the runtime's fast path would have read.
fn fill_load(site: &Site, packed: u64, bytes: &[u8]) {
    let Some(handle) = Address::new(packed).map(GcRef::from_address) else {
        return;
    };
    with_runtime(|runtime| {
        let heap = &runtime.heap;
        let Some(word) = heap.cache_word(handle) else {
            return;
        };
        // An object with an element store answers `length` from it, before anything else the
        // general load asks (D-470): cached while its shape records no sparse length.
        if bytes == b"length" {
            if word & EXOTIC == 0
                && heap.element_count(handle).is_some()
                && let Some(shape) = heap.shape_of(handle)
                && runtime
                    .shapes
                    .try_borrow()
                    .is_ok_and(|shapes| shapes.lookup(shape, &SPARSE_LENGTH.key()).is_none())
            {
                site.publish(Channel {
                    expect: word,
                    kind: LENGTH,
                    ..Channel::default()
                });
                // Generated code reads a `length` site's own word as this entry (D-476): the
                // header alone, the count read from the element store it checks is there.
                let current = site.own_word();
                if current == 0 || current == word {
                    site.set_own(word, 0);
                }
            } else if word & CLOSURE != 0
                && word & (DELETED | ACCESSOR | EXOTIC) == 0
                && heap.element_count(handle).is_none()
                && let Some(shape) = heap.shape_of(handle)
                && let Ok(shapes) = runtime.shapes.try_borrow()
                && let Some(slot) = shapes.lookup(shape, &named_key("length"))
            {
                // A function's `length` is a plain own data property in a slot of its shape
                // (D-478), read like any other: the site's own check answers it inline.
                let slot = slot.index();
                drop(shapes);
                site.record_own(word, slot, heap.inline_slot_offset(handle, slot));
            }
            return;
        }
        match own_data(runtime, handle, bytes) {
            Some(Own::Slot(slot)) => {
                if word & (DELETED | ACCESSOR | EXOTIC) != 0 {
                    return;
                }
                site.record_own(word, slot, heap.inline_slot_offset(handle, slot));
            }
            Some(Own::Absent { .. }) => {
                if word & EXOTIC != 0 {
                    return;
                }
                let Some(first) = heap.prototype_of(handle) else {
                    return;
                };
                let mut current = Some(first);
                for _ in 0..PROTOTYPE_CHAIN_LIMIT {
                    let Some(object) = current else {
                        return;
                    };
                    match own_data(runtime, object, bytes) {
                        Some(Own::Absent { .. }) => current = heap.prototype_of(object),
                        Some(Own::Slot(slot)) => {
                            let kind = if heap.attributes_of(object, slot).accessor {
                                GETTER
                            } else {
                                CHAIN
                            };
                            let epoch = PROTO_EPOCH.load(Ordering::Relaxed);
                            // Where the holder keeps the property, for generated code (D-486): a
                            // data property in the body of a prototype with no tombstone, whose
                            // slot stays put while the epoch does — the terms of the chain record
                            // below.
                            let holder_word = heap.cache_word(object);
                            let place = if kind == CHAIN
                                && let Some(holder_word) = holder_word
                                && holder_word & (DELETED | EXOTIC) == 0
                                && holder_word & crisol_gc::cell::PROTO != 0
                                && let Some(offset) = heap.inline_slot_offset(object, slot)
                                && let Some(address) = crisol_gc::cell::cell_address_of(object)
                            {
                                address as u64 + u64::from(offset)
                            } else {
                                0
                            };
                            site.publish(Channel {
                                expect: word,
                                kind,
                                slot,
                                prototype: first.to_address().get(),
                                holder: object.to_address().get(),
                                epoch,
                                shape: place,
                            });
                            // A data property in the holder's body is generated code's to read
                            // (D-476): the holder's header and the slot's offset, its address, and
                            // the chain it was found through.
                            //
                            // An accessor elsewhere on the holder does not matter (D-484):
                            // `Map.prototype` has `size`, and every `m.get` took the runtime
                            // channel for it. This slot is a data property now, and it stops
                            // being one only through `set_attributes`, which moves the epoch the
                            // record checks — the holder is a prototype, so it carries `PROTO`.
                            if kind == CHAIN
                                && site.chain[0].load(Ordering::Relaxed) == 0
                                && let Some(offset) = heap.inline_slot_offset(object, slot)
                                && let Some(holder_word) = heap.cache_word(object)
                                && holder_word & (DELETED | EXOTIC) == 0
                                && holder_word & crisol_gc::cell::PROTO != 0
                                && let Some(address) = crisol_gc::cell::cell_address_of(object)
                            {
                                site.set_chain(
                                    word,
                                    first.to_address().get(),
                                    epoch,
                                    address as u64,
                                    holder_word | u64::from(offset) << 48,
                                );
                            }
                            return;
                        }
                        None => return,
                    }
                }
            }
            None => {}
        }
    });
}

/// The getter a load of `object.key` would call, for an inlined getter (D-486): when `object` is
/// an ordinary object without the property and the first object up its chain to have it holds an
/// accessor there, the pair's getter — and the site's chain record filled so generated code reads
/// it with no call next time, on the terms a `CHAIN` record holds a data property on (the
/// receiver's header, its prototype word, the epoch, the holder's header and the slot's offset).
/// Anything else answers `undefined`, which no inline guard accepts, so the load is made as
/// written. Walks the chain the way a load site's fill does: no proxy trap, no getter, nothing
/// user code could observe, and no allocation.
///
/// # Safety
///
/// As for [`crisol_property_load_ic`].
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_getter_of_ic(
    object: u64,
    key: *const u8,
    length: u64,
    site: *mut Site,
) -> u64 {
    let undefined = Value::UNDEFINED.to_bits();
    // SAFETY: the caller's promise: the site's record, or null.
    let Some(site) = (unsafe { site.as_ref() }) else {
        return undefined;
    };
    // SAFETY: forwarded unchanged.
    let found = unsafe { find_getter(object, key, length, site) };
    // A site keeps a count of calls that found no getter (a primitive receiver, an own property, a
    // data property, a proxy …) in its first word, which a getter site does not otherwise use;
    // one that found a getter starts it again. Generated code stops calling at
    // [`GETTER_GIVE_UP`], and then asks once in every `GETTER_RETRY` loads (D-486).
    if let Some(getter) = found {
        site.own.store(0, Ordering::Relaxed);
        return getter;
    }
    let misses = site.own.load(Ordering::Relaxed);
    if misses < GETTER_GIVE_UP {
        site.own.store(misses + 1, Ordering::Relaxed);
    }
    undefined
}

/// [`crisol_getter_of_ic`]'s search: the getter, recording it in `site`'s chain record when the
/// holder keeps it in its body.
///
/// # Safety
///
/// `key` must point to `length` readable bytes when it is not null.
unsafe fn find_getter(object: u64, key: *const u8, length: u64, site: &Site) -> Option<u64> {
    let (packed, width) = (object_handle(object)?, usize::try_from(length).ok()?);
    // The reflection hook answers some getters itself (see `getter_hit`).
    if key.is_null() || reflection::hook(reflection::ANSWER).is_some() {
        return None;
    }
    // SAFETY: the caller promises `length` readable bytes at `key`.
    let bytes = unsafe { std::slice::from_raw_parts(key, width) };
    let handle = Address::new(packed).map(GcRef::from_address)?;
    with_runtime(|runtime| {
        let heap = &runtime.heap;
        let word = heap.cache_word(handle)?;
        if word & EXOTIC != 0 || !matches!(own_data(runtime, handle, bytes)?, Own::Absent { .. }) {
            return None;
        }
        let first = heap.prototype_of(handle)?;
        let mut current = first;
        for _ in 0..PROTOTYPE_CHAIN_LIMIT {
            match own_data(runtime, current, bytes)? {
                Own::Absent { .. } => current = heap.prototype_of(current)?,
                Own::Slot(slot) => {
                    let holder_word = heap.cache_word(current)?;
                    if !heap.attributes_of(current, slot).accessor
                        || holder_word & (DELETED | EXOTIC) != 0
                        || holder_word & crisol_gc::cell::PROTO == 0
                    {
                        return None;
                    }
                    let pair = heap.get(current, slot)?.as_address()?.get();
                    // SAFETY: an accessor's pair, a cell of this thread's heap.
                    let getter = unsafe { raw::element(pair, 0) }?;
                    if let Some(offset) = heap.inline_slot_offset(current, slot)
                        && let Some(address) = crisol_gc::cell::cell_address_of(current)
                    {
                        site.set_chain(
                            word,
                            first.to_address().get(),
                            PROTO_EPOCH.load(Ordering::Relaxed),
                            address as u64,
                            holder_word | u64::from(offset) << 48,
                        );
                    }
                    return Some(getter.to_bits());
                }
            }
        }
        None
    })
}

/// `object.key = value` in sloppy code, through `site` (D-463).
///
/// # Safety
///
/// As for [`crisol_property_load_ic`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crisol_property_store_ic(
    object: u64,
    key: *const u8,
    length: u64,
    value: u64,
    site: *mut Site,
) -> u64 {
    // SAFETY: forwarded unchanged.
    unsafe { store_ic::<false>(object, key, length, value, site) }
}

/// `object.key = value` in strict code, through `site` (D-463).
///
/// # Safety
///
/// As for [`crisol_property_load_ic`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crisol_property_store_ic_strict(
    object: u64,
    key: *const u8,
    length: u64,
    value: u64,
    site: *mut Site,
) -> u64 {
    // SAFETY: forwarded unchanged.
    unsafe { store_ic::<true>(object, key, length, value, site) }
}

/// The body of both store entry points.
///
/// # Safety
///
/// As for [`crisol_property_load_ic`].
unsafe fn store_ic<const STRICT: bool>(
    object: u64,
    key: *const u8,
    length: u64,
    value: u64,
    site: *mut Site,
) -> u64 {
    // SAFETY: generated code passes the record it reserved for this site, which lives as long as
    // the program; every access to it is atomic.
    let site = unsafe { &*site };
    let receiver = object_handle(object);
    if let Some(packed) = receiver
        // SAFETY: an object value in a compiled frame names a cell of this thread's heap.
        && let Some(word) = unsafe { raw::cache_word(packed) }
        // SAFETY: as above.
        && let Some(prototype) = unsafe { raw::prototype_word(packed) }
        && let Some(channel) = site.channel(word, prototype)
        // SAFETY: as above.
        && unsafe { store_hit(&channel, packed, Value::from_bits(value)) }
    {
        return Value::UNDEFINED.to_bits();
    }
    if let Some(packed) = receiver
        && let Ok(width) = usize::try_from(length)
        && !key.is_null()
    {
        // SAFETY: the caller promises `length` readable bytes at `key`.
        let bytes = unsafe { std::slice::from_raw_parts(key, width) };
        if store_and_fill(site, packed, bytes, Value::from_bits(value)) {
            return Value::UNDEFINED.to_bits();
        }
    }
    // SAFETY: forwarded unchanged.
    unsafe { property_store::<STRICT>(object, key, length, value) }
}

/// Stores through the runtime channel, if it describes this receiver.
///
/// # Safety
///
/// `packed` names an object of this thread's heap.
unsafe fn store_hit(site: &Channel, packed: u64, value: Value) -> bool {
    // SAFETY: the caller's promise, for each raw access.
    unsafe {
        match site.kind {
            OWN => {
                let stored = raw::store_slot(packed, site.slot, value);
                if stored {
                    super::inline_alloc::store_barrier(packed, value);
                }
                stored
            }
            ADD => {
                if raw::prototype_word(packed) != Some(site.prototype)
                    || PROTO_EPOCH.load(Ordering::Relaxed) != site.epoch
                {
                    return false;
                }
                let Some(handle) = Address::new(packed).map(GcRef::from_address) else {
                    return false;
                };
                let shape = ShapeId::from_index(u32::try_from(site.shape).unwrap_or(u32::MAX));
                with_runtime(|runtime| {
                    runtime
                        .heap
                        .transition(handle, shape, site.slot as usize + 1)
                        && runtime.heap.set(handle, site.slot, value)
                })
            }
            _ => false,
        }
    }
}

/// The store fast path of `property_store` (D-443), recording in `site` what it did. Answers
/// whether the store happened; when it did not, the general path has the whole job.
fn store_and_fill(site: &Site, packed: u64, bytes: &[u8], value: Value) -> bool {
    let Some(handle) = Address::new(packed).map(GcRef::from_address) else {
        return false;
    };
    with_runtime(|runtime| {
        let heap = &runtime.heap;
        let Some(word) = heap.cache_word(handle) else {
            return false;
        };
        match own_data(runtime, handle, bytes) {
            Some(Own::Slot(slot)) => {
                let attributes = heap.attributes_of(handle, slot);
                if attributes.accessor || !attributes.writable {
                    return false;
                }
                if word & (DELETED | ACCESSOR | READONLY | EXOTIC) == 0 {
                    site.record_own(word, slot, heap.inline_slot_offset(handle, slot));
                }
                heap.set(handle, slot, value)
            }
            Some(Own::Absent { key, extensible }) => {
                if !extensible || word & EXOTIC != 0 || !chain_lacks(runtime, handle, bytes) {
                    return false;
                }
                let Some(current) = heap.shape_of(handle) else {
                    return false;
                };
                let added = {
                    let Ok(mut shapes) = runtime.shapes.try_borrow_mut() else {
                        return false;
                    };
                    let shape = shapes.add(current, &key);
                    shapes
                        .lookup(shape, &key)
                        .map(|slot| (shape, slot.index(), shapes.len(shape) as usize))
                };
                let Some((shape, slot, width)) = added else {
                    return false;
                };
                if shape == current {
                    return false;
                }
                // The epoch and the prototype before the transition, which moves the epoch itself
                // when the receiver is a prototype — and then the site will simply not hit.
                let epoch = PROTO_EPOCH.load(Ordering::Relaxed);
                let prototype = heap
                    .prototype_of(handle)
                    .map_or(crisol_gc::cell::NO_PROTOTYPE, |prototype| {
                        prototype.to_address().get()
                    });
                if !heap.transition(handle, shape, width) || !heap.set(handle, slot, value) {
                    return false;
                }
                if width == slot as usize + 1 {
                    site.publish(Channel {
                        expect: word,
                        kind: ADD,
                        slot,
                        prototype,
                        holder: 0,
                        epoch,
                        shape: u64::from(shape.index()),
                    });
                    record_add(site, heap, handle, word, slot, prototype, epoch);
                }
                true
            }
            None => false,
        }
    })
}

/// The words of a global read's site record generated code reads (D-479): the global object's
/// cell address (zero: empty), the watch epoch when it was filled (D-483), and the address of the
/// property's slot. A hit is the epoch, then one load: a second runtime or realm moves the epoch
/// (D-487), so the epoch alone also says there is still one of each.
pub const GLOBAL_SITE_WORDS: usize = 3;

/// `crisol_global_load` through a site record (D-479): reads the global as the general path
/// does, then — while this is the process's one runtime and its one realm, and the global is an
/// own data property in a slot — records where the slot lives, so generated code reads it with
/// no call while nothing about the global object's properties has changed. The global object is
/// watched for that ([`crisol_gc::Heap::watched_slot`]): every change that could move or
/// reinterpret the slot then moves the watch epoch the record holds (D-483).
///
/// # Safety
///
/// `name` must point to `length` readable bytes of UTF-8, and `site` to a zeroed or previously
/// filled record of three words, or be null.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_global_load_ic(
    name: *const u8,
    length: u64,
    site: *const AtomicU64,
) -> u64 {
    // The epoch is read before anything else (D-487): generated code checks only the epoch, and
    // a second runtime or realm moves it after setting its flag, so a record filled under an
    // epoch read here, before the flags are, is stale as soon as either exists.
    let epoch = WATCH_EPOCH.load(Ordering::SeqCst);
    // SAFETY: the caller's promise.
    let value = unsafe { super::crisol_global_load(name, length) };
    if site.is_null() || !super::sole_runtime() || multi_realm() {
        return value;
    }
    // SAFETY: the caller's promise.
    let Some(text) = (unsafe { super::key_text(name, length) }) else {
        return value;
    };
    let found = with_runtime(|runtime| {
        let globals = super::GLOBALS.with(std::cell::Cell::get)?;
        let Some(Own::Slot(slot)) = own_data(runtime, globals, text.as_bytes()) else {
            return None;
        };
        let attributes = runtime.heap.attributes_of(globals, slot);
        if attributes.accessor || runtime.heap.is_deleted(globals, slot) {
            return None;
        }
        let (cell, address) = runtime.heap.watched_slot(globals, slot)?;
        // The value just read must be the one the slot holds: no getter ran in between.
        // SAFETY: an address `watched_slot` answered for a live slot of the global object.
        let held = unsafe { std::ptr::with_exposed_provenance::<u64>(address).read() };
        (held == value).then_some((cell, address))
    });
    if let Some((cell, address)) = found {
        // SAFETY: the caller's promise: three words, written only by this one thread (one runtime).
        let words = unsafe { std::slice::from_raw_parts(site, GLOBAL_SITE_WORDS) };
        words[0].store(0, Ordering::Relaxed);
        words[1].store(epoch, Ordering::Relaxed);
        words[2].store(address as u64, Ordering::Relaxed);
        words[0].store(cell as u64, Ordering::Relaxed);
    }
    value
}

/// A member of a namespace global — `Math.imul` — through a watched-slot record (D-479): the
/// general load, then, on the same terms as [`crisol_global_load_ic`], the receiver's bits, the
/// watch epoch and the address of the slot holding the property, with the receiver watched so
/// that any change that could move the slot or change what it means moves that epoch.
///
/// # Safety
///
/// `key` must point to `length` readable bytes of UTF-8, and `site` to a zeroed or previously
/// filled record of three words, or be null.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_namespace_load_ic(
    object: u64,
    key: *const u8,
    length: u64,
    site: *const AtomicU64,
) -> u64 {
    // Read first, as in `crisol_global_load_ic` (D-487).
    let epoch = WATCH_EPOCH.load(Ordering::SeqCst);
    // SAFETY: the caller's promise.
    let value = unsafe { crisol_property_load(object, key, length) };
    if site.is_null() || !super::sole_runtime() || multi_realm() {
        return value;
    }
    let Some(handle) = object_handle(object)
        .and_then(Address::new)
        .map(GcRef::from_address)
    else {
        return value;
    };
    // SAFETY: the caller's promise.
    let Some(text) = (unsafe { super::key_text(key, length) }) else {
        return value;
    };
    let found = with_runtime(|runtime| {
        let Some(Own::Slot(slot)) = own_data(runtime, handle, text.as_bytes()) else {
            return None;
        };
        if runtime.heap.attributes_of(handle, slot).accessor
            || runtime.heap.is_deleted(handle, slot)
        {
            return None;
        }
        let (_, address) = runtime.heap.watched_slot(handle, slot)?;
        // SAFETY: an address `watched_slot` answered for a live slot of the receiver.
        let held = unsafe { std::ptr::with_exposed_provenance::<u64>(address).read() };
        (held == value).then_some(address)
    });
    if let Some(address) = found {
        // SAFETY: the caller's promise: three words, written only by this one thread (one runtime).
        let words = unsafe { std::slice::from_raw_parts(site, GLOBAL_SITE_WORDS) };
        words[0].store(0, Ordering::Relaxed);
        words[1].store(epoch, Ordering::Relaxed);
        words[2].store(address as u64, Ordering::Relaxed);
        words[0].store(object, Ordering::Relaxed);
    }
    value
}

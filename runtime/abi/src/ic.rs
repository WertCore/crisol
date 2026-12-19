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
use crisol_gc::cell::{ACCESSOR, DELETED, EXOTIC, IC_SITE_BYTES, PROTO_EPOCH, READONLY, raw};
use crisol_value::{Address, ShapeId, Value};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    Own, PROTOTYPE_CHAIN_LIMIT, chain_lacks, crisol_property_load, own_data, property_store,
    with_runtime,
};

/// The site's runtime channel holds nothing.
const NONE: u32 = 0;
/// An own data property in a slot past the body.
const OVERFLOW: u32 = 1;
/// A data property of an object up the prototype chain.
const CHAIN: u32 = 2;
/// A store that adds the property: the transition to take.
const ADD: u32 = 3;

/// One site's record (D-463, D-468). The first word is generated code's: the masked header of a
/// receiver whose property is in a body slot, with that slot's byte offset in the top sixteen bits
/// (zero: none). One word, so a thread never reads one fill's header with another's offset.
///
/// **Shared by every thread running the code**, so every field is atomic. Which runtime filled it
/// is in the shapes themselves — no two live runtimes share a shape number (D-468) — so a fill
/// from another thread simply never matches. The rest is the runtime channel, published under a
/// sequence lock: `seq` is odd while one writer fills it, and a reader that sees it move discards
/// what it read.
#[repr(C)]
#[derive(Debug)]
pub struct Site {
    own: AtomicU64,
    seq: AtomicU64,
    expect: AtomicU64,
    kind_slot: AtomicU64,
    prototype: AtomicU64,
    holder: AtomicU64,
    epoch: AtomicU64,
    shape: AtomicU64,
}

/// The runtime channel, read out of a [`Site`] consistently.
#[derive(Clone, Copy, Debug, Default)]
struct Channel {
    /// The masked header the channel describes.
    expect: u64,
    /// One of the constants above.
    kind: u32,
    /// The property's slot: the receiver's (`OVERFLOW`, `ADD`) or the holder's (`CHAIN`).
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

/// Set in a site's `kind_slot` once its address is in [`SITES`].
const REGISTERED: u64 = 1 << 16;

/// Every site the runtime has filled, by address (D-468): what [`forget_all`] clears when a dropped
/// runtime's shape numbers are handed to a new one. A site is added the first time it is filled,
/// so a program pays one lock per site, not per miss.
static SITES: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// Empties every filled site: both channels, as a miss would find them (D-468).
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

impl Site {
    /// Records this site in [`SITES`] the first time it is filled.
    fn register(&self) {
        if self.kind_slot.load(Ordering::Relaxed) & REGISTERED != 0 {
            return;
        }
        if let Ok(mut sites) = SITES.lock()
            && self.kind_slot.fetch_or(REGISTERED, Ordering::Relaxed) & REGISTERED == 0
        {
            sites.push(std::ptr::from_ref(self).expose_provenance());
        }
    }

    /// Empties both channels, waiting out a writer midway rather than skipping as `publish` does.
    fn clear(&self) {
        self.own.store(0, Ordering::Relaxed);
        let before = loop {
            let before = self.seq.load(Ordering::Relaxed);
            if before & 1 == 0
                && self
                    .seq
                    .compare_exchange(before, before + 1, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
            {
                break before;
            }
            std::hint::spin_loop();
        };
        std::sync::atomic::fence(Ordering::Release);
        self.kind_slot.fetch_and(REGISTERED, Ordering::Relaxed);
        self.seq.store(before + 2, Ordering::Release);
    }

    /// Records an own body-slot hit for generated code.
    fn set_own(&self, word: u64, offset: u32) {
        self.register();
        self.own
            .store(word | u64::from(offset) << 48, Ordering::Relaxed);
    }

    /// The runtime channel, if one is filled and no writer is midway.
    fn channel(&self) -> Option<Channel> {
        let before = self.seq.load(Ordering::Acquire);
        if before & 1 != 0 {
            return None;
        }
        let kind_slot = self.kind_slot.load(Ordering::Relaxed);
        let channel = Channel {
            expect: self.expect.load(Ordering::Relaxed),
            kind: (kind_slot & 0xFFFF) as u32,
            slot: (kind_slot >> 32) as u32,
            prototype: self.prototype.load(Ordering::Relaxed),
            holder: self.holder.load(Ordering::Relaxed),
            epoch: self.epoch.load(Ordering::Relaxed),
            shape: self.shape.load(Ordering::Relaxed),
        };
        std::sync::atomic::fence(Ordering::Acquire);
        (channel.kind != NONE && self.seq.load(Ordering::Relaxed) == before).then_some(channel)
    }

    /// Publishes `channel`, unless another thread is publishing into this site right now.
    ///
    /// A sequence lock: `seq` goes odd, the fields are written, `seq` goes even. The release fence
    /// after the odd mark keeps the field writes from becoming visible before it, and the final
    /// store releases them; a reader takes `seq` with acquire, reads, fences with acquire and
    /// re-reads `seq`, so on a weakly ordered CPU (aarch64) it either sees one whole fill or
    /// discards what it read.
    fn publish(&self, channel: Channel) {
        if channel.kind != NONE {
            self.register();
        }
        let before = self.seq.load(Ordering::Relaxed);
        if before & 1 != 0
            || self
                .seq
                .compare_exchange(before, before + 1, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        std::sync::atomic::fence(Ordering::Release);
        let registered = self.kind_slot.load(Ordering::Relaxed) & REGISTERED;
        self.expect.store(channel.expect, Ordering::Relaxed);
        self.kind_slot.store(
            u64::from(channel.kind) | registered | u64::from(channel.slot) << 32,
            Ordering::Relaxed,
        );
        self.prototype.store(channel.prototype, Ordering::Relaxed);
        self.holder.store(channel.holder, Ordering::Relaxed);
        self.epoch.store(channel.epoch, Ordering::Relaxed);
        self.shape.store(channel.shape, Ordering::Relaxed);
        self.seq.store(before + 2, Ordering::Release);
    }
}

const _: () = assert!(size_of::<Site>() == IC_SITE_BYTES);

/// The packed handle of an object-tagged value.
#[inline]
fn object_handle(object: u64) -> Option<u64> {
    let value = Value::from_bits(object);
    if value.kind() != crisol_value::Kind::Object {
        return None;
    }
    value.as_address().map(Address::get)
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
        if raw::cache_word(packed)? != site.expect {
            return None;
        }
        match site.kind {
            OVERFLOW => raw::load_slot(packed, site.slot),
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
    let receiver = object_handle(object);
    if let Some(packed) = receiver
        && let Some(channel) = site.channel()
        // SAFETY: an object value in a compiled frame names a cell of this thread's heap.
        && let Some(value) = unsafe { load_hit(&channel, packed) }
    {
        return value.to_bits();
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
        match own_data(runtime, handle, bytes) {
            Some(Own::Slot(slot)) => {
                if word & (DELETED | ACCESSOR | EXOTIC) != 0 {
                    return;
                }
                if let Some(offset) = heap.inline_slot_offset(handle, slot) {
                    site.set_own(word, offset);
                } else {
                    site.publish(Channel {
                        expect: word,
                        kind: OVERFLOW,
                        slot,
                        ..Channel::default()
                    });
                }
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
                            if heap.attributes_of(object, slot).accessor {
                                return;
                            }
                            site.publish(Channel {
                                expect: word,
                                kind: CHAIN,
                                slot,
                                prototype: first.to_address().get(),
                                holder: object.to_address().get(),
                                epoch: PROTO_EPOCH.load(Ordering::Relaxed),
                                shape: 0,
                            });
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
        && let Some(channel) = site.channel()
        // SAFETY: an object value in a compiled frame names a cell of this thread's heap.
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
        if raw::cache_word(packed) != Some(site.expect) {
            return false;
        }
        match site.kind {
            OVERFLOW => raw::store_slot(packed, site.slot, value),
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
                    if let Some(offset) = heap.inline_slot_offset(handle, slot) {
                        site.set_own(word, offset);
                    } else {
                        site.publish(Channel {
                            expect: word,
                            kind: OVERFLOW,
                            slot,
                            ..Channel::default()
                        });
                    }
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
                }
                true
            }
            None => false,
        }
    })
}

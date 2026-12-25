//! Where heap cells live, and what one looks like in memory (D-463).
//!
//! A cell is 64 bytes at an address that never changes while it is live: chunks of
//! [`CHUNK_CELLS`] cells are allocated once and never moved, and a handle's slot names a chunk and
//! an index in it. One process-wide directory, [`CELL_CHUNKS`], maps a chunk number to its
//! address, so anything holding a handle — the runtime, or generated code, which reaches the
//! directory as the symbol `crisol_cell_chunks` — finds the cell with one shift, one load and one
//! add, and needs no thread-local and no borrow to do it.
//!
//! The layout is part of the contract with generated code, which is why the offsets and the bits
//! are public constants rather than private details:
//!
//! ```text
//! word 0     shape u32 | flags u8 | layout u8 | generation u16     (the header word)
//! word 1     prototype: a packed GcRef, or NO_PROTOTYPE
//! word 2     ext: *mut Ext, null when nothing lives out of line
//! word 3..7  body: five words — property slots from the front, internals from the back
//! ```

use std::alloc::Layout;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};

use crisol_value::{Attributes, Value};

/// How many bits of a slot index pick the cell within its chunk.
pub const CHUNK_BITS: u32 = 12;
/// Cells per chunk: 4,096 cells of 64 bytes, 256 KiB.
pub const CHUNK_CELLS: usize = 1 << CHUNK_BITS;
/// How many chunks the 31-bit slot space has room for, and so the directory's length.
pub const DIRECTORY_LEN: usize = 1 << (31 - CHUNK_BITS);
/// The size of one cell, and its alignment.
pub const CELL_BYTES: usize = 64;
/// The words of a cell's body.
pub const BODY_WORDS: usize = 5;
/// The byte offset of the body within a cell.
pub const BODY_OFFSET: usize = 24;
/// The byte offset of the prototype word.
pub const PROTOTYPE_OFFSET: usize = 8;
/// The byte offset of internal 0 when it is kept in the body: the body's last word.
pub const INTERNAL_ZERO_OFFSET: usize = BODY_OFFSET + 8 * (BODY_WORDS - 1);

/// The prototype word of a cell with no prototype. No packed handle has all 64 bits set.
pub const NO_PROTOTYPE: u64 = u64::MAX;

/// The header's shape bits.
pub const SHAPE_MASK: u64 = 0xFFFF_FFFF;
/// The cell holds an object (or string, symbol, BigInt) rather than being free.
pub const LIVE: u64 = 1 << 32;
/// Reached by the current collection. Clear whenever the collector is not running.
pub const MARKED: u64 = 1 << 33;
/// Some slot is a tombstone (D-386).
pub const DELETED: u64 = 1 << 34;
/// Some slot holds an accessor pair.
pub const ACCESSOR: u64 = 1 << 35;
/// Some data slot is not writable.
pub const READONLY: u64 = 1 << 36;
/// The cell is, or has been, some object's prototype; changes to it move [`PROTO_EPOCH`].
pub const PROTO: u64 = 1 << 37;
/// A string's text is in body words 0 and 1.
pub const TEXT: u64 = 1 << 38;
/// The runtime marked the object exotic (a proxy): no cache may describe it.
pub const EXOTIC: u64 = 1 << 39;
/// The layout's count of internals kept in the body, 0 to 5.
pub(crate) const INTERNALS_SHIFT: u32 = 40;
const INTERNALS_MASK: u64 = 0b111 << INTERNALS_SHIFT;
/// The internals live in `Ext` instead (there are more than five).
pub const INTERNALS_OUT: u64 = 1 << 43;
/// The layout's count of property slots in the body now, 0 to 5.
const INLINE_SHIFT: u32 = 44;
const INLINE_MASK: u64 = 0b111 << INLINE_SHIFT;
/// A compiled closure, made by `crisol_create_closure` and nothing else: the one kind of object
/// whose internal 0 is an index into the program's function table. A call reads the code straight
/// from the table only for a cell carrying this bit (D-463), so the shortcut rests on a positive
/// mark rather than on no other object happening to keep a non-negative number there.
pub const CLOSURE: u64 = 1 << 47;
/// Where a compiled closure's captures begin among its internals (D-478): internal 0 is its
/// function index and internal 1 its kind, so capture *j* is internal `CLOSURE_CAPTURES_AT + j`.
/// Part of the contract with generated code, which writes captures into a fresh closure and reads
/// them in a prologue straight from the body when they fit there.
pub const CLOSURE_CAPTURES_AT: usize = 2;
/// The bits of a header [`CELL_VARIABLE_HEADER`] is compared under: the shape's local number (not
/// the table's space, D-469 — a value in a frame is always of the running thread's heap), the flags
/// and the layout; not the space, the mark bit (set on an old cell, D-480) or the generation (D-478).
pub const CELL_VARIABLE_MASK: u64 = 0x0000_FFFF_00FF_FFFF & !MARKED;
/// The header of a captured variable's cell (D-478) under [`CELL_VARIABLE_MASK`]: live, at the
/// reserved cell shape, no flag set — so its one property is a plain writable data property — and
/// that property's slot in body word 0. Any object with this header holds `value` there, which is
/// why generated code may read and write it in place.
pub const CELL_VARIABLE_HEADER: u64 = LIVE | 1 << INLINE_SHIFT | crisol_value::CELL_LOCAL as u64;
/// How a string keeps its text in the body (D-477), when [`TEXT`] is set. Body word 0 says which
/// of two forms it is:
///
/// - **short**: bit 63 of word 0 is set, and word 0 is the text's lengths word; the bytes
///   themselves are in words 1 to 4, so a string of up to [`SHORT_TEXT_BYTES`] bytes needs no
///   allocation of its own (V8 keeps short strings in their object the same way). Only in a cell
///   with no internals.
/// - **boxed**: word 0 is the address of a `Box<str>` the cell owns, and word 1 its lengths word.
///
/// A lengths word is the byte length in the low 32 bits and the UTF-16 length in bits 32 to 62,
/// [`UNITS_UNKNOWN`] there until counted. So the UTF-16 length of any string with its text in the
/// body is a load or two, never a scan once counted, and generated code can read it.
pub const SHORT_TEXT: u64 = 1 << 63;
/// The most bytes a short string holds: body words 1 to 4.
pub const SHORT_TEXT_BYTES: usize = 8 * (BODY_WORDS - 1);
/// The shift of the UTF-16 length in a lengths word.
pub const TEXT_UNITS_SHIFT: u32 = 32;
/// The UTF-16 length field of a lengths word whose count is not known yet.
pub const UNITS_UNKNOWN: u64 = 0x7FFF_FFFF;
/// The lengths word of the text in a string cell (see [`SHORT_TEXT`]).
#[must_use]
pub const fn text_lengths(bytes: usize, units: Option<usize>) -> u64 {
    let units = match units {
        Some(units) if (units as u64) < UNITS_UNKNOWN => units as u64,
        _ => UNITS_UNKNOWN,
    };
    (bytes as u64 & 0xFFFF_FFFF) | units << TEXT_UNITS_SHIFT
}
/// Body word 0 of a string that is a rope (D-477): the concatenation of its internals 0 and 1, both
/// strings, not yet written out. Word 1 is its lengths word, word 2 its weight (the cells its tree
/// holds, as a number value; see `Heap::rope_weight`). A rope has [`TEXT`] clear, no slots and
/// exactly two internals in the body; it is flattened — its text made, its internals dropped — the
/// first time anything reads its text.
pub const ROPE_MARK: u64 = 0x524F_5045_524F_5045;
/// Where the generation starts.
pub(crate) const GENERATION_SHIFT: u32 = 48;

/// The header bits a cache compares: shape, flags, where internals live and how many slots the
/// body holds — everything but the mark bit and the generation. Two objects with equal masked
/// headers have the same properties in the same places with the same summary of attributes.
///
/// The body's slot count is compared although the shape normally implies it, so that a cached
/// offset is always inside the slots the collector traces: a store through a cache can never
/// write a body word the object does not count as a slot, whatever produced the object.
pub const CACHE_MASK: u64 =
    (SHAPE_MASK | 0xFF << 32 | INTERNALS_MASK | INTERNALS_OUT | INLINE_MASK | CLOSURE) & !MARKED;

/// Moves every time a cell flagged [`PROTO`] changes in a way that could change a lookup that
/// walks past it: a property added, an attribute or a tombstone changed, its prototype replaced,
/// or it made exotic. A cache that remembered "nothing up this chain until here" is valid only
/// while this has not moved. Process-wide, so an agent's prototypes moving it costs another
/// thread's caches a miss and nothing worse.
#[unsafe(export_name = "crisol_proto_epoch")]
pub static PROTO_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Advances [`PROTO_EPOCH`].
#[inline]
pub(crate) fn bump_epoch() {
    PROTO_EPOCH.fetch_add(1, Ordering::Relaxed);
}

/// Moves every time a cell whose slot a watched-slot record reads (D-479, `Heap::watched_slot`)
/// changes in a way that could move or reinterpret one of its slots: a property added or
/// deleted, an attribute changed, the object made exotic. Separate from [`PROTO_EPOCH`] (D-483):
/// a global added or a `Math` member written no longer costs every prototype-chain record in the
/// program a miss, and a prototype changing no longer costs the global reads theirs.
#[unsafe(export_name = "crisol_watch_epoch")]
pub static WATCH_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Advances [`WATCH_EPOCH`].
#[inline]
pub(crate) fn bump_watch_epoch() {
    WATCH_EPOCH.fetch_add(1, Ordering::Relaxed);
}

/// The chunk directory: chunk number → the address of its first cell, null for a chunk no heap
/// owns. Zero-filled storage, so only the pages naming chunks in use are ever touched.
#[unsafe(export_name = "crisol_cell_chunks")]
pub static CELL_CHUNKS: [AtomicPtr<Cell>; DIRECTORY_LEN] =
    [const { AtomicPtr::new(std::ptr::null_mut()) }; DIRECTORY_LEN];

/// The next chunk number never handed out.
static NEXT_CHUNK: AtomicU32 = AtomicU32::new(0);
/// Chunk numbers a dropped heap gave back.
static FREE_CHUNKS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// One cell. See the module docs for the layout.
#[repr(C, align(64))]
#[derive(Debug)]
pub struct Cell {
    pub(crate) header: u64,
    pub(crate) prototype: u64,
    pub(crate) ext: *mut Ext,
    pub(crate) body: [u64; BODY_WORDS],
}

const _: () = assert!(size_of::<Cell>() == CELL_BYTES);
const _: () = assert!(std::mem::offset_of!(Ext, elements) == 0);
const _: () = assert!(std::mem::offset_of!(Elements, data) == ELEMENTS_DATA_OFFSET);
const _: () = assert!(std::mem::offset_of!(Elements, length) == ELEMENTS_LENGTH_OFFSET);
const _: () = assert!(std::mem::offset_of!(Elements, array) == ELEMENTS_ARRAY_OFFSET);
const _: () = assert!(size_of::<bool>() == 1);
const _: () = assert!(size_of::<Value>() == 8);

/// The byte offset, in a cell's external record, of the element store's first element's address
/// (D-476).
pub const ELEMENTS_DATA_OFFSET: usize = 0;
/// The byte offset, in a cell's external record, of the element store's length: zero for a cell
/// with no store.
pub const ELEMENTS_LENGTH_OFFSET: usize = 8;
/// The byte offset, in a cell's external record, of the byte saying whether the cell has an element
/// store at all.
pub const ELEMENTS_ARRAY_OFFSET: usize = 24;

/// A cell's indexed elements, laid out for generated code (D-476): the address of the first
/// element and the count, at fixed offsets at the very start of [`Ext`], so an indexed read is a
/// bounds compare and a load. Owns a `Vec<Value>`'s allocation, taken apart; "no element store" is
/// `array: false` with a length of zero, so a bounds check alone refuses it.
#[repr(C)]
pub(crate) struct Elements {
    data: *mut Value,
    length: usize,
    capacity: usize,
    array: bool,
}

impl Default for Elements {
    fn default() -> Self {
        Self {
            data: std::ptr::NonNull::dangling().as_ptr(),
            length: 0,
            capacity: 0,
            array: false,
        }
    }
}

impl std::fmt::Debug for Elements {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Elements").field(&self.get()).finish()
    }
}

impl Drop for Elements {
    fn drop(&mut self) {
        drop(self.take());
    }
}

impl Elements {
    /// The store, if the cell has one.
    #[inline]
    pub(crate) fn get(&self) -> Option<&[Value]> {
        // SAFETY: `data`, `length` and `capacity` are the parts of a `Vec<Value>` this owns (or a
        // dangling pointer with nothing in it), so `length` values are initialised there.
        self.array
            .then(|| unsafe { std::slice::from_raw_parts(self.data, self.length) })
    }

    /// Takes the store out, leaving none. A buffer kept for reuse ([`Elements::retain`]) is freed.
    pub(crate) fn take(&mut self) -> Option<Vec<Value>> {
        let had = std::mem::take(self);
        let had = std::mem::ManuallyDrop::new(had);
        if !had.array {
            if had.capacity > 0 {
                // SAFETY: a kept buffer's parts, with nothing in it, handed back exactly once.
                drop(unsafe { Vec::from_raw_parts(had.data, 0, had.capacity) });
            }
            return None;
        }
        // SAFETY: the parts of the `Vec` `set` took apart, handed back exactly once — `had` is not
        // dropped, and `self` no longer names them.
        Some(unsafe { Vec::from_raw_parts(had.data, had.length, had.capacity) })
    }

    /// The largest buffer a recycled record keeps (D-480).
    const RETAIN_CAPACITY: usize = 8;

    /// Stops being an element store but keeps a small buffer for the next one (D-480): no element
    /// store (`array` false, length zero, as generated code and [`Elements::get`] read it), the
    /// allocation kept in `data` and `capacity`. A larger one is freed.
    fn retain(&mut self) {
        if self.array && self.capacity <= Self::RETAIN_CAPACITY {
            // Values need no dropping.
            self.array = false;
            self.length = 0;
        } else {
            drop(self.take());
        }
    }

    /// Makes this the element store holding exactly `values`, in a kept buffer when it is large
    /// enough (D-480).
    pub(crate) fn set_from(&mut self, values: impl ExactSizeIterator<Item = Value>) {
        let count = values.len();
        if !self.array && self.capacity >= count && self.capacity > 0 {
            for (index, value) in values.enumerate() {
                // SAFETY: within the kept allocation's capacity.
                unsafe { self.data.add(index).write(value) };
            }
            self.length = count;
            self.array = true;
        } else {
            self.set(Some(values.collect()));
        }
    }

    /// Replaces the store, dropping any it had.
    pub(crate) fn set(&mut self, elements: Option<Vec<Value>>) {
        drop(self.take());
        if let Some(elements) = elements {
            let mut elements = std::mem::ManuallyDrop::new(elements);
            self.data = elements.as_mut_ptr();
            self.length = elements.len();
            self.capacity = elements.capacity();
            self.array = true;
        }
    }

    /// Runs `body` over the store as a `Vec`, if there is one, and keeps what it leaves.
    pub(crate) fn with_vec<R>(&mut self, body: impl FnOnce(&mut Vec<Value>) -> R) -> Option<R> {
        let mut elements = self.take()?;
        let result = body(&mut elements);
        self.set(Some(elements));
        Some(result)
    }

    /// Writes element `index` in place, if the store has it.
    #[inline]
    pub(crate) fn put(&mut self, index: usize, value: Value) -> bool {
        if !self.array || index >= self.length {
            return false;
        }
        // SAFETY: in bounds of the initialised part of the owned allocation.
        unsafe { *self.data.add(index) = value };
        true
    }
}

/// What a cell keeps out of line, allocated only when it needs any of it.
///
/// `repr(C)` with the element store first: generated code reads its address and length at
/// [`ELEMENTS_DATA_OFFSET`] and [`ELEMENTS_LENGTH_OFFSET`] (D-476).
#[repr(C)]
#[derive(Debug, Default)]
pub(crate) struct Ext {
    /// Indexed elements, for an array.
    pub(crate) elements: Elements,
    /// Property slots past the body's room, in order.
    pub(crate) overflow: Vec<Value>,
    /// The internals, when [`INTERNALS_OUT`] says they are here.
    pub(crate) internals: Vec<Value>,
    /// A string's text when it could not go in the body.
    pub(crate) text: Option<Box<str>>,
    /// The byte store.
    pub(crate) bytes: Option<Box<[u8]>>,
    /// What each property permits, for the ones that are not the default.
    #[expect(
        clippy::box_collection,
        reason = "boxed so the many records without one stay small (D-478)"
    )]
    pub(crate) attributes: Option<Box<HashMap<u32, Attributes>>>,
    /// Slots a `delete` has removed, though the shape still names them.
    #[expect(
        clippy::box_collection,
        reason = "boxed so the many records without one stay small (D-478)"
    )]
    pub(crate) deleted: Option<Box<HashSet<u32>>>,
}

/// Emptied out-of-line records of freed cells (D-480): a short-lived array is a cell, an [`Ext`]
/// and its elements, and recycling the record saves one allocation and one free of each pair.
/// Bounded, so it holds at most [`EXT_POOL_LIMIT`] records however many die at once.
#[derive(Debug, Default)]
#[expect(
    clippy::vec_box,
    reason = "a cell holds its record by address, so a record is reused in place, boxed (D-480)"
)]
pub(crate) struct ExtPool(std::cell::RefCell<Vec<Box<Ext>>>);

/// The most records an [`ExtPool`] keeps: a nursery's worth (D-486). A young collection frees
/// every short-lived array of one nursery at once, and a pool of 512 sent all but 512 of them back
/// to `malloc`, to be asked for again straight after (`alloc`'s array section spent 50% of its time
/// in `malloc`/`free`). At most 1 MiB of records and 0.5 MiB of kept element buffers.
const EXT_POOL_LIMIT: usize = crate::heap::NURSERY_CELLS;

impl ExtPool {
    /// An empty record: a recycled one, or a new one.
    #[inline]
    fn take(&self) -> *mut Ext {
        let recycled = self.0.borrow_mut().pop();
        Box::into_raw(recycled.unwrap_or_default())
    }

    /// Takes back `ext`, a record a freed cell owned, emptying it.
    fn give(&self, ext: *mut Ext) {
        // SAFETY: a `Box<Ext>` the freed cell owned, handed over exactly once.
        let mut ext = unsafe { Box::from_raw(ext) };
        let mut pool = self.0.borrow_mut();
        if pool.len() < EXT_POOL_LIMIT {
            // Emptied in place, field by field; the exhaustive pattern makes a new field a
            // compile error here rather than state a recycled record carries over.
            let Ext {
                elements,
                overflow,
                internals,
                text,
                bytes,
                attributes,
                deleted,
            } = &mut *ext;
            elements.retain();
            *overflow = Vec::new();
            *internals = Vec::new();
            *text = None;
            *bytes = None;
            *attributes = None;
            *deleted = None;
            pool.push(ext);
        }
    }
}

// Every object with more properties than its body holds, and every array, has one: the two maps
// few objects need are boxed so the rest do not carry 80 bytes of empty tables (D-478). 128 with
// D-476's fixed-layout element store, whose `array` flag takes a word of its own.
const _: () = assert!(size_of::<Ext>() == 128);

/// The layout of one chunk's memory.
fn chunk_layout() -> Layout {
    Layout::from_size_align(CHUNK_CELLS * CELL_BYTES, CELL_BYTES).expect("a valid layout")
}

/// Allocates a chunk of free cells and registers it, returning its number.
pub(crate) fn new_chunk() -> u32 {
    let number = FREE_CHUNKS
        .lock()
        .ok()
        .and_then(|mut free| free.pop())
        .unwrap_or_else(|| NEXT_CHUNK.fetch_add(1, Ordering::Relaxed));
    assert!(
        (number as usize) < DIRECTORY_LEN,
        "the heap's slot space is exhausted"
    );
    // SAFETY: the layout has a non-zero size. Zeroed memory is a run of free cells: a zero header
    // is not `LIVE`, with generation zero.
    let memory = unsafe { std::alloc::alloc_zeroed(chunk_layout()) };
    if memory.is_null() {
        std::alloc::handle_alloc_error(chunk_layout());
    }
    CELL_CHUNKS[number as usize].store(memory.cast(), Ordering::Release);
    number
}

/// Unregisters chunk `number` and frees its memory. Its live cells must already be emptied.
pub(crate) fn free_chunk(number: u32) {
    let memory = CELL_CHUNKS[number as usize].swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !memory.is_null() {
        // SAFETY: allocated by `new_chunk` with this layout, and unregistered above, so nothing
        // can reach it any more.
        unsafe { std::alloc::dealloc(memory.cast(), chunk_layout()) };
    }
    if let Ok(mut free) = FREE_CHUNKS.lock() {
        free.push(number);
    }
}

/// The address of the cell `slot` names, or `None` if no chunk holds it. Not a liveness check.
#[inline]
#[must_use]
pub fn cell_address(slot: u32) -> Option<*mut Cell> {
    let chunk = CELL_CHUNKS
        .get((slot >> CHUNK_BITS) as usize)?
        .load(Ordering::Relaxed);
    if chunk.is_null() {
        return None;
    }
    // SAFETY: a registered chunk holds `CHUNK_CELLS` cells, and the index is masked below that.
    Some(unsafe { chunk.add(slot as usize & (CHUNK_CELLS - 1)) })
}

impl Cell {
    /// The header bits a live cell answering to `generation` has set, under [`Cell::LIVENESS`].
    #[inline]
    pub(crate) const fn live_bits(generation: u16) -> u64 {
        LIVE | (generation as u64) << GENERATION_SHIFT
    }

    /// The bits [`Cell::live_bits`] is compared under.
    pub(crate) const LIVENESS: u64 = LIVE | 0xFFFF << GENERATION_SHIFT;

    #[inline]
    pub(crate) const fn generation(&self) -> u16 {
        (self.header >> GENERATION_SHIFT) as u16
    }

    #[inline]
    pub(crate) const fn has(&self, flag: u64) -> bool {
        self.header & flag != 0
    }

    #[inline]
    pub(crate) fn set_flag(&mut self, flag: u64, on: bool) {
        if on {
            self.header |= flag;
        } else {
            self.header &= !flag;
        }
    }

    #[inline]
    pub(crate) const fn shape_bits(&self) -> u32 {
        (self.header & SHAPE_MASK) as u32
    }

    #[inline]
    pub(crate) fn set_shape_bits(&mut self, shape: u32) {
        self.header = (self.header & !SHAPE_MASK) | u64::from(shape);
    }

    /// Internals kept in the body.
    #[inline]
    pub(crate) const fn inline_internals(&self) -> usize {
        ((self.header & INTERNALS_MASK) >> INTERNALS_SHIFT) as usize
    }

    /// Property slots the body has room for.
    #[inline]
    pub(crate) const fn slot_room(&self) -> usize {
        BODY_WORDS - self.inline_internals()
    }

    /// Property slots in the body now.
    #[inline]
    pub(crate) const fn inline_slots(&self) -> usize {
        ((self.header & INLINE_MASK) >> INLINE_SHIFT) as usize
    }

    #[inline]
    pub(crate) fn set_inline_slots(&mut self, count: usize) {
        self.header = (self.header & !INLINE_MASK) | (count as u64) << INLINE_SHIFT;
    }

    #[inline]
    pub(crate) fn ext(&self) -> Option<&Ext> {
        // SAFETY: `ext` is null or a `Box<Ext>` this cell owns.
        unsafe { self.ext.as_ref() }
    }

    #[inline]
    pub(crate) fn ext_mut(&mut self) -> Option<&mut Ext> {
        // SAFETY: as for `ext`, and `&mut self` makes the access exclusive.
        unsafe { self.ext.as_mut() }
    }

    /// The out-of-line part, made if the cell had none — a record from `pool` when it has one
    /// (D-480).
    #[inline]
    pub(crate) fn ext_or_make_from(&mut self, pool: &ExtPool) -> &mut Ext {
        if self.ext.is_null() {
            self.ext = pool.take();
        }
        // SAFETY: non-null now, and owned by this cell.
        unsafe { &mut *self.ext }
    }

    /// [`Cell::empty`], giving the cell's out-of-line record, emptied, to `pool` (D-480).
    pub(crate) fn empty_into(&mut self, pool: &ExtPool) {
        if !self.ext.is_null() {
            pool.give(self.ext);
            self.ext = std::ptr::null_mut();
        }
        self.empty();
    }

    /// How many property slots the object has.
    #[inline]
    pub(crate) fn slot_count(&self) -> usize {
        self.inline_slots() + self.ext().map_or(0, |ext| ext.overflow.len())
    }

    /// Where property slot `slot` lives, if the object has it.
    #[inline]
    pub(crate) fn slot(&self, slot: usize) -> Option<Value> {
        if slot < self.inline_slots() {
            return Some(Value::from_bits(self.body[slot]));
        }
        self.ext()?
            .overflow
            .get(slot.checked_sub(self.slot_room())?)
            .copied()
    }

    /// Writes property slot `slot`, returning whether the object has it.
    #[inline]
    pub(crate) fn set_slot(&mut self, slot: usize, value: Value) -> bool {
        if slot < self.inline_slots() {
            self.body[slot] = value.to_bits();
            return true;
        }
        let room = self.slot_room();
        match slot
            .checked_sub(room)
            .and_then(|at| self.ext_mut()?.overflow.get_mut(at))
        {
            Some(existing) => {
                *existing = value;
                true
            }
            None => false,
        }
    }

    #[inline]
    pub(crate) fn internal(&self, index: usize) -> Option<Value> {
        if self.has(INTERNALS_OUT) {
            return self.ext()?.internals.get(index).copied();
        }
        (index < self.inline_internals())
            .then(|| Value::from_bits(self.body[BODY_WORDS - 1 - index]))
    }

    #[inline]
    pub(crate) fn set_internal(&mut self, index: usize, value: Value) -> bool {
        if self.has(INTERNALS_OUT) {
            return match self.ext_mut().and_then(|ext| ext.internals.get_mut(index)) {
                Some(existing) => {
                    *existing = value;
                    true
                }
                None => false,
            };
        }
        if index < self.inline_internals() {
            self.body[BODY_WORDS - 1 - index] = value.to_bits();
            return true;
        }
        false
    }

    /// The text kept in the body, if it is there.
    #[inline]
    pub(crate) fn inline_text(&self) -> Option<&str> {
        if !self.has(TEXT) {
            return None;
        }
        let first = self.body[0];
        if first & SHORT_TEXT != 0 {
            let length = (first & 0xFFFF_FFFF) as usize;
            let pointer = self.body[1..].as_ptr().cast::<u8>();
            // SAFETY: a short string's `length` (at most `SHORT_TEXT_BYTES`) bytes of UTF-8 are in
            // body words 1 to 4, which `put_inline_text` wrote.
            return Some(unsafe {
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(pointer, length))
            });
        }
        let pointer = std::ptr::with_exposed_provenance::<u8>(first as usize);
        let length = (self.body[1] & 0xFFFF_FFFF) as usize;
        // SAFETY: with `TEXT` set and the short bit clear, body word 0 is the address of a
        // `Box<str>` this cell owns, exposed when it was stored, and word 1 holds its length.
        Some(unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(pointer, length)) })
    }

    /// Takes the text out of the body, clearing `TEXT`.
    pub(crate) fn take_inline_text(&mut self) -> Option<Box<str>> {
        if !self.has(TEXT) {
            return None;
        }
        let first = self.body[0];
        let taken: Box<str> = if first & SHORT_TEXT != 0 {
            self.inline_text().map(Box::from).unwrap_or_default()
        } else {
            let pointer = std::ptr::with_exposed_provenance_mut::<u8>(first as usize);
            let length = (self.body[1] & 0xFFFF_FFFF) as usize;
            // SAFETY: the parts of the `Box<str>` `put_inline_text` stored, now no longer referenced.
            unsafe {
                Box::from_raw(std::ptr::slice_from_raw_parts_mut(pointer, length) as *mut str)
            }
        };
        self.clear_inline_text();
        Some(taken)
    }

    /// Frees the text kept in the body, if any, clearing `TEXT`.
    pub(crate) fn drop_inline_text(&mut self) {
        if !self.has(TEXT) {
            return;
        }
        if self.body[0] & SHORT_TEXT == 0 {
            drop(self.take_inline_text());
        } else {
            self.clear_inline_text();
        }
    }

    /// Clears `TEXT` and the words the text used, leaving them `undefined`.
    fn clear_inline_text(&mut self) {
        self.set_flag(TEXT, false);
        let free = BODY_WORDS - self.inline_internals_or_zero();
        for word in &mut self.body[..free] {
            *word = Value::UNDEFINED.to_bits();
        }
    }

    /// The internals in the body, zero when they are in `Ext`.
    fn inline_internals_or_zero(&self) -> usize {
        if self.has(INTERNALS_OUT) {
            0
        } else {
            self.inline_internals()
        }
    }

    /// Whether `text` could be kept in the body of this cell: no slots, internals out of the way of
    /// words 0 and 1 (and of words 1 to 4 for a short string, which needs none), and lengths that fit
    /// a lengths word.
    pub(crate) fn text_fits(&self, text: &str) -> bool {
        self.inline_slots() == 0
            && !self.has(INTERNALS_OUT)
            && self.inline_internals() <= 3
            && u32::try_from(text.len()).is_ok()
    }

    /// Keeps a copy of `text` in the body as a short string. Needs [`Cell::text_fits`], no
    /// internals and at most [`SHORT_TEXT_BYTES`] bytes.
    pub(crate) fn put_short_text(&mut self, text: &str) {
        debug_assert!(
            self.text_fits(text) && self.inline_internals() == 0 && text.len() <= SHORT_TEXT_BYTES
        );
        let units = if text.is_ascii() {
            text.len()
        } else {
            text.encode_utf16().count()
        };
        let mut words = [0u64; BODY_WORDS - 1];
        // SAFETY: `words` has `SHORT_TEXT_BYTES` bytes and the text at most that many.
        unsafe {
            std::ptr::copy_nonoverlapping(
                text.as_ptr(),
                words.as_mut_ptr().cast::<u8>(),
                text.len(),
            );
        }
        self.body[0] = SHORT_TEXT | text_lengths(text.len(), Some(units));
        self.body[1..].copy_from_slice(&words);
        self.set_flag(TEXT, true);
    }

    /// Keeps `text` in the body: as a short string when it is short and the cell has no internals,
    /// else boxed. Needs [`Cell::text_fits`].
    pub(crate) fn put_inline_text(&mut self, text: Box<str>) {
        debug_assert!(self.text_fits(&text));
        if text.len() <= SHORT_TEXT_BYTES && self.inline_internals() == 0 {
            self.put_short_text(&text);
            return;
        }
        let lengths = text_lengths(text.len(), text.is_ascii().then_some(text.len()));
        let pointer = Box::into_raw(text).cast::<u8>();
        self.body[0] = pointer.expose_provenance() as u64;
        self.body[1] = lengths;
        self.set_flag(TEXT, true);
    }

    /// The lengths word of the text kept in the body (see [`SHORT_TEXT`]), or of a rope.
    #[inline]
    pub(crate) fn lengths_word(&self) -> Option<u64> {
        if self.has(TEXT) {
            let first = self.body[0];
            return Some(if first & SHORT_TEXT != 0 {
                first
            } else {
                self.body[1]
            });
        }
        self.is_rope().then(|| self.body[1])
    }

    /// The UTF-16 length of the text kept in the body or of a rope, counted once and kept in the
    /// lengths word (D-478, D-477). `None` when the body holds neither.
    pub(crate) fn inline_text_units(&mut self) -> Option<usize> {
        let word = self.lengths_word()?;
        let known = (word >> TEXT_UNITS_SHIFT) & UNITS_UNKNOWN;
        if known != UNITS_UNKNOWN {
            return Some(known as usize);
        }
        let text = self.inline_text()?;
        let units = text.encode_utf16().count();
        let lengths = text_lengths(text.len(), Some(units));
        // Only a boxed text's count can be unknown: a short one is counted when it is made.
        if self.body[0] & SHORT_TEXT == 0 {
            self.body[1] = lengths;
        }
        Some(units)
    }

    /// Whether the cell is a rope (see [`ROPE_MARK`]).
    #[inline]
    pub(crate) fn is_rope(&self) -> bool {
        !self.has(TEXT)
            && self.body[0] == ROPE_MARK
            && self.inline_slots() == 0
            && !self.has(INTERNALS_OUT)
            && self.inline_internals() == 2
    }

    /// Makes this freshly allocated cell (no slots, two internals) a rope of `left` and `right`,
    /// whose combined text has `bytes` bytes and `units` UTF-16 code units, and whose tree holds
    /// `weight` cells.
    pub(crate) fn make_rope(
        &mut self,
        left: Value,
        right: Value,
        bytes: usize,
        units: usize,
        weight: u32,
    ) {
        debug_assert!(self.inline_slots() == 0 && self.inline_internals() == 2);
        self.body[0] = ROPE_MARK;
        self.body[1] = text_lengths(bytes, Some(units));
        // A number, so the word is never mistaken for a reference by anything that reads it as a
        // value; no slot or internal covers it.
        self.body[2] = Value::number(f64::from(weight)).to_bits();
        self.body[BODY_WORDS - 1] = left.to_bits();
        self.body[BODY_WORDS - 2] = right.to_bits();
    }

    /// The two halves of a rope.
    #[inline]
    pub(crate) fn rope_parts(&self) -> Option<(Value, Value)> {
        self.is_rope().then(|| {
            (
                Value::from_bits(self.body[BODY_WORDS - 1]),
                Value::from_bits(self.body[BODY_WORDS - 2]),
            )
        })
    }

    /// How many cells a rope's tree holds — itself, its inner ropes and their flat leaves, a
    /// shared subtree counted each time it appears — or 1 for anything that is not a rope.
    #[inline]
    pub(crate) fn rope_weight(&self) -> u32 {
        if !self.is_rope() {
            return 1;
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "written by make_rope from a u32"
        )]
        Value::from_bits(self.body[2])
            .as_number()
            .map_or(1, |weight| weight as u32)
    }

    /// A rope's byte length.
    #[inline]
    pub(crate) fn rope_bytes(&self) -> usize {
        (self.body[1] & 0xFFFF_FFFF) as usize
    }

    /// Turns a rope into a flat string holding `text`: its internals go, so the halves are no
    /// longer reachable through it.
    pub(crate) fn finish_rope(&mut self, text: Box<str>, pool: &ExtPool) {
        debug_assert!(self.is_rope());
        let units = (self.body[1] >> TEXT_UNITS_SHIFT) & UNITS_UNKNOWN;
        self.header &= !INTERNALS_MASK;
        for word in &mut self.body {
            *word = Value::UNDEFINED.to_bits();
        }
        if text.len() <= SHORT_TEXT_BYTES {
            self.put_short_text(&text);
        } else if u32::try_from(text.len()).is_ok() {
            let length = text.len();
            let pointer = Box::into_raw(text).cast::<u8>();
            self.body[0] = pointer.expose_provenance() as u64;
            let units = (units != UNITS_UNKNOWN).then_some(units as usize);
            self.body[1] = text_lengths(length, units);
            self.set_flag(TEXT, true);
        } else {
            self.ext_or_make_from(pool).text = Some(text);
        }
    }

    /// Every reference the cell holds, for the collector.
    pub(crate) fn trace(&self, out: &mut Vec<u64>) {
        let push = |out: &mut Vec<u64>, value: Value| {
            if let Some(address) = value.as_address() {
                out.push(address.get());
            }
        };
        if !self.has(TEXT) {
            for word in &self.body[..self.inline_slots()] {
                push(out, Value::from_bits(*word));
            }
        }
        if !self.has(INTERNALS_OUT) {
            for word in &self.body[BODY_WORDS - self.inline_internals()..] {
                push(out, Value::from_bits(*word));
            }
        }
        if self.prototype != NO_PROTOTYPE {
            out.push(self.prototype);
        }
        if let Some(ext) = self.ext() {
            for value in ext.overflow.iter().chain(&ext.internals) {
                push(out, *value);
            }
            for value in ext.elements.get().into_iter().flatten() {
                push(out, *value);
            }
        }
    }

    /// Releases everything the cell owns and marks it free.
    pub(crate) fn empty(&mut self) {
        // A boxed text is freed; the body words are left as they are (D-485): a free cell's body
        // is written before it is read again (`allocate`, `refill_inline`, generated code's
        // allocation), as a rope's stale internals always were.
        if self.has(TEXT) && self.body[0] & SHORT_TEXT == 0 {
            drop(self.take_inline_text());
        }
        if !self.ext.is_null() {
            // SAFETY: a `Box<Ext>` this cell owns, released exactly once and then forgotten.
            drop(unsafe { Box::from_raw(self.ext) });
            self.ext = std::ptr::null_mut();
        }
        self.header &= 0xFFFF << GENERATION_SHIFT;
        self.prototype = NO_PROTOTYPE;
    }
}

/// The bytes of one inline-cache site record in a program's data (D-463): the first word is the
/// masked header an own body-slot hit compares, the second that slot's byte offset. The rest
/// belong to the runtime.
/// Three words, four entries of six for the runtime (D-470), then the chain record generated code
/// reads (D-476, [`IC_CHAIN_OFFSET`]).
pub const IC_SITE_BYTES: usize = 256;
/// How many times a `getter-of` site (D-486) may find no getter before generated code stops asking
/// the runtime on every miss: the count lives in the first word of the site's record, which a
/// getter site does not otherwise use; past it a miss answers `undefined` without the call, but for
/// one in every [`GETTER_RETRY`].
pub const GETTER_GIVE_UP: u64 = 16;
/// Once a `getter-of` site has given up (D-486), how often it asks the runtime again: once in this
/// many misses (a power of two). A call that finds a getter starts the count again.
pub const GETTER_RETRY: u64 = 1024;
const _: () = assert!(GETTER_RETRY.is_power_of_two() && GETTER_RETRY > GETTER_GIVE_UP);

/// Where, in a site record, the runtime channel's entries start (D-470), which generated code also
/// reads for a load whose receiver matches none of its own records (D-486): [`IC_WAYS`] entries of
/// [`IC_ENTRY_BYTES`] each — the masked header, the kind (low 16 bits) and slot, the prototype word,
/// the holder, the epoch, and a word generated code reads: for an `OWN` entry the slot's byte offset
/// in the body, for a `CHAIN` entry the address of the holder's slot (zero: not in a body).
pub const IC_ENTRIES_OFFSET: usize = 24;
/// Where, in a site record, the runtime channel's sequence word is (D-470): odd while one writer
/// fills an entry. Generated code reads the entries under it (D-486).
pub const IC_SEQUENCE_OFFSET: usize = 8;
/// The bytes of one runtime-channel entry (D-470).
pub const IC_ENTRY_BYTES: usize = 48;
/// How many runtime-channel entries a site has (D-470).
pub const IC_WAYS: usize = 4;
/// Where, in an entry, the word generated code reads (D-486): see [`IC_ENTRIES_OFFSET`].
pub const IC_ENTRY_PLACE_OFFSET: usize = 40;
/// The kind of an entry for an own data property (D-470).
pub const IC_KIND_OWN: u64 = 1;
/// The kind of an entry for a data property up the prototype chain (D-470).
pub const IC_KIND_CHAIN: u64 = 2;

/// Where, in a site record, the chain record starts (D-476): five words generated code reads for a
/// load found up the prototype chain — the receiver's masked header, its prototype word, the
/// [`PROTO_EPOCH`] then, the holder's cell address, and the holder's masked header with the
/// property's byte offset in the top sixteen bits. Written only while one runtime has ever existed,
/// so no other thread writes it while one reads.
pub const IC_CHAIN_OFFSET: usize = 216;

/// The address of a handle's cell, for a chain record (D-476): where generated code reads the
/// holder.
#[must_use]
pub fn cell_address_of(handle: crate::GcRef) -> Option<usize> {
    cell_address(handle.slot()).map(|pointer| pointer as usize)
}

/// Reads and writes through a packed handle without a `Heap` — the runtime's inline-cache paths,
/// which run before anything has looked up the thread's runtime (D-463).
///
/// Every function checks the handle against a live cell, as `Heap`'s methods do.
pub mod raw {
    use super::{Cell, cell_address};
    use crisol_value::{Address, Value};

    /// The live cell a packed handle names.
    ///
    /// # Safety
    ///
    /// The handle must name a cell of the calling thread's heap, or no cell at all.
    #[inline]
    unsafe fn cell(packed: u64) -> Option<*mut Cell> {
        let handle = crate::GcRef::from_address(Address::new(packed)?);
        let pointer = cell_address(handle.slot())?;
        // SAFETY: a registered chunk's cell of this thread's heap.
        let header = unsafe { (*pointer).header };
        (header & Cell::LIVENESS == Cell::live_bits(handle.generation())).then_some(pointer)
    }

    /// The header word under [`super::CACHE_MASK`].
    ///
    /// # Safety
    ///
    /// As for every function here: the handle names a cell of this thread's heap, or none.
    #[inline]
    #[must_use]
    pub unsafe fn cache_word(packed: u64) -> Option<u64> {
        // SAFETY: the caller's promise.
        let cell = unsafe { cell(packed)? };
        // SAFETY: a live cell, only read.
        Some(unsafe { (*cell).header } & super::CACHE_MASK)
    }

    /// The prototype word: a packed handle or [`super::NO_PROTOTYPE`].
    ///
    /// # Safety
    ///
    /// As for [`cache_word`].
    #[inline]
    #[must_use]
    pub unsafe fn prototype_word(packed: u64) -> Option<u64> {
        // SAFETY: the caller's promise.
        let cell = unsafe { cell(packed)? };
        // SAFETY: a live cell, only read.
        Some(unsafe { (*cell).prototype })
    }

    /// Whether the cell `packed` names is old — marked, to the generational collector (D-480).
    /// `false` for no cell.
    ///
    /// # Safety
    ///
    /// As for [`cache_word`].
    #[inline]
    #[must_use]
    pub unsafe fn is_old(packed: u64) -> bool {
        // SAFETY: the caller's promise; a live cell's header, only read.
        unsafe { cell(packed) }.is_some_and(|cell| unsafe { (*cell).header } & super::MARKED != 0)
    }

    /// Whether a store of `value` into the cell `packed` names needs [`crate::Heap::write_barrier`]
    /// (D-480): the cell is old (marked) and `value` names a live young (unmarked) cell.
    ///
    /// # Safety
    ///
    /// As for [`cache_word`].
    #[inline]
    #[must_use]
    pub unsafe fn needs_barrier(packed: u64, value: Value) -> bool {
        // SAFETY: the caller's promise.
        let Some(cell) = (unsafe { cell(packed) }) else {
            return false;
        };
        // SAFETY: a live cell, only read.
        if unsafe { (*cell).header } & super::MARKED == 0 {
            return false;
        }
        let Some(address) = value.as_address() else {
            return false;
        };
        let target = crate::GcRef::from_address(address);
        cell_address(target.slot()).is_some_and(|target| {
            // SAFETY: a registered chunk's cell; only its header is read.
            let header = unsafe { (*target).header };
            header & (super::LIVE | super::MARKED) == super::LIVE
        })
    }

    /// Whether the cell keeps anything out of line (D-480).
    ///
    /// # Safety
    ///
    /// As for [`cache_word`].
    #[inline]
    #[must_use]
    pub unsafe fn has_ext(packed: u64) -> Option<bool> {
        // SAFETY: the caller's promise.
        let cell = unsafe { cell(packed)? };
        // SAFETY: a live cell, only read.
        Some(!unsafe { (*cell).ext }.is_null())
    }

    /// Property slot `slot`.
    ///
    /// # Safety
    ///
    /// As for [`cache_word`].
    #[inline]
    #[must_use]
    pub unsafe fn load_slot(packed: u64, slot: u32) -> Option<Value> {
        // SAFETY: the caller's promise.
        let cell = unsafe { cell(packed)? };
        // SAFETY: a live cell, only read.
        unsafe { (*cell).slot(slot as usize) }
    }

    /// Internal `index`, if the object has it.
    ///
    /// # Safety
    ///
    /// As for [`cache_word`].
    #[inline]
    #[must_use]
    pub unsafe fn internal(packed: u64, index: usize) -> Option<Value> {
        // SAFETY: the caller's promise.
        let cell = unsafe { cell(packed)? };
        // SAFETY: a live cell, only read.
        unsafe { (*cell).internal(index) }
    }

    /// How many elements the object has, if it has an element store.
    ///
    /// # Safety
    ///
    /// As for [`cache_word`].
    #[inline]
    #[must_use]
    pub unsafe fn element_count(packed: u64) -> Option<usize> {
        // SAFETY: the caller's promise.
        let cell = unsafe { cell(packed)? };
        // SAFETY: a live cell, only read.
        unsafe { (*cell).ext() }?.elements.get().map(<[Value]>::len)
    }

    /// Element `index`, if the object has an element store that long.
    ///
    /// # Safety
    ///
    /// As for [`cache_word`].
    #[inline]
    #[must_use]
    pub unsafe fn element(packed: u64, index: usize) -> Option<Value> {
        // SAFETY: the caller's promise.
        let cell = unsafe { cell(packed)? };
        // SAFETY: a live cell, only read.
        unsafe { (*cell).ext() }?
            .elements
            .get()?
            .get(index)
            .copied()
    }

    /// A well-formed string cell's length in UTF-16 code units; `None` for a string holding a lone
    /// surrogate (its text is WTF-8 in the byte store) or a cell with no text.
    ///
    /// # Safety
    ///
    /// As for [`cache_word`].
    #[inline]
    #[must_use]
    pub unsafe fn string_length(packed: u64) -> Option<usize> {
        // SAFETY: the caller's promise.
        let cell = unsafe { cell(packed)? };
        // SAFETY: a live cell of this thread's heap; nothing else refers into it while generated
        // code waits on this call, and the one word written is not a reference.
        let cell = unsafe { &mut *cell };
        if let Some(units) = cell.inline_text_units() {
            return Some(units);
        }
        if cell.ext().is_some_and(|ext| ext.bytes.is_some()) {
            return None;
        }
        let text = cell.ext().and_then(|ext| ext.text.as_deref())?;
        Some(if text.is_ascii() {
            text.len()
        } else {
            text.encode_utf16().count()
        })
    }

    /// The text of a short string (D-477): a live cell with [`super::TEXT`] whose body holds its
    /// bytes, at most [`super::SHORT_TEXT_BYTES`] of well-formed UTF-8. `None` for anything else —
    /// a boxed or rope string, a lone-surrogate string, another cell (D-485).
    ///
    /// # Safety
    ///
    /// As for [`cache_word`]; the bytes are a copy, so nothing borrows the cell.
    #[inline]
    #[must_use]
    pub unsafe fn short_text(packed: u64) -> Option<([u8; super::SHORT_TEXT_BYTES], usize)> {
        // SAFETY: the caller's promise.
        let cell = unsafe { cell(packed)? };
        // SAFETY: a live cell, only read.
        let cell = unsafe { &*cell };
        if !cell.has(super::TEXT) || cell.body[0] & super::SHORT_TEXT == 0 {
            return None;
        }
        let length = (cell.body[0] & 0xFFFF_FFFF) as usize;
        let mut bytes = [0u8; super::SHORT_TEXT_BYTES];
        for (at, word) in cell.body[1..].iter().enumerate() {
            bytes[at * 8..at * 8 + 8].copy_from_slice(&word.to_ne_bytes());
        }
        (length <= super::SHORT_TEXT_BYTES).then_some((bytes, length))
    }

    /// Writes property slot `slot`, returning whether the object has it.
    ///
    /// # Safety
    ///
    /// As for [`cache_word`], and no reference into the cell may be live (no `Heap::with_*` body
    /// is running).
    #[inline]
    pub unsafe fn store_slot(packed: u64, slot: u32, value: Value) -> bool {
        // SAFETY: the caller's promise.
        let Some(cell) = (unsafe { cell(packed) }) else {
            return false;
        };
        // SAFETY: a live cell, and the caller promised no other reference to it.
        unsafe { (*cell).set_slot(slot as usize, value) }
    }
}

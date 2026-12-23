//! The heap, the collector, and the rooting API.

use std::cell::{Cell, RefCell};
use std::marker::PhantomData;

use crisol_value::{Attributes, FixedAttributes, FixedTable, ShapeId, Value};

use crate::cell::{
    ACCESSOR, BODY_OFFSET, BODY_WORDS, CHUNK_BITS, CHUNK_CELLS, CLOSURE, Cell as CellData, DELETED,
    EXOTIC, GENERATION_SHIFT, INTERNALS_OUT, INTERNALS_SHIFT, LIVE, MARKED, NO_PROTOTYPE, PROTO,
    READONLY, TEXT, bump_epoch, cell_address, free_chunk, new_chunk,
};
use crate::handle::GcRef;
use crate::shared::SharedBytes;
use std::sync::Arc;

/// What one collection did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Collected {
    /// Objects reachable from a root, which survived.
    pub marked: usize,
    /// Objects reclaimed.
    pub swept: usize,
    /// Slots retired because their generation could not advance. See [`GcRef`].
    pub retired: usize,
}

/// How the heap has been used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Allocations since the heap was created.
    pub allocated: u64,
    /// Collections run.
    pub collections: u64,
    /// Objects reclaimed over all collections.
    pub swept: u64,
}

/// A source of roots the collector cannot find by itself.
///
/// A newtype purely because `dyn Fn` has no `Debug`, and a `Heap` that could not be printed
/// would be harder to debug than one whose provider prints as a placeholder.
#[derive(Default)]
struct ExtraRoots(Option<Box<dyn Fn() -> Vec<GcRef>>>);

impl std::fmt::Debug for ExtraRoots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Whether one is installed is the part worth seeing. A closure's address is not, and
        // calling it to print the roots would collect-time work in a `Debug` impl.
        f.debug_tuple("ExtraRoots")
            .field(&if self.0.is_some() {
                "installed"
            } else {
                "none"
            })
            .finish()
    }
}

/// A garbage-collected heap.
///
/// # Rooting
///
/// ROADMAP §3.1 calls the GC/FFI boundary the risk of this milestone: Rust code holding a JS
/// value must not hide it from the collector, and getting it wrong produces use-after-free
/// bugs that appear only under memory pressure. §M9 says to make the API hard to misuse and
/// prefers a scope guard to manual push/pop, so that is what this is:
///
/// ```
/// # use crisol_gc::Heap;
/// # use crisol_value::Shapes;
/// let mut shapes = Shapes::new();
/// let heap = Heap::new();
/// let scope = heap.scope();
/// let object = scope.alloc(shapes.root(), 0);
/// // `object` is rooted for as long as `scope` lives, and cannot outlive it.
/// assert!(heap.is_live(object.handle()));
/// ```
///
/// There is no way to obtain a [`Rooted`] without a [`Scope`], and a `Rooted` borrows its
/// scope, so the compiler rejects the mistake rather than the collector discovering it. What
/// remains possible is holding a bare [`GcRef`] across a collection, which is why reading
/// through one is checked rather than assumed — see [`Heap::is_live`].
///
/// # Cells (D-463)
///
/// Objects live in 64-byte cells at addresses that never change (see `cell.rs`): a header word
/// with the shape, flags and generation, the prototype, a pointer to whatever lives out of line,
/// and five body words holding property slots and internals. Reading through a handle is a shift,
/// a load from the process-wide chunk directory, and a compare of the generation in the header —
/// no borrow of a table, and no enum. The old table of `RefCell<Vec<Entry>>` made every read take
/// a borrow, which is also what used to turn a body passed to [`Heap::with_text`] (or another
/// `with_*`) that wrote the heap into a panic. That rule stands — such a body must not allocate or
/// write — and a debug build still checks it.
///
/// # Interior mutability
///
/// `alloc` and `collect` take `&self`. They have to: a scope guard that restored the root
/// stack on drop while allocation held `&mut self` would make two live scopes impossible, and
/// nested scopes are the normal shape of a call stack.
#[derive(Debug)]
pub struct Heap {
    /// A source of roots the shadow stack does not hold — compiled frames, once a program has
    /// registered its stack maps.
    ///
    /// `None` means there are none, which is the truth for an embedder running no compiled
    /// code. It is *not* a default that silently loses roots: a compiled program installs one
    /// before it runs anything, and `collect` refuses when compiled frames exist without it.
    extra_roots: RefCell<ExtraRoots>,
    /// The chunks this heap owns, by number, in the order they were made.
    chunks: RefCell<Vec<u32>>,
    /// Cells handed out of the last chunk; the rest of it has never been used.
    high: Cell<usize>,
    free: RefCell<Vec<u32>>,
    roots: RefCell<Vec<GcRef>>,
    /// The byte stores that live outside their object, keyed by the object's slot: a
    /// `SharedArrayBuffer`'s once another agent can see it (D-422). Empty — and never consulted —
    /// in a program that starts no agent.
    shared: RefCell<std::collections::HashMap<u32, Arc<SharedBytes>>>,
    stress: Cell<bool>,
    stats: Cell<Stats>,
    /// The cell count past which the heap grows only after a collection; zero until the first
    /// collection, which is then due at [`MIN_GROW_AT`] cells.
    grow_at: Cell<usize>,
    /// Bodies of `with_*` running now. A debug build refuses a write while one is (D-463).
    #[cfg(debug_assertions)]
    readers: Cell<u32>,
    /// The attributes shapes fix for their objects (D-478), shared with the runtime's shape table:
    /// what an object without a map of its own has. `None` until the runtime installs it.
    fixed: std::cell::OnceCell<FixedAttributes>,
    /// Moves whenever some object's property changes attributes or is deleted or revived (D-477):
    /// the two changes to what a slot means that need not change the object's masked header. A
    /// cache keyed by the header that also remembers "this slot is a data property" is valid only
    /// while this has not moved.
    layout_epoch: Cell<u64>,
}

/// The summary flags one property's attributes call for.
const fn unusual(attributes: Attributes) -> u64 {
    (if attributes.accessor { ACCESSOR } else { 0 })
        | (if !attributes.accessor && !attributes.writable {
            READONLY
        } else {
            0
        })
}

/// The least cell count the heap grows to before a program's heap collects (D-439).
const MIN_GROW_AT: usize = 1 << 16;

impl Default for Heap {
    fn default() -> Self {
        Self {
            extra_roots: RefCell::default(),
            chunks: RefCell::default(),
            high: Cell::new(CHUNK_CELLS),
            free: RefCell::default(),
            roots: RefCell::default(),
            shared: RefCell::default(),
            stress: Cell::default(),
            stats: Cell::default(),
            grow_at: Cell::default(),
            #[cfg(debug_assertions)]
            readers: Cell::new(0),
            fixed: std::cell::OnceCell::new(),
            layout_epoch: Cell::new(0),
        }
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        let chunks = std::mem::take(self.chunks.get_mut());
        let last = chunks.len().saturating_sub(1);
        for (position, number) in chunks.iter().enumerate() {
            let used = if position == last {
                self.high.get()
            } else {
                CHUNK_CELLS
            };
            for index in 0..used {
                let slot = (*number << CHUNK_BITS) | index as u32;
                if let Some(cell) = cell_address(slot) {
                    // SAFETY: a cell of a chunk this heap owns, and the heap is going away, so
                    // nothing else can be reading it.
                    unsafe { (*cell).empty() };
                }
            }
            free_chunk(*number);
        }
    }
}

/// Runs `body` over the cell `handle` names, if it is live and the handle is current.
macro_rules! with_cell {
    ($heap:expr, $handle:expr, |$cell:ident| $body:expr) => {{
        match $heap.cell($handle) {
            Some(pointer) => {
                // SAFETY: `cell` checked the handle against a live cell; cells never move, and
                // the heap is single-threaded, so the reference is valid for this expression.
                let $cell = unsafe { &*pointer };
                Some($body)
            }
            None => None,
        }
    }};
}

/// [`with_cell!`] for a write.
macro_rules! with_cell_mut {
    ($heap:expr, $handle:expr, |$cell:ident| $body:expr) => {{
        $heap.writing();
        match $heap.cell($handle) {
            Some(pointer) => {
                // SAFETY: as for `with_cell!`, and no other reference to the cell is live: no
                // `with_*` body is running (checked in a debug build), and each method takes
                // its reference for one expression.
                let $cell = unsafe { &mut *pointer };
                Some($body)
            }
            None => None,
        }
    }};
}

impl Heap {
    /// An empty heap.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the table of attributes shapes fix (D-478): from now on an object without a map
    /// of its own has the attributes its shape gives. The runtime installs its shape table's before
    /// it makes any object.
    ///
    /// # Panics
    ///
    /// If a table was installed already: the heap's objects were described by it.
    pub fn set_fixed_attributes(&self, table: FixedAttributes) {
        assert!(
            self.fixed.set(table).is_ok(),
            "a heap's fixed attributes are installed once"
        );
    }

    /// The attributes shape `shape` fixes for its property in `slot`, if it fixes any (D-478).
    #[inline]
    fn fixed_attribute(&self, shape: u32, slot: u32) -> Option<Attributes> {
        self.fixed
            .get()?
            .attribute(ShapeId::from_index(shape), slot)
    }

    /// The summary flags shape `shape` calls for in an object without a map of its own (D-478).
    ///
    /// Asked on every allocation and every transition, so the answer for a shape that fixes nothing
    /// — nearly all of them — is inline: a load and a compare, no call.
    #[inline(always)]
    fn fixed_summary(&self, shape: u32) -> u64 {
        match self.fixed.get() {
            Some(table) if table.may_fix(ShapeId::from_index(shape)) => {
                Self::fixed_summary_of(table, ShapeId::from_index(shape))
            }
            _ => 0,
        }
    }

    /// [`Heap::fixed_summary`] for a shape that may fix something.
    #[inline(never)]
    fn fixed_summary_of(table: &FixedTable, shape: ShapeId) -> u64 {
        table.entry(shape).map_or(0, |entry| {
            entry
                .iter()
                .fold(0, |bits, attributes| bits | unusual(*attributes))
        })
    }

    /// The cell `handle` names, if it is live and `handle` is current.
    #[inline]
    fn cell(&self, handle: GcRef) -> Option<*mut CellData> {
        let pointer = cell_address(handle.slot())?;
        // SAFETY: a registered chunk's cell; reading its header races with nothing, since a heap
        // is used from one thread.
        let header = unsafe { (*pointer).header };
        (header & CellData::LIVENESS == CellData::live_bits(handle.generation())).then_some(pointer)
    }

    /// The address of the cell `handle` names, if it is live (D-463): what an inline cache
    /// compares and loads through. Stable for as long as the object lives.
    #[inline]
    #[must_use]
    pub fn cell_address(&self, handle: GcRef) -> Option<*const u8> {
        self.cell(handle).map(|pointer| pointer.cast_const().cast())
    }

    /// The header word of `handle`'s cell under [`crate::cell::CACHE_MASK`], if it is live —
    /// what an inline cache records and compares (D-463).
    #[inline]
    #[must_use]
    pub fn cache_word(&self, handle: GcRef) -> Option<u64> {
        with_cell!(self, handle, |cell| cell.header & crate::cell::CACHE_MASK)
    }

    /// Where property `slot` of `handle` is, as a byte offset from its cell, when it is in the
    /// body; `None` when it is out of line or absent.
    #[inline]
    #[must_use]
    pub fn inline_slot_offset(&self, handle: GcRef, slot: u32) -> Option<u32> {
        with_cell!(self, handle, |cell| {
            let slot = slot as usize;
            (slot < cell.inline_slots() && !cell.has(TEXT))
                .then(|| u32::try_from(BODY_OFFSET + 8 * slot).unwrap_or(u32::MAX))
        })
        .flatten()
    }

    /// Marks `handle` exotic: a proxy, whose property access no cache may describe (D-463).
    pub fn set_exotic(&self, handle: GcRef) -> bool {
        with_cell_mut!(self, handle, |cell| {
            if cell.has(PROTO) {
                bump_epoch();
            }
            cell.set_flag(EXOTIC, true);
        })
        .is_some()
    }

    /// A write is about to happen. In a debug build, refuses it while a `with_*` body runs.
    #[inline]
    fn writing(&self) {
        #[cfg(debug_assertions)]
        assert!(
            self.readers.get() == 0,
            "the heap was written from inside a `with_*` body, which must only read"
        );
    }

    /// Runs a `with_*` body, counted in a debug build.
    #[inline]
    fn reading<R>(&self, body: impl FnOnce() -> R) -> R {
        #[cfg(debug_assertions)]
        self.readers.set(self.readers.get() + 1);
        let result = body();
        #[cfg(debug_assertions)]
        self.readers.set(self.readers.get() - 1);
        result
    }

    /// Installs a source of roots the shadow stack cannot see.
    ///
    /// A compiled program calls this before running anything, passing something that walks its
    /// native frames. Without it the collector sees only what Rust code has rooted, and every
    /// value held by compiled code looks like garbage.
    ///
    /// Replacing an existing provider is allowed and takes effect on the next collection; there
    /// is no way to *remove* one, because a program that stopped reporting its compiled roots
    /// midway would be strictly worse than one that never reported them.
    pub fn set_extra_roots(&self, provider: Box<dyn Fn() -> Vec<GcRef>>) {
        self.extra_roots.borrow_mut().0 = Some(provider);
    }

    /// Whether a source of compiled roots has been installed.
    #[must_use]
    pub fn has_extra_roots(&self) -> bool {
        self.extra_roots.borrow().0.is_some()
    }

    /// Collect on every allocation.
    ///
    /// ROADMAP §3.1 asks for exactly this, and it is not a debugging convenience — it is how a
    /// missing root is turned from a bug that appears under memory pressure into one that
    /// appears on the next line. Anything not rooted dies immediately.
    pub fn set_stress(&self, stress: bool) {
        self.stress.set(stress);
    }

    /// Whether stress mode is on.
    #[must_use]
    pub fn stress(&self) -> bool {
        self.stress.get()
    }

    /// Opens a rooting scope.
    ///
    /// Everything allocated through it stays reachable until the scope is dropped, and drop
    /// order is lexical, so nested scopes unwind in the order a call stack does.
    #[must_use]
    pub fn scope(&self) -> Scope<'_> {
        Scope {
            heap: self,
            depth: self.roots.borrow().len(),
        }
    }

    /// How the heap has been used.
    #[must_use]
    pub fn stats(&self) -> Stats {
        self.stats.get()
    }

    /// Every slot this heap has handed out, live or free.
    fn used_slots(&self) -> impl Iterator<Item = u32> + '_ {
        let chunks = self.chunks.borrow().clone();
        let last = chunks.len().saturating_sub(1);
        let high = self.high.get();
        chunks
            .into_iter()
            .enumerate()
            .flat_map(move |(position, number)| {
                let used = if position == last { high } else { CHUNK_CELLS };
                (0..used).map(move |index| (number << CHUNK_BITS) | index as u32)
            })
    }

    /// How many cells this heap has handed out, live or free.
    fn used_count(&self) -> usize {
        let chunks = self.chunks.borrow().len();
        if chunks == 0 {
            return 0;
        }
        (chunks - 1) * CHUNK_CELLS + self.high.get()
    }

    /// How many objects are live.
    #[must_use]
    pub fn live(&self) -> usize {
        let mut live = 0;
        for cell in self.used_slots().filter_map(cell_address) {
            // SAFETY: a cell of a chunk this heap owns, only read.
            if unsafe { (*cell).has(LIVE) } {
                live += 1;
            }
        }
        live
    }

    /// Whether a handle still refers to the object it was made for.
    ///
    /// False for a handle whose object has been collected, *including* when the slot has since
    /// been reused — that is what the generation is for.
    #[must_use]
    pub fn is_live(&self, handle: GcRef) -> bool {
        self.cell(handle).is_some()
    }

    /// The shape of the object a handle refers to.
    #[must_use]
    pub fn shape_of(&self, handle: GcRef) -> Option<ShapeId> {
        with_cell!(self, handle, |cell| ShapeId::from_index(cell.shape_bits()))
    }

    /// Reads a slot.
    #[must_use]
    pub fn get(&self, handle: GcRef, slot: u32) -> Option<Value> {
        with_cell!(self, handle, |cell| cell.slot(slot as usize)).flatten()
    }

    /// Writes a slot, returning whether it existed.
    pub fn set(&self, handle: GcRef, slot: u32, value: Value) -> bool {
        with_cell_mut!(self, handle, |cell| cell.set_slot(slot as usize, value)).unwrap_or(false)
    }

    /// Moves `handle` to `shape`, growing it to `slots` values.
    ///
    /// An object literal is lowered as an empty allocation followed by one `PropertyStore` per
    /// property, and a shape names the properties an object has — so storing a *new* property
    /// has to move the object to the shape that includes it.
    ///
    /// Returns whether it happened. It refuses a stale handle, and **any request that would
    /// shrink the object**, because the slots past the new end hold values, and dropping them
    /// would make the collector stop tracing references that the object still logically owns.
    ///
    /// New slots arrive as `undefined` rather than uninitialised: a slot holding a plausible
    /// bit pattern is the worst case for a precise collector, which would read it as a
    /// reference and follow it.
    pub fn transition(&self, handle: GcRef, shape: ShapeId, slots: usize) -> bool {
        self.flatten(handle);
        with_cell_mut!(self, handle, |cell| {
            let count = cell.slot_count();
            if slots < count {
                return false;
            }
            if cell.is_rope() {
                // Its internals are where the slots go; flattened by the caller below.
                return false;
            }
            if let Some(text) = cell.take_inline_text() {
                // A string grows no properties, but nothing forbids it: its text moves out of the
                // body so the slots can have it.
                cell.ext_or_make().text = Some(text);
            }
            if cell.has(PROTO) && (slots != count || cell.shape_bits() != shape.index()) {
                bump_epoch();
            }
            let room = cell.slot_room();
            let inline = cell.inline_slots();
            let wanted = slots.min(room);
            for word in &mut cell.body[inline..wanted.max(inline)] {
                // Volatile so the loop stays a few stores: as a plain loop it became a call to
                // `memset_pattern16` for at most five words (D-476).
                // SAFETY: a valid, exclusive reference to a body word.
                unsafe { std::ptr::write_volatile(word, Value::UNDEFINED.to_bits()) };
            }
            cell.set_inline_slots(wanted.max(inline));
            if slots > room {
                cell.ext_or_make()
                    .overflow
                    .resize(slots - room, Value::UNDEFINED);
            }
            cell.set_shape_bits(shape.index());
            // What the new shape fixes (D-478): an object without a map of its own takes its summary
            // from the shape; one with a map — which is then complete — records the new properties'
            // attributes in it.
            match cell.ext_mut().and_then(|ext| ext.attributes.as_mut()) {
                None => {
                    let summary = self.fixed_summary(shape.index());
                    cell.set_flag(ACCESSOR, summary & ACCESSOR != 0);
                    cell.set_flag(READONLY, summary & READONLY != 0);
                }
                Some(map) => {
                    let mut gained = 0;
                    for slot in count..slots {
                        let slot = u32::try_from(slot).unwrap_or(u32::MAX);
                        if let Some(attributes) = self.fixed_attribute(shape.index(), slot)
                            && attributes != Attributes::DATA
                        {
                            map.insert(slot, attributes);
                            gained |= unusual(attributes);
                        }
                    }
                    cell.header |= gained;
                }
            }
            true
        })
        .unwrap_or(false)
    }

    /// What the property in `slot` permits.
    ///
    /// Absent means the default an assignment creates: writable, enumerable and configurable.
    /// An object keeps a map only of the attributes that differ from the default, and only once
    /// one does; without a map, its shape's fixed attributes answer (D-478). A map, once made, is
    /// complete: it holds every non-default attribute, the shape's included.
    #[must_use]
    pub fn attributes_of(&self, handle: GcRef, slot: u32) -> Attributes {
        with_cell!(self, handle, |cell| {
            match cell.ext().and_then(|ext| ext.attributes.as_ref()) {
                Some(map) => map.get(&slot).copied().unwrap_or(Attributes::DATA),
                None => self
                    .fixed_attribute(cell.shape_bits(), slot)
                    .unwrap_or(Attributes::DATA),
            }
        })
        .unwrap_or(Attributes::DATA)
    }

    /// A count of attribute changes and deletions on any object (D-477): unchanged means no slot
    /// has changed from data to accessor, or been deleted, since it was last read.
    #[inline]
    #[must_use]
    pub fn layout_epoch(&self) -> u64 {
        self.layout_epoch.get()
    }

    /// Whether `handle` has an attribute map of its own (D-477): without one, every property's
    /// attributes are what its shape fixes, the same for every object of the shape.
    #[must_use]
    pub fn has_attribute_map(&self, handle: GcRef) -> bool {
        with_cell!(self, handle, |cell| cell
            .ext()
            .is_some_and(|ext| ext.attributes.is_some()))
        .unwrap_or(true)
    }

    /// Sets what the property in `slot` permits.
    pub fn set_attributes(&self, handle: GcRef, slot: u32, attributes: Attributes) -> bool {
        self.layout_epoch
            .set(self.layout_epoch.get().wrapping_add(1));
        with_cell_mut!(self, handle, |cell| {
            if cell.ext().and_then(|ext| ext.attributes.as_ref()).is_none() {
                if self
                    .fixed_attribute(cell.shape_bits(), slot)
                    .unwrap_or(Attributes::DATA)
                    == attributes
                {
                    // What the shape already gives it: nothing changes (D-478).
                    return true;
                }
                self.materialize(cell);
            }
            if cell.has(PROTO) {
                bump_epoch();
            }
            let previous = if attributes == Attributes::DATA {
                // The default is the absence of an entry, so an object returned to it stops
                // carrying one.
                cell.ext_mut()
                    .and_then(|ext| ext.attributes.as_mut())
                    .and_then(|map| map.remove(&slot))
            } else {
                cell.ext_or_make()
                    .attributes
                    .get_or_insert_with(Default::default)
                    .insert(slot, attributes)
            };
            let gained = unusual(attributes);
            if previous.is_some_and(|previous| unusual(previous) & !gained != 0) {
                // A summary bit may have just lost its last reason: recount from the map.
                let summary = cell
                    .ext()
                    .and_then(|ext| ext.attributes.as_ref())
                    .map_or(0, |map| {
                        map.values()
                            .fold(0, |bits, attributes| bits | unusual(*attributes))
                    });
                cell.set_flag(ACCESSOR, summary & ACCESSOR != 0);
                cell.set_flag(READONLY, summary & READONLY != 0);
            } else {
                cell.header |= gained;
            }
            true
        })
        .unwrap_or(false)
    }

    /// Gives `cell` a map of its own holding every attribute its shape fixes (D-478), before one of
    /// them changes: from then on the map answers alone.
    fn materialize(&self, cell: &mut CellData) {
        let entry = self
            .fixed
            .get()
            .and_then(|table| table.entry(ShapeId::from_index(cell.shape_bits())));
        let Some(entry) = entry else {
            // The shape fixes nothing: the map starts empty, as it always did.
            return;
        };
        let map = cell
            .ext_or_make()
            .attributes
            .get_or_insert_with(Default::default);
        for (slot, attributes) in entry.iter().enumerate() {
            if *attributes != Attributes::DATA {
                map.insert(u32::try_from(slot).unwrap_or(u32::MAX), *attributes);
            }
        }
    }

    /// Whether the property in `slot` has been deleted.
    #[must_use]
    pub fn is_deleted(&self, handle: GcRef, slot: u32) -> bool {
        with_cell!(self, handle, |cell| {
            cell.has(DELETED)
                && cell
                    .ext()
                    .and_then(|ext| ext.deleted.as_ref())
                    .is_some_and(|set| set.contains(&slot))
        })
        .unwrap_or(false)
    }

    /// Marks the property in `slot` deleted, or brings it back.
    ///
    /// Re-assigning a deleted property revives it: the shape still names the slot, so the
    /// tombstone is the only thing that made it absent.
    pub fn set_deleted(&self, handle: GcRef, slot: u32, deleted: bool) -> bool {
        self.layout_epoch
            .set(self.layout_epoch.get().wrapping_add(1));
        with_cell_mut!(self, handle, |cell| {
            if cell.has(PROTO) {
                bump_epoch();
            }
            if deleted {
                cell.ext_or_make()
                    .deleted
                    .get_or_insert_with(Default::default)
                    .insert(slot);
                cell.set_flag(DELETED, true);
                // The value goes too, or the collector keeps whatever it pointed at alive for as
                // long as the object lives.
                cell.set_slot(slot as usize, Value::UNDEFINED);
            } else if let Some(set) = cell.ext_mut().and_then(|ext| ext.deleted.as_mut()) {
                set.remove(&slot);
                let empty = set.is_empty();
                cell.set_flag(DELETED, !empty);
            }
            true
        })
        .unwrap_or(false)
    }

    /// Turns `handle` into a string holding `text`.
    ///
    /// Separate from allocation for the same reason `make_array` is: the cell is allocated
    /// first so it is rooted, and only then filled. A short text is copied into the cell's body
    /// and needs no allocation (D-477).
    pub fn make_string(&self, handle: GcRef, text: &str) -> bool {
        with_cell_mut!(self, handle, |cell| {
            Self::clear_string(cell);
            if text.len() <= crate::cell::SHORT_TEXT_BYTES
                && cell.text_fits(text)
                && cell.inline_internals() == 0
            {
                cell.put_short_text(text);
            } else if cell.text_fits(text) {
                cell.put_inline_text(text.into());
            } else {
                cell.ext_or_make().text = Some(text.into());
            }
            true
        })
        .unwrap_or(false)
    }

    /// [`Heap::make_string`] taking the text's own allocation, so a builder's buffer becomes the
    /// cell's text without a copy (D-474).
    pub fn make_string_owned(&self, handle: GcRef, text: Box<str>) -> bool {
        with_cell_mut!(self, handle, |cell| {
            Self::clear_string(cell);
            if cell.text_fits(&text) {
                cell.put_inline_text(text);
            } else {
                cell.ext_or_make().text = Some(text);
            }
            true
        })
        .unwrap_or(false)
    }

    /// Drops whatever text, rope or WTF-8 a cell held, before it is given new contents.
    fn clear_string(cell: &mut CellData) {
        if cell.is_rope() {
            cell.finish_rope(Box::default());
        }
        cell.drop_inline_text();
        if let Some(ext) = cell.ext_mut() {
            ext.text = None;
            ext.bytes = None;
        }
    }

    /// Turns `handle` — allocated with no slots and two internals — into a rope (D-477): the string
    /// `left` followed by the string `right`, both well-formed, written out only when something
    /// reads it. `bytes` and `units` are the two's lengths added, `weight` the cells of both trees
    /// plus this one (see [`Heap::rope_weight`]).
    pub fn make_rope(
        &self,
        handle: GcRef,
        left: Value,
        right: Value,
        bytes: usize,
        units: usize,
        weight: u32,
    ) -> bool {
        with_cell_mut!(self, handle, |cell| {
            if cell.inline_slots() != 0
                || cell.has(INTERNALS_OUT)
                || cell.inline_internals() != 2
                || cell.has(TEXT)
                || u32::try_from(bytes).is_err()
            {
                return false;
            }
            cell.make_rope(left, right, bytes, units, weight);
            true
        })
        .unwrap_or(false)
    }

    /// The byte and UTF-16 lengths of a **well-formed** string, without writing out a rope (D-477):
    /// what `+` needs to decide whether to make one. `None` for a string with a lone surrogate, or
    /// anything that is not a string.
    #[must_use]
    pub fn well_formed_lengths(&self, handle: GcRef) -> Option<(usize, usize)> {
        let pointer = self.cell(handle)?;
        // SAFETY: a live cell; no reference into it is held while this runs (the one word written
        // is a count, not a reference).
        let cell = unsafe { &mut *pointer };
        if cell.is_rope() {
            let bytes = cell.rope_bytes();
            return Some((bytes, cell.inline_text_units()?));
        }
        if cell.has(TEXT) {
            let bytes = cell.inline_text()?.len();
            return Some((bytes, cell.inline_text_units()?));
        }
        let text = cell.ext()?.text.as_deref()?;
        Some((
            text.len(),
            if text.is_ascii() {
                text.len()
            } else {
                text.encode_utf16().count()
            },
        ))
    }

    /// The cells a rope's tree keeps alive (D-477): 1 for a flat string, and for a rope itself plus
    /// both halves' weights, a shared half counted at each use. What `+` weighs against the text's
    /// length to decide when a rope has become mostly overhead.
    #[must_use]
    pub fn rope_weight(&self, handle: GcRef) -> u32 {
        with_cell!(self, handle, |cell| cell.rope_weight()).unwrap_or(1)
    }

    /// A rope's two halves (D-477), or `None` for anything that is not a rope.
    #[must_use]
    pub fn rope_parts(&self, handle: GcRef) -> Option<(Value, Value)> {
        with_cell!(self, handle, |cell| cell.rope_parts()).flatten()
    }

    /// Whether `handle` is a rope not yet written out (D-477).
    #[must_use]
    pub fn is_rope(&self, handle: GcRef) -> bool {
        with_cell!(self, handle, |cell| cell.is_rope()).unwrap_or(false)
    }

    /// Writes out `handle`'s text if it is a rope (D-477), so every reader below sees a flat string.
    ///
    /// Walks the tree with a stack of its own — `s += c` in a loop builds a rope as deep as the loop
    /// is long — and copies each flat leaf's bytes once. The halves are only read, and nothing on the
    /// heap is allocated, so no collection can run and no text another reader holds moves: this is
    /// safe to run while a `with_*` body holds some other string's text.
    #[inline]
    pub fn flatten(&self, handle: GcRef) {
        if let Some(pointer) = self.cell(handle)
            // SAFETY: a live cell, only read here.
            && unsafe { (*pointer).is_rope() }
        {
            self.flatten_rope(pointer);
        }
    }

    /// [`Heap::flatten`] for a cell known to be a rope.
    #[inline(never)]
    fn flatten_rope(&self, pointer: *mut CellData) {
        // SAFETY: a live rope cell.
        let (bytes, left, right) = unsafe {
            let cell = &*pointer;
            let (left, right) = cell.rope_parts().expect("a rope");
            (cell.rope_bytes(), left, right)
        };
        let mut out = String::with_capacity(bytes);
        let mut pending = vec![right, left];
        while let Some(part) = pending.pop() {
            let Some(child) = part
                .as_address()
                .map(GcRef::from_address)
                .and_then(|handle| self.cell(handle))
            else {
                debug_assert!(false, "a rope's half is a live string");
                continue;
            };
            // SAFETY: a live cell, only read; distinct from `pointer`, which is not written until the
            // walk is done.
            let child = unsafe { &*child };
            if let Some((left, right)) = child.rope_parts() {
                pending.push(right);
                pending.push(left);
            } else if let Some(text) = Self::text_of(child) {
                out.push_str(text);
            } else {
                debug_assert!(false, "a rope's half is a well-formed string");
            }
        }
        // SAFETY: a live rope cell; nothing refers into it now.
        unsafe { (*pointer).finish_rope(out.into_boxed_str()) };
    }

    /// The well-formed text of a string cell, wherever it is kept.
    fn text_of(cell: &CellData) -> Option<&str> {
        cell.inline_text()
            .or_else(|| cell.ext().and_then(|ext| ext.text.as_deref()))
    }

    /// The characters of `handle`, if it is a string.
    ///
    /// Takes a closure rather than returning the text, so a caller cannot hold the text across an
    /// allocation that frees it.
    pub fn with_text<R>(&self, handle: GcRef, body: impl FnOnce(&str) -> R) -> Option<R> {
        self.flatten(handle);
        self.reading(|| with_cell!(self, handle, |cell| Self::text_of(cell).map(body)).flatten())
    }

    /// Turns `handle` into a string holding WTF-8 `bytes` that encode a lone surrogate (D-395).
    ///
    /// **Kept in the byte store, with no text**, so a well-formed string — every string but these
    /// — is laid out and read exactly as before: a string cell with no text is one of these. The
    /// caller guarantees the bytes are canonical WTF-8 that is not UTF-8; a well-formed string
    /// belongs in [`Heap::make_string`].
    pub fn make_wtf8_string(&self, handle: GcRef, bytes: &[u8]) -> bool {
        with_cell_mut!(self, handle, |cell| {
            Self::clear_string(cell);
            let ext = cell.ext_or_make();
            ext.bytes = Some(bytes.into());
            true
        })
        .unwrap_or(false)
    }

    /// The WTF-8 of a string cell, and whether it is well-formed.
    fn wtf8_of(cell: &CellData) -> Option<(&[u8], bool)> {
        match Self::text_of(cell) {
            Some(text) => Some((text.as_bytes(), true)),
            None => cell
                .ext()
                .and_then(|ext| ext.bytes.as_deref())
                .map(|bytes| (bytes, false)),
        }
    }

    /// A string cell's contents as WTF-8, and whether they are well-formed (so also UTF-8).
    ///
    /// The faithful read: a lone surrogate comes back as itself, where [`Heap::with_text`] has no
    /// `str` to give. Only meaningful on a cell the value tags call a string — a BigInt keeps its
    /// digits in the same byte store.
    pub fn with_wtf8<R>(&self, handle: GcRef, body: impl FnOnce(&[u8], bool) -> R) -> Option<R> {
        self.flatten(handle);
        self.reading(|| {
            with_cell!(self, handle, |cell| Self::wtf8_of(cell)
                .map(|(bytes, well_formed)| body(bytes, well_formed)))
            .flatten()
        })
    }

    /// Whether two string cells hold the same code units, compared where they lie.
    ///
    /// Canonical storage (D-395) makes this a byte comparison: a well-formed string never equals
    /// one with a lone surrogate, and two of either kind are equal exactly when their bytes are.
    #[must_use]
    pub fn same_string(&self, left: GcRef, right: GcRef) -> Option<bool> {
        if left == right {
            return Some(true);
        }
        // Two strings of different lengths differ, and neither needs writing out to see it.
        if let (Some(a), Some(b)) = (self.rope_lengths(left), self.rope_lengths(right))
            && a != b
        {
            return Some(false);
        }
        self.flatten(left);
        self.flatten(right);
        let a = self.cell(left)?;
        let b = self.cell(right)?;
        // SAFETY: two live cells, only read.
        let (a, b) = unsafe { (&*a, &*b) };
        Some(Self::wtf8_of(a)? == Self::wtf8_of(b)?)
    }

    /// A rope's lengths word (D-477), or a flat text's when it is in the body; `None` otherwise.
    fn rope_lengths(&self, handle: GcRef) -> Option<u64> {
        with_cell!(self, handle, |cell| cell.lengths_word())
            .flatten()
            .map(|word| word & 0xFFFF_FFFF)
    }

    /// The whole byte store of `handle`, if it has one, without copying it out.
    ///
    /// The counterpart of [`Heap::with_text`] for the byte store: a caller that only reads the
    /// bytes — a BigInt decoding its digits (D-248) is the motivating case — would otherwise take a
    /// `Vec` copy through [`Heap::read_bytes`] on every access.
    pub fn with_bytes<R>(&self, handle: GcRef, body: impl FnOnce(&[u8]) -> R) -> Option<R> {
        self.reading(|| {
            let cell = self.cell(handle)?;
            // SAFETY: a live cell, only read.
            let cell = unsafe { &*cell };
            match cell.ext().and_then(|ext| ext.bytes.as_deref()) {
                Some(bytes) => Some(body(bytes)),
                None => {
                    let shared = self.shared_store(handle)?;
                    Some(body(&shared.read(0, shared.len())?))
                }
            }
        })
    }

    /// Turns `handle` into an array of `length` elements, all holes.
    ///
    /// Separate from allocation so an array is still an object first — it has a shape, a
    /// prototype and properties like anything else, and only additionally a run of elements.
    pub fn make_array(&self, handle: GcRef, length: usize) -> bool {
        with_cell_mut!(self, handle, |cell| {
            // **A fresh array of a given length is all holes**, not `undefined` — `new Array(5)`
            // and `a.length = 5` both leave the slots absent (D-286).
            if cell.has(PROTO) {
                // See `replace_elements` (D-476).
                bump_epoch();
            }
            cell.ext_or_make()
                .elements
                .set(Some(vec![Value::EMPTY; length]));
            true
        })
        .unwrap_or(false)
    }

    /// The elements of a cell, mutably.
    fn elements_mut(cell: &mut CellData) -> Option<&mut crate::cell::Elements> {
        cell.ext_mut().map(|ext| &mut ext.elements)
    }

    /// Shortens an array to `length`, keeping the elements that remain.
    ///
    /// Distinct from `make_array`, which *replaces* the elements. Growing is not this operation's
    /// job and is refused, so a caller that meant to extend cannot quietly get a shorter array.
    pub fn truncate_elements(&self, handle: GcRef, length: usize) -> bool {
        with_cell_mut!(self, handle, |cell| {
            let Some(elements) = Self::elements_mut(cell) else {
                return false;
            };
            elements
                .with_vec(|elements| {
                    if length > elements.len() {
                        return false;
                    }
                    elements.truncate(length);
                    true
                })
                .unwrap_or(false)
        })
        .unwrap_or(false)
    }

    /// How many elements `handle` has, or `None` if it is not an array.
    #[must_use]
    pub fn element_count(&self, handle: GcRef) -> Option<usize> {
        with_cell!(self, handle, |cell| cell
            .ext()
            .and_then(|ext| ext.elements.get())
            .map(<[Value]>::len))
        .flatten()
    }

    /// Reads an element, or `None` if this is not an array or the index is past the end.
    #[must_use]
    pub fn element(&self, handle: GcRef, index: usize) -> Option<Value> {
        with_cell!(self, handle, |cell| cell
            .ext()
            .and_then(|ext| ext.elements.get())
            .and_then(|elements| elements.get(index).copied()))
        .flatten()
    }

    /// Runs `body` over every element of `handle` in place, holes included, or answers `None` if
    /// it is not an array.
    ///
    /// **One lookup for a whole scan**, where [`Heap::element`] takes one per read. `body` must
    /// not allocate or write the heap; reading other cells (a string's text) is fine.
    pub fn with_elements<R>(&self, handle: GcRef, body: impl FnOnce(&[Value]) -> R) -> Option<R> {
        self.reading(|| {
            with_cell!(self, handle, |cell| cell
                .ext()
                .and_then(|ext| ext.elements.get())
                .map(body))
            .flatten()
        })
    }

    /// [`Heap::with_elements`] that also hands `body` the cell's own byte store, if it has one —
    /// never a shared one.
    ///
    /// For an array that keeps a side table of plain numbers next to its elements: a `Map` or
    /// `Set` backing array's hash index (D-455). The same rules as `with_elements`.
    pub fn with_elements_and_bytes<R>(
        &self,
        handle: GcRef,
        body: impl FnOnce(&[Value], Option<&[u8]>) -> R,
    ) -> Option<R> {
        self.reading(|| {
            with_cell!(self, handle, |cell| cell.ext().and_then(|ext| ext
                .elements
                .get()
                .map(|elements| body(elements, ext.bytes.as_deref()))))
            .flatten()
        })
    }

    /// Replaces `handle`'s own byte store with `bytes`, or removes it with `None` — without the
    /// zeroed copy [`Heap::attach_bytes`] makes first. Returns whether the cell is live.
    ///
    /// Allocates nothing on the collector's heap, so it never collects.
    pub fn set_bytes(&self, handle: GcRef, bytes: Option<Box<[u8]>>) -> bool {
        with_cell_mut!(self, handle, |cell| {
            if bytes.is_some() || !cell.ext.is_null() {
                cell.ext_or_make().bytes = bytes;
            }
            true
        })
        .unwrap_or(false)
    }

    /// Makes `handle` an array holding exactly `elements`, replacing any it had.
    pub fn replace_elements(&self, handle: GcRef, elements: Vec<Value>) -> bool {
        with_cell_mut!(self, handle, |cell| {
            if cell.has(PROTO) {
                // A prototype gaining elements can change what an inherited index answers
                // (D-476): caches of "no index up this chain" go stale with the epoch.
                bump_epoch();
            }
            cell.ext_or_make().elements.set(Some(elements));
            true
        })
        .unwrap_or(false)
    }

    /// Writes an element, growing the array if `index` is past the end.
    ///
    /// The skipped indices become *holes* — the `EMPTY` marker, which `in`, `hasOwnProperty`,
    /// enumeration, and the methods that skip holes tell apart from a slot holding `undefined`
    /// (D-282).
    pub fn set_element(&self, handle: GcRef, index: usize, value: Value) -> bool {
        with_cell_mut!(self, handle, |cell| {
            let proto = cell.has(PROTO);
            let Some(elements) = Self::elements_mut(cell) else {
                return false;
            };
            if elements.put(index, value) {
                return true;
            }
            if proto {
                // See `replace_elements` (D-476).
                bump_epoch();
            }
            elements
                .with_vec(|elements| {
                    if index >= elements.len() {
                        elements.resize(index + 1, Value::EMPTY);
                    }
                    elements[index] = value;
                    true
                })
                .unwrap_or(false)
        })
        .unwrap_or(false)
    }

    /// Attaches a fixed-length, zeroed byte store of `length` bytes, replacing any it had.
    ///
    /// An `ArrayBuffer`'s backing store. Separate from `elements`, which are `Value`s.
    pub fn attach_bytes(&self, handle: GcRef, length: usize) -> bool {
        let attached = with_cell_mut!(self, handle, |cell| {
            cell.ext_or_make().bytes = Some(vec![0u8; length].into_boxed_slice());
        })
        .is_some();
        if attached && !self.shared.borrow().is_empty() {
            self.shared.borrow_mut().remove(&handle.slot());
        }
        attached
    }

    /// How many bytes `handle`'s store holds, or `None` if it has none.
    #[must_use]
    pub fn byte_len(&self, handle: GcRef) -> Option<usize> {
        match with_cell!(self, handle, |cell| cell
            .ext()
            .and_then(|ext| ext.bytes.as_ref())
            .map(|bytes| bytes.len()))?
        {
            Some(length) => Some(length),
            None => self.shared_store(handle).map(|shared| shared.len()),
        }
    }

    /// Reads `count` bytes at `offset`, or `None` if the store is absent or the range is past
    /// its end.
    #[must_use]
    pub fn read_bytes(&self, handle: GcRef, offset: usize, count: usize) -> Option<Vec<u8>> {
        let cell = self.cell(handle)?;
        // SAFETY: a live cell, only read.
        let cell = unsafe { &*cell };
        match cell.ext().and_then(|ext| ext.bytes.as_ref()) {
            Some(bytes) => bytes
                .get(offset..offset.checked_add(count)?)
                .map(<[u8]>::to_vec),
            None => self.shared_store(handle)?.read(offset, count),
        }
    }

    /// Writes `data` at `offset`, returning whether the range fit inside the store.
    pub fn write_bytes(&self, handle: GcRef, offset: usize, data: &[u8]) -> bool {
        let Some(end) = offset.checked_add(data.len()) else {
            return false;
        };
        let written = with_cell_mut!(self, handle, |cell| {
            match cell.ext_mut().and_then(|ext| ext.bytes.as_mut()) {
                Some(bytes) => match bytes.get_mut(offset..end) {
                    Some(slice) => {
                        slice.copy_from_slice(data);
                        Some(true)
                    }
                    None => Some(false),
                },
                None => None,
            }
        });
        match written {
            None => false,
            Some(Some(done)) => done,
            Some(None) => self
                .shared_store(handle)
                .is_some_and(|shared| shared.write(offset, data)),
        }
    }

    /// Resizes `handle`'s byte store to `length` bytes, keeping the bytes that still fit and
    /// zeroing any it gains — a resizable `ArrayBuffer`'s `resize`. Returns whether there was a
    /// store to resize.
    pub fn resize_bytes(&self, handle: GcRef, length: usize) -> bool {
        let resized = with_cell_mut!(self, handle, |cell| {
            cell.ext_mut()
                .and_then(|ext| ext.bytes.take().map(|bytes| (ext, bytes)))
                .map(|(ext, bytes)| {
                    let mut grown = bytes.into_vec();
                    grown.resize(length, 0);
                    ext.bytes = Some(grown.into_boxed_slice());
                })
        });
        match resized {
            None => false,
            Some(Some(())) => true,
            Some(None) => self
                .shared_store(handle)
                .is_some_and(|shared| shared.grow(length)),
        }
    }

    /// The shared store `handle`'s bytes live in, if they have been moved into one (D-422).
    /// One emptiness check for every heap that never shared a buffer.
    #[must_use]
    pub fn shared_store(&self, handle: GcRef) -> Option<Arc<SharedBytes>> {
        let shared = self.shared.borrow();
        if shared.is_empty() {
            return None;
        }
        shared.get(&handle.slot()).cloned()
    }

    /// Moves `handle`'s bytes into a store other threads can share, able to grow to `capacity`,
    /// and answers it — or answers the one they already live in. `None` for an object with no
    /// byte store.
    pub fn share_bytes(&self, handle: GcRef, capacity: usize) -> Option<Arc<SharedBytes>> {
        if let Some(shared) = self.shared_store(handle) {
            return Some(shared);
        }
        let bytes = with_cell_mut!(self, handle, |cell| cell
            .ext_mut()
            .and_then(|ext| ext.bytes.take()))??;
        let store = SharedBytes::new(bytes.len(), capacity);
        store.write(0, &bytes);
        let store = Arc::new(store);
        self.shared
            .borrow_mut()
            .insert(handle.slot(), Arc::clone(&store));
        Some(store)
    }

    /// Makes `store` the byte store of `handle`, replacing any it had — a `SharedArrayBuffer`
    /// another agent broadcast, arriving in this one's heap (D-422).
    pub fn attach_shared_bytes(&self, handle: GcRef, store: Arc<SharedBytes>) -> bool {
        let live = with_cell_mut!(self, handle, |cell| {
            if let Some(ext) = cell.ext_mut() {
                ext.bytes = None;
            }
        })
        .is_some();
        if live {
            self.shared.borrow_mut().insert(handle.slot(), store);
        }
        live
    }

    /// Reads engine-private state, which no property access can reach.
    #[must_use]
    pub fn internal(&self, handle: GcRef, index: u32) -> Option<Value> {
        with_cell!(self, handle, |cell| cell.internal(index as usize)).flatten()
    }

    /// Writes engine-private state, returning whether the index existed.
    pub fn set_internal(&self, handle: GcRef, index: u32, value: Value) -> bool {
        with_cell_mut!(self, handle, |cell| {
            // Internal 0 holds a non-negative number only in a compiled closure, which calls trust
            // to find their code (D-463); every other number there is a built-in's negative index.
            debug_assert!(
                index != 0 || cell.has(CLOSURE) || value.as_number().is_none_or(|n| n < 0.0),
                "a non-negative number in internal 0 of a cell not marked as a compiled closure"
            );
            cell.set_internal(index as usize, value)
        })
        .unwrap_or(false)
    }

    /// Marks `handle` a compiled closure (D-463): the bit a call checks before it reads the code
    /// from the function table. Only `crisol_create_closure` sets it, before writing internal 0.
    pub fn set_closure(&self, handle: GcRef) -> bool {
        with_cell_mut!(self, handle, |cell| cell.set_flag(CLOSURE, true)).is_some()
    }

    /// What `handle` inherits from, if anything.
    #[must_use]
    pub fn prototype_of(&self, handle: GcRef) -> Option<GcRef> {
        with_cell!(self, handle, |cell| {
            (cell.prototype != NO_PROTOTYPE).then(|| {
                GcRef::from_address(
                    crisol_value::Address::new(cell.prototype).expect("a packed handle"),
                )
            })
        })
        .flatten()
    }

    /// Sets what `handle` inherits from, returning whether it happened.
    ///
    /// No cycle check. `a.__proto__ = b; b.__proto__ = a` would make a property lookup loop
    /// forever, and the specification forbids it — but the check belongs where prototypes are
    /// *assigned* from source, not here, because the constructor path cannot produce a cycle
    /// and would pay for the walk on every `new`.
    pub fn set_prototype(&self, handle: GcRef, prototype: Option<GcRef>) -> bool {
        if let Some(prototype) = prototype {
            // A prototype is flagged so that a change to it moves the epoch caches check (D-463).
            with_cell_mut!(self, prototype, |cell| cell.set_flag(PROTO, true));
        }
        with_cell_mut!(self, handle, |cell| {
            if cell.has(PROTO) {
                bump_epoch();
            }
            cell.prototype =
                prototype.map_or(NO_PROTOTYPE, |prototype| prototype.to_address().get());
            true
        })
        .unwrap_or(false)
    }

    /// Runs a collection.
    ///
    /// Mark from the roots, sweep what was not reached. Precise rather than conservative: the
    /// roots are exactly the shadow stack, and an object's outgoing references are exactly the
    /// slot values that carry an address, so nothing is retained because an integer happened
    /// to look like a pointer.
    pub fn collect(&self) -> Collected {
        self.writing();
        let marked = self.mark();
        let (swept, retired) = self.sweep();
        crate::memory::collected();
        // The heap may grow to twice what survived before the next collection (D-439).
        self.grow_at.set(marked.saturating_mul(2).max(MIN_GROW_AT));

        let mut stats = self.stats.get();
        stats.collections += 1;
        stats.swept += swept as u64;
        self.stats.set(stats);

        Collected {
            marked,
            swept,
            retired,
        }
    }

    /// Marks everything reachable from the shadow stack, returning how many survived.
    fn mark(&self) -> usize {
        let mut worklist: Vec<u64> = self
            .roots
            .borrow()
            .iter()
            .map(|handle| handle.to_address().get())
            .collect();
        // Roots the shadow stack cannot see. Compiled machine code holds values in registers
        // and frame slots and pushes nothing, so without this every one of them looks like
        // garbage — and marking would free values a running program is still using (§3.1).
        //
        // A callback rather than a direct call into the runtime: the collector defines the
        // hole and whoever knows how to walk a native stack fills it.
        if let Some(extra) = self.extra_roots.borrow().0.as_ref() {
            worklist.extend(extra().into_iter().map(|handle| handle.to_address().get()));
        }
        let mut marked = 0;

        while let Some(packed) = worklist.pop() {
            let Some(address) = crisol_value::Address::new(packed) else {
                continue;
            };
            let Some(cell) = self.cell(GcRef::from_address(address)) else {
                continue;
            };
            // SAFETY: a live cell; the collector holds the only reference while it marks.
            let cell = unsafe { &mut *cell };
            if cell.has(MARKED) {
                // Already seen. This is what stops a cycle from looping forever, and it is
                // the whole reason a cyclic graph is collectable at all.
                continue;
            }
            cell.set_flag(MARKED, true);
            marked += 1;
            // The prototype is traced like any slot. Missing it would free a class's shared
            // prototype the moment nothing else referred to it.
            cell.trace(&mut worklist);
        }
        marked
    }

    /// Frees everything unmarked, clearing the mark bits as it goes.
    fn sweep(&self) -> (usize, usize) {
        let mut free = self.free.borrow_mut();
        let mut shared = self.shared.borrow_mut();
        let mut swept = 0;
        let mut retired = 0;

        for slot in self.used_slots() {
            let Some(cell) = cell_address(slot) else {
                continue;
            };
            // SAFETY: a cell of a chunk this heap owns; the collector holds the only reference.
            let cell = unsafe { &mut *cell };
            if !cell.has(LIVE) {
                continue;
            }
            if cell.has(MARKED) {
                cell.set_flag(MARKED, false);
                continue;
            }
            let generation = cell.generation();
            cell.empty();
            if !shared.is_empty() {
                shared.remove(&slot);
            }
            swept += 1;
            match generation.checked_add(1) {
                Some(next) => {
                    cell.header = u64::from(next) << GENERATION_SHIFT;
                    free.push(slot);
                }
                // The generation cannot advance, so a new handle for this slot would be
                // indistinguishable from an old one. Retiring the slot leaks it — bounded
                // by the number of slots reused 65,536 times — and the alternative is an
                // ABA bug that reads one object through another's handle.
                None => retired += 1,
            }
        }
        (swept, retired)
    }

    /// Whether a program's allocation should collect first (D-439): its bytes in use passed the
    /// trigger ([`crate::memory::collection_due`]), or the heap is about to grow past
    /// [`Heap::grow_at`]. The second is what bounds a loop of small garbage.
    fn collection_due(&self) -> bool {
        if crate::memory::limit() == usize::MAX {
            return false;
        }
        crate::memory::collection_due()
            || (self.free.borrow().is_empty()
                && self.used_count() >= self.grow_at.get().max(MIN_GROW_AT))
    }

    fn allocate(&self, shape: ShapeId, slots: usize, internals: usize) -> GcRef {
        // On every allocation under stress; otherwise once the bytes in use pass the trigger
        // (D-439) — before, nothing collected unless a program asked, and a loop of garbage grew
        // until the machine ran out.
        if self.stress.get() || self.collection_due() {
            self.collect();
        }

        let slot = match self.free.borrow_mut().pop() {
            Some(slot) => slot,
            None => {
                if self.high.get() == CHUNK_CELLS {
                    let number = new_chunk();
                    self.chunks.borrow_mut().push(number);
                    self.high.set(0);
                }
                let number = *self.chunks.borrow().last().expect("a chunk was just made");
                let index = self.high.get();
                self.high.set(index + 1);
                (number << CHUNK_BITS) | index as u32
            }
        };
        let cell = cell_address(slot).expect("a slot of a chunk this heap owns");
        // SAFETY: a free cell of this heap's: nothing refers to it.
        let cell = unsafe { &mut *cell };
        let generation = cell.generation();
        let undefined = Value::UNDEFINED.to_bits();
        // Five plain stores: the array assignment compiled to a call to `memset_pattern16` (D-476).
        let [first, second, third, fourth, fifth] = &mut cell.body;
        *first = undefined;
        *second = undefined;
        *third = undefined;
        *fourth = undefined;
        *fifth = undefined;
        cell.prototype = NO_PROTOTYPE;
        cell.header = CellData::live_bits(generation) | u64::from(shape.index());
        if internals <= BODY_WORDS {
            cell.header |= (internals as u64) << INTERNALS_SHIFT;
        } else {
            cell.header |= INTERNALS_OUT;
            cell.ext_or_make().internals = vec![Value::UNDEFINED; internals];
        }
        let room = cell.slot_room();
        cell.set_inline_slots(slots.min(room));
        if slots > room {
            cell.ext_or_make()
                .overflow
                .resize(slots - room, Value::UNDEFINED);
        }
        // Made straight at a shape that fixes read-only or accessor properties (D-478).
        cell.header |= self.fixed_summary(shape.index());

        let mut stats = self.stats.get();
        stats.allocated += 1;
        self.stats.set(stats);
        GcRef::new(slot, generation)
    }
}

/// A rooting scope.
///
/// Everything allocated or rooted through it is reachable until it is dropped, at which point
/// the shadow stack is cut back to where it was. Dropping is the only way to unroot, which is
/// the point: there is no `pop` to forget to call.
#[derive(Debug)]
pub struct Scope<'heap> {
    heap: &'heap Heap,
    depth: usize,
}

impl<'heap> Scope<'heap> {
    /// Allocates an object with `slots` slots, rooted for this scope.
    pub fn alloc(&self, shape: ShapeId, slots: usize) -> Rooted<'_> {
        let handle = self.heap.allocate(shape, slots, 0);
        self.root(handle)
    }

    /// Allocates with room for engine-private state as well.
    ///
    /// A closure needs this: its function index and captures must not live in the property
    /// slots, because a shape assigns those from zero and would hand slot zero to the first
    /// property stored on the function.
    pub fn alloc_with_internals(
        &self,
        shape: ShapeId,
        slots: usize,
        internals: usize,
    ) -> Rooted<'_> {
        let handle = self.heap.allocate(shape, slots, internals);
        self.root(handle)
    }

    /// Roots an existing handle for this scope.
    ///
    /// The other half of §3.1: a host function handed a `Value` by compiled code holds
    /// something the collector cannot see until it says so.
    pub fn root(&self, handle: GcRef) -> Rooted<'_> {
        self.heap.roots.borrow_mut().push(handle);
        Rooted {
            handle,
            scope: PhantomData,
        }
    }

    /// The heap this scope belongs to.
    #[must_use]
    pub const fn heap(&self) -> &'heap Heap {
        self.heap
    }

    /// How many roots this scope holds.
    #[must_use]
    pub fn rooted(&self) -> usize {
        self.heap.roots.borrow().len() - self.depth
    }
}

impl Drop for Scope<'_> {
    fn drop(&mut self) {
        self.heap.roots.borrow_mut().truncate(self.depth);
    }
}

/// A handle that is rooted for as long as its scope lives.
///
/// Carries no data beyond the handle; the lifetime is the whole point. It cannot outlive the
/// [`Scope`] that produced it, so it cannot name an object the collector has been allowed to
/// free.
#[derive(Clone, Copy, Debug)]
pub struct Rooted<'scope> {
    handle: GcRef,
    scope: PhantomData<&'scope ()>,
}

impl Rooted<'_> {
    /// The handle.
    ///
    /// Bare, and so no longer protected by anything: holding one of these across a collection
    /// is the mistake the type system stops being able to catch. [`Heap::is_live`] is how a
    /// caller checks, and every read through a handle checks anyway.
    #[must_use]
    pub const fn handle(self) -> GcRef {
        self.handle
    }

    /// The handle as a [`Value`].
    #[must_use]
    pub fn to_value(self) -> Value {
        self.handle.to_value()
    }
}

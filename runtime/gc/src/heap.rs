//! The heap, the collector, and the rooting API.

use std::cell::{Cell, RefCell};
use std::marker::PhantomData;

use crisol_value::{Attributes, ShapeId, Value};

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

/// An object: its shape, one value per slot the shape names, and what it inherits from.
#[derive(Debug)]
struct Object {
    shape: ShapeId,
    slots: Vec<Value>,
    /// Its `[[Prototype]]`, or `None` for an object at the end of the chain.
    ///
    /// A `GcRef` rather than a `Value` because a prototype is an object or nothing — there is
    /// no boxed form to get wrong — and because the collector has to trace it, which is easier
    /// to not forget when the type says it is a reference.
    prototype: Option<GcRef>,
    /// Engine-private state: a closure's function index and its captured values.
    ///
    /// **Separate from `slots`, and that separation is the whole point.** Properties are
    /// addressed by *shape*, and a shape assigns slot numbers from zero — so a closure keeping
    /// its function index in slot zero lost it the moment anything stored a property on the
    /// function. `class C {}` does exactly that: it stores `prototype` on the constructor,
    /// which took slot zero and overwrote the index, and the constructor silently stopped
    /// being callable.
    ///
    /// Traced like any other reference, because captures are values the program can still
    /// reach.
    internals: Vec<Value>,
    /// Indexed elements, for an array. `None` for an ordinary object.
    ///
    /// Separate from `slots` because those are addressed by *shape*: every distinct property
    /// name adds a shape. Storing `a[0]`, `a[1]`, … as named properties would give a thousand
    /// element array a thousand shapes, and a dynamic index would have to format a number into
    /// a string to look one up.
    ///
    /// `None` rather than an empty vector, so `[]` and `{}` stay distinguishable — the first
    /// has a `length` and the second does not.
    elements: Option<Vec<Value>>,
    /// The characters, for a string. `None` for everything else.
    ///
    /// A string is a heap cell like an object because a `Value` carries 48 bits and text does
    /// not fit in them. It is *not* an object in the language's sense — it has no properties
    /// and no shape that matters — but it is collected the same way, which is what it needs
    /// from here.
    ///
    /// Holds no references, so the collector traces nothing through it.
    text: Option<Box<str>>,
    /// The bytes, for an `ArrayBuffer`. `None` for everything else.
    ///
    /// A raw byte store, not a `Vec<Value>` of small numbers: an `ArrayBuffer` holds bytes, and
    /// a `Value` per byte would cost eight times the memory it models and read each one through
    /// the number-boxing path. Like `text` it holds no references, so the collector traces
    /// nothing through it, and like `text` its length is fixed once set — every `ArrayBuffer`
    /// but a resizable one, which is not implemented.
    bytes: Option<Box<[u8]>>,
    /// What each property permits, for the ones that are not the default.
    ///
    /// **Per object rather than in the shape**, which is not where a production engine puts
    /// them. A shape would let every object sharing it answer without a lookup, and would mean
    /// rebuilding the shape chain whenever `defineProperty` changes an existing property —
    /// attributes do not affect *layout*, so the chain would be rebuilt for something it does
    /// not describe.
    ///
    /// The cost is that attribute lookup is not shape-cached. The benefit is that an object
    /// nobody calls `defineProperty` on carries **nothing** — the map is absent, not empty,
    /// which is eight bytes against the forty-eight an empty `HashMap` occupies inline. Every
    /// cell in the heap pays for this field, including the free ones.
    #[expect(
        clippy::box_collection,
        reason = "the point is the *inline* size: every cell in the heap carries this field, \
                  free ones included, and `Option<Box<_>>` is eight bytes against a `HashMap`'s \
                  forty-eight. The extra allocation happens only for an object that actually \
                  has attributes."
    )]
    attributes: Option<Box<std::collections::HashMap<u32, Attributes>>>,
    /// Slots a `delete` has removed, though the shape still names them.
    ///
    /// **A tombstone rather than a new shape.** Removing a property from a shape means an
    /// object whose layout no longer matches the chain that describes it, which a real engine
    /// answers by leaving the shape world entirely for a dictionary. Marking the slot keeps one
    /// representation, at the price of a lookup on every read of a property that *was* deleted
    /// — and of the slot staying allocated.
    ///
    /// Absent rather than empty, for the same reason as `attributes`.
    #[expect(clippy::box_collection, reason = "as for `attributes` above")]
    deleted: Option<Box<std::collections::HashSet<u32>>>,
}

#[derive(Debug)]
enum State {
    Live { object: Object, marked: bool },
    Free,
}

#[derive(Debug)]
struct Entry {
    generation: u16,
    state: State,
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
/// # Interior mutability
///
/// `alloc` and `collect` take `&self`. They have to: a scope guard that restored the root
/// stack on drop while allocation held `&mut self` would make two live scopes impossible, and
/// nested scopes are the normal shape of a call stack.
#[derive(Debug, Default)]
pub struct Heap {
    /// A source of roots the shadow stack does not hold — compiled frames, once a program has
    /// registered its stack maps.
    ///
    /// `None` means there are none, which is the truth for an embedder running no compiled
    /// code. It is *not* a default that silently loses roots: a compiled program installs one
    /// before it runs anything, and `collect` refuses when compiled frames exist without it.
    extra_roots: RefCell<ExtraRoots>,
    cells: RefCell<Vec<Entry>>,
    free: RefCell<Vec<u32>>,
    roots: RefCell<Vec<GcRef>>,
    /// The byte stores that live outside their object, keyed by the object's slot: a
    /// `SharedArrayBuffer`'s once another agent can see it (D-422). Empty — and never consulted —
    /// in a program that starts no agent.
    shared: RefCell<std::collections::HashMap<u32, Arc<SharedBytes>>>,
    stress: Cell<bool>,
    stats: Cell<Stats>,
    /// The cell count past which the table grows only after a collection; zero until the first
    /// collection, which is then due at [`MIN_GROW_AT`] cells.
    grow_at: Cell<usize>,
}

/// The least cell count the table grows to before a program's heap collects (D-439).
const MIN_GROW_AT: usize = 1 << 16;

impl Heap {
    /// An empty heap.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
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

    /// How many objects are live.
    #[must_use]
    pub fn live(&self) -> usize {
        self.cells
            .borrow()
            .iter()
            .filter(|cell| matches!(cell.state, State::Live { .. }))
            .count()
    }

    /// Whether a handle still refers to the object it was made for.
    ///
    /// False for a handle whose object has been collected, *including* when the slot has since
    /// been reused — that is what the generation is for.
    #[must_use]
    pub fn is_live(&self, handle: GcRef) -> bool {
        self.cells
            .borrow()
            .get(handle.slot() as usize)
            .is_some_and(|cell| {
                cell.generation == handle.generation() && matches!(cell.state, State::Live { .. })
            })
    }

    /// The shape of the object a handle refers to.
    #[must_use]
    pub fn shape_of(&self, handle: GcRef) -> Option<ShapeId> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => Some(object.shape),
            State::Free => None,
        }
    }

    /// Reads a slot.
    #[must_use]
    pub fn get(&self, handle: GcRef, slot: u32) -> Option<Value> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => object.slots.get(slot as usize).copied(),
            State::Free => None,
        }
    }

    /// Writes a slot, returning whether it existed.
    pub fn set(&self, handle: GcRef, slot: u32, value: Value) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => match object.slots.get_mut(slot as usize) {
                Some(existing) => {
                    *existing = value;
                    true
                }
                None => false,
            },
            State::Free => false,
        }
    }

    /// Moves `handle` to `shape`, growing it to `slots` values.
    ///
    /// An object literal is lowered as an empty allocation followed by one `PropertyStore` per
    /// property, and a shape names the properties an object has — so storing a *new* property
    /// has to move the object to the shape that includes it. Without this, an object allocated
    /// at the root shape could never gain a property, which is every object literal.
    ///
    /// Returns whether it happened. It refuses two things:
    ///
    /// - a stale handle, like every other accessor here;
    /// - **any request that would shrink the object**, because the slots past the new end hold
    ///   values, and dropping them would make the collector stop tracing references that the
    ///   object still logically owns. A transition that removes a property has to be written as
    ///   an explicit rebuild, so that the values being discarded are discarded *visibly*.
    ///
    /// New slots arrive as `undefined` rather than uninitialised: a slot holding a plausible
    /// bit pattern is the worst case for a precise collector, which would read it as a
    /// reference and follow it.
    pub fn transition(&self, handle: GcRef, shape: ShapeId, slots: usize) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                if slots < object.slots.len() {
                    return false;
                }
                object.slots.resize(slots, Value::UNDEFINED);
                object.shape = shape;
                true
            }
            State::Free => false,
        }
    }

    /// What the property in `slot` permits.
    ///
    /// Absent means the default an assignment creates: writable, enumerable and configurable.
    #[must_use]
    pub fn attributes_of(&self, handle: GcRef, slot: u32) -> Attributes {
        let cells = self.cells.borrow();
        let Some(cell) = cells.get(handle.slot() as usize) else {
            return Attributes::DATA;
        };
        if cell.generation != handle.generation() {
            return Attributes::DATA;
        }
        match &cell.state {
            State::Live { object, .. } => object
                .attributes
                .as_ref()
                .and_then(|map| map.get(&slot).copied())
                .unwrap_or(Attributes::DATA),
            State::Free => Attributes::DATA,
        }
    }

    /// Sets what the property in `slot` permits.
    pub fn set_attributes(&self, handle: GcRef, slot: u32, attributes: Attributes) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                if attributes == Attributes::DATA {
                    // The default is the absence of an entry, so an object returned to it stops
                    // carrying one.
                    if let Some(map) = object.attributes.as_mut() {
                        map.remove(&slot);
                    }
                } else {
                    object
                        .attributes
                        .get_or_insert_with(Box::default)
                        .insert(slot, attributes);
                }
                true
            }
            State::Free => false,
        }
    }

    /// Whether the property in `slot` has been deleted.
    #[must_use]
    pub fn is_deleted(&self, handle: GcRef, slot: u32) -> bool {
        let cells = self.cells.borrow();
        let Some(cell) = cells.get(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &cell.state {
            State::Live { object, .. } => object
                .deleted
                .as_ref()
                .is_some_and(|set| set.contains(&slot)),
            State::Free => false,
        }
    }

    /// Marks the property in `slot` deleted, or brings it back.
    ///
    /// Re-assigning a deleted property revives it: the shape still names the slot, so the
    /// tombstone is the only thing that made it absent.
    pub fn set_deleted(&self, handle: GcRef, slot: u32, deleted: bool) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                if deleted {
                    object.deleted.get_or_insert_with(Box::default).insert(slot);
                    // The value goes too, or the collector keeps whatever it pointed at alive
                    // for as long as the object lives.
                    if let Some(existing) = object.slots.get_mut(slot as usize) {
                        *existing = Value::UNDEFINED;
                    }
                } else if let Some(set) = object.deleted.as_mut() {
                    set.remove(&slot);
                }
                true
            }
            State::Free => false,
        }
    }

    /// Turns `handle` into a string holding `text`.
    ///
    /// Separate from allocation for the same reason `make_array` is: the cell is allocated
    /// first so it is rooted, and only then filled.
    pub fn make_string(&self, handle: GcRef, text: &str) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                object.text = Some(text.into());
                true
            }
            State::Free => false,
        }
    }

    /// The characters of `handle`, if it is a string.
    ///
    /// Takes a closure rather than returning the text, so a caller cannot hold a borrow of the
    /// heap across an allocation — which is how a collection would find the cells already
    /// borrowed and panic.
    pub fn with_text<R>(&self, handle: GcRef, body: impl FnOnce(&str) -> R) -> Option<R> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => object.text.as_deref().map(body),
            State::Free => None,
        }
    }

    /// Turns `handle` into a string holding WTF-8 `bytes` that encode a lone surrogate (D-395).
    ///
    /// **Kept in the byte store, with `text` left empty**, so a well-formed string — every string
    /// but these — is laid out and read exactly as before, and no cell grows a flag: a string cell
    /// with no `text` is one of these. The caller guarantees the bytes are canonical WTF-8 that is
    /// not UTF-8; a well-formed string belongs in [`Heap::make_string`].
    pub fn make_wtf8_string(&self, handle: GcRef, bytes: &[u8]) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                object.text = None;
                object.bytes = Some(bytes.into());
                true
            }
            State::Free => false,
        }
    }

    /// A string cell's contents as WTF-8, and whether they are well-formed (so also UTF-8).
    ///
    /// The faithful read: a lone surrogate comes back as itself, where [`Heap::with_text`] has no
    /// `str` to give. Only meaningful on a cell the value tags call a string — a BigInt keeps its
    /// digits in the same byte store.
    pub fn with_wtf8<R>(&self, handle: GcRef, body: impl FnOnce(&[u8], bool) -> R) -> Option<R> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => match (&object.text, &object.bytes) {
                (Some(text), _) => Some(body(text.as_bytes(), true)),
                (None, Some(bytes)) => Some(body(bytes, false)),
                (None, None) => None,
            },
            State::Free => None,
        }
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
        let cells = self.cells.borrow();
        let read = |handle: GcRef| -> Option<(&[u8], bool)> {
            let cell = cells.get(handle.slot() as usize)?;
            if cell.generation != handle.generation() {
                return None;
            }
            match &cell.state {
                State::Live { object, .. } => match (&object.text, &object.bytes) {
                    (Some(text), _) => Some((text.as_bytes(), true)),
                    (None, Some(bytes)) => Some((bytes, false)),
                    (None, None) => None,
                },
                State::Free => None,
            }
        };
        let (a, b) = (read(left)?, read(right)?);
        Some(a == b)
    }

    /// The whole byte store of `handle`, if it has one, without copying it out.
    ///
    /// The counterpart of [`Heap::with_text`] for the byte store, and for the same reason: a
    /// caller that only reads the bytes — a BigInt decoding its digits (D-248) is the motivating
    /// case — would otherwise take a `Vec` copy through [`Heap::read_bytes`] on every access.
    /// The closure keeps the borrow from outliving the call.
    pub fn with_bytes<R>(&self, handle: GcRef, body: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => match object.bytes.as_deref() {
                Some(bytes) => Some(body(bytes)),
                None => {
                    let shared = self.shared_store(handle)?;
                    Some(body(&shared.read(0, shared.len())?))
                }
            },
            State::Free => None,
        }
    }

    /// Turns `handle` into an array of `length` elements, all `undefined`.
    ///
    /// Separate from allocation so an array is still an object first — it has a shape, a
    /// prototype and properties like anything else, and only additionally a run of elements.
    pub fn make_array(&self, handle: GcRef, length: usize) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                // **A fresh array of a given length is all holes**, not `undefined` — `new Array(5)`
                // and `a.length = 5` both leave the slots absent, and a method building a result
                // fills the ones it sets and leaves the rest holes (D-286). A read of a hole is
                // still `undefined`; what changes is that `in` and the hole-skipping methods now see
                // it as absent.
                object.elements = Some(vec![Value::EMPTY; length]);
                true
            }
            State::Free => false,
        }
    }

    /// Shortens an array to `length`, keeping the elements that remain.
    ///
    /// Distinct from `make_array`, which *replaces* the elements — calling that to shorten a
    /// filled array silently discards everything in it, which is exactly what a `filter` that
    /// sized its result afterwards did.
    ///
    /// Growing is not this operation's job and is refused, so a caller that meant to extend
    /// cannot quietly get a shorter array instead.
    pub fn truncate_elements(&self, handle: GcRef, length: usize) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                let Some(elements) = object.elements.as_mut() else {
                    return false;
                };
                if length > elements.len() {
                    return false;
                }
                elements.truncate(length);
                true
            }
            State::Free => false,
        }
    }

    /// How many elements `handle` has, or `None` if it is not an array.
    #[must_use]
    pub fn element_count(&self, handle: GcRef) -> Option<usize> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => object.elements.as_ref().map(Vec::len),
            State::Free => None,
        }
    }

    /// Reads an element, or `None` if this is not an array or the index is past the end.
    #[must_use]
    pub fn element(&self, handle: GcRef, index: usize) -> Option<Value> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => object.elements.as_ref()?.get(index).copied(),
            State::Free => None,
        }
    }

    /// Runs `body` over every element of `handle` in place, holes included, or answers `None` if
    /// it is not an array.
    ///
    /// **One borrow for a whole scan**, where [`Heap::element`] takes one per read. A caller
    /// walking a long run — a `Map` lookup, a collection iterator skipping tombstones — pays a
    /// slice index per element instead of a borrow and a generation check. `body` must not
    /// allocate or write the heap; reading other cells (a string's text) is fine.
    pub fn with_elements<R>(&self, handle: GcRef, body: impl FnOnce(&[Value]) -> R) -> Option<R> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => object.elements.as_deref().map(body),
            State::Free => None,
        }
    }

    /// [`Heap::with_elements`] that also hands `body` the cell's own byte store, if it has one —
    /// never a shared one.
    ///
    /// For an array that keeps a side table of plain numbers next to its elements: a `Map` or
    /// `Set` backing array's hash index (D-455), which a lookup reads in the same borrow as the
    /// entries it points at. The same rules as `with_elements`: `body` must not allocate or write
    /// the heap.
    pub fn with_elements_and_bytes<R>(
        &self,
        handle: GcRef,
        body: impl FnOnce(&[Value], Option<&[u8]>) -> R,
    ) -> Option<R> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => object
                .elements
                .as_deref()
                .map(|elements| body(elements, object.bytes.as_deref())),
            State::Free => None,
        }
    }

    /// Replaces `handle`'s own byte store with `bytes`, or removes it with `None` — without the
    /// zeroed copy [`Heap::attach_bytes`] makes first. Returns whether the cell is live.
    ///
    /// Allocates nothing on the collector's heap, so it never collects.
    pub fn set_bytes(&self, handle: GcRef, bytes: Option<Box<[u8]>>) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                object.bytes = bytes;
                true
            }
            State::Free => false,
        }
    }

    /// Makes `handle` an array holding exactly `elements`, replacing any it had.
    ///
    /// The bulk form of [`Heap::set_element`], for building a whole run at once without a borrow
    /// and a bounds check per element.
    pub fn replace_elements(&self, handle: GcRef, elements: Vec<Value>) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                object.elements = Some(elements);
                true
            }
            State::Free => false,
        }
    }

    /// Writes an element, growing the array if `index` is past the end.
    ///
    /// Growing is what `a[5] = 1` on a three-element array does, and the skipped indices become
    /// *holes* — the `EMPTY` marker, which `in`, `hasOwnProperty`, enumeration, and the methods
    /// that skip holes tell apart from a slot holding `undefined` (D-282). A JS-visible read of a
    /// hole still answers `undefined`; the distinction lives in the store, not in what `a[4]`
    /// evaluates to.
    pub fn set_element(&self, handle: GcRef, index: usize, value: Value) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                let Some(elements) = object.elements.as_mut() else {
                    return false;
                };
                if index >= elements.len() {
                    // The skipped indices are **holes**, not `undefined`: a longer array created by
                    // `a[5] = x` skips 3 and 4, and the marker distinguishes an absent slot from one
                    // holding `undefined` for `in`, enumeration, and the methods that skip holes
                    // (D-282).
                    elements.resize(index + 1, Value::EMPTY);
                }
                elements[index] = value;
                true
            }
            State::Free => false,
        }
    }

    /// Attaches a fixed-length, zeroed byte store of `length` bytes, replacing any it had.
    ///
    /// An `ArrayBuffer`'s backing store. Separate from `elements`, which are `Value`s.
    pub fn attach_bytes(&self, handle: GcRef, length: usize) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                object.bytes = Some(vec![0u8; length].into_boxed_slice());
                if !self.shared.borrow().is_empty() {
                    self.shared.borrow_mut().remove(&handle.slot());
                }
                true
            }
            State::Free => false,
        }
    }

    /// How many bytes `handle`'s store holds, or `None` if it has none.
    #[must_use]
    pub fn byte_len(&self, handle: GcRef) -> Option<usize> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => match object.bytes.as_ref() {
                Some(bytes) => Some(bytes.len()),
                None => self.shared_store(handle).map(|shared| shared.len()),
            },
            State::Free => None,
        }
    }

    /// Reads `count` bytes at `offset`, or `None` if the store is absent or the range is past
    /// its end.
    #[must_use]
    pub fn read_bytes(&self, handle: GcRef, offset: usize, count: usize) -> Option<Vec<u8>> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => match object.bytes.as_ref() {
                Some(bytes) => bytes
                    .get(offset..offset.checked_add(count)?)
                    .map(<[u8]>::to_vec),
                None => self.shared_store(handle)?.read(offset, count),
            },
            State::Free => None,
        }
    }

    /// Writes `data` at `offset`, returning whether the range fit inside the store.
    pub fn write_bytes(&self, handle: GcRef, offset: usize, data: &[u8]) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                let Some(end) = offset.checked_add(data.len()) else {
                    return false;
                };
                if object.bytes.is_none() {
                    return self
                        .shared_store(handle)
                        .is_some_and(|shared| shared.write(offset, data));
                }
                match object
                    .bytes
                    .as_mut()
                    .and_then(|bytes| bytes.get_mut(offset..end))
                {
                    Some(slice) => {
                        slice.copy_from_slice(data);
                        true
                    }
                    None => false,
                }
            }
            State::Free => false,
        }
    }

    /// Resizes `handle`'s byte store to `length` bytes, keeping the bytes that still fit and
    /// zeroing any it gains — a resizable `ArrayBuffer`'s `resize`. Returns whether there was a
    /// store to resize.
    pub fn resize_bytes(&self, handle: GcRef, length: usize) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => match object.bytes.take() {
                Some(bytes) => {
                    let mut grown = bytes.into_vec();
                    grown.resize(length, 0);
                    object.bytes = Some(grown.into_boxed_slice());
                    true
                }
                None => self
                    .shared_store(handle)
                    .is_some_and(|shared| shared.grow(length)),
            },
            State::Free => false,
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
        let mut cells = self.cells.borrow_mut();
        let cell = cells.get_mut(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        let State::Live { object, .. } = &mut cell.state else {
            return None;
        };
        let bytes = object.bytes.take()?;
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
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        let State::Live { object, .. } = &mut cell.state else {
            return false;
        };
        object.bytes = None;
        self.shared.borrow_mut().insert(handle.slot(), store);
        true
    }

    /// Reads engine-private state, which no property access can reach.
    #[must_use]
    pub fn internal(&self, handle: GcRef, index: u32) -> Option<Value> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => object.internals.get(index as usize).copied(),
            State::Free => None,
        }
    }

    /// Writes engine-private state, returning whether the index existed.
    pub fn set_internal(&self, handle: GcRef, index: u32, value: Value) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => match object.internals.get_mut(index as usize) {
                Some(existing) => {
                    *existing = value;
                    true
                }
                None => false,
            },
            State::Free => false,
        }
    }

    /// What `handle` inherits from, if anything.
    #[must_use]
    pub fn prototype_of(&self, handle: GcRef) -> Option<GcRef> {
        let cells = self.cells.borrow();
        let cell = cells.get(handle.slot() as usize)?;
        if cell.generation != handle.generation() {
            return None;
        }
        match &cell.state {
            State::Live { object, .. } => object.prototype,
            State::Free => None,
        }
    }

    /// Sets what `handle` inherits from, returning whether it happened.
    ///
    /// No cycle check. `a.__proto__ = b; b.__proto__ = a` would make a property lookup loop
    /// forever, and the specification forbids it — but the check belongs where prototypes are
    /// *assigned* from source, not here, because the constructor path cannot produce a cycle
    /// and would pay for the walk on every `new`.
    pub fn set_prototype(&self, handle: GcRef, prototype: Option<GcRef>) -> bool {
        let mut cells = self.cells.borrow_mut();
        let Some(cell) = cells.get_mut(handle.slot() as usize) else {
            return false;
        };
        if cell.generation != handle.generation() {
            return false;
        }
        match &mut cell.state {
            State::Live { object, .. } => {
                object.prototype = prototype;
                true
            }
            State::Free => false,
        }
    }

    /// Runs a collection.
    ///
    /// Mark from the roots, sweep what was not reached. Precise rather than conservative: the
    /// roots are exactly the shadow stack, and an object's outgoing references are exactly the
    /// slot values that carry an address, so nothing is retained because an integer happened
    /// to look like a pointer.
    pub fn collect(&self) -> Collected {
        let marked = self.mark();
        let (swept, retired) = self.sweep();
        crate::memory::collected();
        // The cell table may grow to twice what survived before the next collection (D-439).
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
        let mut worklist: Vec<GcRef> = self.roots.borrow().clone();
        // Roots the shadow stack cannot see. Compiled machine code holds values in registers
        // and frame slots and pushes nothing, so without this every one of them looks like
        // garbage — and marking would free values a running program is still using (§3.1).
        //
        // A callback rather than a direct call into the runtime: the collector defines the
        // hole and whoever knows how to walk a native stack fills it. Reversing that would
        // make this crate depend on the ABI crate, which depends on this one to allocate.
        if let Some(extra) = self.extra_roots.borrow().0.as_ref() {
            worklist.extend(extra());
        }
        let mut marked = 0;

        while let Some(handle) = worklist.pop() {
            let mut cells = self.cells.borrow_mut();
            let Some(cell) = cells.get_mut(handle.slot() as usize) else {
                continue;
            };
            if cell.generation != handle.generation() {
                continue;
            }
            let State::Live {
                object,
                marked: bit,
            } = &mut cell.state
            else {
                continue;
            };
            if *bit {
                // Already seen. This is what stops a cycle from looping forever, and it is
                // the whole reason a cyclic graph is collectable at all.
                continue;
            }
            *bit = true;
            marked += 1;

            // Collected before releasing the borrow: the worklist cannot be extended while
            // `cells` is held, and re-borrowing per child would be a borrow error rather
            // than merely slow.
            // The prototype is traced like any slot. Missing it would free a class's shared
            // prototype the moment nothing else referred to it — and every instance would go
            // on pointing at a reclaimed object, which is the use-after-free §3.1 names.
            let mut children: Vec<GcRef> = object
                .slots
                .iter()
                .filter_map(|value| value.as_address().map(GcRef::from_address))
                .collect();
            children.extend(object.prototype);
            children.extend(
                object
                    .internals
                    .iter()
                    .filter_map(|value| value.as_address().map(GcRef::from_address)),
            );
            children.extend(
                object
                    .elements
                    .iter()
                    .flatten()
                    .filter_map(|value| value.as_address().map(GcRef::from_address)),
            );
            drop(cells);
            worklist.extend(children);
        }
        marked
    }

    /// Frees everything unmarked, clearing the mark bits as it goes.
    fn sweep(&self) -> (usize, usize) {
        let mut cells = self.cells.borrow_mut();
        let mut free = self.free.borrow_mut();
        let mut shared = self.shared.borrow_mut();
        let mut swept = 0;
        let mut retired = 0;

        for (index, cell) in cells.iter_mut().enumerate() {
            let State::Live { marked, .. } = &mut cell.state else {
                continue;
            };
            if *marked {
                *marked = false;
                continue;
            }
            cell.state = State::Free;
            if !shared.is_empty() {
                shared.remove(&u32::try_from(index).expect("slots fit in u32"));
            }
            swept += 1;
            match cell.generation.checked_add(1) {
                Some(next) => {
                    cell.generation = next;
                    free.push(u32::try_from(index).expect("slots fit in u32"));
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
    /// trigger ([`crate::memory::collection_due`]), or the cell table is about to grow past
    /// [`Heap::grow_at`]. The second is what bounds a loop of small garbage: a cell is a fat record
    /// and the table never shrinks, so letting it grow without collecting kept every cell a loop
    /// ever made — a 256 MiB limit was spent on empty objects in under a second.
    fn collection_due(&self) -> bool {
        if crate::memory::limit() == usize::MAX {
            return false;
        }
        crate::memory::collection_due()
            || (self.free.borrow().is_empty()
                && self.cells.borrow().len() >= self.grow_at.get().max(MIN_GROW_AT))
    }

    fn allocate(&self, shape: ShapeId, slots: usize, internals: usize) -> GcRef {
        // On every allocation under stress; otherwise once the bytes in use pass the trigger
        // (D-439) — before, nothing collected unless a program asked, and a loop of garbage grew
        // until the machine ran out.
        if self.stress.get() || self.collection_due() {
            self.collect();
        }

        let object = Object {
            shape,
            slots: vec![Value::UNDEFINED; slots],
            prototype: None,
            internals: vec![Value::UNDEFINED; internals],
            elements: None,
            text: None,
            bytes: None,
            attributes: None,
            deleted: None,
        };

        let handle = match self.free.borrow_mut().pop() {
            Some(index) => {
                let mut cells = self.cells.borrow_mut();
                let cell = &mut cells[index as usize];
                cell.state = State::Live {
                    object,
                    marked: false,
                };
                GcRef::new(index, cell.generation)
            }
            None => {
                let mut cells = self.cells.borrow_mut();
                let index = u32::try_from(cells.len()).expect("slots fit in u32");
                cells.push(Entry {
                    generation: 0,
                    state: State::Live {
                        object,
                        marked: false,
                    },
                });
                GcRef::new(index, 0)
            }
        };

        let mut stats = self.stats.get();
        stats.allocated += 1;
        self.stats.set(stats);
        handle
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

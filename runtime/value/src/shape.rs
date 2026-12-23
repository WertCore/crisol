//! Hidden classes.
//!
//! An object does not carry its own property names. It carries a [`ShapeId`] and a flat array
//! of values, and the shape says which name lives in which slot. Objects built the same way
//! share a shape, so the names are stored once for all of them rather than once each — which
//! is the same argument as `crisol-style`'s interner (D-21), applied to a different kind of
//! repetition.
//!
//! # Shapes form a tree, not a set
//!
//! Adding a property to a shape *transitions* to another shape, and the transition is
//! remembered. So `{}` → `.x` → `.y` is walked once and reused forever: every object literal
//! `{x: 1, y: 2}` in a program arrives at the same [`ShapeId`] without comparing any names.
//!
//! The tree is why property *order* is part of a shape's identity. `{x, y}` and `{y, x}` are
//! different shapes, which is not an implementation artefact — JavaScript specifies insertion
//! order for string keys, and `Object.keys` has to produce it.
//!
//! # What lookup costs
//!
//! A shape stores only the property it adds, so finding a name walks the chain to the root:
//! O(properties). Storing a flat map per shape would make lookup O(1) and the memory O(n²)
//! across a transition chain, which is the wrong trade for the objects programs actually
//! build.
//!
//! ROADMAP §3.4 is explicit that the generic path is expected to be the common one in v1 and
//! that the answer is a per-site monomorphic cache: a call site remembers the last shape it
//! saw and the slot it resolved to, so the walk happens once per site rather than once per
//! access. That cache belongs to the IR (M11), not here. What belongs here is a lookup whose
//! answer is stable enough to cache, which is why [`ShapeId`] is dense and comparable.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::key::PropertyKey;

/// Identifies a shape.
///
/// Dense and `Copy` so a per-site cache can hold one and compare it with an integer compare
/// (ROADMAP §3.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShapeId(u32);

impl ShapeId {
    /// The index, for a caller keeping its own side table.
    #[inline]
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }

    /// The shape whose [`ShapeId::index`] is `index`, for a store that keeps the bare number — the
    /// collector's cell header (D-463). Says nothing about whether such a shape exists.
    #[inline]
    #[must_use]
    pub const fn from_index(index: u32) -> Self {
        Self(index)
    }

    /// The shape's number within its own table, without the bits naming the table (D-469): what a
    /// printout shows, so it does not depend on how many other tables are live.
    #[inline]
    #[must_use]
    pub const fn local(self) -> u32 {
        self.0 & LOCAL_MASK
    }
}

/// What a property permits, beyond holding a value.
///
/// **Assignment and `defineProperty` default to opposite ends of this.** `o.x = 1` creates a
/// property that is writable, enumerable and configurable; `Object.defineProperty(o, "x", {})`
/// creates one that is none of those. Getting that backwards makes a defined property behave
/// like an assigned one, which every test of the difference catches and nothing else does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Attributes {
    /// Whether a write is allowed. A write to a non-writable property is silently ignored
    /// outside strict mode, which is why it is not an error here.
    pub writable: bool,
    /// Whether `Object.keys` and `for-in` see it.
    pub enumerable: bool,
    /// Whether it can be deleted or redefined.
    pub configurable: bool,
    /// Whether the slot holds a getter and setter rather than a value.
    ///
    /// **An accessor is a property whose value is computed**, so the slot cannot hold what the
    /// program sees — it holds the pair of functions that produce and receive it. Reading and
    /// writing such a property means *calling* something, which is why this has to be known at
    /// the point of access rather than inferred from what the slot contains.
    pub accessor: bool,
}

impl Attributes {
    /// What `o.x = 1` creates: everything permitted.
    pub const DATA: Self = Self {
        writable: true,
        enumerable: true,
        configurable: true,
        accessor: false,
    };

    /// What `Object.defineProperty` creates when the descriptor says nothing: nothing
    /// permitted.
    pub const DEFINED: Self = Self {
        writable: false,
        enumerable: false,
        configurable: false,
        accessor: false,
    };
}

impl Default for Attributes {
    fn default() -> Self {
        Self::DATA
    }
}

impl Attributes {
    /// The four flags as bits: writable 1, enumerable 2, configurable 4, accessor 8 — what a
    /// shape keeps for the property it adds (D-478).
    #[must_use]
    pub const fn bits(self) -> u8 {
        (self.writable as u8)
            | (self.enumerable as u8) << 1
            | (self.configurable as u8) << 2
            | (self.accessor as u8) << 3
    }

    /// The attributes [`Attributes::bits`] answered.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self {
            writable: bits & 1 != 0,
            enumerable: bits & 2 != 0,
            configurable: bits & 4 != 0,
            accessor: bits & 8 != 0,
        }
    }
}

/// What a shape fixes about its properties' attributes, for every object at it (D-478), by the
/// shape's local number: `None` for a shape whose properties all have [`Attributes::DATA`], else
/// the attributes of slots `0..len` — slots past the end are `DATA`. A shape that adds a `DATA`
/// property shares its parent's entry, so a branch of the tree pays once.
///
/// **Shared with the heap**, which answers an object's attributes from it when the object keeps no
/// map of its own: V8's descriptor array, where a function's read-only `length` and `name` live
/// once per map rather than once per function. Written only by [`Shapes::add_with`].
pub type FixedAttributes = Rc<FixedTable>;

/// The table behind [`FixedAttributes`].
#[derive(Debug, Default)]
pub struct FixedTable {
    entries: RefCell<Vec<Option<Rc<[Attributes]>>>>,
    /// The entries' length: no shape numbered past it fixes anything, so the common answer is one
    /// compare.
    len: std::cell::Cell<u32>,
}

impl FixedTable {
    /// What `shape` fixes: the attributes of its slots `0..len`, the rest `DATA`; `None` when it
    /// fixes nothing.
    #[inline]
    #[must_use]
    pub fn entry(&self, shape: ShapeId) -> Option<Rc<[Attributes]>> {
        let local = shape.local();
        if local >= self.len.get() {
            return None;
        }
        self.entries.borrow().get(local as usize)?.clone()
    }

    /// The attributes `shape` fixes for its property in `slot`, if it fixes any.
    #[inline]
    #[must_use]
    pub fn attribute(&self, shape: ShapeId, slot: u32) -> Option<Attributes> {
        let local = shape.local();
        if local >= self.len.get() {
            return None;
        }
        self.entries
            .borrow()
            .get(local as usize)?
            .as_ref()?
            .get(slot as usize)
            .copied()
    }

    /// Whether `shape` may fix anything — `false` means it fixes nothing — answered with one
    /// compare: the shapes that fix anything are few and made early, so nearly every shape an
    /// object is made at or moves to numbers past the last of them.
    #[inline(always)]
    #[must_use]
    pub fn may_fix(&self, shape: ShapeId) -> bool {
        shape.local() < self.len.get()
    }

    /// Whether `shape` fixes anything: one compare for nearly every shape.
    #[inline]
    #[must_use]
    pub fn fixes(&self, shape: ShapeId) -> bool {
        let local = shape.local();
        local < self.len.get()
            && self
                .entries
                .borrow()
                .get(local as usize)
                .is_some_and(Option::is_some)
    }

    fn set(&self, shape: ShapeId, entry: Rc<[Attributes]>) {
        let at = shape.local() as usize;
        let mut entries = self.entries.borrow_mut();
        if entries.len() <= at {
            entries.resize(at + 1, None);
            self.len
                .set(u32::try_from(entries.len()).unwrap_or(u32::MAX));
        }
        entries[at] = Some(entry);
    }
}

/// Where a property's value lives in an object's slot array.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Slot(u32);

impl Slot {
    /// The index into the object's values.
    #[inline]
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }
}

/// One shape: what it adds to its parent, and where it can go next.
#[derive(Debug)]
struct ShapeData {
    /// The shape this one adds a property to. `None` only for a root.
    parent: Option<ShapeId>,
    /// The property this shape adds, and its slot. `None` only for a root.
    added: Option<(PropertyKey, Slot)>,
    /// How many properties this shape has in total.
    count: u32,
    /// The [`Attributes::bits`] of the property this shape adds (D-478).
    attributes: u8,
    /// Shapes reached by adding one more property.
    ///
    /// This is what makes the second object of a given literal free: the names were compared
    /// when the first one was built, and never again.
    transitions: Transitions,
    /// Whether property access on this object has to take the slow path (ROADMAP §3.2).
    exotic: bool,
    /// The [`ChainIndex`] that answers [`Shapes::lookup`] for this shape, once it has
    /// [`INDEX_FROM`] properties (D-443).
    index: Option<u32>,
}

/// A shape's transitions, in V8's `TransitionArray` forms (D-478): most shapes have none or one, so
/// those cost no allocation; a handful are a short list; only a shape many keys are added to keeps
/// a map. Each target's `added` and `attributes` say which key and attributes it is for, so a
/// transition is just the target's number and the key is not stored twice.
#[derive(Debug, Default)]
enum Transitions {
    /// A leaf: nothing was ever added to it.
    #[default]
    None,
    /// The one shape reached from here, the common case.
    One(ShapeId),
    /// Up to [`FEW_TRANSITIONS`], searched in order; the unused end holds [`NO_SHAPE`]. One
    /// allocation of 32 bytes.
    Few(Box<[ShapeId; FEW_TRANSITIONS]>),
    /// More: the `DATA` transitions by key, and any others in a list.
    Many(Box<ManyTransitions>),
}

/// [`Transitions::Many`].
#[derive(Debug)]
struct ManyTransitions {
    data: HashMap<PropertyKey, ShapeId>,
    other: Vec<ShapeId>,
}

// A transition table is two words, whatever form it takes.
const _: () = assert!(size_of::<Transitions>() == 16);

/// How many transitions a shape keeps in a list before it keeps a map.
const FEW_TRANSITIONS: usize = 8;
/// An unused place in [`Transitions::Few`]: no table hands this number out, since a table's last
/// local number is kept back.
const NO_SHAPE: ShapeId = ShapeId(u32::MAX);

/// Every property of one chain of shapes, by key (D-443).
///
/// **One table serves the whole chain.** Slots are handed out in order along a chain, so a shape
/// with `count` properties has exactly the table's entries whose slot is below `count` — its
/// ancestors can answer from the table its descendant extended. A child of the table's tip takes
/// the table over and adds its own key; a child of any other shape (a branch) starts a table of its
/// own. That keeps the memory one entry per property per branch, not the O(n²) of a map per shape
/// the module docs reject, and makes a miss — which the walk paid for in full, and which the memo
/// cannot help on a shape that was just made — one hash probe.
///
/// Each key maps to the shape that added it, whose `added` holds the slot: the same map type as
/// [`Transitions::Many`], so no second instantiation of the hash table is linked.
#[derive(Debug)]
struct ChainIndex {
    adders: HashMap<PropertyKey, ShapeId>,
    /// How many properties the table holds: the `count` of the shape that last extended it.
    tip: u32,
}

/// Every shape in a runtime.
///
/// Owns the tree. Shapes are never removed: a program's set of shapes is bounded by its
/// source text rather than by its data, so it reaches a fixed point early and stays there.
#[derive(Debug)]
pub struct Shapes {
    shapes: Vec<ShapeData>,
    ordinary_root: ShapeId,
    exotic_root: ShapeId,
    /// A memo of [`Shapes::lookup`] on shapes with many properties (D-439): `(shape, key)` →
    /// slot, absent answers included. A shape never changes once made, so an entry never goes
    /// stale; it is direct-mapped on the key's hash and the shape, so a collision only replaces.
    lookups: RefCell<Vec<Option<Memo>>>,
    /// The chains' tables (D-443), named by [`ShapeData::index`].
    indexes: Vec<ChainIndex>,
    /// This table's number space: every id it hands out is `space << LOCAL_BITS | n` (D-469).
    space: u32,
    /// The attributes shapes fix for their objects (D-478), shared with the heap.
    fixed: FixedAttributes,
    /// Whether the space belonged to a table that has since been dropped — see
    /// [`Shapes::recycled`].
    recycled: bool,
}

/// Bits of a [`ShapeId`] numbering shapes within one table; the bits above name the table.
///
/// **Ids are unique across every live table in the process (D-469)**, so an inline cache filled
/// by one runtime — one thread, one agent — can never match an object of another, though they run
/// the same compiled code: the cached header word holds the shape, and two runtimes' shapes never
/// share a number. Sixteen million shapes per runtime and 256 runtimes at once.
const LOCAL_BITS: u32 = 24;
const LOCAL_MASK: u32 = (1 << LOCAL_BITS) - 1;
/// The local number of [`Shapes::cell`] in every table (D-478).
pub const CELL_LOCAL: u32 = 2;
/// How many tables can be live at once.
const SPACES: u32 = 1 << (32 - LOCAL_BITS);

/// The next space never handed out, and the ones dropped tables gave back.
static NEXT_SPACE: AtomicU32 = AtomicU32::new(0);
static FREE_SPACES: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// A space for a new table, and whether it was used before: a returned one if any (the lowest, so
/// a lone runtime keeps space 0), else the next.
fn take_space() -> (u32, bool) {
    if let Ok(mut free) = FREE_SPACES.lock()
        && let Some(position) = free
            .iter()
            .enumerate()
            .min_by_key(|(_, space)| **space)
            .map(|(position, _)| position)
    {
        return (free.swap_remove(position), true);
    }
    let space = NEXT_SPACE.fetch_add(1, Ordering::Relaxed);
    assert!(
        space < SPACES,
        "more than {SPACES} shape tables at once: every runtime keeps one"
    );
    (space, false)
}

impl Drop for Shapes {
    fn drop(&mut self) {
        if let Ok(mut free) = FREE_SPACES.lock() {
            free.push(self.space);
        }
    }
}

/// One remembered lookup: the shape, the key, and where it is (or that it is absent).
type Memo = (ShapeId, PropertyKey, Option<Slot>);

/// How many entries [`Shapes::lookup`]'s memo holds (a power of two).
const LOOKUP_MEMO: usize = 1024;
/// Shapes with at most this many properties are walked without the memo: the walk is as cheap.
const LOOKUP_WALK: u32 = 8;
/// Shapes with at least this many properties answer from a [`ChainIndex`] (D-443): the global
/// object, the built-in prototypes, and anything else that grows that large.
const INDEX_FROM: u32 = 32;

impl Shapes {
    /// A table with the two roots in it.
    #[must_use]
    pub fn new() -> Self {
        let shapes = vec![ShapeData::root(false), ShapeData::root(true)];
        let (space, recycled) = take_space();
        let base = space << LOCAL_BITS;
        let mut table = Self {
            shapes,
            space,
            recycled,
            ordinary_root: ShapeId(base),
            exotic_root: ShapeId(base | 1),
            lookups: RefCell::new(Vec::new()),
            indexes: Vec::new(),
            fixed: Rc::default(),
        };
        // The cell shape, at its reserved number in every table (D-478).
        let cell = table.add(ShapeId(base), &PropertyKey::new("value"));
        debug_assert_eq!(cell.local(), CELL_LOCAL);
        table
    }

    /// The shape of a captured variable's cell (D-478): the root plus `value`, which every table
    /// makes third, so its local number is [`CELL_LOCAL`] in every runtime. An object literal
    /// `{value}` reaches it too, and nothing tells the two apart — which is what makes reading a
    /// cell in place exactly a property read.
    #[must_use]
    pub const fn cell(&self) -> ShapeId {
        ShapeId(self.space << LOCAL_BITS | CELL_LOCAL)
    }

    /// The table of attributes shapes fix (D-478), for the heap to answer from.
    #[must_use]
    pub fn fixed_attributes(&self) -> FixedAttributes {
        Rc::clone(&self.fixed)
    }

    /// The attributes `shape` gives the property in `slot`, for an object with none of its own
    /// (D-478): [`Attributes::DATA`] unless a property on the way to `shape` was added with others.
    #[must_use]
    pub fn attributes(&self, shape: ShapeId, slot: Slot) -> Attributes {
        self.fixed
            .attribute(shape, slot.0)
            .unwrap_or(Attributes::DATA)
    }

    /// Whether this table's numbers were used by a table that has since been dropped (D-469).
    ///
    /// **Its runtime must forget every inline cache before it makes an object**: a cache filled
    /// under the old table holds the old table's shape numbers, which this one will reuse for
    /// shapes of other layouts.
    #[must_use]
    pub const fn recycled(&self) -> bool {
        self.recycled
    }

    /// The shape of `{}`.
    #[must_use]
    pub const fn root(&self) -> ShapeId {
        self.ordinary_root
    }

    /// The shape of an exotic empty object — a `Proxy`, or anything else whose property
    /// access cannot be specialised (ROADMAP §3.2).
    #[must_use]
    pub const fn exotic_root(&self) -> ShapeId {
        self.exotic_root
    }

    /// The shape `index` names — what [`ShapeId::index`] answered — if there is one (D-451).
    #[must_use]
    pub fn id(&self, index: u32) -> Option<ShapeId> {
        (index >> LOCAL_BITS == self.space && ((index & LOCAL_MASK) as usize) < self.shapes.len())
            .then_some(ShapeId(index))
    }

    /// Whether access on this shape must take the slow path.
    ///
    /// One field read and one branch, which is the whole of §3.2's resolution: programs that
    /// never construct a `Proxy` pay one predictable branch rather than a check per access.
    #[must_use]
    pub fn is_exotic(&self, shape: ShapeId) -> bool {
        self.data(shape).exotic
    }

    /// How many properties a shape has.
    #[must_use]
    pub fn len(&self, shape: ShapeId) -> u32 {
        self.data(shape).count
    }

    /// Whether a shape has no properties.
    #[must_use]
    pub fn is_empty(&self, shape: ShapeId) -> bool {
        self.len(shape) == 0
    }

    /// The shape that results from adding `key` to `shape`.
    ///
    /// Adding a property the shape already has is not a transition — it is an assignment, and
    /// assignment does not change an object's shape. Returning the same id for that case is
    /// what stops `for (…) obj.x = i` from growing the tree once per iteration.
    pub fn add(&mut self, shape: ShapeId, key: &PropertyKey) -> ShapeId {
        self.add_with(shape, key, Attributes::DATA)
    }

    /// [`Shapes::add`] for a property every object reaching the new shape has with `attributes`
    /// (D-478): the shape keeps them, so no object needs a map of its own for them. A different
    /// transition from adding the same key with other attributes, so `{length, name}` built by
    /// assignment never reaches a function's shape, whose two are read-only.
    pub fn add_with(
        &mut self,
        shape: ShapeId,
        key: &PropertyKey,
        attributes: Attributes,
    ) -> ShapeId {
        if self.lookup(shape, key).is_some() {
            return shape;
        }
        let bits = attributes.bits();
        if let Some(existing) = self.transition(shape, key, bits) {
            return existing;
        }

        let parent = self.data(shape);
        let slot = Slot(parent.count);
        let count = parent.count + 1;
        let exotic = parent.exotic;

        let local = u32::try_from(self.shapes.len())
            .ok()
            .filter(|local| *local < LOCAL_MASK)
            .expect("a runtime's shapes fit in its number space");
        let id = ShapeId(self.space << LOCAL_BITS | local);
        let index = (count >= INDEX_FROM).then(|| self.index_for(shape, key, id));
        self.shapes.push(ShapeData {
            parent: Some(shape),
            added: Some((key.clone(), slot)),
            count,
            attributes: bits,
            transitions: Transitions::None,
            exotic,
            index,
        });
        self.remember(shape, key, bits, id);
        self.fix_attributes(shape, id, slot, attributes);
        id
    }

    /// Whether `target` is what adding `key` with attribute bits `bits` makes.
    fn reaches(&self, target: ShapeId, key: &PropertyKey, bits: u8) -> bool {
        let data = self.data(target);
        data.attributes == bits && data.added.as_ref().is_some_and(|(name, _)| name == key)
    }

    /// The shape adding `key` with attribute bits `bits` to `shape` made before, if any.
    fn transition(&self, shape: ShapeId, key: &PropertyKey, bits: u8) -> Option<ShapeId> {
        match &self.data(shape).transitions {
            Transitions::None => None,
            Transitions::One(target) => self.reaches(*target, key, bits).then_some(*target),
            Transitions::Few(targets) => targets
                .iter()
                .copied()
                .take_while(|target| *target != NO_SHAPE)
                .find(|target| self.reaches(*target, key, bits)),
            Transitions::Many(many) => {
                if bits == Attributes::DATA.bits() {
                    many.data.get(key).copied()
                } else {
                    many.other
                        .iter()
                        .copied()
                        .find(|target| self.reaches(*target, key, bits))
                }
            }
        }
    }

    /// Records that adding `key` with attribute bits `bits` to `shape` makes `target`.
    #[inline(never)]
    fn remember(&mut self, shape: ShapeId, key: &PropertyKey, bits: u8, target: ShapeId) {
        let at = (shape.0 & LOCAL_MASK) as usize;
        let current = std::mem::take(&mut self.shapes[at].transitions);
        let next = match current {
            Transitions::None => Transitions::One(target),
            Transitions::One(first) => {
                let mut targets = Box::new([NO_SHAPE; FEW_TRANSITIONS]);
                targets[0] = first;
                targets[1] = target;
                Transitions::Few(targets)
            }
            Transitions::Few(mut targets) if targets[FEW_TRANSITIONS - 1] == NO_SHAPE => {
                if let Some(free) = targets.iter_mut().find(|place| **place == NO_SHAPE) {
                    *free = target;
                }
                Transitions::Few(targets)
            }
            Transitions::Few(targets) => {
                let mut many = ManyTransitions {
                    data: HashMap::new(),
                    other: Vec::new(),
                };
                for existing in targets.iter().copied().chain([target]) {
                    let data = self.data(existing);
                    match &data.added {
                        Some((name, _)) if data.attributes == Attributes::DATA.bits() => {
                            many.data.insert(name.clone(), existing);
                        }
                        _ => many.other.push(existing),
                    }
                }
                Transitions::Many(Box::new(many))
            }
            Transitions::Many(mut many) => {
                if bits == Attributes::DATA.bits() {
                    many.data.insert(key.clone(), target);
                } else {
                    many.other.push(target);
                }
                Transitions::Many(many)
            }
        };
        self.shapes[at].transitions = next;
    }

    /// Records what `child`, made from `parent` by adding `slot` with `attributes`, fixes
    /// (D-478): the parent's entry, extended when the new property is not `DATA`.
    #[inline(never)]
    fn fix_attributes(&self, parent: ShapeId, child: ShapeId, slot: Slot, attributes: Attributes) {
        let inherited = self.fixed.entry(parent);
        let entry = if attributes == Attributes::DATA {
            inherited
        } else {
            let mut list = inherited.map(|list| list.to_vec()).unwrap_or_default();
            list.resize(slot.0 as usize, Attributes::DATA);
            list.push(attributes);
            Some(Rc::from(list))
        };
        if let Some(entry) = entry {
            self.fixed.set(child, entry);
        }
    }

    /// The table for `child`, a child of `parent` that adds `key` (D-443): the parent's, extended,
    /// when the parent is that table's tip; otherwise a new one holding the parent's properties and
    /// `key`.
    fn index_for(&mut self, parent: ShapeId, key: &PropertyKey, child: ShapeId) -> u32 {
        let data = self.data(parent);
        let tip = data.count + 1;
        if let Some(at) = data.index
            && self.indexes[at as usize].tip == data.count
        {
            let table = &mut self.indexes[at as usize];
            table.adders.insert(key.clone(), child);
            table.tip = tip;
            return at;
        }
        let mut adders = HashMap::new();
        adders.insert(key.clone(), child);
        let mut current = Some(parent);
        while let Some(id) = current {
            let data = self.data(id);
            if let Some((name, _)) = &data.added {
                adders.insert(name.clone(), id);
            }
            current = data.parent;
        }
        let at = u32::try_from(self.indexes.len()).expect("indexes fit in u32");
        self.indexes.push(ChainIndex { adders, tip });
        at
    }

    /// The slot `key` occupies in `shape`, if it has one.
    ///
    /// Walks to the root. See the module docs for why that is the right cost here and where
    /// the cache that hides it belongs.
    #[must_use]
    pub fn lookup(&self, shape: ShapeId, key: &PropertyKey) -> Option<Slot> {
        // A built-in prototype or the global object has dozens to hundreds of properties, and
        // the walk below visits each: `new Date(); d.setTime(t)` walked the global object and
        // `Date.prototype` on every call (`dst-offset-caching-*`). Those answers are memoised.
        let data = self.data(shape);
        if data.count <= LOOKUP_WALK {
            return self.walk(shape, key);
        }
        // A large shape's chain table (D-443): the entries below its count are its properties.
        if let Some(at) = data.index {
            let adder = *self.indexes[at as usize].adders.get(key)?;
            return self
                .data(adder)
                .added
                .as_ref()
                .map(|(_, slot)| *slot)
                .filter(|slot| slot.0 < data.count);
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "only the low bits pick the entry"
        )]
        let at = (key.hash_value() ^ u64::from(shape.0).wrapping_mul(0x9E37_79B9_7F4A_7C15))
            as usize
            & (LOOKUP_MEMO - 1);
        if let Ok(memo) = self.lookups.try_borrow()
            && let Some(Some((known, name, slot))) = memo.get(at)
            && *known == shape
            && name == key
        {
            return *slot;
        }
        let found = self.walk(shape, key);
        if let Ok(mut memo) = self.lookups.try_borrow_mut() {
            if memo.is_empty() {
                memo.resize(LOOKUP_MEMO, None);
            }
            memo[at] = Some((shape, key.clone(), found));
        }
        found
    }

    /// [`Shapes::lookup`] without the memo: the walk to the root.
    fn walk(&self, shape: ShapeId, key: &PropertyKey) -> Option<Slot> {
        let mut current = Some(shape);
        while let Some(id) = current {
            let data = self.data(id);
            if let Some((name, slot)) = &data.added
                && name == key
            {
                return Some(*slot);
            }
            current = data.parent;
        }
        None
    }

    /// Every property of `shape`, in insertion order.
    ///
    /// Insertion order because JavaScript specifies it for string keys and `Object.keys` has
    /// to produce it. The walk is rootward, so the result is reversed before it is returned
    /// rather than left for each caller to remember.
    #[must_use]
    pub fn properties(&self, shape: ShapeId) -> Vec<(PropertyKey, Slot)> {
        let mut out = Vec::with_capacity(self.len(shape) as usize);
        let mut current = Some(shape);
        while let Some(id) = current {
            let data = self.data(id);
            if let Some((name, slot)) = &data.added {
                out.push((name.clone(), *slot));
            }
            current = data.parent;
        }
        out.reverse();
        out
    }

    /// How many shapes exist. For tests and for a runtime that wants to report its own size.
    #[must_use]
    pub fn count(&self) -> usize {
        self.shapes.len()
    }

    fn data(&self, shape: ShapeId) -> &ShapeData {
        &self.shapes[(shape.0 & LOCAL_MASK) as usize]
    }
}

impl Default for Shapes {
    fn default() -> Self {
        Self::new()
    }
}

impl ShapeData {
    fn root(exotic: bool) -> Self {
        Self {
            parent: None,
            added: None,
            count: 0,
            attributes: Attributes::DATA.bits(),
            transitions: Transitions::None,
            exotic,
            index: None,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_shape_record_is_small() {
        // D-478: the per-shape `HashMap` of transitions (48 bytes, and a bucket allocation once it
        // held one) is a 16-byte enum; a record was 112 bytes.
        assert_eq!(size_of::<super::ShapeData>(), 80);
    }
}

//! Property names.
//!
//! Deliberately not `crisol_tree::Atom`, which is the same idea for a different vocabulary.
//! The two tracks do not converge until M16 (ROADMAP §4) and a runtime crate reaching into
//! the UI tree for a string type would couple them years early. The requirements differ too:
//! `Atom` has a `lowercase` constructor because HTML names are case-insensitive, and applying
//! that to a JavaScript property name would be a bug rather than a convenience.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::value::Address;

/// A property name, interned, with its hash computed once.
///
/// Shape lookup compares names on every step of a chain walk, so the cost that matters is
/// comparison rather than construction: two keys for the same name are almost always the same
/// allocation, which makes the common case a pointer compare.
///
/// # A symbol is a name too
///
/// A key is **either** a string or a symbol, and the difference is identity rather than
/// spelling: two symbols with the same description are different properties, and a symbol is
/// never equal to the string that describes it. So a symbol key carries its address and
/// compares on that, while keeping the description for [`PropertyKey::as_str`] — which exists
/// for display and for the compiler, neither of which ever sees a symbol.
///
/// **The text is not the identity.** Anything deciding behaviour from `as_str` has to ask
/// [`PropertyKey::is_symbol`] first, or a symbol described `"length"` will be mistaken for the
/// property of that name.
#[derive(Clone)]
pub struct PropertyKey {
    text: Arc<str>,
    /// Where the symbol lives, or [`PropertyKey::NOT_A_SYMBOL`].
    ///
    /// A bare `u64` with a sentinel rather than `Option<Address>`, because `Address` wraps a
    /// plain `u64` and has no spare bit pattern for Rust to use as a niche — the `Option`
    /// costs a second word. A key sits in every shape transition and every property list, so
    /// eight bytes here is eight bytes per property of every object in the heap.
    symbol: u64,
    hash: u64,
}

impl PropertyKey {
    /// The `symbol` field of a key that names a string.
    ///
    /// Outside the 48 bits an [`Address`] can hold, so it cannot collide with a real one.
    const NOT_A_SYMBOL: u64 = u64::MAX;

    /// Interns `name`.
    ///
    /// **Through a small per-thread table** (D-443): the runtime makes a key from the name's bytes on
    /// every named property access, and an allocation for each — `o.x` in a loop, a global's `value`
    /// cell read — was a fifth of a string-heavy loop's time. A name seen recently hands back the
    /// same allocation, which also makes the pointer compare in [`PartialEq`] the whole comparison.
    /// Direct-mapped on the hash, short names only, so it holds at most a few kilobytes.
    #[must_use]
    pub fn new(name: &str) -> Self {
        let hash = fnv1a(name.as_bytes());
        if name.len() > INTERN_LONGEST {
            return Self::fresh(name, hash);
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "only the low bits pick the entry"
        )]
        let at = hash as usize & (INTERN_ENTRIES - 1);
        INTERNED
            .try_with(|table| {
                let Ok(mut table) = table.try_borrow_mut() else {
                    return Self::fresh(name, hash);
                };
                if table.is_empty() {
                    table.resize(INTERN_ENTRIES, None);
                }
                if let Some(known) = &table[at]
                    && known.hash == hash
                    && &*known.text == name
                {
                    return known.clone();
                }
                let key = Self::fresh(name, hash);
                table[at] = Some(key.clone());
                key
            })
            .unwrap_or_else(|_| Self::fresh(name, hash))
    }

    /// A string key with its own allocation.
    fn fresh(name: &str, hash: u64) -> Self {
        Self {
            text: Arc::from(name),
            symbol: Self::NOT_A_SYMBOL,
            hash,
        }
    }

    /// A key naming the symbol at `address`, described by `description`.
    ///
    /// The hash comes from the address, not the description: two symbols described alike are
    /// different keys, and hashing them together would put every `Symbol("id")` in one bucket.
    #[must_use]
    pub fn symbol(address: Address, description: &str) -> Self {
        Self {
            text: Arc::from(description),
            symbol: address.get(),
            hash: fnv1a(&address.get().to_le_bytes()),
        }
    }

    /// The name, or a symbol's description.
    ///
    /// **Not an identity.** See the type's documentation: check [`PropertyKey::is_symbol`]
    /// before deciding anything from this.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether this names a symbol rather than a string.
    #[inline]
    #[must_use]
    pub const fn is_symbol(&self) -> bool {
        self.symbol != Self::NOT_A_SYMBOL
    }

    /// Where the symbol lives, when this names one — a private name's cell included.
    #[must_use]
    pub const fn symbol_address(&self) -> Option<Address> {
        if self.is_symbol() {
            return Address::new(self.symbol & !Self::PRIVATE);
        }
        None
    }

    /// The bit a [private name](PropertyKey::private)'s `symbol` field carries over its address.
    ///
    /// Above the 48 bits an [`Address`] holds, and short of [`PropertyKey::NOT_A_SYMBOL`] once or-ed
    /// onto one, so a private key is a symbol key equal to no ordinary symbol key — the same cell
    /// named as a plain symbol is a different property.
    const PRIVATE: u64 = 1 << 62;

    /// A key naming the **private name** whose cell is at `address` (D-417): the `#x` of one
    /// evaluation of one class. Compared and hashed like a symbol key, by the cell, so two classes'
    /// `#x` — or two evaluations of one class — are different properties. No reflection path reports
    /// one ([`PropertyKey::is_private`]) and no program value converts to one: only the private
    /// element operations make them.
    #[must_use]
    pub fn private(address: Address) -> Self {
        let symbol = address.get() | Self::PRIVATE;
        Self {
            text: PRIVATE_TEXT.with(Arc::clone),
            symbol,
            hash: fnv1a(&symbol.to_le_bytes()),
        }
    }

    /// Whether this names a private name — a property every reflection path skips (D-417).
    /// An [internal slot](PropertyKey::internal) is one too.
    #[must_use]
    pub const fn is_private(&self) -> bool {
        self.is_symbol() && self.symbol & Self::PRIVATE != 0
    }

    /// The bit an [internal slot](PropertyKey::internal)'s `symbol` field carries, beside
    /// [`PropertyKey::PRIVATE`]: above every address, so no private name's cell has it.
    const INTERNAL: u64 = 1 << 61;

    /// A key naming the engine's internal slot `name` (D-435) — `[[BoundTargetFunction]]`, a
    /// collection's entries, a typed array's buffer. A private key of its own kind: equal only to
    /// another internal key of the same name, never to the string `name` or to any symbol or
    /// private name, so **no program can name one** — `o.__target = x`,
    /// `Object.defineProperty(o, "[[IntlTarget]]", …)` and `"__mapData" in o` all address ordinary
    /// properties the runtime never reads as state. Every reflection path skips it, as it skips
    /// every private name.
    #[must_use]
    pub fn internal(name: &str) -> Self {
        let symbol = Self::PRIVATE | Self::INTERNAL | (fnv1a(name.as_bytes()) & Address::MAX);
        Self {
            text: Arc::from(name),
            symbol,
            hash: fnv1a(&symbol.to_le_bytes()),
        }
    }

    /// Whether this names an [internal slot](PropertyKey::internal).
    #[must_use]
    pub const fn is_internal(&self) -> bool {
        self.is_symbol() && self.symbol & Self::INTERNAL != 0
    }

    /// The cached hash.
    #[inline]
    #[must_use]
    pub const fn hash_value(&self) -> u64 {
        self.hash
    }
}

impl PartialEq for PropertyKey {
    fn eq(&self, other: &Self) -> bool {
        // **A symbol compares by address and nothing else**, so two symbols described alike
        // stay different properties and neither is the string that describes them. One
        // integer compare covers both the "either is a symbol" test and the answer, because
        // a string key's sentinel can never equal an address.
        if self.is_symbol() || other.is_symbol() {
            return self.symbol == other.symbol;
        }
        // Pointer first: two keys for the same name usually share an allocation, and when
        // they do this is the whole comparison. The hash second, which rejects almost every
        // mismatch without touching the bytes.
        Arc::ptr_eq(&self.text, &other.text) || (self.hash == other.hash && self.text == other.text)
    }
}

impl Eq for PropertyKey {}

impl Hash for PropertyKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

impl fmt::Debug for PropertyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_symbol() {
            // Distinguishable from a string key of the same spelling, which is the one thing
            // a reader of this needs.
            return write!(f, "Symbol({})", self.text);
        }
        write!(f, "{:?}", self.text)
    }
}

impl fmt::Display for PropertyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl From<&str> for PropertyKey {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

/// How many names [`PropertyKey::new`]'s table holds (a power of two).
const INTERN_ENTRIES: usize = 512;
/// The longest name [`PropertyKey::new`] keeps: property names are short, and a long string used as
/// a key should not stay alive in the table.
const INTERN_LONGEST: usize = 32;

thread_local! {
    /// [`PropertyKey::new`]'s recently made string keys, by hash (D-443).
    static INTERNED: std::cell::RefCell<Vec<Option<PropertyKey>>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The text every private key shares: a private element is looked up on every `this.#x`, and an
    /// allocation per lookup for a description nothing reads would be most of the cost of one.
    static PRIVATE_TEXT: Arc<str> = Arc::from("#");
}

/// FNV-1a, 64-bit.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

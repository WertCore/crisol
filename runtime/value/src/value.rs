//! A JavaScript value in 64 bits.
//!
//! Every value is one `u64`. Numbers are IEEE-754 doubles stored as themselves; everything
//! else hides in the space doubles do not use. That space exists because a double has 2^52
//! distinct NaN bit patterns and JavaScript can observe only one of them, so all but one are
//! free real estate.
//!
//! # The layout
//!
//! ```text
//! 63          51                                            0
//! ┌─┬───────────┬─┬─┬───┬──────────────────────────────────┐
//! │s│ exponent  │q│e│tg │             payload               │
//! └─┴───────────┴─┴─┴───┴──────────────────────────────────┘
//! ```
//!
//! A value is a **number** unless its exponent is all ones *and* both `q` (bit 51, the quiet
//! bit) and `e` (bit 50) are set. That pair is [`TAG_BASE`]. Reserving `e` as well as `q` is
//! what leaves the canonical quiet NaN — `0x7FF8…`, the one every FPU produces — on the
//! number side of the line, so arithmetic that overflows into NaN needs no special handling
//! at the point it happens.
//!
//! `tg` is three bits (bits 49–47) saying what the remaining 47 hold. It was two until BigInt
//! (D-248) needed a fifth reference tag alongside object, string and symbol, and there was no
//! spare bit above the payload: the tagged space below `e` is exactly fifty bits, so a third
//! tag bit is one fewer payload bit. The payload is not a raw machine pointer but a garbage
//! collector handle — a slot index and a generation (`crisol-gc`'s `GcRef`) — and 47 bits still
//! carries two billion live slots, more than any reachable heap, so the narrowing costs
//! nothing real. [`Address`] is the type that refuses anything wider rather than truncating it.
//!
//! # Why not tag numbers instead
//!
//! The other arrangement — tag the pointers' space and leave doubles boxed — costs an
//! allocation and an indirection on every arithmetic result. JavaScript's only number type is
//! the double, so that is the hot path by definition, and making it the slow one to keep
//! pointer handling tidy is the wrong way round.

use std::fmt;

/// Bits that are set on every value that is not a number.
///
/// Exponent all ones, plus the quiet bit, plus one more mantissa bit. See the module docs for
/// why the extra bit is there.
const TAG_BASE: u64 = 0x7FFC_0000_0000_0000;

/// Selects the three bits that say what a non-number value is.
const TAG_MASK: u64 = 0x0003_8000_0000_0000;

/// The 47 bits a non-number value carries.
const PAYLOAD_MASK: u64 = 0x0000_7FFF_FFFF_FFFF;

const TAG_SINGLETON: u64 = 0x0000_0000_0000_0000;
const TAG_OBJECT: u64 = 0x0000_8000_0000_0000;
const TAG_STRING: u64 = 0x0001_0000_0000_0000;
const TAG_SYMBOL: u64 = 0x0001_8000_0000_0000;
/// A BigInt, by reference (D-248). Its magnitude lives in the heap cell's byte store, so a
/// value carries only the handle, exactly as the other reference tags do.
const TAG_BIGINT: u64 = 0x0002_0000_0000_0000;

const SINGLETON_UNDEFINED: u64 = 0;
const SINGLETON_NULL: u64 = 1;
const SINGLETON_FALSE: u64 = 2;
const SINGLETON_TRUE: u64 = 3;
/// Not a JavaScript value: the signal that a call threw. See [`Value::EXCEPTION`].
const SINGLETON_EXCEPTION: u64 = 4;
/// Not a JavaScript value: the marker for an array *hole* — an index a sparse array skips. See
/// [`Value::EMPTY`]. Only ever lives in the element store; a read that would return it answers
/// `undefined`, and the questions that distinguish an absent slot from one holding `undefined`
/// (`in`, `hasOwnProperty`, enumeration) check for it first (D-282).
const SINGLETON_EMPTY: u64 = 5;
/// Not a JavaScript value: the tag in internal slot zero of a generator object. See
/// [`Value::GENERATOR_MARKER`].
const SINGLETON_GENERATOR: u64 = 6;

/// The NaN every value that is not a number canonicalises to.
///
/// `f64::NAN`'s own bits, which is the pattern hardware produces. Any *other* NaN is rewritten
/// to this on the way in — see [`Value::number`].
const CANONICAL_NAN: u64 = 0x7FF8_0000_0000_0000;

/// How many bits of a pointer a [`Value`] can carry.
pub const ADDRESS_BITS: u32 = 47;

/// A heap address small enough to live inside a [`Value`].
///
/// Constructed through [`Address::new`], which rejects anything wider than
/// [`ADDRESS_BITS`] rather than truncating it. Truncation here would produce a pointer that
/// is merely *wrong* rather than obviously invalid, and the failure would surface as a
/// corrupt read somewhere else entirely.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address(u64);

impl Address {
    /// The largest address that fits.
    pub const MAX: u64 = PAYLOAD_MASK;

    /// Wraps `raw`, or `None` if it does not fit in [`ADDRESS_BITS`].
    #[inline]
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        if raw > Self::MAX {
            return None;
        }
        Some(Self(raw))
    }

    /// The address as an integer.
    #[inline]
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Address({:#014x})", self.0)
    }
}

/// What a [`Value`] is, once asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// `true` or `false`.
    Boolean,
    /// Any double, including infinities and NaN.
    Number,
    /// A string, by reference.
    String,
    /// A symbol, by reference.
    Symbol,
    /// A BigInt, by reference.
    BigInt,
    /// An object, by reference.
    Object,
}

/// A JavaScript value.
///
/// `Copy`, eight bytes, and cheap to pass in a register — which is the entire point, because
/// this type is the calling convention as much as it is a value (ROADMAP §M9).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Value {
    bits: u64,
}

impl Value {
    /// `undefined`.
    pub const UNDEFINED: Self = Self::singleton(SINGLETON_UNDEFINED);
    /// `null`.
    pub const NULL: Self = Self::singleton(SINGLETON_NULL);
    /// `true`.
    pub const TRUE: Self = Self::singleton(SINGLETON_TRUE);
    /// `false`.
    pub const FALSE: Self = Self::singleton(SINGLETON_FALSE);

    /// **Not a JavaScript value.** The signal that a call threw.
    ///
    /// A call returns this instead of a result, and the thrown value waits in the runtime. It
    /// lives in the value space rather than in a second return register so that adding
    /// exceptions changes no function's signature — a call site that ignores it compiles
    /// exactly as before.
    ///
    /// [`Value::kind`] deliberately reports this as `Undefined`. It should never reach a
    /// program, and if a propagation is ever missed the value behaves as `undefined` rather
    /// than aborting — a wrong answer in a corner is recoverable, and a crash inside a
    /// half-unwound call is not.
    pub const EXCEPTION: Self = Self::singleton(SINGLETON_EXCEPTION);

    /// An array hole — the absence of an element at an index a sparse array skips (D-282).
    ///
    /// Like [`Value::EXCEPTION`], it is not a JavaScript value and [`Value::kind`] reports it as
    /// `Undefined`: a read that reaches a hole answers `undefined`, which is what `a[i]` on a hole
    /// gives. It lives only in the element store, and the operations that must tell an absent slot
    /// from one holding `undefined` — `in`, `hasOwnProperty`, enumeration, the array methods that
    /// skip holes — ask [`Value::is_empty`] before deciding.
    pub const EMPTY: Self = Self::singleton(SINGLETON_EMPTY);

    /// **Not a JavaScript value.** What a generator object keeps in internal slot zero (D-435).
    ///
    /// Internal slot zero tells the runtime's object kinds apart — a number is a function, `null`
    /// a proxy, `true` a promise — and none of those values could mark a generator without being
    /// mistaken for one of them. It lives only in that slot, so no program ever sees it; like
    /// [`Value::EMPTY`], [`Value::kind`] reports it as `Undefined`.
    pub const GENERATOR_MARKER: Self = Self::singleton(SINGLETON_GENERATOR);

    /// Whether this is the [`Value::EMPTY`] hole marker.
    #[inline]
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.bits == Self::EMPTY.bits
    }

    const fn singleton(which: u64) -> Self {
        Self {
            bits: TAG_BASE | TAG_SINGLETON | which,
        }
    }

    const fn pointer(tag: u64, address: Address) -> Self {
        Self {
            bits: TAG_BASE | tag | address.0,
        }
    }

    /// A number.
    ///
    /// **NaN is canonicalised.** A NaN carrying an arbitrary payload — which bit manipulation
    /// or a foreign producer can hand over, even though arithmetic will not — could have the
    /// tag bits set and would then be read back as an object, with the mantissa as its
    /// address. Rewriting it to one known NaN costs a predictable branch and removes the
    /// entire class of confusion. JavaScript cannot tell two NaNs apart, so nothing is lost.
    #[inline]
    #[must_use]
    pub fn number(value: f64) -> Self {
        if value.is_nan() {
            return Self {
                bits: CANONICAL_NAN,
            };
        }
        Self {
            bits: value.to_bits(),
        }
    }

    /// `true` or `false`.
    #[inline]
    #[must_use]
    pub const fn boolean(value: bool) -> Self {
        if value { Self::TRUE } else { Self::FALSE }
    }

    /// An object, by address.
    #[inline]
    #[must_use]
    pub const fn object(address: Address) -> Self {
        Self::pointer(TAG_OBJECT, address)
    }

    /// A string, by address.
    #[inline]
    #[must_use]
    pub const fn string(address: Address) -> Self {
        Self::pointer(TAG_STRING, address)
    }

    /// A symbol, by address.
    #[inline]
    #[must_use]
    pub const fn symbol(address: Address) -> Self {
        Self::pointer(TAG_SYMBOL, address)
    }

    /// A BigInt, by address.
    #[inline]
    #[must_use]
    pub const fn bigint(address: Address) -> Self {
        Self::pointer(TAG_BIGINT, address)
    }

    /// Whether this is a number.
    ///
    /// The whole discrimination, and it is one mask and one compare. Every other predicate
    /// below is this question answered first.
    #[inline]
    #[must_use]
    pub const fn is_number(self) -> bool {
        self.bits & TAG_BASE != TAG_BASE
    }

    /// What this value is.
    #[inline]
    #[must_use]
    pub const fn kind(self) -> Kind {
        if self.is_number() {
            return Kind::Number;
        }
        match self.bits & TAG_MASK {
            TAG_OBJECT => Kind::Object,
            TAG_STRING => Kind::String,
            TAG_SYMBOL => Kind::Symbol,
            TAG_BIGINT => Kind::BigInt,
            // Singleton. The payload says which, and anything unrecognised is `undefined`
            // rather than a panic: this is reached from compiled code, and a value that
            // cannot be constructed through the safe API should not be able to abort a
            // program either.
            _ => match self.bits & PAYLOAD_MASK {
                SINGLETON_NULL => Kind::Null,
                SINGLETON_TRUE | SINGLETON_FALSE => Kind::Boolean,
                _ => Kind::Undefined,
            },
        }
    }

    /// Whether this is the [`Value::EXCEPTION`] signal rather than a value.
    #[inline]
    #[must_use]
    pub const fn is_exception(self) -> bool {
        self.bits == Self::EXCEPTION.bits
    }

    /// The number, if this is one.
    #[inline]
    #[must_use]
    pub fn as_number(self) -> Option<f64> {
        self.is_number().then(|| f64::from_bits(self.bits))
    }

    /// The boolean, if this is one.
    #[inline]
    #[must_use]
    pub const fn as_boolean(self) -> Option<bool> {
        if self.bits == Self::TRUE.bits {
            Some(true)
        } else if self.bits == Self::FALSE.bits {
            Some(false)
        } else {
            None
        }
    }

    /// Whether this is a BigInt.
    #[inline]
    #[must_use]
    pub const fn is_bigint(self) -> bool {
        !self.is_number() && (self.bits & TAG_MASK) == TAG_BIGINT
    }

    /// The address, if this value holds one.
    ///
    /// Objects, strings, symbols and BigInts all do; nothing else does. A collector walks these
    /// and only these, which is why the question is asked once here rather than four times at
    /// every call site.
    #[inline]
    #[must_use]
    pub const fn as_address(self) -> Option<Address> {
        if self.is_number() {
            return None;
        }
        match self.bits & TAG_MASK {
            TAG_OBJECT | TAG_STRING | TAG_SYMBOL | TAG_BIGINT => {
                Some(Address(self.bits & PAYLOAD_MASK))
            }
            _ => None,
        }
    }

    /// Whether this is `undefined`.
    #[inline]
    #[must_use]
    pub const fn is_undefined(self) -> bool {
        self.bits == Self::UNDEFINED.bits
    }

    /// Whether this is `null`.
    #[inline]
    #[must_use]
    pub const fn is_null(self) -> bool {
        self.bits == Self::NULL.bits
    }

    /// Whether this is `null` or `undefined`, which JavaScript treats together more often
    /// than it treats them apart.
    #[inline]
    #[must_use]
    pub const fn is_nullish(self) -> bool {
        self.is_null() || self.is_undefined()
    }

    /// The raw bits, for a collector or a code generator that needs them.
    #[inline]
    #[must_use]
    pub const fn to_bits(self) -> u64 {
        self.bits
    }

    /// Rebuilds a value from [`Value::to_bits`].
    ///
    /// Any `u64` is a valid `Value` — every pattern is either a double or a tagged value with
    /// some payload — so this cannot fail. It can still produce a value that no safe
    /// constructor would, which is why [`Value::kind`] has a total answer for every pattern
    /// rather than a panic for the ones it does not expect.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u64) -> Self {
        Self { bits }
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind() {
            Kind::Undefined => f.write_str("undefined"),
            Kind::Null => f.write_str("null"),
            Kind::Boolean => write!(f, "{}", self.as_boolean().unwrap_or_default()),
            Kind::Number => write!(f, "{}", self.as_number().unwrap_or(f64::NAN)),
            Kind::String => write!(f, "String({:?})", self.as_address()),
            Kind::Symbol => write!(f, "Symbol({:?})", self.as_address()),
            Kind::BigInt => write!(f, "BigInt({:?})", self.as_address()),
            Kind::Object => write!(f, "Object({:?})", self.as_address()),
        }
    }
}

impl Default for Value {
    /// `undefined`, which is what an uninitialised binding holds.
    fn default() -> Self {
        Self::UNDEFINED
    }
}

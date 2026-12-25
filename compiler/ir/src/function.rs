//! Functions, blocks, instructions.
//!
//! # Shape of the IR
//!
//! SSA with **block parameters** rather than phi nodes. The two are equivalent, and block
//! parameters are what Cranelift takes — §4 names Cranelift as the codegen backend, so an IR
//! that already speaks in block parameters lowers without an intermediate rewrite. They also
//! make the awkward case of a phi obvious rather than implicit: a value that differs by
//! predecessor is *passed*, and the verifier can check the argument count at every edge.
//!
//! **Terminators are a separate type from operations.** A block holds a list of [`Op`] and
//! exactly one [`Terminator`], so "every block ends with exactly one terminator, and no
//! terminator appears in the middle" is not a rule the verifier enforces — it is a shape the
//! type system does not permit to be wrong. What is left for the verifier is the part that
//! genuinely cannot be structural.
//!
//! # Safepoints
//!
//! §M11 says the IR must represent safepoints explicitly *or the GC integration in M13 will
//! not work*, which is a strong enough claim to build around rather than annotate afterwards.
//! Any operation that can allocate or transfer control — and therefore can collect — carries a
//! [`Safepoint`] naming the values that must stay reachable across it. [`Op::can_collect`]
//! decides which those are, and the verifier rejects one without a safepoint: a missing
//! safepoint is precisely the bug that produces a use-after-free under memory pressure
//! (§3.1), so it is refused at the point where it is still cheap to see.

use std::fmt;

use crisol_value::{PropertyKey, ShapeId};

use crate::Type;

/// An SSA value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ValueId(pub(crate) u32);

impl ValueId {
    /// The index.
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }

    /// Rebuilds an id from [`ValueId::index`]. For tests and for a pass keeping a side table.
    #[must_use]
    pub const fn from_index(index: u32) -> Self {
        Self(index)
    }
}

impl fmt::Display for ValueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}", self.0)
    }
}

/// A basic block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockId(pub(crate) u32);

impl BlockId {
    /// The index.
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }

    /// Rebuilds an id from [`BlockId::index`].
    #[must_use]
    pub const fn from_index(index: u32) -> Self {
        Self(index)
    }

    /// The block every function starts with.
    pub const ENTRY: Self = Self(0);
}

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bb{}", self.0)
    }
}

/// Another function, for [`Op::Closure`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FunctionId(pub u32);

impl FunctionId {
    /// The index.
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }
}

/// A literal.
#[derive(Clone, Debug, PartialEq)]
pub enum Constant {
    /// `undefined`.
    Undefined,
    /// An array *hole* — the absent element of `[1, , 3]`, stored so a sparse literal keeps its
    /// gaps rather than filling them with `undefined` (D-282). Only ever an array element; it reads
    /// back as `undefined` but `in`, `hasOwnProperty`, and the hole-skipping methods tell it apart.
    Empty,
    /// `null`.
    Null,
    /// A boolean.
    Bool(bool),
    /// A number.
    Number(f64),
    /// A string.
    String(String),
    /// A string holding a lone surrogate, which Rust's `String` cannot (D-395). Carried in the
    /// parser's escape — U+FFFD then the code unit as four hex digits, and U+FFFD itself as
    /// `\u{FFFD}fffd` — and decoded into WTF-8 by the runtime when the literal is evaluated.
    EscapedString(String),
    /// A BigInt, as the base-10 digit string the parser normalised the literal to (`0xFFn`
    /// arrives here as `"255"`). Kept as text because the value is unbounded — it cannot be a
    /// machine word — and the runtime is what turns it into a heap cell (D-248).
    BigInt(String),
}

impl Constant {
    /// The type this constant has, which is always exact.
    #[must_use]
    pub const fn type_of(&self) -> Type {
        match self {
            Self::Undefined => Type::Undefined,
            // A hole reads as `undefined`, so that is its type everywhere the optimiser looks
            // (D-282).
            Self::Empty => Type::Undefined,
            Self::Null => Type::Null,
            Self::Bool(_) => Type::Bool,
            Self::Number(_) => Type::Number,
            Self::String(_) | Self::EscapedString(_) => Type::String,
            // No `Type::BigInt` in the lattice, as there is none for symbols either: the
            // optimiser treats a BigInt as an opaque value rather than reasoning about it.
            Self::BigInt(_) => Type::Unknown,
        }
    }
}

/// One element of a constant array literal built from a table ([`Op::CreateConstantArray`],
/// D-449): a constant, or a nested array literal of constants.
#[derive(Clone, Debug, PartialEq)]
pub enum TableElement {
    /// A hole, `null`, a boolean, a number or a string (plain or escaped). Never `undefined` or a
    /// BigInt: the lowering builds a table only from literals that need no run-time lookup.
    Constant(Constant),
    /// `[…]`, itself all constants.
    Array(Vec<TableElement>),
}

impl TableElement {
    /// The text the runtime's `crisol_create_constant_array` reads back into the array `elements`
    /// make: every element as a tag letter and its payload, with no separators.
    ///
    /// - `a<count>;` — an array of the `count` elements that follow;
    /// - `s<bytes>;<text>` — a string of `bytes` bytes of UTF-8;
    /// - `e<bytes>;<text>` — the same for an escaped string (D-395), decoded to WTF-8;
    /// - `n<16 hex digits>` — a number, by its IEEE-754 bits (exact, and quick to read back);
    /// - `t`, `f`, `z`, `h` — `true`, `false`, `null` and a hole.
    ///
    /// UTF-8 text rather than bytes so it is interned like any other string constant, one copy in the
    /// data section however often it is named. `None` for a constant no table holds.
    #[must_use]
    pub fn encode_table(elements: &[Self]) -> Option<String> {
        use std::fmt::Write as _;
        fn array(out: &mut String, elements: &[TableElement]) -> Option<()> {
            let _ = write!(out, "a{};", elements.len());
            for element in elements {
                match element {
                    TableElement::Array(inner) => array(out, inner)?,
                    TableElement::Constant(constant) => match constant {
                        Constant::String(text) => {
                            let _ = write!(out, "s{};{text}", text.len());
                        }
                        Constant::EscapedString(text) => {
                            let _ = write!(out, "e{};{text}", text.len());
                        }
                        Constant::Number(number) => {
                            let _ = write!(out, "n{:016x}", number.to_bits());
                        }
                        Constant::Bool(true) => out.push('t'),
                        Constant::Bool(false) => out.push('f'),
                        Constant::Null => out.push('z'),
                        Constant::Empty => out.push('h'),
                        Constant::Undefined | Constant::BigInt(_) => return None,
                    },
                }
            }
            Some(())
        }
        let mut out = String::new();
        array(&mut out, elements)?;
        Some(out)
    }

    /// Every string the table holds, nested ones included.
    pub fn strings<'a>(elements: &'a [Self], found: &mut impl FnMut(&'a str)) {
        for element in elements {
            match element {
                Self::Array(inner) => Self::strings(inner, found),
                Self::Constant(Constant::String(text) | Constant::EscapedString(text)) => {
                    found(text);
                }
                Self::Constant(_) => {}
            }
        }
    }
}

/// Arithmetic and bitwise operators.
///
/// **`Add` is the odd one out and the reason this is not simply "arithmetic".** Every other
/// operator here coerces both operands with `ToNumber` and produces a number. `+` does not: if
/// either operand is a string after `ToPrimitive`, it concatenates. So `1 + 1` is `2` and
/// `1 + "1"` is `"11"`, and an IR that typed `Add` as `Number` would let codegen emit a float
/// add for a string concatenation.
///
/// The shift operators are also not what they look like: they coerce to **int32** (or uint32
/// for `UnsignedShiftRight`) and back to a double, so `1 << 31` is negative and
/// `1 << 32` is `1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    /// `+` — numeric addition **or** string concatenation.
    Add,
    /// `-`.
    Subtract,
    /// `*`.
    Multiply,
    /// `/`.
    Divide,
    /// `%` — the sign follows the *dividend*, unlike a mathematical modulo.
    Remainder,
    /// `**`.
    Exponent,
    /// `&`, on int32.
    BitAnd,
    /// `|`, on int32.
    BitOr,
    /// `^`, on int32.
    BitXor,
    /// `<<`, on int32.
    ShiftLeft,
    /// `>>`, sign-propagating, on int32.
    ShiftRight,
    /// `>>>`, zero-filling, on **uint32** — the one operator whose result can exceed `i32::MAX`.
    UnsignedShiftRight,
    /// `instanceof` — whether the right side's `prototype` is in the left side's chain.
    ///
    /// A binary operator rather than a comparison: it answers a question about the prototype
    /// chain, not about ordering or equality, and it is not symmetric in any sense `CompareOp`
    /// would suggest.
    InstanceOf,
    /// `==` — equality **after** coercion.
    ///
    /// A binary operator rather than a [`CompareOp`] on purpose. Every `CompareOp` has a
    /// machine instruction behind it when both sides are numbers; `==` never does, because
    /// deciding what to compare means reading both types first. Putting it here keeps the
    /// comparison lattice honest about which comparisons can be lowered to a `fcmp`.
    LooseEqual,
    /// `!=`.
    LooseNotEqual,
    /// `in` — whether a property is on the object or anywhere up its chain.
    In,
    /// A template literal's substitution: the string `left` followed by `ToString(right)` (D-398).
    ///
    /// Not [`BinaryOp::Add`], whose `ToPrimitive` takes the *default* hint — `valueOf` first —
    /// where a substitution takes the string hint, `toString` first. Either can throw.
    Concat,
    /// `PrivateGet` of a private field, or the brand check before a private method or accessor
    /// (D-417): the value `left` holds under the private name `right`, or a `TypeError` when it
    /// has none. No proxy trap and no prototype chain. Internal, like [`BinaryOp::Concat`].
    PrivateGet,
    /// `#x in obj` (D-417): whether `right` holds the private name `left` — a `TypeError` when
    /// `right` is not an object.
    PrivateIn,
    /// A tagged template's site object (D-432): `left` is the site's number, `right` the cooked
    /// strings array with its `raw` array already stored on it. Makes `raw` non-enumerable,
    /// non-writable and non-configurable, freezes both arrays, records the result as the site's
    /// object in the realm's template registry and answers it. Internal.
    TemplateObject,
    /// A `using` declaration's `AddDisposableResource` (D-419): records `right` on the scope's
    /// resource stack `left` (`undefined` until the first resource) and answers the stack — or a
    /// `TypeError` when `right` is neither nullish nor an object with a callable
    /// `[Symbol.dispose]`. Internal, like [`BinaryOp::Concat`].
    UsingAdd,
    /// [`BinaryOp::UsingAdd`] for `await using`: `[Symbol.asyncDispose]`, falling back to
    /// `[Symbol.dispose]`, and a nullish value is still recorded (its disposal awaits).
    AwaitUsingAdd,
    /// `DisposeResources` when a `using` scope is left (D-419): disposes the stack `left` in
    /// reverse order. `right` is the exception the scope is being left by, or the hole marker;
    /// answers `undefined`, or the exception signal carrying the (possibly `SuppressedError`-
    /// wrapped) error.
    Dispose,
    /// [`BinaryOp::Dispose`] for a scope holding an `await using`: the hole marker when it finished
    /// without needing to await (the error, if any, already thrown), else a promise the scope
    /// awaits, settling once each disposal has been awaited in turn.
    DisposeAsync,
    /// A `for-in` step's check that the name `left`, gathered up front, is still a property of the
    /// loop's object `right` (D-437): a name deleted before its turn is skipped. `true` for a
    /// primitive subject or when a proxy is on the chain (no trap is run). Internal; never throws.
    EnumerateLive,
}

impl BinaryOp {
    /// Whether the result is always a number.
    ///
    /// This is the distinction codegen needs before it can emit a float instruction, so it is
    /// **listed rather than negated**. It was `!matches!(self, Self::Add)`, which is true of
    /// the arithmetic and also of `instanceof` — an operator that answers a boolean and was
    /// therefore typed `number` from the day it was added. Writing the true cases out means a
    /// new operator has to be classified rather than inheriting the answer for arithmetic.
    #[must_use]
    pub const fn is_always_numeric(self) -> bool {
        matches!(
            self,
            Self::Subtract
                | Self::Multiply
                | Self::Divide
                | Self::Remainder
                | Self::Exponent
                | Self::BitAnd
                | Self::BitOr
                | Self::BitXor
                | Self::ShiftLeft
                | Self::ShiftRight
                | Self::UnsignedShiftRight
        )
    }

    /// Whether the result is always a boolean.
    #[must_use]
    pub const fn is_always_boolean(self) -> bool {
        matches!(
            self,
            Self::InstanceOf
                | Self::LooseEqual
                | Self::LooseNotEqual
                | Self::In
                | Self::PrivateIn
                | Self::EnumerateLive
        )
    }

    /// The symbol, for the text dump.
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Subtract => "-",
            Self::Multiply => "*",
            Self::Divide => "/",
            Self::Remainder => "%",
            Self::Exponent => "**",
            Self::BitAnd => "&",
            Self::BitOr => "|",
            Self::BitXor => "^",
            Self::ShiftLeft => "<<",
            Self::ShiftRight => ">>",
            Self::UnsignedShiftRight => ">>>",
            Self::InstanceOf => "instanceof",
            Self::LooseEqual => "==",
            Self::LooseNotEqual => "!=",
            Self::In => "in",
            Self::Concat => "concat",
            Self::PrivateGet => "private-get",
            Self::PrivateIn => "private-in",
            Self::TemplateObject => "template-object",
            Self::UsingAdd => "using-add",
            Self::AwaitUsingAdd => "await-using-add",
            Self::Dispose => "dispose",
            Self::DisposeAsync => "dispose-async",
            Self::EnumerateLive => "enumerate-live",
        }
    }
}

/// Operators taking one operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    /// `-`.
    Negate,
    /// `+` — `ToNumber`, which is why `+"1"` is `1`.
    ToNumber,
    /// `!` — `ToBoolean` then inverted, so it never fails.
    Not,
    /// `~`, on int32.
    BitNot,
    /// `typeof` — the only operator that does **not** throw on an undeclared identifier.
    TypeOf,
    /// `void` — evaluates its operand and gives `undefined`.
    Void,
    /// `throw` — records the operand as the value in flight and yields the exception signal.
    ///
    /// An operation rather than a terminator, so that a `throw` inside a `try` is followed by
    /// the same check every call is. One propagation path rather than two means a handler
    /// cannot be reached by one and missed by the other.
    Throw,
    /// Whether the operand is the exception signal rather than a value.
    ///
    /// **This is how explicit propagation is written down.** A call returns the signal instead
    /// of a result, and the frontend follows every call with this test and a branch — so the
    /// unwinding is ordinary control flow the verifier already checks, rather than metadata a
    /// backend has to honour.
    IsException,
    /// Starts an async function's body (a generator, D-249) and returns the promise it settles.
    /// Not a JavaScript operator — an internal one-in, one-out call, like [`UnaryOp::Throw`].
    AsyncStart,
    /// Turns a freshly-made generator into an async generator (D-267): sets its brand and async
    /// prototype, then returns it. Internal, like [`UnaryOp::AsyncStart`].
    AsyncGenerator,
    /// The frame of a freshly-made generator (D-435): the engine-owned object its body runs on,
    /// where a generator function's outer stub stores the parameters. Never reaches the program.
    /// A slot read; never fails.
    GeneratorFrame,
    /// `ToObject` — the object a `with` statement binds (D-405): an object unchanged, a primitive
    /// wrapped, `null`/`undefined` a `TypeError` (the exception signal). Internal, like
    /// [`UnaryOp::AsyncStart`].
    ToObject,
    /// An assignment to an immutable binding — a `const`, a class's own name, or a strict named
    /// function expression's own name (D-408): a `TypeError`, the exception signal. The operand is
    /// the binding's name. Internal, like [`UnaryOp::AsyncStart`].
    ThrowConstAssign,
    /// A read or write of a `let`, `const` or `class` binding before its declaration ran — its
    /// temporal dead zone (D-409): a `ReferenceError`. The operand is the binding's name.
    ThrowUninitialized,
    /// A table of fresh private names (D-417, D-423) — one per private field, plus the brands, per
    /// class evaluation, the keys their elements live under. The operand is how many; the result
    /// is an engine array indexed by [`Op::ComputedLoad`], never reachable by the program.
    PrivateNames,
    /// A private element used against its kind (D-417) — assigning to a private method or a
    /// getter-only accessor, reading a setter-only one: a `TypeError`. The operand is the message.
    ThrowTypeError,
    /// `ToPropertyKey` — a class field's computed key, evaluated once at definition (D-423):
    /// `ToPrimitive` with the string hint, a symbol kept, anything else `ToString`ed. Either step
    /// can throw (the exception signal). Internal, like [`UnaryOp::AsyncStart`].
    ToPropertyKey,
    /// `ToNumeric` — the old value an update expression steps and a postfix one answers: a number
    /// or a BigInt. An object converts with the number hint and may throw (D-427).
    ToNumeric,
    /// `++`'s step: `ToNumeric`, then plus one of the matching kind, so a BigInt stays a BigInt
    /// (D-427).
    Increment,
    /// `--`'s step, as [`UnaryOp::Increment`] (D-427).
    Decrement,
    /// Whether the operand is exactly `null` or `undefined` — what `??` and `?.` test. Not `==
    /// null`, which the `[[IsHTMLDDA]]` object also satisfies (D-428). Two bit compares; never fails.
    IsNullish,
    /// A derived class's heritage (D-428): the operand is the `extends` value; the result is the
    /// prototype its `prototype` inherits from — `null` for `extends null`, else the superclass's
    /// `prototype`, which must be an object or `null`. A non-constructor or a bad `prototype` is
    /// a `TypeError`, and the `prototype` getter may throw.
    ClassHeritage,
    /// A computed member key converted **once**, for a reference read and then written (`o[k] += v`,
    /// `o[k]++`, D-432): an object goes through `ToPropertyKey` (`ToPrimitive` with the string
    /// hint — observable, and may throw); any other value is kept as it is, since every keyed
    /// access converts a primitive to the same key without anything observable — so a number
    /// index stays a number and takes the indexed path.
    ToKey,
    /// A `ReferenceError` carrying the operand as its message — a strict-mode write or read of a
    /// `with` object's binding that vanished after the reference was resolved (D-432).
    ThrowReferenceError,
    /// The object the realm's template registry holds for the tagged template site the operand
    /// numbers, or `undefined` before the site's first evaluation (D-432). A lookup; never fails.
    TemplateCached,
    /// `GetSuperBase` (D-430): the operand is a method's `[[HomeObject]]`; the result is its
    /// `[[Prototype]]` — read when the `super` reference is made, so a prototype changed since the
    /// method was defined is the one used. Never fails.
    SuperBase,
    /// `super(...)`'s `IsConstructor` test (D-430): the operand — what [`UnaryOp::SuperBase`] found
    /// as the active class's `[[Prototype]]` — unchanged when it is a constructor, otherwise a
    /// `TypeError`.
    SuperConstructor,
    /// `CreateAsyncFromSyncIterator` (D-433): the operand is a sync iterator `for await` or an async
    /// generator's `yield*` fell back to; the result is an async iterator whose `next`/`return`/
    /// `throw` answer promises, awaiting each value and closing the sync iterator when one rejects.
    /// Reads the iterator's `next`, which may throw.
    AsyncFromSyncIterator,
    /// Whether the operand is the realm's own `%eval%` (D-437): `eval(x)` with computed text is a
    /// direct eval only then, and otherwise an ordinary call. A comparison; never fails.
    IsIntrinsicEval,
    /// The global object's shape now, as a number (D-451; the operand is `undefined`,
    /// unused): taken before a strict assignment to an undeclared name runs its right side, so
    /// [`Op::GlobalStore`]'s `resolved` can answer whether the name resolved then. A field read;
    /// never fails, never collects.
    GlobalShape,
}

impl UnaryOp {
    /// The symbol, for the text dump.
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Negate => "-",
            Self::ToNumber => "+",
            Self::Not => "!",
            Self::BitNot => "~",
            Self::TypeOf => "typeof",
            Self::Void => "void",
            Self::Throw => "throw",
            Self::IsException => "is-exception",
            Self::AsyncStart => "async-start",
            Self::AsyncGenerator => "async-generator",
            Self::GeneratorFrame => "generator-frame",
            Self::ToObject => "to-object",
            Self::ThrowConstAssign => "throw-const-assign",
            Self::ThrowUninitialized => "throw-uninitialized",
            Self::PrivateNames => "private-names",
            Self::ThrowTypeError => "throw-type-error",
            Self::ToPropertyKey => "to-property-key",
            Self::ToNumeric => "to-numeric",
            Self::Increment => "++",
            Self::Decrement => "--",
            Self::IsNullish => "is-nullish",
            Self::ClassHeritage => "class-heritage",
            Self::ToKey => "to-key",
            Self::ThrowReferenceError => "throw-reference-error",
            Self::TemplateCached => "template-cached",
            Self::SuperBase => "super-base",
            Self::SuperConstructor => "super-constructor",
            Self::AsyncFromSyncIterator => "async-from-sync-iterator",
            Self::IsIntrinsicEval => "is-intrinsic-eval",
            Self::GlobalShape => "global-shape",
        }
    }
}

/// A `Math` built-in computed inline (D-479, D-487), by its property name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Intrinsic {
    /// `Math.imul(a, b)`: `ToInt32(a) * ToInt32(b)` modulo 2^32, an int32.
    Imul,
    /// `Math.sqrt(x)`.
    Sqrt,
    /// `Math.floor(x)`.
    Floor,
    /// `Math.ceil(x)`.
    Ceil,
    /// `Math.trunc(x)`.
    Trunc,
    /// `Math.abs(x)`.
    Abs,
    /// `Math.min(a, b)`, of exactly two arguments.
    Min,
    /// `Math.max(a, b)`, of exactly two arguments.
    Max,
}

impl Intrinsic {
    /// Every one, in the order of the runtime's `crisol_intrinsic_ids` table.
    pub const ALL: [Self; 8] = [
        Self::Imul,
        Self::Sqrt,
        Self::Floor,
        Self::Ceil,
        Self::Trunc,
        Self::Abs,
        Self::Min,
        Self::Max,
    ];

    /// The property name it is read by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Imul => "imul",
            Self::Sqrt => "sqrt",
            Self::Floor => "floor",
            Self::Ceil => "ceil",
            Self::Trunc => "trunc",
            Self::Abs => "abs",
            Self::Min => "min",
            Self::Max => "max",
        }
    }

    /// The one named `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|intrinsic| intrinsic.name() == name)
    }

    /// How many arguments it reads.
    #[must_use]
    pub const fn reads(self) -> usize {
        match self {
            Self::Imul | Self::Min | Self::Max => 2,
            _ => 1,
        }
    }
}

/// How two values are compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareOp {
    /// `===`.
    StrictEqual,
    /// `!==`.
    StrictNotEqual,
    /// `<`.
    Less,
    /// `<=`.
    LessEqual,
    /// `>`.
    Greater,
    /// `>=`.
    GreaterEqual,
}

/// An operation that produces a value, or has an effect, but does not end a block.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// A literal.
    Const(Constant),
    /// Reads a local slot.
    Load {
        /// Which slot.
        slot: u32,
    },
    /// Writes a local slot.
    Store {
        /// Which slot.
        slot: u32,
        /// What to write.
        value: ValueId,
    },
    /// Calls a value.
    Call {
        /// What is being called.
        callee: ValueId,
        /// The receiver — what `this` is inside the callee.
        ///
        /// **Not optional.** A plain `f()` passes `undefined` explicitly rather than omitting
        /// it, because "no receiver" and "a receiver that is `undefined`" are the same thing
        /// in the language and making one of them absent invites a lowering to forget it.
        /// `o.m()` must pass `o`: losing the receiver means `this` inside `m` is wrong, and
        /// that is silent — the call still happens and still returns something.
        this_value: ValueId,
        /// Its arguments.
        args: Vec<ValueId>,
    },
    /// [`Op::Call`] that carries an explicit `new.target` — `super(args)` in a derived constructor.
    /// A plain call forces `new.target` to `undefined`; a `super` call must pass on the one its own
    /// frame received, so that a base constructor reached through `super()` sees the derived class
    /// that was `new`ed rather than `undefined` (D-284). The receiver is the `this` being built, as
    /// with any constructor call.
    SuperCall {
        /// The parent constructor.
        callee: ValueId,
        /// The receiver — the instance being constructed, shared down the chain.
        this_value: ValueId,
        /// The `new.target` to pass on: the current frame's own.
        new_target: ValueId,
        /// Its arguments.
        args: Vec<ValueId>,
    },
    /// Calls `callee` with `this_value` as the receiver and the elements of `arguments` (an
    /// array) spread as its arguments — `f(...xs)`. Separate from [`Op::Call`] (D-250) because the
    /// argument count is known only at runtime, so they arrive as one array the runtime unpacks
    /// rather than as a fixed operand list.
    CallSpread {
        /// What is being called.
        callee: ValueId,
        /// The receiver.
        this_value: ValueId,
        /// An array whose elements are the arguments.
        arguments: ValueId,
    },
    /// [`Op::CallSpread`] that carries an explicit `new.target` — `super(...args)`, and the implicit
    /// derived constructor's `super(...arguments)`. A spread call otherwise passes `undefined`, so a
    /// native parent (`RegExp`, `Map`, `Error`) reached that way saw a plain call and built a
    /// separate object instead of initializing the derived `this`.
    SuperCallSpread {
        /// The parent constructor.
        callee: ValueId,
        /// The receiver — the instance being constructed.
        this_value: ValueId,
        /// The `new.target` to pass on: the current frame's own.
        new_target: ValueId,
        /// An array whose elements are the arguments.
        arguments: ValueId,
    },
    /// Finishes a class body (D-377): every own property of `object` becomes non-enumerable — a
    /// class's methods, accessors and `prototype.constructor` are, unlike an object literal's — and,
    /// with `lock_prototype`, its `prototype` becomes non-writable and non-configurable.
    HideMembers {
        /// The prototype object or the constructor.
        object: ValueId,
        /// Whether to lock `object.prototype` (the constructor's case).
        lock_prototype: bool,
    },
    /// Reads a property.
    PropertyLoad {
        /// The receiver.
        object: ValueId,
        /// The name.
        key: PropertyKey,
    },
    /// The names a `for-in` over `object` visits, as an array.
    ///
    /// Computed once, before the loop runs. The specification allows a property deleted during
    /// the loop to be skipped and one added not to be visited; taking the list up front is
    /// within that, and it means the loop cannot be affected by its own body in a way that
    /// depends on enumeration order.
    Enumerate {
        /// What to enumerate.
        object: ValueId,
    },
    /// What a `for-of` over `object` walks, as something indexable.
    ///
    /// An array is itself, indexed live; a string becomes an array of its code points. Anything
    /// else raises, because without `Symbol.iterator` there is nothing to ask.
    Iterate {
        /// What to iterate.
        object: ValueId,
    },
    /// Gives a generator (1), async (2) or async generator (3) function its `[[Prototype]]`
    /// (`%GeneratorFunction.prototype%` and its siblings, D-401), right after its closure is made.
    FunctionKind {
        /// The closure just made.
        closure: ValueId,
        /// 1 generator, 2 async, 3 async generator.
        kind: u8,
    },
    /// `for-of`'s `GetIterator` (D-392): the subject itself when it is an array walked by index, a
    /// string's code points as an array, otherwise an iteration record holding the iterator and its
    /// `next`. Raises on a non-iterable.
    IterateOpen {
        /// What to iterate.
        object: ValueId,
    },
    /// One `for-of` step over what [`Op::IterateOpen`] answered: the next value, or the hole marker
    /// when the walk is done. `index` counts the steps taken, which an array walk reads.
    IterateStep {
        /// The array or iteration record.
        record: ValueId,
        /// Steps taken so far.
        index: ValueId,
    },
    /// A `for (const [k, v] of …)` turn (D-484): [`Op::IterateStep`], except that when the record
    /// is a Map or Set entries iterator and destructuring a fresh array is still the plain element
    /// walk, the `[key, value]` pair is never made — the answer is the key, and [`Op::EntryPart`]
    /// reads that it was and the value. Otherwise the step's own answer, for the general
    /// destructuring.
    IterateStepEntry {
        /// The array or iteration record.
        record: ValueId,
        /// Steps taken so far.
        index: ValueId,
    },
    /// What the last [`Op::IterateStepEntry`] of this function left (D-484): part 0 `true` when it
    /// answered a key without making the pair, part 1 that entry's value. Read before anything
    /// that could run code or collect: the words are in the frame, which nothing scans.
    EntryPart {
        /// 0 or 1.
        part: u8,
    },
    /// `IteratorClose` for a `for-of` left before its iterator was done. `suppress` for a throw
    /// completion, whose own exception wins over anything `return()` does.
    IterateClose {
        /// The array or iteration record.
        record: ValueId,
        /// Whether the loop is being left by a throw.
        suppress: bool,
    },
    /// `/source/flags` — a regular expression object.
    ///
    /// The pattern and flags are constants, so they ride in the operation rather than as
    /// operands: a literal's pattern cannot be computed.
    CreateRegExp {
        /// The pattern, without its delimiters.
        source: String,
        /// The flag letters.
        flags: String,
        /// Whether `source` is in the parser's lone-surrogate escape (`wtf8::to_escaped`), as a
        /// pattern from run-time text with a lone surrogate is (D-437); otherwise plain UTF-8.
        escaped: bool,
    },
    /// Appends to an array being built by a literal.
    ///
    /// **Two jobs in one operation because they differ by one bit at the call site.** With
    /// `spread`, every element of the operand is appended; without it, the operand itself is.
    /// `[...a]` and `[a]` differ in exactly that and nothing else.
    ArrayExtend {
        /// The array under construction.
        array: ValueId,
        /// What to append, or to append the elements of.
        value: ValueId,
        /// Whether `value` is spread.
        spread: bool,
    },
    /// Defines element `index` of an array a literal is building (D-449) — `CreateDataProperty`,
    /// as [`Op::CreateArray`]'s own elements are; the hole marker writes a hole. A long literal's
    /// elements past its first run, so each is stored as soon as it is made rather than held live
    /// for one `CreateArray`. Never allocates on the collected heap, so it is no safepoint.
    ArrayInitialize {
        /// The array under construction.
        array: ValueId,
        /// The element's index.
        index: u32,
        /// Its value.
        value: ValueId,
    },
    /// Copies `source`'s own enumerable properties onto `object` — the `...src` of an object
    /// literal (D-250). The counterpart of [`Op::ArrayExtend`] for `{ ...src }`.
    ObjectExtend {
        /// The object literal under construction.
        object: ValueId,
        /// What to copy the own enumerable properties of.
        source: ValueId,
    },
    /// An object rest element's copy, `{ a, ...rest } = source` (D-446): `source`'s own enumerable
    /// properties onto `object`, the fresh rest object, except the keys in the array `excluded` —
    /// `CopyDataProperties` with its excluded list, which never asks the source about an excluded
    /// key.
    ObjectRest {
        /// The fresh rest object.
        object: ValueId,
        /// What to copy the own enumerable properties of.
        source: ValueId,
        /// An array of the property keys the pattern named.
        excluded: ValueId,
    },
    /// `delete object[key]`.
    ///
    /// One operation for both spellings, because `delete o.x` and `delete o["x"]` are the same
    /// thing — the frontend makes a string constant for the static form rather than the IR
    /// carrying two shapes of the same question.
    Delete {
        /// The receiver.
        object: ValueId,
        /// The key, as a value.
        key: ValueId,
        /// Whether the `delete` is strict code, where a refusal (a non-configurable property) is a
        /// `TypeError` rather than `false` (D-385). Known when the IR is built, so it selects a
        /// different runtime entry point instead of being asked at run time.
        strict: bool,
    },
    /// Assigns to a name that resolves to no binding (`PutValue` on an unresolvable reference).
    /// Strict code (D-385) writes the global's property when the global object has one and throws a
    /// `ReferenceError` when it does not; sloppy code (D-403) creates or writes the global object's
    /// property — the implicit global.
    GlobalStore {
        /// The name.
        name: PropertyKey,
        /// What to write.
        value: ValueId,
        /// Whether the assignment is strict code.
        strict: bool,
        /// For a strict assignment whose reference was resolved before its right side ran
        /// (D-451): the global object's shape then, from [`UnaryOp::GlobalShape`]. A name the
        /// global object did not have then is the `ReferenceError` even if the right side made it.
        resolved: Option<ValueId>,
    },
    /// Publishes a script's top-level `var` or function binding on the global object (D-406): an
    /// accessor over the binding's `cell`, so the script's own reads and writes stay cell accesses
    /// while `this.name`, `globalThis.name` and run-time code see the same storage.
    BindGlobal {
        /// The name.
        name: PropertyKey,
        /// The binding's cell.
        cell: ValueId,
        /// Whether a function declaration made it (`CreateGlobalFunctionBinding`) rather than a
        /// `var` (`CreateGlobalVarBinding`).
        function: bool,
        /// Whether sloppy `eval` code declares it (D-431): the binding is then **deletable**
        /// (configurable), and one the global object cannot take is a `TypeError`. A `cell` that
        /// is not an object only *checks* that the binding can be made — the pass
        /// `EvalDeclarationInstantiation` runs over every name before it creates any.
        eval: bool,
    },
    /// Reads a name that resolves to no binding: a global, answering `undefined` when it is
    /// absent instead of raising.
    ///
    /// **Only `typeof` may ask this way.** Every other read of a missing global is a
    /// `ReferenceError`, and `typeof` is the one operator the specification exempts — which is
    /// why `typeof somethingUndeclared` is `"undefined"` and not a thrown error.
    GlobalLoadOptional {
        /// The name.
        name: PropertyKey,
    },
    /// Reads a name that resolves to no binding: a global.
    ///
    /// Distinct from [`Op::Load`] because a global is not a slot — it is a property of an
    /// object the runtime owns, and it may not exist, which is a `ReferenceError` rather than
    /// `undefined`. Making it look like a local read is what turned `Object` into a fresh
    /// empty variable.
    GlobalLoad {
        /// The name.
        name: PropertyKey,
    },
    /// The value a `catch` binds — whatever the throw in flight is carrying.
    ///
    /// Nullary, because the value is not in any register the IR can name: it was recorded by
    /// the `throw` and the frames between have already returned.
    CaughtValue,
    /// Reads a property whose name is computed: `o[k]`.
    ///
    /// Separate from [`Op::PropertyLoad`] because the key is a *value*, not a name known when
    /// the IR is built. JavaScript makes no distinction between `a[0]` and `a["0"]` — element
    /// access **is** property access with a computed key — so one operation covers both, and
    /// the runtime decides whether the key names an element or a property.
    ComputedLoad {
        /// The receiver.
        object: ValueId,
        /// The key, as a value.
        key: ValueId,
    },
    /// Writes a property whose name is computed: `o[k] = v`.
    ComputedStore {
        /// The receiver.
        object: ValueId,
        /// The key, as a value.
        key: ValueId,
        /// What to store.
        value: ValueId,
        /// Whether the store is strict code — see [`Op::PropertyStore`]'s `strict`.
        strict: bool,
    },
    /// A `super` property read (D-430): `base.[[Get]](ToPropertyKey(key), receiver)`, `base` being
    /// what [`UnaryOp::SuperBase`] answered and `receiver` the current `this` — so a getter on the
    /// parent prototype sees the instance. A `null` base is a `TypeError`.
    SuperLoad {
        /// The home object's prototype.
        base: ValueId,
        /// The key, as a value (a string constant for `super.x`).
        key: ValueId,
        /// The `this` the property is read for.
        receiver: ValueId,
    },
    /// A `super` property write (D-430): `base.[[Set]](ToPropertyKey(key), value, receiver)`. A
    /// refused write is a `TypeError` in strict code and ignored in sloppy code.
    SuperStore {
        /// The home object's prototype.
        base: ValueId,
        /// The key, as a value.
        key: ValueId,
        /// What to write.
        value: ValueId,
        /// The `this` the property is written for.
        receiver: ValueId,
        /// Whether the write is strict code.
        strict: bool,
    },
    /// Writes a property.
    PropertyStore {
        /// The receiver.
        object: ValueId,
        /// The name.
        key: PropertyKey,
        /// What to write.
        value: ValueId,
        /// Whether the store is strict code, where a refused write (non-writable, non-extensible,
        /// getter-only, a primitive receiver) is a `TypeError` instead of silently doing nothing
        /// (D-385). Known when the IR is built, so it picks the runtime entry point; a sloppy store
        /// calls exactly what it always has.
        strict: bool,
    },
    /// Defines an own enumerable/writable/configurable data property — an object literal's
    /// `{ x: v }` (`CreateDataPropertyOrThrow`). Unlike [`Op::PropertyStore`] it runs no inherited
    /// setter and ignores an inherited non-writable property (D-379).
    PropertyDefine {
        /// The object being built.
        object: ValueId,
        /// The name.
        key: PropertyKey,
        /// The value.
        value: ValueId,
    },
    /// [`Op::PropertyDefine`] with a computed key — `{ [k]: v }`.
    ComputedDefine {
        /// The object being built.
        object: ValueId,
        /// The key, coerced with `ToPropertyKey`.
        key: ValueId,
        /// The value.
        value: ValueId,
    },
    /// Defines an accessor property — `{get x() {…}}` and `{set x(v) {…}}`.
    ///
    /// **Not a `PropertyStore` of a function.** A getter is *called* on read and a data
    /// property holding a function is not, so lowering one as the other is a wrong answer
    /// rather than a missing feature: `({get x() { return 1; }}).x` was the function.
    ///
    /// One operation for both halves, because `{get x() {…}, set x(v) {…}}` is a single
    /// property with two functions on it — defining them separately would make the second
    /// replace the first.
    DefineAccessor {
        /// The receiver.
        object: ValueId,
        /// The name.
        key: PropertyKey,
        /// The getter, or `undefined` when there is none.
        getter: ValueId,
        /// The setter, or `undefined` when there is none.
        setter: ValueId,
    },
    /// [`DefineAccessor`](Self::DefineAccessor) with the name computed at run time —
    /// `{ get [k]() {…} }` and `class { get [k]() {…} }`. The key is a value rather than an
    /// interned name, so it coerces through `ToPropertyKey` and may be a symbol; a partial
    /// descriptor merges with any accessor already there, so a `get [k]` and a `set [k]` on the
    /// same key become one property (D-270).
    ComputedDefineAccessor {
        /// The receiver.
        object: ValueId,
        /// The key, as a value.
        key: ValueId,
        /// The getter, or `undefined` when there is none.
        getter: ValueId,
        /// The setter, or `undefined` when there is none.
        setter: ValueId,
    },
    /// Reads parameter `index` of a function whose `arguments` object is **mapped** (D-399): the
    /// object's own index property while the index is still mapped, the object's private parameter
    /// store once it is not (or when the argument never arrived). Only a function
    /// [`Function::mapped_parameters`] marks reads its parameters this way; every other function
    /// keeps them in slots.
    ParamGet {
        /// The function's own mapped `arguments` object.
        arguments: ValueId,
        /// Which parameter, by position.
        index: u32,
    },
    /// Writes parameter `index` of a mapped-`arguments` function — see [`Op::ParamGet`]. A write
    /// while the index is mapped is seen as `arguments[index]`.
    ParamSet {
        /// The function's own mapped `arguments` object.
        arguments: ValueId,
        /// Which parameter, by position.
        index: u32,
        /// What to write.
        value: ValueId,
    },
    /// Writes a private element (D-417): `PrivateSet` of a private field — a `TypeError` when
    /// `object` does not have it — or, with `add`, `PrivateFieldAdd` (a field initialiser, or a
    /// class's brand) — a `TypeError` when `object` already has it or is not extensible. No proxy
    /// trap, no prototype chain, and never visible to reflection.
    PrivateStore {
        /// The object holding the element.
        object: ValueId,
        /// The private name (an entry of a [`UnaryOp::PrivateNames`] table).
        name: ValueId,
        /// What to write.
        value: ValueId,
        /// `PrivateFieldAdd` rather than `PrivateSet`.
        add: bool,
    },
    /// Sets `object`'s `[[Prototype]]`. `class B extends A` links `B.prototype` to `A.prototype`
    /// and `B` to `A`, which is what makes an instance inherit the parent's methods and a static
    /// call reach the parent's statics.
    SetPrototype {
        /// The object whose prototype changes.
        object: ValueId,
        /// The new prototype.
        prototype: ValueId,
    },
    /// Stamps a freshly made closure with its JavaScript-visible `name` and `length`, each a
    /// non-enumerable, non-writable, configurable own property (D-298). Emitted right after
    /// [`Op::Closure`]; `name` is a string and `length` a number the frontend computed from the source.
    NameClosure {
        /// The closure to name.
        closure: ValueId,
        /// Its `.name`.
        name: ValueId,
        /// Its `.length`.
        length: ValueId,
    },
    /// Names a closure from a computed key — `{ [k]() {…} }` and `class { [k]() {…} }` (D-324).
    /// Unlike [`Op::NameClosure`], whose name is a constant the frontend spelled, the name here is the
    /// property key rendered at run time (a string as itself, a symbol as `"[description]"`), so the
    /// frontend emits only the closure and the key and the runtime does the rendering. The `.length`
    /// the closure already carries is left as it is.
    NameComputed {
        /// The closure to name.
        closure: ValueId,
        /// The property key its name is rendered from.
        key: ValueId,
    },
    /// Builds the generator object a `function*` returns: an object carrying the state-machine
    /// `body` closure and the caller's `this_value`, with `%GeneratorPrototype%` and the initial
    /// resume state. The outer function stores the parameters on it and returns it; the body runs
    /// only when `next` is first called.
    MakeGenerator {
        /// The state-machine body closure.
        body: ValueId,
        /// The `this` the generator was called with, kept for the body to read.
        this_value: ValueId,
    },
    /// Whether the name `name` resolves on `object`, the object of an enclosing `with` statement
    /// (D-405): `HasProperty(object, name)` — a proxy's `has` trap runs — and then, when present,
    /// that `object[Symbol.unscopables]` does not name it truthily. Answers a boolean, or the
    /// exception signal when a trap, getter or `@@unscopables` lookup throws. Only an identifier
    /// inside a `with` body is lowered through this; no other code emits it.
    WithHas {
        /// The `with` statement's object (already `ToObject`ed).
        object: ValueId,
        /// The identifier being resolved.
        name: PropertyKey,
    },
    /// Allocates the cell a captured-and-assigned variable lives in (D-478): an object whose one
    /// property, `value`, holds the variable — at the shape every table reserves for it, so
    /// [`Op::CellLoad`] and [`Op::CellStore`] reach the value with one header compare and one load
    /// or store, as V8 reaches a context slot. Starts out `undefined`.
    CellCreate,
    /// Reads a cell's variable (D-478): the `value` property of `cell`, read in place when `cell` is
    /// an object at the reserved cell shape holding a plain writable data property, and through the
    /// general property load otherwise — so it means exactly what `cell.value` does.
    CellLoad {
        /// The cell.
        cell: ValueId,
    },
    /// Writes a cell's variable (D-478): `cell.value = value`, in place on the same terms as
    /// [`Op::CellLoad`], through the general (sloppy) property store otherwise.
    CellStore {
        /// The cell.
        cell: ValueId,
        /// What to write.
        value: ValueId,
    },
    /// Whether a call inlined from `function` may run its inlined body (D-481): the process has one
    /// realm (a second one's closures switch realms through the runtime's call path), and — with a
    /// `callee` — that value is a compiled closure of `function` (without one the callee was proved
    /// to be such a closure), and — with a `receiver` — that value is an object. Answers a boolean; reads, never fails,
    /// never collects. The branch on it leads to the inlined body or to the original call.
    InlineGuard {
        /// The value the call reaches, when it has to be checked.
        callee: Option<ValueId>,
        /// The function inlined.
        function: FunctionId,
        /// The call's receiver, when the function binds a sloppy `this`: it must be an object,
        /// the one kind of receiver `OrdinaryCallBindThis` binds unchanged.
        receiver: Option<ValueId>,
    },
    /// Whether a call of `callee` with `args` may be computed as [`Op::Intrinsic`] (D-487): `callee`
    /// is the built-in `intrinsic` (its code, so in any realm and whatever object held it), and
    /// every argument it reads is a number, so no `valueOf` runs. Answers a boolean; reads, never
    /// fails, never collects. The branch on it leads to the inline computation or to the call.
    IntrinsicGuard {
        /// The value the call reaches.
        callee: ValueId,
        /// The built-in it must be.
        intrinsic: Intrinsic,
        /// The arguments it reads, which must be numbers.
        args: Vec<ValueId>,
    },
    /// The built-in `intrinsic` applied to `args` (D-487), which an [`Op::IntrinsicGuard`] found to
    /// be numbers: the call's answer, computed inline. Never fails, never collects.
    Intrinsic {
        /// Which built-in.
        intrinsic: Intrinsic,
        /// The arguments it reads.
        args: Vec<ValueId>,
    },
    /// Captured value `index` of `closure`, a closure of `function` (D-481) — what that function's
    /// prologue binds its capture slot `index` to, for a body inlined behind an
    /// [`Op::InlineGuard`] on that closure. A read; never fails, never collects.
    ClosureCapture {
        /// The closure.
        closure: ValueId,
        /// The function it is a closure of.
        function: FunctionId,
        /// Which capture.
        index: u32,
    },
    /// The getter a load of `object.key` would call (D-486), when the load would find an accessor
    /// on `object`'s prototype chain the way the load's inline cache describes one: the receiver's
    /// header, prototype and the prototype epoch as when the site was filled, the holder's header
    /// unchanged — then the getter is read from the holder's slot, fresh. Anything else, and any
    /// receiver that is not an object, answers `undefined`: never a getter that the load would not
    /// call. Runs no user code, never fails, never collects. An [`Op::InlineGuard`] on its result
    /// decides whether a getter's body inlined after it may run.
    GetterOf {
        /// The receiver of the load.
        object: ValueId,
        /// The name loaded.
        key: PropertyKey,
    },
    /// The receiver `new callee(…)` makes before its body runs (D-486): `OrdinaryCreateFromConstructor`
    /// from `callee.prototype`, or the exception signal when `callee` is not a constructor — what
    /// [`Op::Construct`] does first, for a constructor body inlined after it.
    ConstructThis {
        /// The constructor.
        callee: ValueId,
    },
    /// The value of `new` whose constructor body returned `returned` (D-486): `returned` when it is
    /// an object, else `this_value` — the rule [`Op::Construct`] applies after its call. Never
    /// given the exception signal (the caller branches on it first); never fails, never collects.
    ConstructResult {
        /// The receiver [`Op::ConstructThis`] made.
        this_value: ValueId,
        /// What the body returned.
        returned: ValueId,
    },
    /// Allocates an object.
    CreateObject {
        /// Its initial shape.
        shape: ShapeId,
    },
    /// Allocates an object literal whose properties are all plain `name: value` data properties
    /// with distinct, ordinary names (D-476): the object is made at its final shape, with every
    /// value in its slot, instead of empty and then grown by one [`Op::PropertyDefine`] each.
    ///
    /// Equivalent to `CreateObject` followed by the defines because nothing can observe the
    /// object before the literal is complete: the values are evaluated first, in source order, and
    /// none of them can refer to the object being built.
    CreateLiteral {
        /// The property names, in source order (which is also the shape's order).
        keys: Vec<PropertyKey>,
        /// Their values, one per key.
        values: Vec<ValueId>,
    },
    /// Allocates an array.
    CreateArray {
        /// Its initial elements.
        elements: Vec<ValueId>,
    },
    /// Allocates an array literal made only of constants — nested array literals of them included —
    /// in one runtime call that reads `elements` from a table in the data section (D-449). A fresh
    /// array, and fresh nested arrays, every time it runs, exactly as the literal is.
    CreateConstantArray {
        /// Its elements.
        elements: Vec<TableElement>,
    },
    /// `Function(…)`, `new Function(…)` or `eval(…)` whose source text was compiled **at build time**
    /// (D-383): `entry` is the precompiled unit's program function (it returns the new function, or
    /// the eval's completion value). The runtime checks that the global `Function`/`eval` is still
    /// the built-in — then it runs `entry` — and otherwise calls or constructs whatever the global now
    /// is with `arguments`, the original strings.
    PrecompiledDynamic {
        /// 0 `Function(…)`, 1 `new Function(…)`, 2 `eval(…)` of literal text (inlined); a direct
        /// `eval` of computed text (D-437) is 3 from a sloppy function, 4 from strict code, 5 from
        /// sloppy global code, with `entry` the `[environment, this]` pair.
        kind: u8,
        /// A closure over the precompiled unit's entry function.
        entry: ValueId,
        /// The call's arguments, as an array.
        arguments: ValueId,
    },
    /// Allocates a closure.
    Closure {
        /// The function it runs.
        function: FunctionId,
        /// The values it captures.
        captures: Vec<ValueId>,
        /// Whether the closure has `[[Construct]]` — false for an arrow, a method, an accessor, a
        /// generator or an async function, which `new` and `extends` refuse (D-428).
        constructor: bool,
        /// Whether it is a **sloppy-mode ordinary function** — a non-strict `function`, the one
        /// kind the legacy `caller`/`arguments` extension applies to (D-431).
        sloppy: bool,
    },
    /// `new callee(args)`.
    ///
    /// One op rather than the sequence it stands for, because that sequence has a rule no
    /// caller should have to remember: **a constructor that returns an object replaces the
    /// newly created `this`**, while one returning a primitive does not. Spelling `new` out as
    /// allocate-then-call would put that rule at every call site, and the first lowering to
    /// forget it would produce a constructor whose explicit `return` is silently ignored.
    ///
    /// It also covers `OrdinaryCreateFromConstructor`, which reads `callee.prototype` — so the
    /// prototype link is established here rather than needing a separate op that could be
    /// omitted.
    Construct {
        /// The constructor.
        callee: ValueId,
        /// Its arguments.
        args: Vec<ValueId>,
    },
    /// Suspends until a promise settles.
    Await {
        /// What is awaited.
        value: ValueId,
    },
    /// Compares two values.
    Compare {
        /// Which comparison.
        op: CompareOp,
        /// Left operand.
        left: ValueId,
        /// Right operand.
        right: ValueId,
    },
    /// Arithmetic or a bitwise operation.
    Binary {
        /// Which operator.
        op: BinaryOp,
        /// Left operand.
        left: ValueId,
        /// Right operand.
        right: ValueId,
    },
    /// A one-operand operator.
    Unary {
        /// Which operator.
        op: UnaryOp,
        /// The operand.
        operand: ValueId,
    },
}

/// The key table an [`Op::CreateLiteral`] hands the runtime (D-476): `<byte length>:<name>` per
/// key, in order — one interned text, whose address the runtime remembers the literal's shape by.
#[must_use]
pub fn literal_key_table(keys: &[PropertyKey]) -> String {
    let mut table = String::new();
    for key in keys {
        table.push_str(&key.as_str().len().to_string());
        table.push(':');
        table.push_str(key.as_str());
    }
    table
}

impl Op {
    /// Whether a collection can happen during this operation.
    ///
    /// The allocating ones, and the ones that transfer control to code that might allocate.
    /// `Const`, `Load`, `Store` and `Compare` cannot: they touch values that already exist.
    ///
    /// A `PropertyLoad` **can** — a getter is a call, and on an exotic shape (D-54) the lookup
    /// itself runs user code. Treating it as safe would be right for the common case and wrong
    /// for the one that matters, which is the wrong way round for something whose failure mode
    /// is a use-after-free.
    #[must_use]
    pub const fn can_collect(&self) -> bool {
        matches!(
            self,
            Self::Call { .. }
                | Self::SuperCall { .. }
                | Self::CallSpread { .. }
                | Self::SuperCallSpread { .. }
                // **Every operator that can reach user code or allocate.** `+`, template
                // concatenation, the relational and loose comparisons and `ToNumber` reach
                // `ToPrimitive`, which calls `valueOf`/`toString`/`@@toPrimitive`; `instanceof`
                // calls `@@hasInstance`, `in` a proxy's `has` trap; arithmetic on BigInts allocates
                // its result. Marking one too many costs a spill at a call; missing one let a value
                // live only across it be collected under the program's feet.
                | Self::Binary { .. }
                | Self::Unary {
                    op: UnaryOp::Negate
                        | UnaryOp::ToNumber
                        | UnaryOp::BitNot
                        | UnaryOp::ToObject
                        | UnaryOp::ThrowConstAssign
                        | UnaryOp::ThrowUninitialized
                        | UnaryOp::PrivateNames
                        | UnaryOp::ThrowTypeError
                        | UnaryOp::ToPropertyKey
                        | UnaryOp::ToNumeric
                        | UnaryOp::Increment
                        | UnaryOp::Decrement
                        | UnaryOp::ClassHeritage
                        | UnaryOp::ToKey
                        | UnaryOp::ThrowReferenceError
                        | UnaryOp::SuperConstructor
                        | UnaryOp::AsyncFromSyncIterator,
                    ..
                }
                // Adding an element can grow the object; a refusal allocates its `TypeError`.
                | Self::PrivateStore { .. }
                // A proxy's `has` trap, a getter on `@@unscopables`, or one on the unscopables
                // object itself — all user code (D-405).
                | Self::WithHas { .. }
                | Self::Compare {
                    op: CompareOp::Less
                        | CompareOp::LessEqual
                        | CompareOp::Greater
                        | CompareOp::GreaterEqual,
                    ..
                }
                // A global can be an accessor (`Object.defineProperty(globalThis, …)`), and its
                // getter is user code.
                | Self::GlobalLoad { .. }
                | Self::GlobalLoadOptional { .. }
                | Self::PropertyLoad { .. }
                | Self::PropertyStore { .. }
                // Only on the general path, which a cell never takes; the allocation always.
                | Self::CellCreate
                | Self::CellLoad { .. }
                | Self::CellStore { .. }
                | Self::PropertyDefine { .. }
                | Self::PrecompiledDynamic { .. }
                | Self::ComputedDefine { .. }
                | Self::DefineAccessor { .. }
                | Self::ComputedDefineAccessor { .. }
                | Self::ComputedLoad { .. }
                | Self::ComputedStore { .. }
                | Self::SuperLoad { .. }
                | Self::SuperStore { .. }
                | Self::Delete { .. }
                | Self::GlobalStore { .. }
                | Self::BindGlobal { .. }
                | Self::Enumerate { .. }
                | Self::Iterate { .. }
                | Self::IterateOpen { .. }
                | Self::IterateStep { .. }
                | Self::IterateStepEntry { .. }
                | Self::IterateClose { .. }
                | Self::CreateRegExp { .. }
                | Self::ArrayExtend { .. }
                | Self::ObjectExtend { .. }
                | Self::ObjectRest { .. }
                | Self::Construct { .. }
                | Self::ConstructThis { .. }
                | Self::CreateObject { .. }
                | Self::CreateLiteral { .. }
                | Self::CreateArray { .. }
                | Self::CreateConstantArray { .. }
                | Self::Closure { .. }
                | Self::Await { .. }
                | Self::MakeGenerator { .. }
                | Self::NameClosure { .. }
                | Self::NameComputed { .. }
        )
    }

    /// Every value this operation reads.
    #[must_use]
    pub fn operands(&self) -> Vec<ValueId> {
        match self {
            Self::Const(_)
            | Self::Load { .. }
            | Self::CreateObject { .. }
            | Self::CellCreate
            | Self::CreateConstantArray { .. }
            | Self::CreateRegExp { .. }
            | Self::CaughtValue
            | Self::EntryPart { .. }
            | Self::GlobalLoad { .. }
            | Self::GlobalLoadOptional { .. } => Vec::new(),
            Self::CellLoad { cell } => vec![*cell],
            Self::CellStore { cell, value } => vec![*cell, *value],
            Self::InlineGuard {
                callee, receiver, ..
            } => callee.iter().chain(receiver.iter()).copied().collect(),
            Self::IntrinsicGuard { callee, args, .. } => std::iter::once(*callee)
                .chain(args.iter().copied())
                .collect(),
            Self::Intrinsic { args, .. } => args.clone(),
            Self::ClosureCapture { closure, .. } => vec![*closure],
            Self::GetterOf { object, .. } => vec![*object],
            Self::ConstructThis { callee } => vec![*callee],
            Self::ConstructResult {
                this_value,
                returned,
            } => vec![*this_value, *returned],
            Self::Store { value, .. }
            | Self::Await { value }
            | Self::GlobalStore {
                value,
                resolved: None,
                ..
            }
            | Self::BindGlobal { cell: value, .. } => {
                vec![*value]
            }
            Self::GlobalStore {
                value,
                resolved: Some(shape),
                ..
            } => vec![*value, *shape],
            Self::Call {
                callee,
                this_value,
                args,
            } => {
                let mut all = vec![*callee, *this_value];
                all.extend(args);
                all
            }
            Self::SuperCall {
                callee,
                this_value,
                new_target,
                args,
            } => {
                let mut all = vec![*callee, *this_value, *new_target];
                all.extend(args);
                all
            }
            Self::CallSpread {
                callee,
                this_value,
                arguments,
            } => vec![*callee, *this_value, *arguments],
            Self::SuperCallSpread {
                callee,
                this_value,
                new_target,
                arguments,
            } => vec![*callee, *this_value, *new_target, *arguments],
            Self::HideMembers { object, .. } => vec![*object],
            Self::PropertyLoad { object, .. }
            | Self::WithHas { object, .. }
            | Self::Enumerate { object }
            | Self::Iterate { object }
            | Self::IterateOpen { object } => vec![*object],
            Self::IterateStep { record, index } | Self::IterateStepEntry { record, index } => {
                vec![*record, *index]
            }
            Self::FunctionKind { closure, .. } => vec![*closure],
            Self::IterateClose { record, .. } => vec![*record],
            Self::PropertyStore { object, value, .. } => vec![*object, *value],
            Self::PropertyDefine { object, value, .. } => vec![*object, *value],
            Self::PrecompiledDynamic {
                entry, arguments, ..
            } => vec![*entry, *arguments],
            Self::ComputedDefine { object, key, value } => vec![*object, *key, *value],
            Self::SetPrototype { object, prototype } => vec![*object, *prototype],
            Self::PrivateStore {
                object,
                name,
                value,
                ..
            } => vec![*object, *name, *value],
            Self::ParamGet { arguments, .. } => vec![*arguments],
            Self::ParamSet {
                arguments, value, ..
            } => vec![*arguments, *value],
            Self::NameClosure {
                closure,
                name,
                length,
            } => vec![*closure, *name, *length],
            Self::NameComputed { closure, key } => vec![*closure, *key],
            Self::MakeGenerator { body, this_value } => vec![*body, *this_value],
            Self::DefineAccessor {
                object,
                getter,
                setter,
                ..
            } => vec![*object, *getter, *setter],
            Self::ComputedDefineAccessor {
                object,
                key,
                getter,
                setter,
            } => vec![*object, *key, *getter, *setter],
            Self::ComputedLoad { object, key } | Self::Delete { object, key, .. } => {
                vec![*object, *key]
            }
            Self::ArrayExtend { array, value, .. } | Self::ArrayInitialize { array, value, .. } => {
                vec![*array, *value]
            }
            Self::ObjectExtend { object, source } => vec![*object, *source],
            Self::ObjectRest {
                object,
                source,
                excluded,
            } => vec![*object, *source, *excluded],
            Self::ComputedStore {
                object, key, value, ..
            } => vec![*object, *key, *value],
            Self::SuperLoad {
                base,
                key,
                receiver,
            } => vec![*base, *key, *receiver],
            Self::SuperStore {
                base,
                key,
                value,
                receiver,
                ..
            } => vec![*base, *key, *value, *receiver],
            Self::CreateArray { elements }
            | Self::CreateLiteral {
                values: elements, ..
            } => elements.clone(),
            Self::Construct { callee, args } => {
                let mut all = vec![*callee];
                all.extend(args);
                all
            }
            Self::Closure { captures, .. } => captures.clone(),
            Self::Compare { left, right, .. } | Self::Binary { left, right, .. } => {
                vec![*left, *right]
            }
            Self::Unary { operand, .. } => vec![*operand],
        }
    }

    /// Every value this operation reads, mutably — the same values, in the same order, as
    /// [`Self::operands`], for a pass that renames a use.
    pub fn operands_mut(&mut self) -> Vec<&mut ValueId> {
        match self {
            Self::Const(_)
            | Self::Load { .. }
            | Self::CreateObject { .. }
            | Self::CellCreate
            | Self::CreateConstantArray { .. }
            | Self::CreateRegExp { .. }
            | Self::CaughtValue
            | Self::EntryPart { .. }
            | Self::GlobalLoad { .. }
            | Self::GlobalLoadOptional { .. } => Vec::new(),
            Self::CellLoad { cell } => vec![cell],
            Self::CellStore { cell, value } => vec![cell, value],
            Self::InlineGuard {
                callee, receiver, ..
            } => callee.iter_mut().chain(receiver.iter_mut()).collect(),
            Self::IntrinsicGuard { callee, args, .. } => {
                std::iter::once(callee).chain(args.iter_mut()).collect()
            }
            Self::Intrinsic { args, .. } => args.iter_mut().collect(),
            Self::ClosureCapture { closure, .. } => vec![closure],
            Self::GetterOf { object, .. } => vec![object],
            Self::ConstructThis { callee } => vec![callee],
            Self::ConstructResult {
                this_value,
                returned,
            } => vec![this_value, returned],
            Self::Store { value, .. }
            | Self::Await { value }
            | Self::GlobalStore {
                value,
                resolved: None,
                ..
            }
            | Self::BindGlobal { cell: value, .. } => {
                vec![value]
            }
            Self::GlobalStore {
                value,
                resolved: Some(shape),
                ..
            } => vec![value, shape],
            Self::Call {
                callee,
                this_value,
                args,
            } => {
                let mut all = vec![callee, this_value];
                all.extend(args.iter_mut());
                all
            }
            Self::SuperCall {
                callee,
                this_value,
                new_target,
                args,
            } => {
                let mut all = vec![callee, this_value, new_target];
                all.extend(args.iter_mut());
                all
            }
            Self::CallSpread {
                callee,
                this_value,
                arguments,
            } => vec![callee, this_value, arguments],
            Self::SuperCallSpread {
                callee,
                this_value,
                new_target,
                arguments,
            } => vec![callee, this_value, new_target, arguments],
            Self::HideMembers { object, .. } => vec![object],
            Self::PropertyLoad { object, .. }
            | Self::WithHas { object, .. }
            | Self::Enumerate { object }
            | Self::Iterate { object }
            | Self::IterateOpen { object } => vec![object],
            Self::IterateStep { record, index } | Self::IterateStepEntry { record, index } => {
                vec![record, index]
            }
            Self::FunctionKind { closure, .. } => vec![closure],
            Self::IterateClose { record, .. } => vec![record],
            Self::PropertyStore { object, value, .. } => vec![object, value],
            Self::PropertyDefine { object, value, .. } => vec![object, value],
            Self::PrecompiledDynamic {
                entry, arguments, ..
            } => vec![entry, arguments],
            Self::ComputedDefine { object, key, value } => vec![object, key, value],
            Self::SetPrototype { object, prototype } => vec![object, prototype],
            Self::PrivateStore {
                object,
                name,
                value,
                ..
            } => vec![object, name, value],
            Self::ParamGet { arguments, .. } => vec![arguments],
            Self::ParamSet {
                arguments, value, ..
            } => vec![arguments, value],
            Self::NameClosure {
                closure,
                name,
                length,
            } => vec![closure, name, length],
            Self::NameComputed { closure, key } => vec![closure, key],
            Self::MakeGenerator { body, this_value } => vec![body, this_value],
            Self::DefineAccessor {
                object,
                getter,
                setter,
                ..
            } => vec![object, getter, setter],
            Self::ComputedDefineAccessor {
                object,
                key,
                getter,
                setter,
            } => vec![object, key, getter, setter],
            Self::ComputedLoad { object, key } | Self::Delete { object, key, .. } => {
                vec![object, key]
            }
            Self::ArrayExtend { array, value, .. } | Self::ArrayInitialize { array, value, .. } => {
                vec![array, value]
            }
            Self::ObjectExtend { object, source } => vec![object, source],
            Self::ObjectRest {
                object,
                source,
                excluded,
            } => vec![object, source, excluded],
            Self::ComputedStore {
                object, key, value, ..
            } => vec![object, key, value],
            Self::SuperLoad {
                base,
                key,
                receiver,
            } => vec![base, key, receiver],
            Self::SuperStore {
                base,
                key,
                value,
                receiver,
                ..
            } => vec![base, key, value, receiver],
            Self::CreateArray { elements }
            | Self::CreateLiteral {
                values: elements, ..
            } => elements.iter_mut().collect(),
            Self::Construct { callee, args } => {
                let mut all = vec![callee];
                all.extend(args.iter_mut());
                all
            }
            Self::Closure { captures, .. } => captures.iter_mut().collect(),
            Self::Compare { left, right, .. } | Self::Binary { left, right, .. } => {
                vec![left, right]
            }
            Self::Unary { operand, .. } => vec![operand],
        }
    }
}

/// The values that must stay reachable across an operation that can collect.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Safepoint {
    /// Values live across this point.
    pub live: Vec<ValueId>,
}

/// One instruction: an operation, what it defines, and its safepoint if it needs one.
#[derive(Clone, Debug, PartialEq)]
pub struct Instruction {
    /// The value produced, when there is one. `Store` produces nothing.
    pub result: Option<ValueId>,
    /// The type of `result`.
    pub ty: Type,
    /// What it does.
    pub op: Op,
    /// Present exactly when [`Op::can_collect`] is true — the verifier says so.
    pub safepoint: Option<Safepoint>,
}

/// How a block ends. Exactly one per block, by construction.
#[derive(Clone, Debug, PartialEq)]
pub enum Terminator {
    /// Unconditional branch.
    Jump {
        /// Where to.
        target: BlockId,
        /// Arguments for the target's parameters.
        args: Vec<ValueId>,
    },
    /// Conditional branch.
    Branch {
        /// What decides.
        condition: ValueId,
        /// Taken when truthy.
        then_block: BlockId,
        /// Arguments for it.
        then_args: Vec<ValueId>,
        /// Taken otherwise.
        else_block: BlockId,
        /// Arguments for it.
        else_args: Vec<ValueId>,
    },
    /// Leaves the function.
    Return(Option<ValueId>),
    /// Throws.
    Throw(ValueId),
}

impl Terminator {
    /// The blocks this can transfer to.
    #[must_use]
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            Self::Jump { target, .. } => vec![*target],
            Self::Branch {
                then_block,
                else_block,
                ..
            } => vec![*then_block, *else_block],
            Self::Return(_) | Self::Throw(_) => Vec::new(),
        }
    }

    /// Every value this reads.
    #[must_use]
    pub fn operands(&self) -> Vec<ValueId> {
        match self {
            Self::Jump { args, .. } => args.clone(),
            Self::Branch {
                condition,
                then_args,
                else_args,
                ..
            } => {
                let mut all = vec![*condition];
                all.extend(then_args);
                all.extend(else_args);
                all
            }
            Self::Return(value) => value.iter().copied().collect(),
            Self::Throw(value) => vec![*value],
        }
    }

    /// Every value this reads, mutably, in [`Self::operands`]' order.
    pub fn operands_mut(&mut self) -> Vec<&mut ValueId> {
        match self {
            Self::Jump { args, .. } => args.iter_mut().collect(),
            Self::Branch {
                condition,
                then_args,
                else_args,
                ..
            } => {
                let mut all = vec![condition];
                all.extend(then_args.iter_mut());
                all.extend(else_args.iter_mut());
                all
            }
            Self::Return(value) => value.iter_mut().collect(),
            Self::Throw(value) => vec![value],
        }
    }
}

/// A basic block.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// Values that arrive from predecessors, with their types. SSA's phi nodes, made explicit.
    pub params: Vec<(ValueId, Type)>,
    /// What it does.
    pub instructions: Vec<Instruction>,
    /// How it ends.
    pub terminator: Terminator,
}

/// A function in SSA form.
#[derive(Clone, Debug)]
pub struct Function {
    /// For the text dump.
    pub name: String,
    /// The JavaScript-visible `.name` of the function the user gets — `""` for an anonymous function
    /// or arrow, the bare method name for a method, the class name for a constructor (D-298). Distinct
    /// from `name`, which is a debug label like `"C.m"` or `"arrow"`.
    pub js_name: String,
    /// The JavaScript-visible `.length`: the count of formal parameters before the first one with a
    /// default or a rest parameter (ECMAScript ExpectedArgumentCount) (D-298).
    pub arity: u32,
    /// Slots that receive the arguments, in declaration order.
    ///
    /// Slots rather than block parameters because locals live in slots until `mem2reg`
    /// (D-59), and a parameter is a local that arrives pre-assigned. When that pass lands
    /// these become entry-block parameters and this list goes away.
    pub parameters: Vec<u32>,
    /// Its own index in the module's function list.
    ///
    /// [`Op::Closure`] names a callee by [`FunctionId`], and a backend has to turn that into
    /// the right compiled function. It could instead rely on compiling them in order and
    /// counting — which is true today and is exactly the kind of coupling that breaks quietly
    /// the first time anything compiles them in a different order or skips one.
    ///
    /// [`crate::verify_module`] checks `functions[i].id == i`, so the field cannot drift from
    /// the position it claims.
    pub id: FunctionId,
    /// The slot holding `this`, when the function binds one.
    ///
    /// `None` for an arrow function, which does not bind its own `this` but captures the
    /// enclosing one — so for an arrow, `this` arrives as a capture like any other value.
    ///
    /// Recorded rather than left implicit. The frontend declares `this` ahead of the
    /// parameters, so it is slot zero in every ordinary function, and the backend could simply
    /// assume that. It would be right today and wrong the first time anything is declared
    /// earlier, and the failure would be a `this` bound to some other local — a plausible
    /// value, not a crash.
    pub this_slot: Option<u32>,
    /// Whether the incoming `this` is coerced on entry, as a **sloppy-mode** function's is:
    /// `undefined`/`null` become the global object and a primitive is boxed (`OrdinaryCallBindThis`).
    /// `false` for strict code (modules, classes, `"use strict"`), arrows (no own `this`), and a
    /// generator's body (whose `this` is the generator object).
    pub sloppy_this: bool,
    /// The slot holding `arguments`, for a function whose body names it.
    ///
    /// `None` when the body never mentions it, which is almost every function — **building the
    /// array unconditionally would put an allocation in the prologue of every call**, and the
    /// collector would have to trace it, for a binding nothing reads.
    ///
    /// On the function rather than inferred from position, for the same reason `this_slot` is:
    /// the backend has to know which slot to fill, and guessing would bind a plausible wrong
    /// value rather than fail.
    pub arguments_slot: Option<u32>,
    /// Whether the `arguments` object is the specification's **unmapped** kind with a throwing
    /// `callee` — a strict function, or one whose parameters are not simple. A sloppy function
    /// with simple parameters gets `callee` set to itself.
    pub strict_arguments: bool,
    /// How many parameters the `arguments` object **maps** (D-399) — non-zero only for a sloppy,
    /// plain function with a simple parameter list whose body names `arguments` and holds no `with`
    /// or direct `eval`. Such a function reads and writes its parameters through [`Op::ParamGet`]
    /// and [`Op::ParamSet`], so `arguments[0] = 1` changes `a` and `a = 1` changes `arguments[0]`;
    /// a nested function naming a parameter captures the `arguments` object and does the same
    /// (D-479).
    /// Zero everywhere else: those functions keep their parameters in slots and get the unmapped
    /// object, exactly as before.
    pub mapped_parameters: u32,
    /// A sloppy ordinary function (a closure of it is made with `sloppy` set): one whose active
    /// call `f.caller` and `f.arguments` can observe (D-450). A backend asked to track calls
    /// records such a function's activation on entry and drops it on return; every other function,
    /// and every function of a program that never reads `caller` or `arguments` off a function,
    /// is compiled exactly as before.
    pub legacy_reflection: bool,
    /// A slot filled in the prologue with a fresh `Array` of the arguments from `start` on —
    /// a rest parameter (`...rest`, `start` = the fixed parameter count), or an implicit derived
    /// constructor forwarding everything (`start` = 0).
    ///
    /// Separate from [`Function::arguments_slot`]: the `arguments` object is an ordinary object
    /// a program can observe and change, so gathering a rest parameter from it (by calling its
    /// `slice`) would read whatever the program put there.
    pub rest: Option<RestParameter>,
    /// The slot holding `new.target`, for a non-arrow function whose body reads it. The backend
    /// fills it from the third incoming argument, exactly as `this_slot` is filled from the
    /// second — `None` when the body never mentions it, so no call pays to bind what it will not
    /// read. An arrow has none and captures the enclosing one, the same way it does `this`.
    pub new_target_slot: Option<u32>,
    /// Slots that receive the captured values, positionally matching [`Op::Closure`]'s
    /// `captures`.
    ///
    /// **The pairing is by position**, so the two must be built together. A closure that passed
    /// three values to a function expecting two would otherwise leave the third slot
    /// uninitialised — and an uninitialised slot holds a plausible value, which is the worst
    /// kind of wrong.
    ///
    /// [`crate::verify_module`] checks this, and it is the one rule that **cannot** be checked
    /// by looking at a single function, which is why that entry point exists alongside
    /// [`crate::verify`].
    pub captures: Vec<u32>,
    /// The first block.
    pub entry: BlockId,
    /// Every block. Index is [`BlockId`].
    pub blocks: Vec<Block>,
    /// How many SSA values have been handed out.
    pub values: u32,
    /// The function's **source text** (`[[SourceText]]`), which `Function.prototype.toString`
    /// answers (D-431): a byte range of the unit's source. `None` for a function the program did
    /// not write — a generator's body, an initialiser — which nothing can call `toString` on.
    pub source: Option<SourceText>,
}

/// A byte range of a unit's source text — the text shared by every function of the unit, so
/// the backend stores it once however deeply the functions nest (D-431).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceText {
    /// The whole source of the unit the function was written in.
    pub text: std::sync::Arc<str>,
    /// Byte offset of the first character of the function's text.
    pub start: u32,
    /// Byte offset just past its last character.
    pub end: u32,
}

impl SourceText {
    /// The function's own text.
    #[must_use]
    pub fn slice(&self) -> &str {
        self.text
            .get(self.start as usize..self.end as usize)
            .unwrap_or_default()
    }
}

/// Where a function's prologue gathers trailing arguments into an `Array` — see [`Function::rest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestParameter {
    /// The slot that receives the array.
    pub slot: u32,
    /// The index of the first argument gathered.
    pub start: u32,
}

impl Function {
    /// An empty function with one block that returns `undefined`.
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self {
            id: FunctionId(0),
            name: name.to_owned(),
            js_name: String::new(),
            arity: 0,
            parameters: Vec::new(),
            this_slot: None,
            sloppy_this: false,
            arguments_slot: None,
            strict_arguments: false,
            mapped_parameters: 0,
            legacy_reflection: false,
            rest: None,
            new_target_slot: None,
            captures: Vec::new(),
            entry: BlockId(0),
            blocks: vec![Block {
                params: Vec::new(),
                instructions: Vec::new(),
                terminator: Terminator::Return(None),
            }],
            values: 0,
            source: None,
        }
    }

    /// Hands out a fresh SSA value.
    pub fn value(&mut self) -> ValueId {
        let id = ValueId(self.values);
        self.values += 1;
        id
    }

    /// Adds a block.
    pub fn block(&mut self, block: Block) -> BlockId {
        let id = BlockId(u32::try_from(self.blocks.len()).expect("blocks fit in u32"));
        self.blocks.push(block);
        id
    }

    /// A block, if the id names one.
    #[must_use]
    pub fn get(&self, block: BlockId) -> Option<&Block> {
        self.blocks.get(block.0 as usize)
    }

    /// A block, mutably.
    pub fn get_mut(&mut self, block: BlockId) -> Option<&mut Block> {
        self.blocks.get_mut(block.0 as usize)
    }
}

//! What the inference knows about one value: its type, and for a number, an integer range.
//!
//! The range is V8's `Type::Range` (TurboFan's typer) cut down to what representation selection
//! needs: `Some((lo, hi))` says the value is an **integer-valued number in `[lo, hi]` that is not
//! `-0`**. `-0` is excluded because a 32-bit integer register cannot hold it — keeping `-0` as
//! integer `0` would turn `1 / x` from `-Infinity` into `Infinity`. `None` on a number says only
//! that it is some double (`NaN`, `-0`, a fraction, an infinity).

use crisol_ir::Type;

/// The magnitude past which an integer range is dropped: above 2^53 a double no longer holds
/// every integer, and nothing here needs more.
const LIMIT: i64 = 1 << 53;

/// `i32::MIN` and `i32::MAX`, widened.
pub(crate) const I32_MIN: i64 = i32::MIN as i64;
pub(crate) const I32_MAX: i64 = i32::MAX as i64;

/// One value's fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fact {
    /// Its type in the IR's lattice.
    pub ty: Type,
    /// For a number: an integer range, or `None` for any double. Always `None` otherwise.
    pub range: Option<(i64, i64)>,
    /// For an object: the function every value here is a closure of, when one is known — what
    /// lets a call through it go straight to that function's code (D-475). Always `None`
    /// otherwise.
    pub function: Option<u32>,
}

impl Fact {
    /// Anything at all.
    pub const UNKNOWN: Self = Self {
        ty: Type::Unknown,
        range: None,
        function: None,
    };
    /// Some double.
    pub const NUMBER: Self = Self {
        ty: Type::Number,
        range: None,
        function: None,
    };
    /// A boolean.
    pub const BOOL: Self = Self {
        ty: Type::Bool,
        range: None,
        function: None,
    };
    /// Any int32.
    pub const INT32: Self = Self::int(I32_MIN, I32_MAX);

    /// A closure of function `id`.
    #[must_use]
    pub const fn closure(id: u32) -> Self {
        Self {
            ty: Type::Object(None),
            range: None,
            function: Some(id),
        }
    }

    /// What a type alone says.
    #[must_use]
    pub const fn of(ty: Type) -> Self {
        Self {
            ty,
            range: None,
            function: None,
        }
    }

    /// An integer in `[lo, hi]`, or a plain number when that is out of the tracked span.
    #[must_use]
    pub const fn int(lo: i64, hi: i64) -> Self {
        if lo < -LIMIT || hi > LIMIT || lo > hi {
            Self::NUMBER
        } else {
            Self {
                ty: Type::Number,
                range: Some((lo, hi)),
                function: None,
            }
        }
    }

    /// A constant number.
    #[must_use]
    pub fn constant(number: f64) -> Self {
        #[expect(clippy::cast_possible_truncation, reason = "checked by the round trip")]
        let integer = number as i64;
        #[expect(clippy::cast_precision_loss, reason = "checked by the round trip")]
        let exact = integer as f64 == number;
        if exact && !(number == 0.0 && number.is_sign_negative()) {
            Self::int(integer, integer)
        } else {
            Self::NUMBER
        }
    }

    /// Whether this is a primitive number.
    #[must_use]
    pub fn is_number(self) -> bool {
        self.ty == Type::Number
    }

    /// Whether this is a number every value of which fits an `i32`.
    #[must_use]
    pub fn is_int32(self) -> bool {
        matches!(self.range, Some((lo, hi)) if lo >= I32_MIN && hi <= I32_MAX)
    }

    /// The least fact covering both.
    #[must_use]
    pub fn join(self, other: Self) -> Self {
        if self.ty == Type::Never {
            return other;
        }
        if other.ty == Type::Never {
            return self;
        }
        let ty = self.ty.join(other.ty);
        let range = match (ty, self.range, other.range) {
            (Type::Number, Some((a, b)), Some((c, d))) => Some((a.min(c), b.max(d))),
            _ => None,
        };
        let function = match (ty, self.function, other.function) {
            (Type::Object(_), Some(a), Some(b)) if a == b => Some(a),
            _ => None,
        };
        Self {
            ty,
            range,
            function,
        }
    }

    /// [`Fact::join`] at a loop head: a bound that grew jumps to the int32 limit, then to
    /// unbounded, so the iteration ends after a few rounds however long the loop runs.
    #[must_use]
    pub fn widen(self, grown: Self) -> Self {
        let joined = self.join(grown);
        match (self.range, joined.range) {
            (Some((old_lo, old_hi)), Some((lo, hi))) => {
                let lo = if lo < old_lo {
                    if old_lo >= I32_MIN && lo >= I32_MIN {
                        I32_MIN
                    } else {
                        return Self::of(joined.ty);
                    }
                } else {
                    lo
                };
                let hi = if hi > old_hi {
                    if old_hi <= I32_MAX && hi <= I32_MAX {
                        I32_MAX
                    } else {
                        return Self::of(joined.ty);
                    }
                } else {
                    hi
                };
                Self::int(lo, hi)
            }
            _ => joined,
        }
    }

    /// The narrower of two facts about one value, for a type the frontend already stated: the
    /// frontend's type wins unless it is `Unknown`.
    #[must_use]
    pub fn under(self, stated: Type) -> Self {
        if stated == Type::Unknown || stated == self.ty {
            self
        } else {
            Self::of(stated)
        }
    }
}

/// Saturating range arithmetic: `None` past the tracked span.
pub(crate) fn add(a: (i64, i64), b: (i64, i64)) -> Fact {
    Fact::int(a.0.saturating_add(b.0), a.1.saturating_add(b.1))
}

pub(crate) fn sub(a: (i64, i64), b: (i64, i64)) -> Fact {
    Fact::int(a.0.saturating_sub(b.1), a.1.saturating_sub(b.0))
}

pub(crate) fn mul(a: (i64, i64), b: (i64, i64)) -> Fact {
    // A zero times a negative is `-0`, which no integer range holds.
    let a_zero = a.0 <= 0 && a.1 >= 0;
    let b_zero = b.0 <= 0 && b.1 >= 0;
    if (a_zero && b.0 < 0) || (b_zero && a.0 < 0) {
        return Fact::NUMBER;
    }
    let corners = [
        a.0.saturating_mul(b.0),
        a.0.saturating_mul(b.1),
        a.1.saturating_mul(b.0),
        a.1.saturating_mul(b.1),
    ];
    let lo = corners.iter().copied().min().unwrap_or(i64::MIN);
    let hi = corners.iter().copied().max().unwrap_or(i64::MAX);
    Fact::int(lo, hi)
}

pub(crate) fn rem(a: (i64, i64), b: (i64, i64)) -> Fact {
    // Only a non-negative dividend: a negative one can give `-0`.
    if a.0 < 0 {
        return Fact::NUMBER;
    }
    if b.0 >= 1 {
        Fact::int(0, a.1.min(b.1 - 1))
    } else if b.1 <= -1 {
        Fact::int(0, a.1.min(-b.0 - 1))
    } else {
        Fact::NUMBER
    }
}

/// Whether a range lies in `[0, i32::MAX]`, where `ToInt32` is the identity and non-negative.
pub(crate) fn non_negative_int32(range: Option<(i64, i64)>) -> Option<(i64, i64)> {
    range.filter(|(lo, hi)| *lo >= 0 && *hi <= I32_MAX)
}

/// Whether a range lies in the int32 span, where `ToInt32` is the identity.
pub(crate) fn int32(range: Option<(i64, i64)>) -> Option<(i64, i64)> {
    range.filter(|(lo, hi)| *lo >= I32_MIN && *hi <= I32_MAX)
}

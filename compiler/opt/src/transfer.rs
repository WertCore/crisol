//! The typer's rules: what an operation answers, given what its operands are, and whether it can
//! answer the exception signal at all.
//!
//! Every rule here is a statement about the **non-exception** result, which is how the IR's
//! types already read (a `lt` typed `bool` may still answer the signal, and the frontend checks
//! it right after). Whether the signal is possible is [`cannot_throw`]'s separate question.

use crisol_ir::{BinaryOp, CompareOp, Constant, Op, Type, UnaryOp};

use crate::fact::{self, Fact, I32_MAX};

/// The fact for the result of `op`, whose IR type is `stated`. `operand` answers an operand's
/// fact; `slot` a slot's current one.
pub(crate) fn result(
    op: &Op,
    stated: Type,
    operand: &dyn Fn(crisol_ir::ValueId) -> Fact,
    slot: &dyn Fn(u32) -> Fact,
    returns: &dyn Fn(u32, &[Fact]) -> Option<Fact>,
) -> Fact {
    // An operator applied to a value that has no non-exception result never runs (the frontend
    // branches away on the signal first), so neither has it. What lets a self-recursive
    // function's return fact grow from nothing to its fixpoint (D-479). `is-exception` itself is
    // the one operator the signal does reach.
    let unreachable = match op {
        Op::Binary { left, right, .. } | Op::Compare { left, right, .. } => {
            operand(*left).ty == Type::Never || operand(*right).ty == Type::Never
        }
        Op::Unary { op, operand: value } => {
            *op != UnaryOp::IsException && operand(*value).ty == Type::Never
        }
        _ => false,
    };
    if unreachable {
        return Fact::of(Type::Never);
    }
    let fact = match op {
        Op::Closure { function, .. } => Fact::closure(function.index()),
        // A call of a known function whose specialised entry answers a known fact for these
        // arguments (D-475, D-479).
        Op::Call { callee, args, .. } => operand(*callee)
            .function
            .and_then(|function| {
                let passed: Vec<Fact> = args.iter().map(|arg| operand(*arg)).collect();
                returns(function, &passed)
            })
            .unwrap_or_else(|| Fact::of(stated)),
        Op::Const(Constant::Number(number)) => Fact::constant(*number),
        Op::Const(constant) => Fact::of(constant.type_of()),
        Op::Load { slot: index } => slot(*index),
        Op::Compare { .. } | Op::IntrinsicGuard { .. } => Fact::BOOL,
        Op::Intrinsic { intrinsic, args } => {
            let first = args.first().map_or(Fact::UNKNOWN, |arg| operand(*arg));
            let second = args.get(1).map_or(Fact::UNKNOWN, |arg| operand(*arg));
            intrinsic_result(*intrinsic, first, second)
        }
        Op::Binary { op, left, right } => binary(*op, operand(*left), operand(*right), stated),
        Op::Unary { op, operand: value } => unary(*op, operand(*value), stated),
        _ => Fact::of(stated),
    };
    fact.under(stated)
}

fn binary(op: BinaryOp, left: Fact, right: Fact, stated: Type) -> Fact {
    let both = left.is_number() && right.is_number();
    // With one operand a number, the other is either a BigInt — a `TypeError`, so no result —
    // or converts with `ToNumber`: every operator but `+` then answers a number.
    let either = left.is_number() || right.is_number();
    let ranges = match (left.range, right.range) {
        (Some(a), Some(b)) if both => Some((a, b)),
        _ => None,
    };
    match op {
        BinaryOp::Add if both => ranges.map_or(Fact::NUMBER, |(a, b)| fact::add(a, b)),
        BinaryOp::Add if left.ty == Type::String || right.ty == Type::String => {
            Fact::of(Type::String)
        }
        BinaryOp::Subtract if either => ranges.map_or(Fact::NUMBER, |(a, b)| fact::sub(a, b)),
        BinaryOp::Multiply if either => ranges.map_or(Fact::NUMBER, |(a, b)| fact::mul(a, b)),
        BinaryOp::Remainder if either => ranges.map_or(Fact::NUMBER, |(a, b)| fact::rem(a, b)),
        BinaryOp::Divide | BinaryOp::Exponent if either => Fact::NUMBER,
        BinaryOp::BitAnd if either => {
            let mask =
                fact::non_negative_int32(left.range).or(fact::non_negative_int32(right.range));
            match mask {
                // Either side non-negative bounds the result by it.
                Some(_) => {
                    let hi = [left.range, right.range]
                        .iter()
                        .filter_map(|range| fact::non_negative_int32(*range))
                        .map(|(_, hi)| hi)
                        .min()
                        .unwrap_or(I32_MAX);
                    Fact::int(0, hi)
                }
                None => Fact::INT32,
            }
        }
        BinaryOp::BitOr | BinaryOp::BitXor | BinaryOp::ShiftLeft if either => Fact::INT32,
        BinaryOp::ShiftRight if either => match (fact::int32(left.range), shift_constant(right)) {
            (Some((lo, hi)), Some(shift)) => Fact::int(lo >> shift, hi >> shift),
            _ => Fact::INT32,
        },
        BinaryOp::UnsignedShiftRight if either => {
            match (fact::non_negative_int32(left.range), shift_constant(right)) {
                (Some((lo, hi)), Some(shift)) => Fact::int(lo >> shift, hi >> shift),
                (_, Some(shift)) if shift > 0 => Fact::int(0, i64::from(u32::MAX) >> shift),
                _ => Fact::int(0, i64::from(u32::MAX)),
            }
        }
        _ => Fact::of(stated),
    }
}

/// What a `Math` built-in answers for number arguments with these facts (D-487). An integer range
/// excludes `-0` and `NaN`, so on one `floor`, `ceil` and `trunc` are the identity, `abs`
/// folds the range over zero, and `min`/`max` take the bounds' minimum or maximum.
fn intrinsic_result(intrinsic: crisol_ir::Intrinsic, first: Fact, second: Fact) -> Fact {
    use crisol_ir::Intrinsic;
    let first_range = first.range.filter(|_| first.is_number());
    let second_range = second.range.filter(|_| second.is_number());
    match intrinsic {
        Intrinsic::Imul => Fact::INT32,
        Intrinsic::Floor | Intrinsic::Ceil | Intrinsic::Trunc => {
            first_range.map_or(Fact::NUMBER, |(lo, hi)| Fact::int(lo, hi))
        }
        Intrinsic::Abs => first_range.map_or(Fact::NUMBER, |(lo, hi)| {
            if lo >= 0 {
                Fact::int(lo, hi)
            } else if hi <= 0 {
                Fact::int(-hi, -lo)
            } else {
                Fact::int(0, hi.max(-lo))
            }
        }),
        Intrinsic::Min => match (first_range, second_range) {
            (Some((a, b)), Some((c, d))) => Fact::int(a.min(c), b.min(d)),
            _ => Fact::NUMBER,
        },
        Intrinsic::Max => match (first_range, second_range) {
            (Some((a, b)), Some((c, d))) => Fact::int(a.max(c), b.max(d)),
            _ => Fact::NUMBER,
        },
        Intrinsic::Sqrt => Fact::NUMBER,
    }
}

/// A shift count known to one value, as the operator uses it (its low five bits).
fn shift_constant(count: Fact) -> Option<i64> {
    match count.range {
        Some((lo, hi)) if lo == hi && (0..32).contains(&lo) => Some(lo),
        _ => None,
    }
}

fn unary(op: UnaryOp, operand: Fact, stated: Type) -> Fact {
    let number = operand.is_number();
    match op {
        UnaryOp::Negate if number => match operand.range {
            // Zero negates to `-0`, so only a range without it stays an integer range.
            Some((lo, hi)) if lo > 0 || hi < 0 => Fact::int(-hi, -lo),
            _ => Fact::NUMBER,
        },
        // `+x` on a BigInt is a `TypeError`; everything else becomes a number.
        UnaryOp::ToNumber => {
            if number {
                operand
            } else {
                Fact::NUMBER
            }
        }
        UnaryOp::ToNumeric if number => operand,
        UnaryOp::Increment if number => operand
            .range
            .map_or(Fact::NUMBER, |range| fact::add(range, (1, 1))),
        UnaryOp::Decrement if number => operand
            .range
            .map_or(Fact::NUMBER, |range| fact::sub(range, (1, 1))),
        UnaryOp::BitNot if number => match fact::int32(operand.range) {
            Some((lo, hi)) => Fact::int(-hi - 1, -lo - 1),
            None => Fact::INT32,
        },
        UnaryOp::Not | UnaryOp::IsException | UnaryOp::IsNullish | UnaryOp::IsIntrinsicEval => {
            Fact::BOOL
        }
        UnaryOp::TypeOf => Fact::of(Type::String),
        UnaryOp::Void => Fact::of(Type::Undefined),
        _ => Fact::of(stated),
    }
}

/// Whether `op` can never answer the exception signal, given its operands' facts. `false` is
/// always safe.
pub(crate) fn cannot_throw(op: &Op, operand: &dyn Fn(crisol_ir::ValueId) -> Fact) -> bool {
    match op {
        // A slot never holds the signal: the frontend branches on it before any store. A guarded
        // built-in on numbers cannot fail (D-487).
        Op::Const(_) | Op::Load { .. } | Op::Intrinsic { .. } | Op::IntrinsicGuard { .. } => true,
        Op::Compare {
            op: CompareOp::StrictEqual | CompareOp::StrictNotEqual,
            ..
        } => true,
        Op::Compare { left, right, .. } => {
            operand(*left).is_number() && operand(*right).is_number()
        }
        Op::Binary { op, left, right } => {
            matches!(
                op,
                BinaryOp::Add
                    | BinaryOp::Subtract
                    | BinaryOp::Multiply
                    | BinaryOp::Divide
                    | BinaryOp::Remainder
                    | BinaryOp::Exponent
                    | BinaryOp::BitAnd
                    | BinaryOp::BitOr
                    | BinaryOp::BitXor
                    | BinaryOp::ShiftLeft
                    | BinaryOp::ShiftRight
                    | BinaryOp::UnsignedShiftRight
            ) && operand(*left).is_number()
                && operand(*right).is_number()
        }
        Op::Unary { op, operand: value } => match op {
            UnaryOp::Negate
            | UnaryOp::ToNumber
            | UnaryOp::ToNumeric
            | UnaryOp::Increment
            | UnaryOp::Decrement
            | UnaryOp::BitNot => operand(*value).is_number(),
            UnaryOp::Not
            | UnaryOp::TypeOf
            | UnaryOp::IsException
            | UnaryOp::IsNullish
            | UnaryOp::Void => true,
            _ => false,
        },
        _ => false,
    }
}

/// The range a value has on the edge where `left op right` is `holds`, for the left operand.
pub(crate) fn refine(op: CompareOp, holds: bool, left: Fact, right: Fact) -> Option<(i64, i64)> {
    let (Some((lo, hi)), Some((right_lo, right_hi))) = (left.range, right.range) else {
        return None;
    };
    // `NaN` makes every relational comparison false, but neither side here is `NaN`: both are
    // integer ranges. So the false edge is the opposite comparison.
    let op = if holds {
        op
    } else {
        match op {
            CompareOp::Less => CompareOp::GreaterEqual,
            CompareOp::LessEqual => CompareOp::Greater,
            CompareOp::Greater => CompareOp::LessEqual,
            CompareOp::GreaterEqual => CompareOp::Less,
            CompareOp::StrictEqual => CompareOp::StrictNotEqual,
            CompareOp::StrictNotEqual => CompareOp::StrictEqual,
        }
    };
    let (lo, hi) = match op {
        CompareOp::Less => (lo, hi.min(right_hi - 1)),
        CompareOp::LessEqual => (lo, hi.min(right_hi)),
        CompareOp::Greater => (lo.max(right_lo + 1), hi),
        CompareOp::GreaterEqual => (lo.max(right_lo), hi),
        CompareOp::StrictEqual => (lo.max(right_lo), hi.min(right_hi)),
        CompareOp::StrictNotEqual => (lo, hi),
    };
    // An empty range is an edge never taken; keep the old one rather than invent a bottom.
    if lo > hi { None } else { Some((lo, hi)) }
}

/// The comparison with its operands swapped: `a < b` is `b > a`.
pub(crate) const fn flip(op: CompareOp) -> CompareOp {
    match op {
        CompareOp::Less => CompareOp::Greater,
        CompareOp::LessEqual => CompareOp::GreaterEqual,
        CompareOp::Greater => CompareOp::Less,
        CompareOp::GreaterEqual => CompareOp::LessEqual,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fact::I32_MIN;

    #[test]
    fn negative_zero_is_never_an_integer() {
        assert_eq!(Fact::constant(-0.0), Fact::NUMBER);
        assert_eq!(fact::mul((-3, -1), (0, 2)), Fact::NUMBER);
        assert_eq!(
            unary(UnaryOp::Negate, Fact::int(0, 4), Type::Unknown),
            Fact::NUMBER
        );
        assert_eq!(fact::rem((-5, 5), (3, 3)), Fact::NUMBER);
        assert!(Fact::constant(3.0).is_int32());
        assert!(!Fact::constant(0.5).is_int32());
    }

    #[test]
    fn bit_operators_are_int32_whatever_the_other_side() {
        let f = binary(
            BinaryOp::BitOr,
            Fact::UNKNOWN,
            Fact::constant(0.0),
            Type::Unknown,
        );
        assert!(f.is_int32());
        let f = binary(BinaryOp::BitOr, Fact::UNKNOWN, Fact::UNKNOWN, Type::Unknown);
        assert_eq!(f, Fact::UNKNOWN);
        let f = binary(
            BinaryOp::UnsignedShiftRight,
            Fact::UNKNOWN,
            Fact::constant(0.0),
            Type::Unknown,
        );
        assert!(!f.is_int32());
        let f = binary(
            BinaryOp::BitAnd,
            Fact::UNKNOWN,
            Fact::constant(7.0),
            Type::Unknown,
        );
        assert_eq!(f.range, Some((0, 7)));
    }

    #[test]
    fn widening_ends() {
        let a = Fact::int(0, 0);
        let b = a.widen(Fact::int(1, 1));
        assert_eq!(b.range, Some((0, I32_MAX)));
        let c = b.widen(Fact::int(1, I32_MAX + 1));
        assert_eq!(c, Fact::NUMBER);
        assert_eq!(Fact::int(I32_MIN, 0).range, Some((I32_MIN, 0)));
    }
}

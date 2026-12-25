//! Chains of string `+` joined in one call (D-485): `"k" + i + "_" + (i & 255)` is three `+`s,
//! three runtime calls and three strings, two of them garbage at once. V8 builds such chains with
//! a string builder; here the chain's last `+` calls `crisol_concat_parts` with every part, and the
//! `+`s before it make nothing.
//!
//! **When the order cannot be seen.** `a + b + c` converts `b` (its `ToPrimitive`, which may run
//! `valueOf`) before `c` is even evaluated, so joining at the end is only sound when nothing the
//! conversions or the code between the `+`s do can be observed. A `+` is folded into the next one
//! only when:
//! - it gives a string (the IR's type), and every part of the chain is typed a string, number,
//!   boolean, `undefined` or `null` — primitives whose `ToString` runs no code and cannot throw;
//! - its value has no use but the next `+`'s left operand, its own exception test and the
//!   `return` that test branches to (the frontend's propagation, never taken now: the placeholder
//!   is not the signal);
//! - the path from it to the next `+` is straight — the exception test's fall-through, then
//!   single-predecessor blocks joined by jumps — and runs only constants, slot loads and stores,
//!   exception tests and arithmetic or comparisons on numbers.
//!
//! The one thing a `+` of strings can still raise, the `RangeError` of a string too long, is then
//! raised by the joined call at the end instead — after code nobody can observe.

use std::collections::{HashMap, HashSet};

use crisol_ir::{BinaryOp, Function, Op, Terminator, Type, UnaryOp, ValueId};

/// Which `+`s are folded into a later one, and the parts of each chain's last.
#[derive(Debug, Default)]
pub(crate) struct ConcatPlan {
    /// Values of `+`s folded into the next: their Cranelift value is a placeholder.
    pub(crate) deferred: HashSet<u32>,
    /// The last `+` of each chain, by value: every part, in order.
    pub(crate) ends: HashMap<u32, Vec<ValueId>>,
}

/// Where a value is used.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// By instruction `index` of block `block`.
    Instruction(usize, usize),
    /// By block `block`'s terminator.
    Terminator(usize),
}

/// How many blocks the path between two `+`s may cross.
const MAX_HOPS: usize = 8;

/// The plan for `function`.
pub(crate) fn plan(function: &Function) -> ConcatPlan {
    let mut types: HashMap<u32, Type> = HashMap::new();
    let mut defs: HashMap<u32, (usize, usize)> = HashMap::new();
    let mut uses: HashMap<u32, Vec<Use>> = HashMap::new();
    let mut predecessors = vec![0usize; function.blocks.len()];
    for (b, block) in function.blocks.iter().enumerate() {
        for (param, ty) in &block.params {
            types.insert(param.index(), *ty);
        }
        for (k, instruction) in block.instructions.iter().enumerate() {
            if let Some(result) = instruction.result {
                types.insert(result.index(), instruction.ty);
                defs.insert(result.index(), (b, k));
            }
            for operand in instruction.op.operands() {
                uses.entry(operand.index())
                    .or_default()
                    .push(Use::Instruction(b, k));
            }
        }
        for operand in block.terminator.operands() {
            uses.entry(operand.index())
                .or_default()
                .push(Use::Terminator(b));
        }
        for successor in block.terminator.successors() {
            if let Some(count) = predecessors.get_mut(successor.index() as usize) {
                *count += 1;
            }
        }
    }
    let primitive = |id: ValueId| {
        matches!(
            types.get(&id.index()),
            Some(Type::String | Type::Number | Type::Bool | Type::Undefined | Type::Null)
        )
    };
    let number = |id: ValueId| types.get(&id.index()) == Some(&Type::Number);
    let pure = |op: &Op| match op {
        Op::Const(_) | Op::Load { .. } | Op::Store { .. } => true,
        Op::Unary {
            op: UnaryOp::IsException,
            ..
        } => true,
        Op::Unary {
            op:
                UnaryOp::Negate
                | UnaryOp::ToNumber
                | UnaryOp::ToNumeric
                | UnaryOp::Increment
                | UnaryOp::Decrement
                | UnaryOp::BitNot,
            operand,
        } => number(*operand),
        // Only arithmetic, bitwise and shift operators are pure on two numbers; `in`,
        // `instanceof` and the private/disposal forms throw, so they never count.
        Op::Binary {
            op:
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
                | BinaryOp::UnsignedShiftRight,
            left,
            right,
        }
        | Op::Compare { left, right, .. } => number(*left) && number(*right),
        _ => false,
    };

    // `link[b] = a`: the `+` making `a` is folded into the `+` making `b`.
    let mut link: HashMap<u32, ValueId> = HashMap::new();
    for (b, block) in function.blocks.iter().enumerate() {
        for (k, instruction) in block.instructions.iter().enumerate() {
            let (Some(result), Op::Binary { op, left, right }) =
                (instruction.result, &instruction.op)
            else {
                continue;
            };
            if !matches!(op, BinaryOp::Add | BinaryOp::Concat) || !primitive(*right) {
                continue;
            }
            let Some(&(a, j)) = defs.get(&left.index()) else {
                continue;
            };
            let defining = &function.blocks[a].instructions[j];
            let Op::Binary {
                op: BinaryOp::Add | BinaryOp::Concat,
                left: first,
                right: second,
            } = &defining.op
            else {
                continue;
            };
            if defining.ty != Type::String || !primitive(*first) || !primitive(*second) {
                continue;
            }
            if folds(
                function,
                &uses,
                &defs,
                *left,
                (a, j),
                (b, k),
                &pure,
                &predecessors,
            ) {
                link.insert(result.index(), *left);
            }
        }
    }

    let deferred: HashSet<u32> = link.values().map(|value| value.index()).collect();
    let mut ends = HashMap::new();
    for &end in link.keys() {
        if deferred.contains(&end) {
            continue;
        }
        let mut parts = Vec::new();
        collect(function, &defs, &link, ValueId::from_index(end), &mut parts);
        ends.insert(end, parts);
    }
    ConcatPlan { deferred, ends }
}

/// The parts of the chain ending at `value`, appended to `parts` in order.
fn collect(
    function: &Function,
    defs: &HashMap<u32, (usize, usize)>,
    link: &HashMap<u32, ValueId>,
    value: ValueId,
    parts: &mut Vec<ValueId>,
) {
    let Some(&(b, k)) = defs.get(&value.index()) else {
        return;
    };
    let Op::Binary { left, right, .. } = &function.blocks[b].instructions[k].op else {
        return;
    };
    if link.get(&value.index()) == Some(left) {
        collect(function, defs, link, *left, parts);
    } else {
        parts.push(*left);
    }
    parts.push(*right);
}

/// Whether the `+` at `from` making `value` can be folded into the `+` at `to` (see the module
/// docs): its only uses are that `+`'s left operand, its exception test and the `return` that
/// test branches to, and the path between runs nothing observable.
#[expect(
    clippy::too_many_arguments,
    reason = "the analysis' tables, passed by reference"
)]
fn folds(
    function: &Function,
    uses: &HashMap<u32, Vec<Use>>,
    defs: &HashMap<u32, (usize, usize)>,
    value: ValueId,
    from: (usize, usize),
    to: (usize, usize),
    pure: &dyn Fn(&Op) -> bool,
    predecessors: &[usize],
) -> bool {
    let (a, j) = from;
    let (b, k) = to;
    // The next `+` reads it once, as its left operand.
    let consumer = &function.blocks[b].instructions[k];
    if consumer
        .op
        .operands()
        .iter()
        .filter(|id| **id == value)
        .count()
        != 1
    {
        return false;
    }
    // Its exception test, if any: in its block, branching to a block that only returns it.
    let mut test: Option<ValueId> = None;
    let mut handler: Option<usize> = None;
    for site in uses.get(&value.index()).into_iter().flatten() {
        match *site {
            Use::Instruction(ub, uk) if (ub, uk) == (b, k) => {}
            Use::Instruction(ub, uk) => {
                let instruction = &function.blocks[ub].instructions[uk];
                let is_test = matches!(
                    instruction.op,
                    Op::Unary {
                        op: UnaryOp::IsException,
                        ..
                    }
                );
                if !is_test || ub != a || test.is_some() {
                    return false;
                }
                test = instruction.result;
            }
            Use::Terminator(ub) => {
                let block = &function.blocks[ub];
                if block.terminator != Terminator::Return(Some(value))
                    || !block.instructions.is_empty()
                {
                    return false;
                }
                if handler.is_some_and(|known| known != ub) {
                    return false;
                }
                handler = Some(ub);
            }
        }
    }
    // The test's only use is the branch that ends the defining block.
    let mut next: Option<usize> = None;
    if let Some(test) = test {
        let Terminator::Branch {
            condition,
            then_block,
            then_args,
            else_block,
            else_args,
        } = &function.blocks[a].terminator
        else {
            return false;
        };
        let test_uses = uses.get(&test.index()).map_or(0, Vec::len);
        if *condition != test
            || test_uses != 1
            || !then_args.is_empty()
            || !else_args.is_empty()
            || Some(then_block.index() as usize) != handler
        {
            return false;
        }
        next = Some(else_block.index() as usize);
        if defs.get(&test.index()).is_none_or(|&(tb, _)| tb != a) {
            return false;
        }
    } else if handler.is_some() {
        return false;
    }
    let block_a = &function.blocks[a];
    if a == b {
        return j < k
            && block_a.instructions[j + 1..k]
                .iter()
                .all(|instruction| pure(&instruction.op));
    }
    if !block_a.instructions[j + 1..]
        .iter()
        .all(|instruction| pure(&instruction.op))
    {
        return false;
    }
    let mut current = match next {
        Some(next) => next,
        None => match &block_a.terminator {
            Terminator::Jump { target, args } if args.is_empty() => target.index() as usize,
            _ => return false,
        },
    };
    for _ in 0..MAX_HOPS {
        let block = &function.blocks[current];
        if predecessors.get(current) != Some(&1) || !block.params.is_empty() {
            return false;
        }
        if current == b {
            return block.instructions[..k]
                .iter()
                .all(|instruction| pure(&instruction.op));
        }
        if !block
            .instructions
            .iter()
            .all(|instruction| pure(&instruction.op))
        {
            return false;
        }
        current = match &block.terminator {
            Terminator::Jump { target, args } if args.is_empty() => target.index() as usize,
            _ => return false,
        };
    }
    false
}

impl crate::Lowering<'_> {
    /// A `+` of a chain [`plan`] folded (D-485): a placeholder for one folded into the next — its
    /// parts kept for the collector, since they are now read later than the IR said — and the one
    /// call for the chain's last. `None` for any other instruction.
    pub(crate) fn concat_part(
        &mut self,
        instruction: &crisol_ir::Instruction,
    ) -> Option<Option<cranelift_codegen::ir::Value>> {
        use cranelift_codegen::ir::InstBuilder;
        let result = instruction.result?.index();
        if !matches!(instruction.op, Op::Binary { .. }) {
            return None;
        }
        if self.concat.deferred.contains(&result) {
            if let Op::Binary { left, right, .. } = &instruction.op {
                for part in [*left, *right] {
                    let reference = self
                        .types
                        .get(&part.index())
                        .is_none_or(|ty| crate::may_hold_a_reference(*ty));
                    if reference && !self.concat.deferred.contains(&part.index()) {
                        let value = self.value(part);
                        self.builder.declare_value_needs_stack_map(value);
                    }
                }
            }
            return Some(Some(self.undefined()));
        }
        let parts = self.concat.ends.get(&result)?.clone();
        let entry = self.concat_parts?;
        let (argv, _) = self.build_arguments(&parts);
        let count = i64::try_from(parts.len()).unwrap_or(i64::MAX);
        let count = self
            .builder
            .ins()
            .iconst(cranelift_codegen::ir::types::I64, count);
        let call = self.builder.ins().call(entry, &[argv, count]);
        Some(Some(self.builder.inst_results(call)[0]))
    }
}

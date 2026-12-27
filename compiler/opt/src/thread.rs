//! Jump threading through short-circuit tests (D-487).
//!
//! The frontend lowers `a && b` (and `||`, `??`) used as a condition into a slot: each operand's
//! value is stored into a temporary, and one block reads the temporary back and branches on it:
//!
//! ```text
//! bb114: store $24, v171        ; v171 = k < 100
//!        branch v171 -> bb115, bb116
//! bb115: … store $24, v184 ; jump bb116
//! bb116: v186 = load $24
//!        branch v186 -> body, exit
//! ```
//!
//! On the edge `bb114 → bb116` the temporary holds `v171`, already known false there, so
//! `bb116` goes to `exit`. Sending that edge straight to `exit` changes nothing the program can
//! observe — a branch tests `ToBoolean` of its condition, which has no effects, and the store
//! stays — but it lets the typer see the loop's own test guarding the body: before, the join at
//! `bb116` mixed the edge where `k < 100` failed with the one where it held, so `k` lost its bound
//! and the counter `k++` widened past int32 (a float register, and a boxed `+` wherever it
//! flowed). V8 gets this from its bytecode, whose `JumpIfFalse` for `&&` jumps straight out.

use std::collections::HashMap;

use crisol_ir::{Block, BlockId, Constant, Function, Instruction, Op, Terminator, Type, ValueId};

/// The most rounds of threading: each round can expose one more link of a chain (`a && b && c`).
const ROUNDS: usize = 8;

/// Threads every edge into a short-circuit test whose outcome the edge already decides.
/// Answers whether anything changed.
pub(crate) fn thread_short_circuits(function: &mut Function) -> bool {
    let mut any = false;
    for _ in 0..ROUNDS {
        if !thread_once(function) {
            break;
        }
        any = true;
    }
    any
}

/// A block that is only `v = load $s`, copies of `v` into other slots (`store $t, v`, which a
/// chain of short-circuits makes), and `branch v -> then, else`, with no arguments either way.
struct Test {
    slot: u32,
    copies: Vec<u32>,
    then_block: BlockId,
    else_block: BlockId,
}

fn thread_once(function: &mut Function) -> bool {
    // Every use of every value, counted, so a test's loaded value is known to be read only by its
    // own branch.
    let mut uses: HashMap<ValueId, usize> = HashMap::new();
    let mut constants: HashMap<ValueId, bool> = HashMap::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            for operand in instruction.op.operands() {
                *uses.entry(operand).or_default() += 1;
            }
            if let Some(safepoint) = &instruction.safepoint {
                for live in &safepoint.live {
                    *uses.entry(*live).or_default() += 1;
                }
            }
            if let (Some(result), Op::Const(Constant::Bool(flag))) =
                (instruction.result, &instruction.op)
            {
                constants.insert(result, *flag);
            }
        }
        for operand in block.terminator.operands() {
            *uses.entry(operand).or_default() += 1;
        }
    }
    let mut tests: HashMap<usize, Test> = HashMap::new();
    for (index, block) in function.blocks.iter().enumerate() {
        let Some((instruction, rest)) = block.instructions.split_first() else {
            continue;
        };
        if !block.params.is_empty() {
            continue;
        }
        let (Some(loaded), Op::Load { slot }) = (instruction.result, &instruction.op) else {
            continue;
        };
        let copies: Option<Vec<u32>> = rest
            .iter()
            .map(|instruction| match instruction.op {
                Op::Store { slot: copy, value } if value == loaded && copy != *slot => Some(copy),
                _ => None,
            })
            .collect();
        let Some(copies) = copies else {
            continue;
        };
        let Terminator::Branch {
            condition,
            then_block,
            then_args,
            else_block,
            else_args,
        } = &block.terminator
        else {
            continue;
        };
        if *condition != loaded
            || !then_args.is_empty()
            || !else_args.is_empty()
            || uses.get(&loaded).copied() != Some(1 + copies.len())
            || then_block.index() as usize == index
            || else_block.index() as usize == index
        {
            continue;
        }
        tests.insert(
            index,
            Test {
                slot: *slot,
                copies,
                then_block: *then_block,
                else_block: *else_block,
            },
        );
    }
    if tests.is_empty() {
        return false;
    }

    // Where each decided edge goes instead: (block, which edge — 0 the jump or then edge, 1 the
    // else edge — the test's chosen successor, the value the slot holds, the test's copies).
    let mut edits: Vec<(usize, usize, BlockId, ValueId, Vec<u32>)> = Vec::new();
    for (index, block) in function.blocks.iter().enumerate() {
        // The value the block last stores into a slot.
        let last_store = |slot: u32| {
            block
                .instructions
                .iter()
                .rev()
                .find_map(|instruction| match instruction.op {
                    Op::Store { slot: s, value } if s == slot => Some(value),
                    _ => None,
                })
        };
        // Where an edge into a test goes instead, if the edge decides the test: the slot holds the
        // value this block branches on (true on the then edge, false on the else edge), or a
        // boolean constant.
        let decided = |target: BlockId, edge: Option<(ValueId, bool)>| {
            let test = tests.get(&(target.index() as usize))?;
            let stored = last_store(test.slot)?;
            let truth = match edge {
                Some((condition, holds)) if condition == stored => holds,
                _ => *constants.get(&stored)?,
            };
            let mut to = if truth {
                test.then_block
            } else {
                test.else_block
            };
            // The slots now known to hold `stored`. A test the chosen successor is, of one of
            // them, is decided too (`a && b && c` copies one temporary into the next).
            let mut copies = test.copies.clone();
            let mut known = vec![test.slot];
            known.extend(&copies);
            let mut steps = 0;
            while let Some(next) = tests.get(&(to.index() as usize))
                && known.contains(&next.slot)
                && steps < tests.len()
            {
                steps += 1;
                copies.extend(&next.copies);
                known.extend(&next.copies);
                to = if truth {
                    next.then_block
                } else {
                    next.else_block
                };
            }
            Some((to, stored, copies))
        };
        match &block.terminator {
            Terminator::Jump { target, args } if args.is_empty() => {
                if let Some((to, stored, copies)) = decided(*target, None) {
                    edits.push((index, 0, to, stored, copies));
                }
            }
            Terminator::Branch {
                condition,
                then_block,
                then_args,
                else_block,
                else_args,
            } if then_block != else_block => {
                if then_args.is_empty()
                    && let Some((to, stored, copies)) =
                        decided(*then_block, Some((*condition, true)))
                {
                    edits.push((index, 0, to, stored, copies));
                }
                if else_args.is_empty()
                    && let Some((to, stored, copies)) =
                        decided(*else_block, Some((*condition, false)))
                {
                    edits.push((index, 1, to, stored, copies));
                }
            }
            _ => {}
        }
    }
    let changed = !edits.is_empty();
    for (index, edge, to, stored, copies) in edits {
        // A test that copies its value into other slots still does on the new edge: a block of
        // just those stores, of the value the slot held, then the chosen successor. The value is
        // defined on the way to this edge, so it dominates the new block.
        let to = if copies.is_empty() {
            to
        } else {
            function.block(Block {
                params: Vec::new(),
                instructions: copies
                    .into_iter()
                    .map(|slot| Instruction {
                        result: None,
                        ty: Type::Undefined,
                        op: Op::Store {
                            slot,
                            value: stored,
                        },
                        safepoint: None,
                    })
                    .collect(),
                terminator: Terminator::Jump {
                    target: to,
                    args: Vec::new(),
                },
            })
        };
        match &mut function.blocks[index].terminator {
            Terminator::Jump { target, .. } => *target = to,
            Terminator::Branch {
                then_block,
                else_block,
                ..
            } => {
                if edge == 0 {
                    *then_block = to;
                } else {
                    *else_block = to;
                }
            }
            Terminator::Return(_) | Terminator::Throw(_) => {}
        }
    }
    changed
}

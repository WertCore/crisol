//! Typed `Math` results (D-487): a call of `Math.imul`, `Math.floor` and the rest of
//! [`Intrinsic::ALL`] inside a loop becomes a guard and two copies of what follows it.
//!
//! Codegen already computed these inline behind a guard on the callee (D-479), but the answer
//! met the call's at a join, so every operator after it saw an unknown value:
//! `(Math.imul(x, k) + i) | 0` tested a tag, converted to a double and back, and kept the
//! exception checks. V8 types the result because its feedback says the call reached the
//! built-in. Ahead of time the same fact holds on one side of a guard, so the code after the call
//! is copied there:
//!
//! ```text
//!     g = intrinsic-guard f Math.imul(a, b)      ; f is the built-in, a and b are numbers
//!     branch g -> fast, slow
//! fast:  r' = Math.imul(a, b)                    ; an int32; cannot fail
//!        … a copy of the rest of the iteration, reading r' …
//! slow:  r = call f(this, a, b)                  ; the original call
//!        … the rest of the iteration, unchanged …
//! ```
//!
//! What is copied is the call's block from the call on and every block reached from it that has
//! no other predecessor — the frontend's chain of `op; is-exception; branch` blocks, up to the
//! loop's back edge or the next join — within a budget. Nothing outside the copied blocks may
//! read a value they define (that would need a join), or the call is left as it is. The typer
//! then types the fast copy: the int32 flows into `+` and `|`, whose exception checks fold.

use std::collections::{HashMap, HashSet};

use crisol_ir::{Block, BlockId, Function, Instruction, Intrinsic, Op, Terminator, Type, ValueId};

/// The most instructions one call's copy may hold.
const MAX_REGION: usize = 160;

/// The most instructions copies may add to one function.
const MAX_GROWTH: usize = 1600;

/// Splits every intrinsic call in a loop of `function` into a guard and two copies of what
/// follows it, while the budget lasts. Answers whether anything changed.
pub(crate) fn specialise_intrinsic_calls(function: &mut Function) -> bool {
    let mut growth = 0;
    let mut done: HashSet<ValueId> = HashSet::new();
    let mut changed = false;
    // Each round handles one call; the copies it makes can hold further calls.
    for _ in 0..64 {
        let Some((block, position, intrinsic)) = next_call(function, &done) else {
            break;
        };
        let result = function.blocks[block].instructions[position]
            .result
            .expect("a call found by its result");
        done.insert(result);
        if let Some(added) = specialise(
            function,
            block,
            position,
            intrinsic,
            MAX_GROWTH.saturating_sub(growth),
        ) {
            growth += added;
            changed = true;
        }
    }
    if changed {
        crate::inline::renumber(function);
    }
    changed
}

/// The next call, not yet handled, whose callee is read as a property named like an intrinsic
/// and which passes the arguments the intrinsic reads (`min`/`max` exactly two), in a block on a
/// cycle.
fn next_call(function: &Function, done: &HashSet<ValueId>) -> Option<(usize, usize, Intrinsic)> {
    let mut named: HashMap<ValueId, Intrinsic> = HashMap::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            if let (Op::PropertyLoad { key, .. }, Some(result)) =
                (&instruction.op, instruction.result)
                && let Some(intrinsic) = Intrinsic::named(key.as_str())
            {
                named.insert(result, intrinsic);
            }
        }
    }
    if named.is_empty() {
        return None;
    }
    for (index, block) in function.blocks.iter().enumerate() {
        for (position, instruction) in block.instructions.iter().enumerate() {
            let Op::Call { callee, args, .. } = &instruction.op else {
                continue;
            };
            let Some(result) = instruction.result else {
                continue;
            };
            let Some(intrinsic) = named.get(callee).copied() else {
                continue;
            };
            let reads = intrinsic.reads();
            let fits = args.len() >= reads
                && (!matches!(intrinsic, Intrinsic::Min | Intrinsic::Max) || args.len() == 2);
            if done.contains(&result) || !fits || !on_cycle(function, index) {
                continue;
            }
            return Some((index, position, intrinsic));
        }
    }
    None
}

/// Whether block `start` can reach itself.
fn on_cycle(function: &Function, start: usize) -> bool {
    let mut seen = vec![false; function.blocks.len()];
    let mut stack: Vec<usize> = successors(function, start);
    while let Some(block) = stack.pop() {
        if block == start {
            return true;
        }
        if block >= seen.len() || seen[block] {
            continue;
        }
        seen[block] = true;
        stack.extend(successors(function, block));
    }
    false
}

fn successors(function: &Function, block: usize) -> Vec<usize> {
    function.blocks[block]
        .terminator
        .successors()
        .iter()
        .map(|target| target.index() as usize)
        .collect()
}

/// Splits the call at `position` of `block` (D-487). Answers the instructions added, or `None`
/// with `function` unchanged when the copy would not be well formed or would not fit `budget`.
fn specialise(
    function: &mut Function,
    block: usize,
    position: usize,
    intrinsic: Intrinsic,
    budget: usize,
) -> Option<usize> {
    let Op::Call { callee, args, .. } = function.blocks[block].instructions[position].op.clone()
    else {
        return None;
    };
    let read: Vec<ValueId> = args[..intrinsic.reads()].to_vec();

    // The region, on a copy of the function so nothing changes if it is refused: the call's own
    // block from the call on (split off into a block of its own) and every block reached from it
    // with no other predecessor.
    let mut work = function.clone();
    let rest = work.blocks[block].instructions.split_off(position);
    let terminator =
        std::mem::replace(&mut work.blocks[block].terminator, Terminator::Return(None));
    let start = work.block(Block {
        params: Vec::new(),
        instructions: rest,
        terminator,
    });
    work.blocks[block].terminator = Terminator::Jump {
        target: start,
        args: Vec::new(),
    };
    let start = start.index() as usize;

    let mut predecessors = vec![0_usize; work.blocks.len()];
    for candidate in &work.blocks {
        for successor in candidate.terminator.successors() {
            if let Some(count) = predecessors.get_mut(successor.index() as usize) {
                *count += 1;
            }
        }
    }
    let entry = work.entry.index() as usize;
    let mut region: Vec<usize> = vec![start];
    let mut size = work.blocks[start].instructions.len() + 1;
    // The call's own block counts against the region's cap like any other.
    if size > MAX_REGION {
        return None;
    }
    let mut queue = vec![start];
    while let Some(at) = queue.pop() {
        for next in successors(&work, at) {
            if next == entry
                || predecessors.get(next) != Some(&1)
                || region.contains(&next)
                || !work.blocks[next].params.is_empty()
            {
                continue;
            }
            let cost = work.blocks[next].instructions.len() + 1;
            if size + cost > MAX_REGION {
                continue;
            }
            size += cost;
            region.push(next);
            queue.push(next);
        }
    }
    // The guard is one more instruction: what this adds is `size + 1`, which must fit.
    if size + 1 > budget {
        return None;
    }

    // Nothing outside the region may read what the region defines.
    let inside: HashSet<usize> = region.iter().copied().collect();
    let mut defined: HashSet<ValueId> = HashSet::new();
    for &at in &region {
        let block = &work.blocks[at];
        defined.extend(block.params.iter().map(|(param, _)| *param));
        defined.extend(block.instructions.iter().filter_map(|i| i.result));
    }
    for (at, block) in work.blocks.iter().enumerate() {
        if inside.contains(&at) {
            continue;
        }
        let read_outside = block.instructions.iter().any(|instruction| {
            instruction
                .op
                .operands()
                .iter()
                .any(|v| defined.contains(v))
                || instruction
                    .safepoint
                    .as_ref()
                    .is_some_and(|safepoint| safepoint.live.iter().any(|v| defined.contains(v)))
        }) || block
            .terminator
            .operands()
            .iter()
            .any(|v| defined.contains(v));
        if read_outside {
            return None;
        }
    }

    // The copy: fresh blocks and fresh values, the same slots.
    let mut block_map: HashMap<usize, BlockId> = HashMap::new();
    for &at in &region {
        let copy = work.block(Block {
            params: Vec::new(),
            instructions: Vec::new(),
            terminator: Terminator::Return(None),
        });
        block_map.insert(at, copy);
    }
    let mut value_map: HashMap<ValueId, ValueId> = HashMap::new();
    for &value in &defined {
        let fresh = work.value();
        value_map.insert(value, fresh);
    }
    let value_of = |value: ValueId| value_map.get(&value).copied().unwrap_or(value);
    let block_of = |target: BlockId| {
        block_map
            .get(&(target.index() as usize))
            .copied()
            .unwrap_or(target)
    };
    for &at in &region {
        let original = work.blocks[at].clone();
        let mut copy = Block {
            params: original
                .params
                .iter()
                .map(|(param, ty)| (value_of(*param), *ty))
                .collect(),
            instructions: Vec::with_capacity(original.instructions.len()),
            terminator: original.terminator.clone(),
        };
        for (index, instruction) in original.instructions.iter().enumerate() {
            let mut instruction = instruction.clone();
            if at == start && index == 0 {
                // The call itself: on this side, the built-in computed inline.
                instruction = Instruction {
                    result: instruction.result,
                    ty: Type::Number,
                    op: Op::Intrinsic {
                        intrinsic,
                        args: read.clone(),
                    },
                    safepoint: None,
                };
            }
            instruction.result = instruction.result.map(value_of);
            for operand in instruction.op.operands_mut() {
                *operand = value_of(*operand);
            }
            if let Some(safepoint) = &mut instruction.safepoint {
                for live in &mut safepoint.live {
                    *live = value_of(*live);
                }
            }
            copy.instructions.push(instruction);
        }
        for operand in copy.terminator.operands_mut() {
            *operand = value_of(*operand);
        }
        match &mut copy.terminator {
            Terminator::Jump { target, .. } => *target = block_of(*target),
            Terminator::Branch {
                then_block,
                else_block,
                ..
            } => {
                *then_block = block_of(*then_block);
                *else_block = block_of(*else_block);
            }
            Terminator::Return(_) | Terminator::Throw(_) => {}
        }
        work.blocks[block_map[&at].index() as usize] = copy;
    }

    // The guard, where the call was.
    let guard = work.value();
    work.blocks[block].instructions.push(Instruction {
        result: Some(guard),
        ty: Type::Bool,
        op: Op::IntrinsicGuard {
            callee,
            intrinsic,
            args: read,
        },
        safepoint: None,
    });
    work.blocks[block].terminator = Terminator::Branch {
        condition: guard,
        then_block: block_map[&start],
        then_args: Vec::new(),
        else_block: BlockId::from_index(u32::try_from(start).ok()?),
        else_args: Vec::new(),
    };
    if crisol_ir::verify(&work).is_err() {
        debug_assert!(
            false,
            "specialising an intrinsic call broke {}: {:?}",
            work.name,
            crisol_ir::verify(&work)
        );
        return None;
    }
    *function = work;
    Some(size + 1)
}

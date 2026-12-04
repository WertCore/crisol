//! Values live across a suspension, kept on the generator object (D-432).
//!
//! A generator (or async) body is one function the driver re-enters at every resume: the entry
//! block dispatches on the stored state straight to the block after the `yield` that suspended.
//! A compiler temporary computed *before* a `yield` and used *after* it — the `a` of `a + (yield)`,
//! the object of `o[yield]`, the source of `[x = yield] = v` — is an SSA value whose definition no
//! longer dominates its use, because the dispatch reaches the resume block without passing the
//! definition. Lowering each such construct by hand (spill this operand, reload it after) does
//! not scale to "a `yield` anywhere in an expression", so this pass does it once, for every
//! construct, after the body is lowered.
//!
//! **The rule is dominance.** Lowered as if each `yield` fell through to its resume block, the body
//! is well-formed SSA; with the real edges, the only uses a definition fails to dominate are those
//! reached through a resume. Each such value is stored on the generator object right after it is
//! defined, under a key of its own, and read back from there in every block that uses it without
//! being dominated by it. The store always ran before the use in the same activation of the code
//! (that is what the lowering-as-fallthrough guarantees), so the reload sees exactly the value the
//! SSA use meant — the latest, in a loop.
//!
//! A value nothing reads across a suspension costs nothing, so an ordinary body is unchanged.

use std::collections::{HashMap, HashSet};

use crisol_ir::{Function, Instruction, Op, Safepoint, Terminator, Type, UnaryOp, ValueId};
use crisol_value::PropertyKey;

/// The generator-object key a spilled value lives under — distinct from a generator local's
/// `$g_…` and from every hidden key the runtime uses.
fn spill_key(value: ValueId) -> PropertyKey {
    PropertyKey::new(&format!("$v{}", value.index()))
}

fn instruction(result: Option<ValueId>, ty: Type, op: Op) -> Instruction {
    let safepoint = op.can_collect().then(Safepoint::default);
    Instruction {
        result,
        ty,
        op,
        safepoint,
    }
}

/// Immediate dominators by the Cooper–Harvey–Kennedy iteration over reverse postorder. `None` for
/// an unreachable block.
fn immediate_dominators(function: &Function) -> (Vec<Option<usize>>, Vec<usize>) {
    let count = function.blocks.len();
    let entry = function.entry.index() as usize;
    // Reverse postorder, iteratively.
    let mut order = Vec::with_capacity(count);
    let mut visited = vec![false; count];
    let mut stack: Vec<(usize, usize)> = vec![(entry, 0)];
    visited[entry] = true;
    while let Some((block, next)) = stack.last_mut() {
        let successors = function.blocks[*block].terminator.successors();
        if let Some(successor) = successors.get(*next) {
            *next += 1;
            let successor = successor.index() as usize;
            if successor < count && !visited[successor] {
                visited[successor] = true;
                stack.push((successor, 0));
            }
        } else {
            order.push(*block);
            stack.pop();
        }
    }
    order.reverse();
    let mut rank = vec![usize::MAX; count];
    for (position, block) in order.iter().enumerate() {
        rank[*block] = position;
    }
    let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (raw, block) in function.blocks.iter().enumerate() {
        if rank[raw] == usize::MAX {
            continue;
        }
        for successor in block.terminator.successors() {
            let successor = successor.index() as usize;
            if successor < count {
                predecessors[successor].push(raw);
            }
        }
    }
    let mut idom: Vec<Option<usize>> = vec![None; count];
    idom[entry] = Some(entry);
    let mut changed = true;
    while changed {
        changed = false;
        for &block in order.iter().skip(1) {
            let mut chosen: Option<usize> = None;
            for &predecessor in &predecessors[block] {
                if idom[predecessor].is_none() {
                    continue;
                }
                chosen = Some(match chosen {
                    None => predecessor,
                    Some(mut other) => {
                        let mut finger = predecessor;
                        while finger != other {
                            while rank[finger] > rank[other] {
                                finger = idom[finger].unwrap_or(entry);
                            }
                            while rank[other] > rank[finger] {
                                other = idom[other].unwrap_or(entry);
                            }
                        }
                        finger
                    }
                });
            }
            if chosen.is_some() && idom[block] != chosen {
                idom[block] = chosen;
                changed = true;
            }
        }
    }
    (idom, rank)
}

/// Whether `over` dominates `block` (both reachable).
fn dominates(idom: &[Option<usize>], entry: usize, over: usize, block: usize) -> bool {
    let mut at = block;
    loop {
        if at == over {
            return true;
        }
        if at == entry {
            return false;
        }
        match idom[at] {
            Some(parent) if parent != at => at = parent,
            _ => return false,
        }
    }
}

/// Spills every value of a generator body that is used where its definition does not dominate —
/// that is, across a suspension — onto the generator object held in `this_slot`.
pub(super) fn spill_across_suspensions(function: &mut Function, this_slot: u32) {
    let count = function.blocks.len();
    let entry = function.entry.index() as usize;
    let (idom, rank) = immediate_dominators(function);

    let mut home: HashMap<ValueId, usize> = HashMap::new();
    for (raw, block) in function.blocks.iter().enumerate() {
        for (value, _) in &block.params {
            home.insert(*value, raw);
        }
        for instruction in &block.instructions {
            if let Some(value) = instruction.result {
                home.insert(value, raw);
            }
        }
    }

    // Which (value, using block) pairs need a reload.
    let mut reloads: Vec<HashSet<ValueId>> = vec![HashSet::new(); count];
    let mut spilled: HashSet<ValueId> = HashSet::new();
    for (raw, block) in function.blocks.iter().enumerate() {
        if rank[raw] == usize::MAX {
            continue;
        }
        let operands = block
            .instructions
            .iter()
            .flat_map(|instruction| instruction.op.operands())
            .chain(block.terminator.operands());
        for operand in operands {
            let Some(&defined) = home.get(&operand) else {
                continue;
            };
            if defined == raw || rank[defined] == usize::MAX {
                continue;
            }
            if !dominates(&idom, entry, defined, raw) {
                reloads[raw].insert(operand);
                spilled.insert(operand);
            }
        }
    }
    if spilled.is_empty() {
        return;
    }
    let types: HashMap<ValueId, Type> = function
        .blocks
        .iter()
        .flat_map(|block| {
            block.params.iter().copied().chain(
                block
                    .instructions
                    .iter()
                    .filter_map(|instruction| instruction.result.map(|r| (r, instruction.ty))),
            )
        })
        .collect();

    // Where each spilled value is stored: right after its definition — except a value that is
    // tested for an exception straight after (a call's result, checked by `propagate`), which is
    // stored at the start of the normal continuation, so the exception signal itself is never
    // written to the generator object.
    let mut at_start: Vec<Vec<ValueId>> = vec![Vec::new(); count];
    let mut deferred: HashSet<ValueId> = HashSet::new();
    for (raw, block) in function.blocks.iter().enumerate() {
        for (value, _) in &block.params {
            if spilled.contains(value) {
                at_start[raw].push(*value);
            }
        }
        let length = block.instructions.len();
        if length < 2 {
            continue;
        }
        let (last, defining) = (
            &block.instructions[length - 1],
            &block.instructions[length - 2],
        );
        if let (
            Some(value),
            Op::Unary {
                op: UnaryOp::IsException,
                operand,
            },
            Terminator::Branch {
                condition,
                else_block,
                ..
            },
        ) = (defining.result, &last.op, &block.terminator)
            && *operand == value
            && last.result == Some(*condition)
            && spilled.contains(&value)
        {
            at_start[else_block.index() as usize].push(value);
            deferred.insert(value);
        }
    }

    for raw in 0..count {
        let wanted = std::mem::take(&mut reloads[raw]);
        let old = std::mem::take(&mut function.blocks[raw].instructions);
        let mut rebuilt: Vec<Instruction> = Vec::with_capacity(old.len());
        let mut renamed: HashMap<ValueId, ValueId> = HashMap::new();
        let store = |function: &mut Function, rebuilt: &mut Vec<Instruction>, value: ValueId| {
            let this = function.value();
            rebuilt.push(instruction(
                Some(this),
                Type::Unknown,
                Op::Load { slot: this_slot },
            ));
            rebuilt.push(instruction(
                None,
                Type::Undefined,
                Op::PropertyStore {
                    object: this,
                    key: spill_key(value),
                    value,
                    strict: false,
                },
            ));
        };
        let reload = |function: &mut Function,
                      rebuilt: &mut Vec<Instruction>,
                      renamed: &mut HashMap<ValueId, ValueId>,
                      value: ValueId| {
            if renamed.contains_key(&value) {
                return;
            }
            let this = function.value();
            rebuilt.push(instruction(
                Some(this),
                Type::Unknown,
                Op::Load { slot: this_slot },
            ));
            let loaded = function.value();
            rebuilt.push(instruction(
                Some(loaded),
                types.get(&value).copied().unwrap_or(Type::Unknown),
                Op::PropertyLoad {
                    object: this,
                    key: spill_key(value),
                },
            ));
            renamed.insert(value, loaded);
        };
        for value in std::mem::take(&mut at_start[raw]) {
            store(function, &mut rebuilt, value);
        }
        for mut instruction in old {
            for operand in instruction.op.operands() {
                if wanted.contains(&operand) {
                    reload(function, &mut rebuilt, &mut renamed, operand);
                }
            }
            for operand in instruction.op.operands_mut() {
                if let Some(new) = renamed.get(operand) {
                    *operand = *new;
                }
            }
            let result = instruction.result;
            rebuilt.push(instruction);
            if let Some(value) = result
                && spilled.contains(&value)
                && !deferred.contains(&value)
            {
                store(function, &mut rebuilt, value);
            }
        }
        let mut terminator = std::mem::replace(
            &mut function.blocks[raw].terminator,
            Terminator::Return(None),
        );
        for operand in terminator.operands() {
            if wanted.contains(&operand) {
                reload(function, &mut rebuilt, &mut renamed, operand);
            }
        }
        for operand in terminator.operands_mut() {
            if let Some(new) = renamed.get(operand) {
                *operand = *new;
            }
        }
        let block = &mut function.blocks[raw];
        block.instructions = rebuilt;
        block.terminator = terminator;
    }
}

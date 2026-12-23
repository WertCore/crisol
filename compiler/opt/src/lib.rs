//! IR optimization passes (ROADMAP §M20, D-475).
//!
//! The first pass is a **flow-sensitive typer** over one function — TurboFan's typer and
//! representation selection, adapted to an ahead-of-time compiler whose locals still live in
//! slots (D-59). It walks the control-flow graph to a fixpoint, keeping for every slot what the
//! last store put there, and answers:
//!
//! - a type for every `load` (and so for everything computed from one), written back into the
//!   IR where the frontend said `unknown`, so codegen's existing number paths apply;
//! - an integer range for every number, narrowed by the comparisons that guard each edge, so a
//!   loop counter bounded by `i < n` is an int32 inside its loop (V8's induction-variable typing,
//!   with widening at loop heads so the iteration ends);
//! - which exception checks can never fire — an `is-exception` of a value whose operation cannot
//!   throw on the operands it has — folded to `false`, and the branch on it to a jump;
//! - a representation for every slot ([`SlotRepr`]): a slot that only ever holds int32s lives in
//!   a 32-bit register, one that only holds numbers in a float register, and neither is in any
//!   stack map.
//!
//! Every fact is about the values the program can produce, never a guess: when the analysis
//! cannot tell, it says `unknown`, which is always correct and merely slow.

#![doc(html_root_url = "https://docs.rs/crisol-opt/0.0.0")]

mod fact;
mod transfer;

use std::collections::HashMap;

use crisol_ir::{Constant, Function, Op, Terminator, Type, UnaryOp, ValueId};

pub use fact::Fact;

/// How codegen keeps a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotRepr {
    /// A NaN-boxed value — anything.
    Boxed,
    /// A double: every store is a number.
    Float,
    /// A 32-bit integer: every store is an int32 (never `-0`).
    Int32,
}

/// What the typer found in one function, for codegen.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// Each value's fact, by [`ValueId::index`]. A value never reached has none.
    pub values: Vec<Option<Fact>>,
    /// Each slot's representation; a slot not listed is [`SlotRepr::Boxed`].
    pub slots: HashMap<u32, SlotRepr>,
}

impl Facts {
    /// A value's fact, when it has one.
    #[must_use]
    pub fn fact(&self, value: ValueId) -> Option<Fact> {
        self.values.get(value.index() as usize).copied().flatten()
    }

    /// Whether every value `value` can hold is an int32 (never `-0`).
    #[must_use]
    pub fn is_int32(&self, value: ValueId) -> bool {
        self.fact(value).is_some_and(Fact::is_int32)
    }

    /// A slot's representation.
    #[must_use]
    pub fn slot(&self, slot: u32) -> SlotRepr {
        self.slots.get(&slot).copied().unwrap_or(SlotRepr::Boxed)
    }
}

/// One slot's state at a program point: its fact, and the SSA value it is known to equal (the
/// last one stored or loaded), which is what lets a branch on `v < n` narrow the slot `v` came
/// from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SlotState {
    fact: Fact,
    alias: Option<ValueId>,
}

/// A slot never stored on some path reads as Cranelift's zero for an undefined variable, which
/// is the number `+0` in every representation (a NaN-boxed number is its own bits).
const UNSET: SlotState = SlotState {
    fact: Fact::int(0, 0),
    alias: None,
};

type State = Vec<SlotState>;

/// Types `function`, rewrites what that proves, and answers the facts codegen needs.
#[must_use]
pub fn optimize(function: &mut Function) -> Facts {
    let facts = infer(function);
    rewrite(function, &facts);
    facts
}

/// Every slot a function's prologue fills from outside — parameters, `this`, captures and the
/// like. Their values are whatever the caller passed.
fn prologue_slots(function: &Function) -> Vec<u32> {
    let mut slots = function.parameters.clone();
    slots.extend(function.captures.iter().copied());
    slots.extend(function.this_slot);
    slots.extend(function.new_target_slot);
    slots.extend(function.arguments_slot);
    slots.extend(function.rest.map(|rest| rest.slot));
    slots
}

fn slot_count(function: &Function) -> usize {
    let mut count = prologue_slots(function)
        .iter()
        .map(|slot| *slot as usize + 1)
        .max()
        .unwrap_or(0);
    for block in &function.blocks {
        for instruction in &block.instructions {
            if let Op::Load { slot } | Op::Store { slot, .. } = instruction.op {
                count = count.max(slot as usize + 1);
            }
        }
    }
    count
}

fn join_state(into: &mut State, from: &State, widen: bool) -> bool {
    let mut changed = false;
    for (slot, incoming) in into.iter_mut().zip(from) {
        let fact = if widen {
            slot.fact.widen(incoming.fact)
        } else {
            slot.fact.join(incoming.fact)
        };
        let alias = if slot.alias == incoming.alias {
            slot.alias
        } else {
            None
        };
        let next = SlotState { fact, alias };
        if next != *slot {
            *slot = next;
            changed = true;
        }
    }
    changed
}

/// The back edges — where [`Fact::widen`] applies — found by a depth-first walk from the entry:
/// an edge to a block still on the walk's stack. Only a back edge widens: a loop head's entry
/// edge carries what an enclosing loop computed, which that loop's own back edge bounds.
fn back_edges(function: &Function) -> std::collections::HashSet<(usize, usize)> {
    let count = function.blocks.len();
    let mut back = std::collections::HashSet::new();
    // 0 unvisited, 1 on the stack, 2 done.
    let mut mark = vec![0_u8; count];
    let entry = function.entry.index() as usize;
    let mut stack: Vec<(usize, Vec<usize>)> = Vec::new();
    let successors = |block: usize| -> Vec<usize> {
        function.blocks[block]
            .terminator
            .successors()
            .iter()
            .map(|b| b.index() as usize)
            .collect()
    };
    mark[entry] = 1;
    stack.push((entry, successors(entry)));
    while let Some((from, pending)) = stack.last_mut() {
        let from = *from;
        if let Some(next) = pending.pop() {
            match mark[next] {
                0 => {
                    mark[next] = 1;
                    let following = successors(next);
                    stack.push((next, following));
                }
                1 => {
                    back.insert((from, next));
                }
                _ => {}
            }
        } else if let Some((done, _)) = stack.pop() {
            mark[done] = 2;
        }
    }
    back
}

fn infer(function: &Function) -> Facts {
    let slots = slot_count(function);
    let mut values: Vec<Option<Fact>> = vec![None; function.values as usize];
    // Where each value is defined, for the branch refinement and the exception folding.
    let mut defined: HashMap<ValueId, (usize, usize)> = HashMap::new();
    for (b, block) in function.blocks.iter().enumerate() {
        for (i, instruction) in block.instructions.iter().enumerate() {
            if let Some(result) = instruction.result {
                defined.insert(result, (b, i));
            }
        }
    }

    let mut entry_state: State = vec![UNSET; slots];
    for slot in prologue_slots(function) {
        entry_state[slot as usize] = SlotState {
            fact: Fact::UNKNOWN,
            alias: None,
        };
    }
    let back = back_edges(function);
    let mut states: Vec<Option<State>> = vec![None; function.blocks.len()];
    states[function.entry.index() as usize] = Some(entry_state);
    let mut work = vec![function.entry.index() as usize];
    let mut queued = vec![false; function.blocks.len()];
    queued[function.entry.index() as usize] = true;

    while let Some(index) = work.pop() {
        queued[index] = false;
        let Some(mut state) = states[index].clone() else {
            continue;
        };
        let block = &function.blocks[index];
        for (param, ty) in &block.params {
            if values[param.index() as usize].is_none() {
                values[param.index() as usize] = Some(Fact::of(*ty));
            }
        }
        for instruction in &block.instructions {
            let operand = |value: ValueId| values[value.index() as usize].unwrap_or(Fact::UNKNOWN);
            if let Some(result) = instruction.result {
                let fact = transfer::result(&instruction.op, instruction.ty, &operand, &|slot| {
                    state[slot as usize].fact
                });
                let slot_fact = &mut values[result.index() as usize];
                *slot_fact = Some(slot_fact.map_or(fact, |old| old.join(fact)));
                // The slot now equals this load's value: a comparison of it narrows the slot.
                if let Op::Load { slot } = instruction.op {
                    state[slot as usize].alias = Some(result);
                }
            }
            if let Op::Store { slot, value } = instruction.op {
                state[slot as usize] = SlotState {
                    fact: values[value.index() as usize].unwrap_or(Fact::UNKNOWN),
                    alias: Some(value),
                };
            }
        }
        // Each edge with the state it carries.
        let mut edges: Vec<(usize, State, Vec<ValueId>, Vec<Type>)> = Vec::new();
        match &block.terminator {
            Terminator::Jump { target, args } => {
                edges.push((target.index() as usize, state, args.clone(), Vec::new()));
            }
            Terminator::Branch {
                condition,
                then_block,
                then_args,
                else_block,
                else_args,
            } => {
                let mut then_state = state.clone();
                let mut else_state = state;
                if let Some(&(b, i)) = defined.get(condition)
                    && let Op::Compare { op, left, right } = function.blocks[b].instructions[i].op
                {
                    let fact_of =
                        |value: ValueId| values[value.index() as usize].unwrap_or(Fact::UNKNOWN);
                    let (lf, rf) = (fact_of(left), fact_of(right));
                    for (state, holds) in [(&mut then_state, true), (&mut else_state, false)] {
                        for slot in state.iter_mut() {
                            let refined = if slot.alias == Some(left) {
                                transfer::refine(op, holds, slot.fact.join(lf), rf)
                            } else if slot.alias == Some(right) {
                                transfer::refine(transfer::flip(op), holds, slot.fact.join(rf), lf)
                            } else {
                                None
                            };
                            if let Some((lo, hi)) = refined {
                                slot.fact = Fact::int(lo, hi);
                            }
                        }
                    }
                }
                edges.push((
                    then_block.index() as usize,
                    then_state,
                    then_args.clone(),
                    Vec::new(),
                ));
                edges.push((
                    else_block.index() as usize,
                    else_state,
                    else_args.clone(),
                    Vec::new(),
                ));
            }
            Terminator::Return(_) | Terminator::Throw(_) => {}
        }
        for (target, state, args, _) in edges {
            // Block parameters take the join of what every edge passes.
            for ((param, ty), arg) in function.blocks[target].params.iter().zip(&args) {
                let incoming = values[arg.index() as usize]
                    .unwrap_or(Fact::UNKNOWN)
                    .under(*ty);
                let slot = &mut values[param.index() as usize];
                let next = slot.map_or(incoming, |old| {
                    if back.contains(&(index, target)) {
                        old.widen(incoming)
                    } else {
                        old.join(incoming)
                    }
                });
                if Some(next) != *slot {
                    *slot = Some(next);
                    if !queued[target] {
                        queued[target] = true;
                        work.push(target);
                    }
                }
            }
            let changed = match &mut states[target] {
                Some(existing) => join_state(existing, &state, back.contains(&(index, target))),
                none @ None => {
                    *none = Some(state);
                    true
                }
            };
            if changed && !queued[target] {
                queued[target] = true;
                work.push(target);
            }
        }
    }

    let mut facts = Facts {
        values,
        slots: HashMap::new(),
    };
    facts.slots = slot_representations(function, &facts);
    facts
}

/// A slot is an int32 register when every store into it is an int32, a float register when
/// every store is a number. Prologue slots arrive boxed and stay so.
fn slot_representations(function: &Function, facts: &Facts) -> HashMap<u32, SlotRepr> {
    let mut reprs: HashMap<u32, SlotRepr> = HashMap::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            if let Op::Store { slot, value } = instruction.op {
                let fact = facts.fact(value).unwrap_or(Fact::UNKNOWN);
                let here = if fact.is_int32() {
                    SlotRepr::Int32
                } else if fact.is_number() {
                    SlotRepr::Float
                } else {
                    SlotRepr::Boxed
                };
                let entry = reprs.entry(slot).or_insert(here);
                *entry = match (*entry, here) {
                    (SlotRepr::Boxed, _) | (_, SlotRepr::Boxed) => SlotRepr::Boxed,
                    (SlotRepr::Float, _) | (_, SlotRepr::Float) => SlotRepr::Float,
                    _ => SlotRepr::Int32,
                };
            }
        }
    }
    for slot in prologue_slots(function) {
        reprs.remove(&slot);
    }
    reprs.retain(|_, repr| *repr != SlotRepr::Boxed);
    reprs
}

/// Writes the facts back: sharper types where the frontend said `unknown`, and the exception
/// checks that cannot fire folded away.
fn rewrite(function: &mut Function, facts: &Facts) {
    let fact = |value: ValueId| facts.fact(value).unwrap_or(Fact::UNKNOWN);
    // What each value's operation is, for the exception folding.
    let mut ops: HashMap<ValueId, Op> = HashMap::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            if let Some(result) = instruction.result {
                ops.insert(result, instruction.op.clone());
            }
        }
    }
    let mut constants: HashMap<ValueId, bool> = HashMap::new();
    for block in &mut function.blocks {
        for (param, ty) in &mut block.params {
            if let Some(found) = facts.fact(*param)
                && *ty == Type::Unknown
            {
                *ty = found.ty;
            }
        }
        for instruction in &mut block.instructions {
            let Some(result) = instruction.result else {
                continue;
            };
            if let Op::Unary {
                op: UnaryOp::IsException,
                operand,
            } = instruction.op
                && ops
                    .get(&operand)
                    .is_some_and(|op| transfer::cannot_throw(op, &fact))
            {
                instruction.op = Op::Const(Constant::Bool(false));
                instruction.safepoint = None;
            }
            if let Op::Const(Constant::Bool(flag)) = instruction.op {
                constants.insert(result, flag);
            }
            if instruction.ty == Type::Unknown
                && let Some(found) = facts.fact(result)
                && found.ty != Type::Never
            {
                instruction.ty = found.ty;
            }
        }
        if let Terminator::Branch {
            condition,
            then_block,
            then_args,
            else_block,
            else_args,
        } = &block.terminator
            && let Some(flag) = constants.get(condition)
        {
            block.terminator = if *flag {
                Terminator::Jump {
                    target: *then_block,
                    args: then_args.clone(),
                }
            } else {
                Terminator::Jump {
                    target: *else_block,
                    args: else_args.clone(),
                }
            };
        }
    }
}

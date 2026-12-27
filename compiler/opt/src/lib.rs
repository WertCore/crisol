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
mod inline;
mod intrinsic;
mod program;
mod thread;
mod transfer;

use std::collections::HashMap;

use crisol_ir::{Constant, Function, Op, Terminator, Type, UnaryOp, ValueId};

pub use fact::Fact;
pub use inline::inline_program;
pub use program::{Options, Program, Special, direct_callee, fits, optimize_program};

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
    /// Values that are *probably* a closure of a known function, by value index (D-479): every
    /// store the program makes into the cell they were read from stores one, but the cell can be
    /// written where this cannot see (through the global object, say). A call through one is
    /// guarded on the callee's function.
    pub hints: HashMap<u32, u32>,
    /// Each block the typer visited, by index (D-479). Only meaningful when `gave_up` is false.
    pub reached: Vec<bool>,
    /// The typer hit its pass cap and answers nothing (D-479): every value has no fact, which
    /// must never be read as "unreached" — nothing about this function may be specialised on.
    pub gave_up: bool,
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
    intrinsic::specialise_intrinsic_calls(function);
    thread::thread_short_circuits(function);
    let facts = infer(function, &Context::default());
    rewrite(function, &facts);
    facts
}

/// What a call of a known function answers, by function index and argument facts (D-479).
pub(crate) type Returns<'a> = &'a dyn Fn(u32, &[Fact]) -> Option<Fact>;

/// What the typer of one function is told from outside it (D-479): facts about its parameters
/// (for a specialised entry, which only proven call sites reach), about values read out of cells
/// the whole program proved, and about what a known callee returns.
#[derive(Default)]
pub(crate) struct Context<'a> {
    /// Each parameter's fact, by position, for a specialised entry; `None` for the generic entry,
    /// whose parameters are whatever a caller passed.
    pub params: Option<&'a [Fact]>,
    /// What the whole-program cell analysis found about `cell.load` results.
    pub cells: Option<&'a program::CellFacts>,
    /// What a call of a known function answers when it does not throw, by function index.
    pub returns: Option<Returns<'a>>,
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

pub(crate) fn infer(function: &Function, context: &Context<'_>) -> Facts {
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
    if let Some(params) = context.params {
        for (slot, fact) in function.parameters.iter().zip(params) {
            entry_state[*slot as usize] = SlotState {
                fact: *fact,
                alias: None,
            };
        }
    }
    let back = back_edges(function);
    let order = reverse_postorder(function);
    let mut states: Vec<Option<State>> = vec![None; function.blocks.len()];
    states[function.entry.index() as usize] = Some(entry_state);

    // Whole passes over the reachable blocks in reverse postorder until neither a block's entry
    // state nor any value's fact changes. A worklist that re-queued only branch targets would
    // leave a block that merely *uses* a value whose fact grew with a stale, too-narrow fact
    // (a mistyped unboxed value, or a reference missing from a stack map), so every pass revisits
    // every block. Facts only grow, and every cycle runs through a back edge, which widens; the
    // pass cap is a backstop that falls back to knowing nothing, which is always sound.
    let limit = 64 + 4 * function.blocks.len();
    let mut passes = 0;
    loop {
        passes += 1;
        if passes > limit {
            return Facts {
                values: vec![None; function.values as usize],
                slots: HashMap::new(),
                hints: HashMap::new(),
                reached: vec![true; function.blocks.len()],
                gave_up: true,
            };
        }
        let mut changed = false;
        for &index in &order {
            let Some(state) = states[index].clone() else {
                continue;
            };
            changed |= visit(
                function,
                index,
                state,
                &defined,
                &back,
                context,
                &mut values,
                &mut states,
            );
        }
        if !changed {
            break;
        }
    }

    let mut facts = Facts {
        values,
        slots: HashMap::new(),
        hints: HashMap::new(),
        reached: states.iter().map(Option::is_some).collect(),
        gave_up: false,
    };
    facts.slots = slot_representations(function, &facts, context.params);
    if let Some(cells) = context.cells {
        for (value, function) in &cells.hinted {
            // A proven fact makes the hint moot; one never reached is no call.
            if facts
                .fact(*value)
                .is_some_and(|fact| fact.function.is_none())
            {
                facts.hints.insert(value.index(), *function);
            }
        }
    }
    facts
}

/// Blocks reachable from the entry, in reverse postorder: every block after the blocks that
/// dominate it, so one pass sees each value's definition before its uses.
fn reverse_postorder(function: &Function) -> Vec<usize> {
    let count = function.blocks.len();
    let mut seen = vec![false; count];
    let mut post = Vec::with_capacity(count);
    let entry = function.entry.index() as usize;
    let successors = |block: usize| -> Vec<usize> {
        function.blocks[block]
            .terminator
            .successors()
            .iter()
            .map(|b| b.index() as usize)
            .collect()
    };
    seen[entry] = true;
    let mut stack: Vec<(usize, Vec<usize>)> = vec![(entry, successors(entry))];
    while let Some((block, pending)) = stack.last_mut() {
        let block = *block;
        if let Some(next) = pending.pop() {
            if !seen[next] {
                seen[next] = true;
                let following = successors(next);
                stack.push((next, following));
            }
        } else {
            post.push(block);
            stack.pop();
        }
    }
    post.reverse();
    post
}

/// Runs one block from its entry state, joins what it computes into `values` and what it passes
/// into its successors' parameters and entry states. Answers whether anything changed.
#[expect(
    clippy::too_many_arguments,
    reason = "the pass's shared tables, borrowed separately from what it writes"
)]
fn visit(
    function: &Function,
    index: usize,
    mut state: State,
    defined: &HashMap<ValueId, (usize, usize)>,
    back: &std::collections::HashSet<(usize, usize)>,
    context: &Context<'_>,
    values: &mut [Option<Fact>],
    states: &mut [Option<State>],
) -> bool {
    let mut changed = false;
    let block = &function.blocks[index];
    for (param, ty) in &block.params {
        if values[param.index() as usize].is_none() {
            values[param.index() as usize] = Some(Fact::of(*ty));
            changed = true;
        }
    }
    for instruction in &block.instructions {
        if let Some(result) = instruction.result {
            let known = context
                .cells
                .and_then(|cells| cells.proven.get(&result).copied());
            let fact = if let Some(known) = known {
                known
            } else {
                let operand =
                    |value: ValueId| values[value.index() as usize].unwrap_or(Fact::UNKNOWN);
                let none = |_: u32, _: &[Fact]| None;
                transfer::result(
                    &instruction.op,
                    instruction.ty,
                    &operand,
                    &|slot| state[slot as usize].fact,
                    context.returns.unwrap_or(&none),
                )
            };
            let old = values[result.index() as usize];
            let next = old.map_or(fact, |old| old.join(fact));
            if old != Some(next) {
                values[result.index() as usize] = Some(next);
                changed = true;
            }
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
    let mut edges: Vec<(usize, State, &[ValueId])> = Vec::new();
    match &block.terminator {
        Terminator::Jump { target, args } => {
            edges.push((target.index() as usize, state, args));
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
            edges.push((then_block.index() as usize, then_state, then_args));
            edges.push((else_block.index() as usize, else_state, else_args));
        }
        Terminator::Return(_) | Terminator::Throw(_) => {}
    }
    for (target, state, args) in edges {
        let widen = back.contains(&(index, target));
        // Block parameters take the join of what every edge passes.
        for ((param, ty), arg) in function.blocks[target].params.iter().zip(args) {
            let incoming = values[arg.index() as usize]
                .unwrap_or(Fact::UNKNOWN)
                .under(*ty);
            let old = values[param.index() as usize];
            let next = old.map_or(incoming, |old| {
                if widen {
                    old.widen(incoming)
                } else {
                    old.join(incoming)
                }
            });
            if Some(next) != old {
                values[param.index() as usize] = Some(next);
                changed = true;
            }
        }
        changed |= match &mut states[target] {
            Some(existing) => join_state(existing, &state, widen),
            none @ None => {
                *none = Some(state);
                true
            }
        };
    }
    changed
}

/// A slot is an int32 register when every store into it is an int32, a float register when
/// every store is a number. Prologue slots arrive boxed and stay so.
fn slot_representations(
    function: &Function,
    facts: &Facts,
    params: Option<&[Fact]>,
) -> HashMap<u32, SlotRepr> {
    let mut reprs: HashMap<u32, SlotRepr> = HashMap::new();
    let mut note = |slot: u32, fact: Fact| {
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
    };
    for block in &function.blocks {
        for instruction in &block.instructions {
            if let Op::Store { slot, value } = instruction.op {
                note(slot, facts.fact(value).unwrap_or(Fact::UNKNOWN));
            }
        }
    }
    // A specialised entry's parameters arrive with the facts its callers proved (D-479): each is
    // a store of that fact, so a number parameter can live in a register.
    let mut arriving = Vec::new();
    if let Some(params) = params {
        for (slot, fact) in function.parameters.iter().zip(params) {
            note(*slot, *fact);
            arriving.push(*slot);
        }
    }
    for slot in prologue_slots(function) {
        if !arriving.contains(&slot) {
            reprs.remove(&slot);
        }
    }
    reprs.retain(|_, repr| *repr != SlotRepr::Boxed);
    reprs
}

/// Writes the facts back: sharper types where the frontend said `unknown`, and the exception
/// checks that cannot fire folded away.
pub(crate) fn rewrite(function: &mut Function, facts: &Facts) {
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

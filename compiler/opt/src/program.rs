//! Interprocedural specialisation (D-479): what the whole program proves about its calls.
//!
//! V8 learns at run time which function a call site reaches and what its arguments are, and
//! TurboFan compiles the callee again for those arguments. Ahead of time the program is closed,
//! so the same facts can be *proved* instead:
//!
//! - **Which function a call reaches.** A closure held in a slot is already known to the typer
//!   (D-475). One held in a captured variable's cell — `function fib(n) { … fib(n - 1) … }`
//!   reaches itself through one — is known when the whole program stores only closures of one
//!   function into that cell, stores the first one before anything can read it, and never lets
//!   the cell go anywhere this analysis cannot follow ([`cell_facts`]).
//! - **What its arguments are.** Every call site that reaches a function `F` this way passes
//!   arguments the caller's typer describes. Their join is what a **specialised entry** of `F`
//!   can assume about its parameters — it is compiled a second time with those facts, takes its
//!   number parameters unboxed in registers, and only those call sites call it, directly. Every
//!   other way to call `F` (an escaped closure, `call`/`apply`, a callback from a built-in) still
//!   reaches the generic entry, which is unchanged.
//! - **What it returns.** The specialised entry's typer joins what its `return`s answer, which
//!   is then the fact of every call that reaches it.
//!
//! The three depend on each other (a recursive function's argument facts depend on its own
//! parameter facts, its return fact on itself), so they are found together, by iterating to a
//! fixpoint over coarsened facts — an int32, a number, or a type — which a few rounds reach.

use std::collections::{HashMap, HashSet};

use crisol_ir::{Constant, Function, Op, Terminator, Type, UnaryOp, ValueId};

use crate::{Context, Fact, Facts};

/// What the whole program found, per function (by `FunctionId` index).
#[derive(Debug, Default)]
pub struct Program {
    /// Each function's generic entry: its IR (with the facts written back) and its facts.
    pub generic: Vec<(Function, Facts)>,
    /// The specialised entries, by function index.
    pub special: HashMap<u32, Special>,
}

/// A function compiled a second time for the arguments its proven callers pass (D-479).
#[derive(Debug)]
pub struct Special {
    /// Its IR, with the facts written back.
    pub function: Function,
    /// Its facts.
    pub facts: Facts,
    /// What each parameter is known to be, by position — an int32 or a number is passed unboxed.
    pub params: Vec<Fact>,
    /// What a call of it answers when it does not throw.
    pub returns: Fact,
}

/// How the program will be compiled, as far as specialisation cares.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Sloppy functions record their activations (D-450): those are not specialised, so the
    /// record is made by the one entry that makes it.
    pub track_calls: bool,
}

/// The most parameters a specialised entry takes; a function with more keeps the generic one.
const MAX_PARAMS: usize = 8;

/// The most rounds the fixpoint is given before specialisation is abandoned for the program.
const MAX_ROUNDS: usize = 32;

/// Types every function of a program, specialising the ones whose callers are all known.
#[must_use]
pub fn optimize_program(functions: &[Function], options: Options) -> Program {
    // Intrinsic calls in loops get a typed copy of what follows them, and short-circuit tests an
    // edge already decides are skipped (D-487), so the typer sees the built-ins' answers and the
    // comparisons that guard each edge.
    let threaded: Vec<Function> = functions
        .iter()
        .map(|function| {
            let mut function = function.clone();
            crate::intrinsic::specialise_intrinsic_calls(&mut function);
            crate::thread::thread_short_circuits(&mut function);
            function
        })
        .collect();
    let functions = threaded.as_slice();
    // Each function's parameter count, when it can have a specialised entry. `verify_module`
    // checks that a function's id is its index.
    let eligible: Vec<Option<usize>> = functions
        .iter()
        .map(|function| specialisable(function, options).then_some(function.parameters.len()))
        .collect();
    let cells = cell_facts(functions);
    let empty = CellFacts::default();
    let cells_of = |index: usize| cells.get(index).unwrap_or(&empty);

    // The fixpoint: parameter facts of specialised entries and their return facts. It starts
    // from every function some call reaches knowing nothing — so the generic entry of each of
    // them is excluded from the first round on, and its unknown parameters never reach the facts.
    let mut params: HashMap<u32, Vec<Fact>> = HashMap::new();
    for (index, function) in functions.iter().enumerate() {
        let context = Context {
            params: None,
            cells: Some(cells_of(index)),
            returns: None,
        };
        let facts = crate::infer(function, &context);
        let mut found = HashMap::new();
        collect_calls(function, &facts, &eligible, &HashSet::new(), &mut found);
        for (target, passed) in found {
            params.insert(target, vec![Fact::of(Type::Never); passed.len()]);
        }
    }
    let mut returns: HashMap<u32, Fact> = HashMap::new();
    // Functions whose specialised typing gave up: never specialised (D-479).
    let mut abandoned: HashSet<u32> = HashSet::new();
    let mut converged = false;
    for _ in 0..MAX_ROUNDS {
        // Facts only grow from round to round — a post-fixpoint is what makes them sound (every
        // direct call passes what its callee's parameter facts admit; every return answers what
        // its function's return fact admits, assuming the calls it makes do) — so each round
        // starts from the last.
        let mut next_params = params.clone();
        let mut next_returns = returns.clone();
        let oracle = |index: u32, passed: &[Fact]| answer(&params, &returns, index, passed);
        for (index, function) in functions.iter().enumerate() {
            let context = Context {
                params: None,
                cells: Some(cells_of(index)),
                returns: Some(&oracle),
            };
            let facts = crate::infer(function, &context);
            let id = function.id.index();
            // The generic entry of a specialised function is reached only by calls nothing could
            // prove, with arguments nothing is known about: its calls do not shape what a
            // specialised entry assumes. Codegen calls one directly from there only when the
            // arguments happen to fit (`fits`).
            if !params.contains_key(&id) {
                collect_calls(function, &facts, &eligible, &abandoned, &mut next_params);
            }
            if let Some(known) = params.get(&id) {
                let context = Context {
                    params: Some(known),
                    cells: Some(cells_of(index)),
                    returns: Some(&oracle),
                };
                let facts = crate::infer(function, &context);
                if facts.gave_up {
                    // Nothing about this entry is known: no specialised entry (D-479).
                    abandoned.insert(id);
                    continue;
                }
                collect_calls(function, &facts, &eligible, &abandoned, &mut next_params);
                let answer = coarsen(returned(function, &facts));
                let joined = next_returns
                    .get(&id)
                    .map_or(answer, |previous| coarsen(previous.join(answer)));
                next_returns.insert(id, joined);
            }
        }
        // Calls collected earlier in the round than their callee gave up still named it.
        for id in &abandoned {
            next_params.remove(id);
            next_returns.remove(id);
        }
        if next_params == params && next_returns == returns {
            converged = true;
            break;
        }
        params = next_params;
        returns = next_returns;
    }
    if !converged {
        params.clear();
        returns.clear();
    }

    let program = finish(functions, &cells, &params, &returns);
    if program.special.values().any(|entry| entry.facts.gave_up) {
        // The same contexts as the converged round, so this does not happen; were it to, every
        // caller trusted a return fact nothing backs, so nothing is specialised (D-479).
        return finish(functions, &cells, &HashMap::new(), &HashMap::new());
    }
    program
}

/// The final pass: each function's generic entry and, where `params` has it, its specialised
/// entry, typed against the fixpoint's parameter and return facts.
fn finish(
    functions: &[Function],
    cells: &[CellFacts],
    params: &HashMap<u32, Vec<Fact>>,
    returns: &HashMap<u32, Fact>,
) -> Program {
    let empty = CellFacts::default();
    let cells_of = |index: usize| cells.get(index).unwrap_or(&empty);
    let oracle = |index: u32, passed: &[Fact]| answer(params, returns, index, passed);
    let mut program = Program::default();
    for (index, function) in functions.iter().enumerate() {
        let context = Context {
            params: None,
            cells: Some(cells_of(index)),
            returns: Some(&oracle),
        };
        let mut generic = function.clone();
        let facts = crate::infer(&generic, &context);
        crate::rewrite(&mut generic, &facts);
        program.generic.push((generic, facts));
        let id = function.id.index();
        if let Some(known) = params.get(&id) {
            let context = Context {
                params: Some(known),
                cells: Some(cells_of(index)),
                returns: Some(&oracle),
            };
            let mut special = function.clone();
            let facts = crate::infer(&special, &context);
            crate::rewrite(&mut special, &facts);
            program.special.insert(
                id,
                Special {
                    function: special,
                    facts,
                    params: known.clone(),
                    returns: returns.get(&id).copied().unwrap_or(Fact::of(Type::Never)),
                },
            );
        }
    }
    program
}

/// What a call of function `index` with arguments `passed` answers, when its specialised entry
/// is what it reaches: the arguments fit the entry's parameter facts.
fn answer(
    params: &HashMap<u32, Vec<Fact>>,
    returns: &HashMap<u32, Fact>,
    index: u32,
    passed: &[Fact],
) -> Option<Fact> {
    let known = params.get(&index)?;
    fits(known, passed).then(|| {
        returns
            .get(&index)
            .copied()
            .unwrap_or(Fact::of(Type::Never))
    })
}

/// Whether arguments with facts `passed` are ones a specialised entry with parameter facts
/// `params` admits: each argument's fact (a missing one is `undefined`) is within its parameter's.
#[must_use]
pub fn fits(params: &[Fact], passed: &[Fact]) -> bool {
    params.iter().enumerate().all(|(position, param)| {
        let arg = passed
            .get(position)
            .copied()
            .map_or(Fact::of(Type::Undefined), coarsen);
        coarsen(param.join(arg)) == *param
    })
}

/// The function a call site reaches, and whether that is only a guess the call must check: the
/// callee's fact names it (proven), or the cell it was read from only ever held closures of it
/// (a hint). Codegen asks the same question of the final facts, so a specialised entry is called
/// from exactly the sites whose arguments made its parameter facts.
#[must_use]
pub fn direct_callee(facts: &Facts, callee: ValueId) -> Option<(u32, bool)> {
    if let Some(function) = facts.fact(callee).and_then(|fact| fact.function) {
        return Some((function, false));
    }
    facts
        .hints
        .get(&callee.index())
        .map(|function| (*function, true))
}

/// Whether a function can have a specialised entry: one whose prologue does nothing a plain call
/// with its arguments in registers would skip — no `arguments` object, no rest parameter, no
/// mapped parameters, not a generator or async function, no activation record to make.
fn specialisable(function: &Function, options: Options) -> bool {
    if function.arguments_slot.is_some()
        || function.rest.is_some()
        || function.mapped_parameters != 0
        || function.parameters.len() > MAX_PARAMS
        || (options.track_calls && function.legacy_reflection)
    {
        return false;
    }
    !function.blocks.iter().any(|block| {
        block.instructions.iter().any(|instruction| {
            matches!(
                instruction.op,
                Op::MakeGenerator { .. }
                    | Op::Await { .. }
                    | Op::Unary {
                        op: UnaryOp::AsyncStart | UnaryOp::AsyncGenerator | UnaryOp::GeneratorFrame,
                        ..
                    }
            )
        })
    })
}

/// A fact cut down to what the fixpoint tracks, so it ends: an int32, a number, or a type (with
/// the function, for a closure).
fn coarsen(fact: Fact) -> Fact {
    if fact.ty == Type::Number {
        if fact.is_int32() {
            Fact::INT32
        } else {
            Fact::NUMBER
        }
    } else {
        Fact {
            ty: fact.ty,
            range: None,
            function: fact.function,
        }
    }
}

/// Joins into `params` what every reachable call of a function with a specialised entry passes,
/// skipping calls of the functions in `abandoned`, which never get one.
fn collect_calls(
    function: &Function,
    facts: &Facts,
    eligible: &[Option<usize>],
    abandoned: &HashSet<u32>,
    params: &mut HashMap<u32, Vec<Fact>>,
) {
    for block in &function.blocks {
        for instruction in &block.instructions {
            let Op::Call { callee, args, .. } = &instruction.op else {
                continue;
            };
            // Only a call the typer reached has facts at all; one that gave up has none, and its
            // calls stay indirect (codegen finds no callee either).
            if facts.gave_up
                || instruction
                    .result
                    .is_none_or(|result| facts.fact(result).is_none())
            {
                continue;
            }
            let Some((target, _)) = direct_callee(facts, *callee) else {
                continue;
            };
            if abandoned.contains(&target) {
                continue;
            }
            let Some(&count) = eligible.get(target as usize).and_then(Option::as_ref) else {
                continue;
            };
            let passed: Vec<Fact> = (0..count)
                .map(|position| {
                    args.get(position).map_or(Fact::of(Type::Undefined), |arg| {
                        coarsen(facts.fact(*arg).unwrap_or(Fact::UNKNOWN))
                    })
                })
                .collect();
            let entry = params
                .entry(target)
                .or_insert_with(|| vec![Fact::of(Type::Never); passed.len()]);
            for (slot, fact) in entry.iter_mut().zip(passed) {
                *slot = coarsen(slot.join(fact));
            }
        }
    }
}

/// What a function answers when it does not throw: the join of its reachable `return`s. A
/// `return v` that only runs when `v` is the exception signal — every predecessor branched on
/// `is-exception v` to get there — passes the signal on and answers nothing.
fn returned(function: &Function, facts: &Facts) -> Fact {
    if facts.gave_up {
        return Fact::UNKNOWN;
    }
    let mut defined: HashMap<ValueId, &Op> = HashMap::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            if let Some(result) = instruction.result {
                defined.insert(result, &instruction.op);
            }
        }
    }
    // Each block's incoming edges: (predecessor's terminator, whether this is its `then` edge).
    let mut incoming: Vec<Vec<(&Terminator, bool)>> = vec![Vec::new(); function.blocks.len()];
    for block in &function.blocks {
        match &block.terminator {
            Terminator::Jump { target, .. } => {
                incoming[target.index() as usize].push((&block.terminator, false));
            }
            Terminator::Branch {
                then_block,
                else_block,
                ..
            } => {
                incoming[then_block.index() as usize].push((&block.terminator, true));
                incoming[else_block.index() as usize].push((&block.terminator, false));
            }
            Terminator::Return(_) | Terminator::Throw(_) => {}
        }
    }
    let propagates = |index: usize, value: ValueId| -> bool {
        function.blocks[index].instructions.is_empty()
            && !incoming[index].is_empty()
            && incoming[index].iter().all(|(terminator, then)| {
                *then
                    && matches!(terminator, Terminator::Branch { condition, .. }
                        if matches!(defined.get(condition), Some(Op::Unary {
                            op: UnaryOp::IsException,
                            operand,
                        }) if *operand == value))
            })
    };
    let reachable = reachable_blocks(function, facts);
    let mut answer = Fact::of(Type::Never);
    for (index, block) in function.blocks.iter().enumerate() {
        if !reachable.contains(&index) {
            continue;
        }
        match block.terminator {
            Terminator::Return(Some(value)) => {
                if propagates(index, value) {
                    continue;
                }
                answer = answer.join(facts.fact(value).unwrap_or(Fact::UNKNOWN));
            }
            Terminator::Return(None) => answer = answer.join(Fact::of(Type::Undefined)),
            _ => {}
        }
    }
    answer
}

/// The blocks the typer reached: those with a fact for some value they define or a parameter,
/// or the entry. A block with no instructions and no parameters is reached when a predecessor is.
fn reachable_blocks(function: &Function, facts: &Facts) -> HashSet<usize> {
    // The typer records the blocks it visited (D-479). A missing fact is never read as
    // "unreached": a typer that gave up has none, and then every block counts.
    (0..function.blocks.len())
        .filter(|index| facts.gave_up || facts.reached.get(*index).copied().unwrap_or(true))
        .collect()
}

/// Where a cell value comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Origin {
    /// Exactly this cell site: (function index, the `cell` instruction's value).
    Site(usize, ValueId),
    /// Something that is not a cell this analysis made — a parameter, a number, a cell read off
    /// an object.
    Other,
    /// More than one of these, every site among which is marked escaped.
    Mixed,
}

/// What the cell analysis found in one function.
#[derive(Debug, Default)]
pub struct CellFacts {
    /// `cell.load` results proved to be a closure of a known function.
    pub(crate) proven: HashMap<ValueId, Fact>,
    /// `cell.load` results that are a closure of a known function unless the cell was written
    /// somewhere this analysis cannot see: a guess a call checks before it relies on it.
    pub(crate) hinted: HashMap<ValueId, u32>,
}

/// Joins `origin` into what `slot` holds; answers whether that changed anything.
fn join_origin(
    into: &mut HashMap<u32, Origin>,
    slot: u32,
    origin: Origin,
    escaped: &mut HashSet<Origin>,
) -> bool {
    match into.get(&slot).copied() {
        None => {
            into.insert(slot, origin);
            true
        }
        Some(existing) if existing == origin => false,
        Some(existing) => {
            escaped.insert(existing);
            escaped.insert(origin);
            into.insert(slot, Origin::Mixed);
            existing != Origin::Mixed
        }
    }
}

/// The whole-program cell analysis (D-479).
///
/// A cell **site** is one `cell` instruction; every activation of its function makes a cell
/// there. The analysis follows each site's cells through slots (`store`/`load`) and closure
/// captures (into the captured function's capture slots), and calls a site **escaped** the moment
/// one of its cells is used any other way — passed to a call, put in an array or on an object
/// (a generator frame, a direct eval's environment), bound to the global object, stored in
/// another cell, or passed along an edge. A site that does not escape is reached only by the
/// `cell.store`s and `cell.load`s the analysis saw. When every store to it stores a closure of one
/// function `g`, and the site's own block stores one right after making the cell, before anything
/// that can run code, every load of it reads a closure of `g` — proven. When the site escaped but
/// every store the analysis saw is still one of `g`, a load is *probably* one: a hint, which a
/// call checks.
pub(crate) fn cell_facts(functions: &[Function]) -> Vec<CellFacts> {
    let count = functions.len();
    let index_of: HashMap<u32, usize> = functions
        .iter()
        .enumerate()
        .map(|(index, function)| (function.id.index(), index))
        .collect();
    let mut escaped: HashSet<Origin> = HashSet::new();
    let mut values: Vec<HashMap<ValueId, Origin>> = vec![HashMap::new(); count];
    let mut slots: Vec<HashMap<u32, Origin>> = vec![HashMap::new(); count];

    // Slots and captures to a fixpoint, first following only cells, then — once every cell's
    // origin is known — adding what is not a cell, so a slot that holds both is mixed. Origins
    // only grow towards `Mixed`.
    for others in [false, true] {
        if others {
            // A slot the prologue fills from the caller holds something that is not a cell.
            for (index, function) in functions.iter().enumerate() {
                let mut filled = function.parameters.clone();
                filled.extend(function.this_slot);
                filled.extend(function.new_target_slot);
                filled.extend(function.arguments_slot);
                filled.extend(function.rest.map(|rest| rest.slot));
                for slot in filled {
                    join_origin(&mut slots[index], slot, Origin::Other, &mut escaped);
                }
            }
        }
        for _ in 0..(4 * count + 16) {
            let mut changed = false;
            for (index, function) in functions.iter().enumerate() {
                for block in &function.blocks {
                    for instruction in &block.instructions {
                        match &instruction.op {
                            Op::CellCreate => {
                                if let Some(result) = instruction.result {
                                    values[index].insert(result, Origin::Site(index, result));
                                }
                            }
                            Op::Load { slot } => {
                                if let (Some(result), Some(origin)) =
                                    (instruction.result, slots[index].get(slot).copied())
                                    && values[index].insert(result, origin) != Some(origin)
                                {
                                    changed = true;
                                }
                            }
                            Op::Store { slot, value } => {
                                let origin = match values[index].get(value).copied() {
                                    Some(origin) => origin,
                                    None if others => Origin::Other,
                                    None => continue,
                                };
                                changed |=
                                    join_origin(&mut slots[index], *slot, origin, &mut escaped);
                            }
                            // A capture read off a closure of `callee` by a body inlined from it
                            // (D-481) is what that function's capture slot holds: the closures
                            // made of it were given exactly what the slot was joined from.
                            Op::ClosureCapture {
                                function: callee,
                                index: position,
                                ..
                            } => {
                                let Some(result) = instruction.result else {
                                    continue;
                                };
                                let held = index_of
                                    .get(&callee.index())
                                    .and_then(|&target| {
                                        functions[target]
                                            .captures
                                            .get(*position as usize)
                                            .map(|slot| (target, *slot))
                                    })
                                    .and_then(|(target, slot)| slots[target].get(&slot).copied());
                                let origin = match held {
                                    Some(origin) => origin,
                                    None if others => Origin::Other,
                                    None => continue,
                                };
                                if values[index].insert(result, origin) != Some(origin) {
                                    changed = true;
                                }
                            }
                            Op::Closure {
                                function: callee,
                                captures,
                                ..
                            } => {
                                let Some(&target) = index_of.get(&callee.index()) else {
                                    for capture in captures {
                                        if let Some(origin) = values[index].get(capture) {
                                            escaped.insert(*origin);
                                        }
                                    }
                                    continue;
                                };
                                for (position, capture) in captures.iter().enumerate() {
                                    let origin = match values[index].get(capture).copied() {
                                        Some(origin) => origin,
                                        None if others => Origin::Other,
                                        None => continue,
                                    };
                                    let Some(&slot) = functions[target].captures.get(position)
                                    else {
                                        escaped.insert(origin);
                                        continue;
                                    };
                                    changed |=
                                        join_origin(&mut slots[target], slot, origin, &mut escaped);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    // Every other use of a cell lets it escape; the stores are collected per site.
    let mut stores: HashMap<Origin, Vec<(usize, ValueId)>> = HashMap::new();
    for (index, function) in functions.iter().enumerate() {
        let origin_of = |value: &ValueId| values[index].get(value).copied();
        for block in &function.blocks {
            for instruction in &block.instructions {
                match &instruction.op {
                    Op::Store { .. } | Op::Closure { .. } | Op::CellLoad { .. } => {}
                    Op::CellStore { cell, value } => {
                        if let Some(origin) = origin_of(value) {
                            escaped.insert(origin);
                        }
                        if let Some(origin) = origin_of(cell) {
                            stores.entry(origin).or_default().push((index, *value));
                        }
                    }
                    op => {
                        for operand in op.operands() {
                            if let Some(origin) = origin_of(&operand) {
                                escaped.insert(origin);
                            }
                        }
                    }
                }
            }
            for operand in block.terminator.operands() {
                if let Some(origin) = origin_of(&operand) {
                    escaped.insert(origin);
                }
            }
        }
    }

    // Each function's closures, by the value that holds one.
    let closures: Vec<HashMap<ValueId, u32>> = functions
        .iter()
        .map(|function| {
            function
                .blocks
                .iter()
                .flat_map(|block| &block.instructions)
                .filter_map(|instruction| match (&instruction.op, instruction.result) {
                    (Op::Closure { function, .. }, Some(result)) => {
                        Some((result, function.index()))
                    }
                    _ => None,
                })
                .collect()
        })
        .collect();

    // The values each function holds the TDZ marker or `undefined` in: what a class binding's cell
    // holds before the class is made (D-486).
    let placeholders: Vec<HashSet<ValueId>> = functions
        .iter()
        .map(|function| {
            function
                .blocks
                .iter()
                .flat_map(|block| &block.instructions)
                .filter_map(|instruction| match (&instruction.op, instruction.result) {
                    (Op::Const(Constant::Empty | Constant::Undefined), Some(result)) => {
                        Some(result)
                    }
                    _ => None,
                })
                .collect()
        })
        .collect();

    // What each site holds: proven, or only seen.
    let mut proven: HashMap<Origin, u32> = HashMap::new();
    let mut seen: HashMap<Origin, u32> = HashMap::new();
    for (index, function) in functions.iter().enumerate() {
        for block in &function.blocks {
            for (position, instruction) in block.instructions.iter().enumerate() {
                let (Op::CellCreate, Some(result)) = (&instruction.op, instruction.result) else {
                    continue;
                };
                let site = Origin::Site(index, result);
                let Some(all) = stores.get(&site) else {
                    continue;
                };
                // Every store the program makes is of a closure of one function.
                // A store of the TDZ marker or `undefined` besides (a class binding before its
                // class exists) still leaves a hint, which a guard checks, but nothing proven.
                let mut stored: Option<u32> = None;
                let mut uniform = true;
                let mut placeholder = false;
                for (at, value) in all {
                    match (closures[*at].get(value).copied(), stored) {
                        (Some(id), None) => stored = Some(id),
                        (Some(id), Some(known)) if id == known => {}
                        (None, _) if placeholders[*at].contains(value) => placeholder = true,
                        _ => uniform = false,
                    }
                }
                let (true, Some(target)) = (uniform, stored) else {
                    continue;
                };
                seen.insert(site, target);
                if placeholder || escaped.contains(&site) {
                    continue;
                }
                // The first store follows the `cell` in its block with nothing that can run code
                // (or read this cell) between them.
                let mine = &values[index];
                let mut initialised = false;
                for later in &block.instructions[position + 1..] {
                    match &later.op {
                        Op::CellStore { cell, .. } if mine.get(cell) == Some(&site) => {
                            initialised = true;
                            break;
                        }
                        Op::CellLoad { cell } if mine.get(cell) == Some(&site) => break,
                        Op::Store { .. }
                        | Op::Load { .. }
                        | Op::Const(_)
                        | Op::Closure { .. }
                        | Op::NameClosure { .. }
                        | Op::CellCreate
                        | Op::CellStore { .. }
                        | Op::CellLoad { .. } => {}
                        _ => break,
                    }
                }
                if initialised {
                    proven.insert(site, target);
                }
            }
        }
    }

    let mut facts: Vec<CellFacts> = (0..count).map(|_| CellFacts::default()).collect();
    for (index, function) in functions.iter().enumerate() {
        for block in &function.blocks {
            for instruction in &block.instructions {
                let (Op::CellLoad { cell }, Some(result)) = (&instruction.op, instruction.result)
                else {
                    continue;
                };
                let Some(origin) = values[index].get(cell) else {
                    continue;
                };
                if let Some(target) = proven.get(origin) {
                    facts[index].proven.insert(result, Fact::closure(*target));
                } else if let Some(target) = seen.get(origin) {
                    facts[index].hinted.insert(result, *target);
                }
            }
        }
    }
    facts
}

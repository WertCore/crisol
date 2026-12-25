//! Inlining of small known callees (D-481), and the closures that inlining leaves unused.
//!
//! TurboFan inlines a call when feedback names its target and the target's bytecode is small,
//! within a per-function cumulative budget. Ahead of time the program is closed, so the target
//! comes from the same proofs D-479's direct calls use ([`crate::direct_callee`]): a closure the
//! typer follows (proven), or one the whole-program cell analysis says is the only thing a cell
//! ever held (a hint, which is checked). The call becomes
//!
//! ```text
//!     g = inline-guard [callee] @F          ; one realm; with a hint, also "a closure of F"
//!     branch g -> inline, slow
//! slow:   r' = call callee(this, args…)      ; the original call, unchanged
//!         jump cont(r')
//! inline: $p = arg…  (missing ones undefined), $this = this, captures read off the closure
//!         … F's blocks, renumbered; each `return v` is `jump cont(v)` …
//! cont(r):
//!         … the rest of the original block …
//! ```
//!
//! Exceptions need nothing: the IR propagates them by value (a call answers the exception signal
//! and the caller branches on `is-exception`), so a `return` of the signal inside the inlined body
//! reaches the caller's own check exactly as the returned signal did. A callee whose prologue does
//! more than bind slots — an `arguments` object, a rest parameter, mapped parameters, a recorded
//! activation (`f.caller`, D-450), a generator or async body, `super`, a direct `eval`, `with` — is
//! never inlined, nor one that is recursive through the chain being inlined.
//!
//! After inlining, a closure literal whose only uses are the guards, capture reads and slow-path
//! calls of bodies inlined from it is not made where it was written: each guard asks only the
//! realm, each capture read is the captured value itself, and the closure is made only on the
//! path that still needs it ([`sink_closures`]).

use std::collections::{HashMap, HashSet};

use crisol_ir::{
    Block, BlockId, Constant, Function, FunctionId, Instruction, Op, Safepoint, Terminator, Type,
    UnaryOp, ValueId,
};

use crate::program::{Options, cell_facts};
use crate::{Context, direct_callee};

/// The most instructions a function may have and still be inlined — about TurboFan's "small
/// function" bound, in this IR's units (`add(a, b)` is 7, `apply3` 11).
const MAX_CALLEE: usize = 48;

/// How many instructions inlining may add to one function, cumulatively (TurboFan's
/// `max_inlined_bytecode_size_cumulative` in spirit).
const MAX_GROWTH: usize = 1200;

/// A function this large is not inlined into: typing it again would cost more than it gains.
const MAX_CALLER: usize = 40_000;

/// Rounds of inlining: a body inlined in one round has its own calls considered in the next, so
/// a chain is inlined at most this deep.
const ROUNDS: usize = 3;

/// Inlines small known callees into their callers throughout `functions`, and drops the closures
/// that leaves unused. Answers the new functions, in the same order with the same ids.
#[must_use]
pub fn inline_program(functions: &[Function], options: Options) -> Vec<Function> {
    let bodies = generator_bodies(functions);
    let eligible: Vec<Option<Callee>> = functions
        .iter()
        .map(|function| callee_info(function, options, &bodies))
        .collect();
    let methods = method_candidates(functions, &eligible);
    let getters = getter_candidates(functions, &eligible);
    let mut current = functions.to_vec();
    // Per function: the call results that came from inlined bodies, with the chain of functions
    // they were inlined through, so recursion is never unrolled.
    let mut chains: Vec<HashMap<ValueId, Vec<u32>>> = vec![HashMap::new(); functions.len()];
    let mut growth: Vec<usize> = vec![0; functions.len()];
    let mut changed = vec![false; functions.len()];
    for _ in 0..ROUNDS {
        let cells = cell_facts(&current);
        let mut any = false;
        for index in 0..current.len() {
            let caller = &current[index];
            if bodies.contains(&caller.id.index()) || !may_inline_into(caller, options) {
                continue;
            }
            let size = size_of(caller);
            if size > MAX_CALLER {
                continue;
            }
            let context = Context {
                params: None,
                cells: cells.get(index),
                returns: None,
            };
            let facts = crate::infer(caller, &context);
            if facts.gave_up {
                continue;
            }
            let sites = sites(
                caller,
                &facts,
                &eligible,
                (&methods, &getters),
                &chains[index],
                &mut growth[index],
            );
            if sites.is_empty() {
                continue;
            }
            let backup = current[index].clone();
            let backup_chains = chains[index].clone();
            let mut function = current[index].clone();
            for site in sites {
                let chain = chains[index].get(&site.result).cloned().unwrap_or_default();
                let Some((slow, bodies)) = inline_site(&mut function, &site, functions) else {
                    continue;
                };
                // The original call, left on the slow path, is never inlined again.
                let mut slow_chain = chain.clone();
                slow_chain.extend(site.targets.iter().map(|target| target.function));
                chains[index].insert(slow, slow_chain);
                for (target, calls) in bodies {
                    let mut inner = chain.clone();
                    inner.push(target);
                    for call in calls {
                        chains[index].insert(call, inner.clone());
                    }
                }
            }
            renumber(&mut function);
            if crisol_ir::verify(&function).is_err() {
                // A malformed result is a bug here; the program is still compiled as written.
                debug_assert!(
                    false,
                    "inlining into {} broke it: {:?}",
                    function.name,
                    crisol_ir::verify(&function)
                );
                current[index] = backup;
                chains[index] = backup_chains;
                continue;
            }
            current[index] = function;
            changed[index] = true;
            any = true;
        }
        if !any {
            break;
        }
    }
    for (index, function) in current.iter_mut().enumerate() {
        if changed[index] {
            let before = function.clone();
            sink_closures(function, functions, options, &bodies);
            renumber(function);
            if crisol_ir::verify(function).is_err() {
                debug_assert!(
                    false,
                    "closure sinking broke {}: {:?}\n{}",
                    function.name,
                    crisol_ir::verify(function),
                    function
                );
                *function = before;
            }
        }
    }
    current
}

/// What makes a function inlinable, found once.
#[derive(Clone, Debug)]
struct Callee {
    /// Its size in instructions.
    size: usize,
    /// It reads a sloppy `this`, which only an object passes through unchanged.
    sloppy_this_read: bool,
}

/// One call to inline: a call, a load that may call a getter, or a `new` (D-486).
#[derive(Clone, Debug)]
struct Site {
    /// The call's result, which names it.
    result: ValueId,
    /// What kind of operation it is.
    kind: Kind,
    /// The functions it may reach, each with what its guard checks, tried in order.
    targets: Vec<Target>,
}

/// The operation a [`Site`] inlines a body into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// `callee(…)`.
    Call,
    /// `object.key`, where `key` names getters the program defines (D-486): the getter is read
    /// with `getter-of`, the guard tried on it, the load left on the slow path.
    Getter,
    /// `new callee(…)` (D-486): the receiver made with `construct-this`, the body run with it as
    /// `this` and `callee` as `new.target`, its result decided by `construct-result`.
    Construct,
}

/// One function a call site may reach.
#[derive(Clone, Copy, Debug)]
struct Target {
    /// The function.
    function: u32,
    /// Whether the callee is only guessed to be a closure of it, which the guard checks.
    guessed: bool,
    /// Whether the guard also requires the receiver to be an object: the function reads a sloppy
    /// `this`, which only an object binds unchanged.
    receiver: bool,
}

/// The most functions one call site is inlined for (TurboFan's polymorphic limit).
const MAX_TARGETS: usize = 4;

/// Whether `function` may have bodies inlined into it: not a generator or async function's
/// outer stub's machinery, which keeps state across suspensions in ways slots do not show; and
/// not a function whose activations are tracked (D-450). `f.caller` answers a tracked activation
/// only when its frame is the direct parent of `f`'s, so a callee frame removed between them
/// would make `c` the caller of `f` in `c → h → f` where it was `null` (a non-tracked `h`).
/// Into a non-tracked caller the answer is `null` with or without the frame in between.
fn may_inline_into(function: &Function, options: Options) -> bool {
    if options.track_calls && function.legacy_reflection {
        return false;
    }
    !function.blocks.iter().any(|block| {
        block.instructions.iter().any(|instruction| {
            matches!(
                instruction.op,
                Op::Await { .. }
                    | Op::Unary {
                        op: UnaryOp::GeneratorFrame | UnaryOp::AsyncStart | UnaryOp::AsyncGenerator,
                        ..
                    }
            )
        })
    })
}

/// The functions that are a generator's (or async function's) body: those a `make-generator`
/// takes a closure of. They are re-entered at every resume and are neither inlined nor inlined
/// into.
fn generator_bodies(functions: &[Function]) -> HashSet<u32> {
    let mut bodies = HashSet::new();
    for function in functions {
        let mut closures: HashMap<ValueId, u32> = HashMap::new();
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let (Op::Closure { function: id, .. }, Some(result)) =
                    (&instruction.op, instruction.result)
                {
                    closures.insert(result, id.index());
                }
            }
        }
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let Op::MakeGenerator { body, .. } = instruction.op
                    && let Some(id) = closures.get(&body)
                {
                    bodies.insert(*id);
                }
            }
        }
    }
    bodies
}

fn size_of(function: &Function) -> usize {
    function
        .blocks
        .iter()
        .map(|block| block.instructions.len() + 1)
        .sum()
}

/// Whether `function` can be inlined at all, and what its sites must check.
fn callee_info(function: &Function, options: Options, bodies: &HashSet<u32>) -> Option<Callee> {
    if function.arguments_slot.is_some()
        || function.rest.is_some()
        || function.mapped_parameters != 0
        || (options.track_calls && function.legacy_reflection)
        || bodies.contains(&function.id.index())
    {
        return None;
    }
    let size = size_of(function);
    if size > MAX_CALLEE {
        return None;
    }
    let mut this_read = false;
    for block in &function.blocks {
        if !block.params.is_empty() || matches!(block.terminator, Terminator::Throw(_)) {
            return None;
        }
        for instruction in &block.instructions {
            match &instruction.op {
                Op::MakeGenerator { .. }
                | Op::Await { .. }
                | Op::SuperCall { .. }
                | Op::SuperCallSpread { .. }
                | Op::SuperLoad { .. }
                | Op::SuperStore { .. }
                | Op::PrecompiledDynamic { .. }
                | Op::WithHas { .. }
                | Op::ParamGet { .. }
                | Op::ParamSet { .. }
                | Op::BindGlobal { .. }
                | Op::InlineGuard { .. }
                | Op::ClosureCapture { .. }
                | Op::Unary {
                    op:
                        UnaryOp::AsyncStart
                        | UnaryOp::AsyncGenerator
                        | UnaryOp::GeneratorFrame
                        | UnaryOp::IsIntrinsicEval
                        | UnaryOp::SuperBase
                        | UnaryOp::SuperConstructor,
                    ..
                } => return None,
                Op::Load { slot } if Some(*slot) == function.this_slot => this_read = true,
                Op::Store { slot, .. }
                    if Some(*slot) == function.this_slot
                        || Some(*slot) == function.new_target_slot =>
                {
                    return None;
                }
                _ => {}
            }
        }
    }
    Some(Callee {
        size,
        sloppy_this_read: function.sloppy_this && this_read,
    })
}

/// The calls of `caller` to inline this round, innermost loops first, within the budget.
///
/// A call's targets are the function its callee is proved (or hinted) to be a closure of, or —
/// for `o.m(…)`, whose callee is a property read — every function the program installs under that
/// name as a method (`methods`), when there are at most [`MAX_TARGETS`]: V8's polymorphic call
/// feedback, read off the closed world. Each such target is guarded on the callee's function, so a
/// method the program replaced at run time takes the call as written.
fn sites(
    caller: &Function,
    facts: &crate::Facts,
    eligible: &[Option<Callee>],
    (methods, getters): (&HashMap<String, Vec<u32>>, &HashMap<String, Vec<u32>>),
    chains: &HashMap<ValueId, Vec<u32>>,
    growth: &mut usize,
) -> Vec<Site> {
    let looping = blocks_in_loops(caller);
    let mut loaded: HashMap<ValueId, &str> = HashMap::new();
    for block in &caller.blocks {
        for instruction in &block.instructions {
            if let (Op::PropertyLoad { key, .. }, Some(result)) =
                (&instruction.op, instruction.result)
            {
                loaded.insert(result, key.as_str());
            }
        }
    }
    let mut found: Vec<(bool, Site, usize)> = Vec::new();
    for (index, block) in caller.blocks.iter().enumerate() {
        for instruction in &block.instructions {
            let Some(result) = instruction.result else {
                continue;
            };
            // Only an operation the typer reached.
            if facts.fact(result).is_none() {
                continue;
            }
            let (kind, candidates, this_object): (Kind, Vec<(u32, bool)>, bool) =
                match &instruction.op {
                    Op::Call {
                        callee, this_value, ..
                    } => {
                        let candidates = match direct_callee(facts, *callee) {
                            Some(known) => vec![known],
                            None => match loaded.get(callee).and_then(|key| methods.get(*key)) {
                                Some(functions) if functions.len() <= MAX_TARGETS => {
                                    functions.iter().map(|function| (*function, true)).collect()
                                }
                                _ => continue,
                            },
                        };
                        let this_object = facts
                            .fact(*this_value)
                            .is_some_and(|fact| fact.ty.is_object());
                        (Kind::Call, candidates, this_object)
                    }
                    // A load of a name the program defines getters under: each is guessed, and
                    // the guard on `getter-of` checks which (if any) the load would call. Only
                    // on a receiver that may be an object: `getter-of` answers nothing else.
                    Op::PropertyLoad { object, key } => {
                        let Some(functions) = getters.get(key.as_str()) else {
                            continue;
                        };
                        let object_fact = facts.fact(*object);
                        if functions.len() > MAX_TARGETS
                            || object_fact.is_some_and(|fact| {
                                !matches!(fact.ty, Type::Object(_) | Type::Unknown)
                            })
                        {
                            continue;
                        }
                        // A getter is called with the receiver as `this`, and `getter-of` answers a
                        // getter only for an object receiver.
                        let candidates = functions.iter().map(|function| (*function, true));
                        (Kind::Getter, candidates.collect(), true)
                    }
                    // `new` of a known constructor: its receiver is a fresh object.
                    Op::Construct { callee, .. } => match direct_callee(facts, *callee) {
                        Some(known) => (Kind::Construct, vec![known], true),
                        None => continue,
                    },
                    _ => continue,
                };
            let mut targets = Vec::new();
            let mut size = 0;
            for (function, guessed) in candidates {
                if function == caller.id.index()
                    || chains
                        .get(&result)
                        .is_some_and(|chain| chain.contains(&function))
                {
                    continue;
                }
                let Some(Some(info)) = eligible.get(function as usize) else {
                    continue;
                };
                size += info.size;
                targets.push(Target {
                    function,
                    guessed,
                    receiver: info.sloppy_this_read && !this_object,
                });
            }
            if targets.is_empty() {
                continue;
            }
            found.push((
                looping[index],
                Site {
                    result,
                    kind,
                    targets,
                },
                size,
            ));
        }
    }
    // Calls inside loops first: they are where the time goes.
    found.sort_by_key(|(in_loop, _, _)| !*in_loop);
    let mut chosen = Vec::new();
    for (_, site, size) in found {
        if *growth + size > MAX_GROWTH {
            continue;
        }
        *growth += size;
        chosen.push(site);
    }
    chosen
}

/// Every function the program installs as a method under each name: the closures a
/// `define`, a `set` or an object literal puts under that key. Only a candidate list for guarded
/// inlining — nothing relies on it being complete.
fn method_candidates(
    functions: &[Function],
    eligible: &[Option<Callee>],
) -> HashMap<String, Vec<u32>> {
    let mut methods: HashMap<String, Vec<u32>> = HashMap::new();
    for function in functions {
        let mut closures: HashMap<ValueId, u32> = HashMap::new();
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let (Op::Closure { function: id, .. }, Some(result)) =
                    (&instruction.op, instruction.result)
                {
                    closures.insert(result, id.index());
                }
            }
        }
        let mut note = |key: &str, value: &ValueId| {
            if let Some(id) = closures.get(value) {
                let list = methods.entry(key.to_owned()).or_default();
                if !list.contains(id) {
                    list.push(*id);
                }
            }
        };
        for block in &function.blocks {
            for instruction in &block.instructions {
                match &instruction.op {
                    Op::PropertyDefine { key, value, .. }
                    | Op::PropertyStore { key, value, .. } => {
                        note(key.as_str(), value);
                    }
                    Op::CreateLiteral { keys, values } => {
                        for (key, value) in keys.iter().zip(values) {
                            note(key.as_str(), value);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    // A name with a candidate that cannot be inlined is still worth the others; but a name with
    // none that can is dropped.
    methods.retain(|_, list| {
        list.retain(|id| eligible.get(*id as usize).is_some_and(Option::is_some));
        !list.is_empty()
    });
    methods
}

/// Every function the program installs as a getter under each name (D-486): the closures a
/// `get name() {…}` in a class or an object literal defines. A candidate list for guarded inlining
/// of loads of that name, as [`method_candidates`] is for calls. `length` and index-like names are
/// left out: the runtime never describes those loads by a chain record.
fn getter_candidates(
    functions: &[Function],
    eligible: &[Option<Callee>],
) -> HashMap<String, Vec<u32>> {
    let mut getters: HashMap<String, Vec<u32>> = HashMap::new();
    for function in functions {
        let mut closures: HashMap<ValueId, u32> = HashMap::new();
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let (Op::Closure { function: id, .. }, Some(result)) =
                    (&instruction.op, instruction.result)
                {
                    closures.insert(result, id.index());
                }
            }
        }
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let Op::DefineAccessor { key, getter, .. } = &instruction.op
                    && let Some(id) = closures.get(getter)
                {
                    let name = key.as_str();
                    if name == "length" || name.starts_with(|c: char| c.is_ascii_digit()) {
                        continue;
                    }
                    let list = getters.entry(name.to_owned()).or_default();
                    if !list.contains(id) {
                        list.push(*id);
                    }
                }
            }
        }
    }
    getters.retain(|_, list| {
        list.retain(|id| eligible.get(*id as usize).is_some_and(Option::is_some));
        !list.is_empty()
    });
    getters
}

/// Which blocks are on a cycle: in a strongly connected component with an edge inside it.
fn blocks_in_loops(function: &Function) -> Vec<bool> {
    let count = function.blocks.len();
    let successors: Vec<Vec<usize>> = function
        .blocks
        .iter()
        .map(|block| {
            block
                .terminator
                .successors()
                .iter()
                .map(|target| target.index() as usize)
                .filter(|target| *target < count)
                .collect()
        })
        .collect();
    // Tarjan's algorithm, iteratively.
    let mut index_of = vec![usize::MAX; count];
    let mut low = vec![0; count];
    let mut on_stack = vec![false; count];
    let mut stack: Vec<usize> = Vec::new();
    let mut looping = vec![false; count];
    let mut next = 0;
    for root in 0..count {
        if index_of[root] != usize::MAX {
            continue;
        }
        let mut work: Vec<(usize, usize)> = vec![(root, 0)];
        index_of[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&mut (node, ref mut edge)) = work.last_mut() {
            if let Some(&to) = successors[node].get(*edge) {
                *edge += 1;
                if index_of[to] == usize::MAX {
                    index_of[to] = next;
                    low[to] = next;
                    next += 1;
                    stack.push(to);
                    on_stack[to] = true;
                    work.push((to, 0));
                } else if on_stack[to] {
                    low[node] = low[node].min(index_of[to]);
                }
            } else {
                work.pop();
                if let Some(&(parent, _)) = work.last() {
                    low[parent] = low[parent].min(low[node]);
                }
                if low[node] == index_of[node] {
                    let mut members = Vec::new();
                    while let Some(member) = stack.pop() {
                        on_stack[member] = false;
                        members.push(member);
                        if member == node {
                            break;
                        }
                    }
                    let cyclic = members.len() > 1 || successors[node].contains(&node);
                    if cyclic {
                        for member in members {
                            looping[member] = true;
                        }
                    }
                }
            }
        }
    }
    looping
}

/// The number of slots `function` uses: one past the highest it names.
fn slot_count(function: &Function) -> u32 {
    let mut count = 0;
    let mut note = |slot: u32| count = count.max(slot + 1);
    function.parameters.iter().for_each(|slot| note(*slot));
    function.captures.iter().for_each(|slot| note(*slot));
    function.this_slot.into_iter().for_each(&mut note);
    function.new_target_slot.into_iter().for_each(&mut note);
    function.arguments_slot.into_iter().for_each(&mut note);
    function.rest.into_iter().for_each(|rest| note(rest.slot));
    for block in &function.blocks {
        for instruction in &block.instructions {
            if let Op::Load { slot } | Op::Store { slot, .. } = instruction.op {
                note(slot);
            }
        }
    }
    count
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

fn new_block(
    function: &mut Function,
    instructions: Vec<Instruction>,
    terminator: Terminator,
) -> BlockId {
    function.block(Block {
        params: Vec::new(),
        instructions,
        terminator,
    })
}

/// The call left on the slow path, and per inlined target the calls its copied body makes.
type Inlined = (ValueId, Vec<(u32, Vec<ValueId>)>);

/// Inlines the call named by `site.result` (D-481), for each of its targets behind a guard of its
/// own, the original call last. Answers the result of the call left on the slow path and, per
/// target, the calls its inlined body makes, so the next round knows what chain they came through.
fn inline_site(caller: &mut Function, site: &Site, functions: &[Function]) -> Option<Inlined> {
    let (block, position) = caller.blocks.iter().enumerate().find_map(|(b, block)| {
        block
            .instructions
            .iter()
            .position(|instruction| instruction.result == Some(site.result))
            .map(|i| (b, i))
    })?;
    let call = caller.blocks[block].instructions[position].clone();
    // The value whose function the guard checks, the body's `this`, its arguments, and (for a
    // getter) the `getter-of` read made in front of the guards.
    let mut getter_read = None;
    let (callee_value, this_value, args) = match (site.kind, call.op.clone()) {
        (
            Kind::Call,
            Op::Call {
                callee,
                this_value,
                args,
            },
        ) => (callee, this_value, args),
        (Kind::Getter, Op::PropertyLoad { object, key }) => {
            let getter = caller.value();
            getter_read = Some(instruction(
                Some(getter),
                Type::Unknown,
                Op::GetterOf { object, key },
            ));
            (getter, object, Vec::new())
        }
        (Kind::Construct, Op::Construct { callee, args }) => (callee, callee, args),
        _ => return None,
    };
    if site
        .targets
        .iter()
        .any(|target| functions.get(target.function as usize).is_none())
    {
        return None;
    }
    let result = site.result;
    let mut next_slot = slot_count(caller);

    // Split the block: what follows the call moves to the continuation.
    let post = caller.blocks[block].instructions.split_off(position + 1);
    caller.blocks[block].instructions.pop();
    caller.blocks[block].instructions.extend(getter_read);
    let terminator = std::mem::replace(
        &mut caller.blocks[block].terminator,
        Terminator::Return(None),
    );

    // The continuation: the result as its parameter, then the rest of the block. A parameter,
    // not a slot: the value may be the exception signal, which no slot ever holds (the typer
    // reads a slot as never the signal).
    let joined = caller.value();
    let cont = caller.block(Block {
        params: vec![(joined, Type::Unknown)],
        instructions: post,
        terminator,
    });

    // The slow path: the original call, unchanged but for its result's name.
    let slow_result = caller.value();
    let mut slow_call = call.clone();
    slow_call.result = Some(slow_result);
    let slow = new_block(
        caller,
        vec![slow_call],
        Terminator::Jump {
            target: cont,
            args: vec![slow_result],
        },
    );

    // Each target's body, and the chain of guards in front of them: the first in the call's own
    // block, each next one in a block of its own, the last falling to the slow path.
    let mut bodies = Vec::new();
    let mut entries = Vec::new();
    for target in &site.targets {
        let callee = &functions[target.function as usize];
        let (entry, calls) = if site.kind == Kind::Construct {
            inline_construct(caller, callee, callee_value, &args, cont, &mut next_slot)
        } else {
            inline_body(
                caller,
                callee,
                callee_value,
                Bound {
                    this_value,
                    new_target: None,
                },
                &args,
                cont,
                &mut next_slot,
            )
        };
        entries.push(entry);
        bodies.push((target.function, calls));
    }
    let mut test = block;
    for (position, (target, entry)) in site.targets.iter().zip(&entries).enumerate() {
        let otherwise = if position + 1 == site.targets.len() {
            slow
        } else {
            new_block(caller, Vec::new(), Terminator::Return(None))
        };
        let guard = caller.value();
        let test_block = &mut caller.blocks[test];
        test_block.instructions.push(instruction(
            Some(guard),
            Type::Bool,
            Op::InlineGuard {
                callee: target.guessed.then_some(callee_value),
                function: FunctionId(target.function),
                receiver: target.receiver.then_some(this_value),
            },
        ));
        test_block.terminator = Terminator::Branch {
            condition: guard,
            then_block: *entry,
            then_args: Vec::new(),
            else_block: otherwise,
            else_args: Vec::new(),
        };
        test = otherwise.index() as usize;
    }

    // Everything that read the call's result reads the continuation's.
    rename(caller, result, joined);
    Some((slow_result, bodies))
}

/// Copies `callee`'s body into `caller` as a call with these operands would run it, every
/// `return` jumping to `cont` with its value. Answers the body's entry block and the results of
/// the calls it makes.
#[expect(
    clippy::too_many_lines,
    reason = "one copy of the prologue's bindings and of every block, kept in order"
)]
fn inline_body(
    caller: &mut Function,
    callee: &Function,
    callee_value: ValueId,
    bound: Bound,
    args: &[ValueId],
    cont: BlockId,
    next_slot: &mut u32,
) -> (BlockId, Vec<ValueId>) {
    let Bound {
        this_value,
        new_target,
    } = bound;
    // The inlined body's entry: bind what the callee's prologue would.
    let mut entry: Vec<Instruction> = Vec::new();
    let undefined = caller.value();
    entry.push(instruction(
        Some(undefined),
        Type::Undefined,
        Op::Const(Constant::Undefined),
    ));
    let stored: HashSet<u32> = callee
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter_map(|instruction| match instruction.op {
            Op::Store { slot, .. } => Some(slot),
            _ => None,
        })
        .collect();
    let loaded: HashSet<u32> = callee
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter_map(|instruction| match instruction.op {
            Op::Load { slot } => Some(slot),
            _ => None,
        })
        .collect();
    // A prologue slot nothing writes is the value it is bound to; one the body writes gets a slot.
    let mut substitute: HashMap<u32, ValueId> = HashMap::new();
    let mut slots: HashMap<u32, u32> = HashMap::new();
    let bind = |slot: u32,
                value: ValueId,
                entry: &mut Vec<Instruction>,
                substitute: &mut HashMap<u32, ValueId>,
                slots: &mut HashMap<u32, u32>,
                next_slot: &mut u32| {
        if stored.contains(&slot) {
            let fresh = *next_slot;
            *next_slot += 1;
            slots.insert(slot, fresh);
            entry.push(instruction(
                None,
                Type::Undefined,
                Op::Store { slot: fresh, value },
            ));
        } else {
            substitute.insert(slot, value);
        }
    };
    for (position, slot) in callee.parameters.iter().enumerate() {
        let value = args.get(position).copied().unwrap_or(undefined);
        bind(
            *slot,
            value,
            &mut entry,
            &mut substitute,
            &mut slots,
            next_slot,
        );
    }
    if let Some(slot) = callee.this_slot {
        bind(
            slot,
            this_value,
            &mut entry,
            &mut substitute,
            &mut slots,
            next_slot,
        );
    }
    if let Some(slot) = callee.new_target_slot {
        bind(
            slot,
            new_target.unwrap_or(undefined),
            &mut entry,
            &mut substitute,
            &mut slots,
            next_slot,
        );
    }
    for (index, slot) in callee.captures.iter().enumerate() {
        if !loaded.contains(slot) && !stored.contains(slot) {
            continue;
        }
        let read = caller.value();
        entry.push(instruction(
            Some(read),
            Type::Unknown,
            Op::ClosureCapture {
                closure: callee_value,
                function: callee.id,
                index: u32::try_from(index).unwrap_or(u32::MAX),
            },
        ));
        bind(
            *slot,
            read,
            &mut entry,
            &mut substitute,
            &mut slots,
            next_slot,
        );
    }
    // Every other slot the callee names starts each call unset — Cranelift's zero, the number
    // `+0` — so an inlined copy inside a loop must not see the last iteration's value.
    let mut others: Vec<u32> = loaded
        .iter()
        .chain(stored.iter())
        .copied()
        .filter(|slot| !substitute.contains_key(slot) && !slots.contains_key(slot))
        .collect();
    others.sort_unstable();
    others.dedup();
    let zero = caller.value();
    entry.push(instruction(
        Some(zero),
        Type::Number,
        Op::Const(Constant::Number(0.0)),
    ));
    for slot in others {
        let fresh = *next_slot;
        *next_slot += 1;
        slots.insert(slot, fresh);
        if loaded.contains(&slot) {
            entry.push(instruction(
                None,
                Type::Undefined,
                Op::Store {
                    slot: fresh,
                    value: zero,
                },
            ));
        }
    }

    // The callee's values and blocks, renamed.
    let mut values: HashMap<ValueId, ValueId> = HashMap::new();
    for block in &callee.blocks {
        for (param, _) in &block.params {
            let fresh = caller.value();
            values.insert(*param, fresh);
        }
        for instruction in &block.instructions {
            if let Some(result) = instruction.result {
                if let Op::Load { slot } = instruction.op
                    && let Some(value) = substitute.get(&slot)
                {
                    values.insert(result, *value);
                } else {
                    let fresh = caller.value();
                    values.insert(result, fresh);
                }
            }
        }
    }
    let base = u32::try_from(caller.blocks.len()).unwrap_or(u32::MAX) + 1;
    let map_block = |id: BlockId| BlockId::from_index(base + id.index());
    let map_value = |value: ValueId| values.get(&value).copied().unwrap_or(value);
    let inline_entry = new_block(
        caller,
        entry,
        Terminator::Jump {
            target: map_block(callee.entry),
            args: Vec::new(),
        },
    );
    debug_assert_eq!(inline_entry.index() + 1, base);
    let mut calls = Vec::new();
    for block in &callee.blocks {
        let mut instructions = Vec::new();
        for original in &block.instructions {
            if let Op::Load { slot } = original.op
                && substitute.contains_key(&slot)
            {
                continue;
            }
            let mut copy = original.clone();
            copy.result = original.result.map(map_value);
            for operand in copy.op.operands_mut() {
                *operand = map_value(*operand);
            }
            match &mut copy.op {
                Op::Load { slot } | Op::Store { slot, .. } => {
                    *slot = slots.get(slot).copied().unwrap_or(*slot);
                }
                // Every site a later round may inline, so it knows the chain it came through.
                Op::Call { .. } | Op::PropertyLoad { .. } | Op::Construct { .. } => {
                    if let Some(result) = copy.result {
                        calls.push(result);
                    }
                }
                _ => {}
            }
            if let Some(safepoint) = &mut copy.safepoint {
                for live in &mut safepoint.live {
                    *live = map_value(*live);
                }
            }
            instructions.push(copy);
        }
        let terminator = match &block.terminator {
            Terminator::Jump { target, args } => Terminator::Jump {
                target: map_block(*target),
                args: args.iter().map(|arg| map_value(*arg)).collect(),
            },
            Terminator::Branch {
                condition,
                then_block,
                then_args,
                else_block,
                else_args,
            } => Terminator::Branch {
                condition: map_value(*condition),
                then_block: map_block(*then_block),
                then_args: then_args.iter().map(|arg| map_value(*arg)).collect(),
                else_block: map_block(*else_block),
                else_args: else_args.iter().map(|arg| map_value(*arg)).collect(),
            },
            Terminator::Return(value) => {
                let value = match value {
                    Some(value) => map_value(*value),
                    None => {
                        let fresh = caller.value();
                        instructions.push(instruction(
                            Some(fresh),
                            Type::Undefined,
                            Op::Const(Constant::Undefined),
                        ));
                        fresh
                    }
                };
                Terminator::Jump {
                    target: cont,
                    args: vec![value],
                }
            }
            // Refused by `callee_info`; kept as it was should it ever get here.
            Terminator::Throw(value) => Terminator::Throw(map_value(*value)),
        };
        let params = block
            .params
            .iter()
            .map(|(param, ty)| (map_value(*param), *ty))
            .collect();
        caller.block(Block {
            params,
            instructions,
            terminator,
        });
    }

    (inline_entry, calls)
}

/// What an inlined body's prologue binds besides its parameters and captures.
#[derive(Clone, Copy, Debug)]
struct Bound {
    /// `this`.
    this_value: ValueId,
    /// `new.target`; `undefined` when `None`, as for a call.
    new_target: Option<ValueId>,
}

/// `new callee(args…)` inlined (D-486): the receiver made as `Op::Construct` makes it, the body run
/// with it as `this` and the constructor as `new.target`, and the value of `new` decided as
/// `Op::Construct` decides it — the exception signal as it is, an object the body returned, or
/// else the receiver:
///
/// ```text
///         this = construct-this callee            ; the exception signal if not a constructor
///         branch is-exception this -> cont(this), body
/// body:   … the constructor's blocks, each `return v` jumping to done(v) …
/// done(v):  branch is-exception v -> cont(v), result
/// result:   r = construct-result this, v ; jump cont(r)
/// ```
fn inline_construct(
    caller: &mut Function,
    callee: &Function,
    callee_value: ValueId,
    args: &[ValueId],
    cont: BlockId,
    next_slot: &mut u32,
) -> (BlockId, Vec<ValueId>) {
    let this_value = caller.value();
    let returned = caller.value();
    let result = caller.value();
    let thrown = caller.value();
    let finish = new_block(
        caller,
        vec![instruction(
            Some(result),
            Type::Object(None),
            Op::ConstructResult {
                this_value,
                returned,
            },
        )],
        Terminator::Jump {
            target: cont,
            args: vec![result],
        },
    );
    let done = caller.block(Block {
        params: vec![(returned, Type::Unknown)],
        instructions: vec![instruction(
            Some(thrown),
            Type::Bool,
            Op::Unary {
                op: UnaryOp::IsException,
                operand: returned,
            },
        )],
        terminator: Terminator::Branch {
            condition: thrown,
            then_block: cont,
            then_args: vec![returned],
            else_block: finish,
            else_args: Vec::new(),
        },
    });
    let (body, calls) = inline_body(
        caller,
        callee,
        callee_value,
        Bound {
            this_value,
            new_target: Some(callee_value),
        },
        args,
        done,
        next_slot,
    );
    let refused = caller.value();
    let entry = new_block(
        caller,
        vec![
            instruction(
                Some(this_value),
                Type::Object(None),
                Op::ConstructThis {
                    callee: callee_value,
                },
            ),
            instruction(
                Some(refused),
                Type::Bool,
                Op::Unary {
                    op: UnaryOp::IsException,
                    operand: this_value,
                },
            ),
        ],
        Terminator::Branch {
            condition: refused,
            then_block: cont,
            then_args: vec![this_value],
            else_block: body,
            else_args: Vec::new(),
        },
    );
    (entry, calls)
}

/// Replaces every use of `from` with `to`.
fn rename(function: &mut Function, from: ValueId, to: ValueId) {
    for block in &mut function.blocks {
        for instruction in &mut block.instructions {
            for operand in instruction.op.operands_mut() {
                if *operand == from {
                    *operand = to;
                }
            }
            if let Some(safepoint) = &mut instruction.safepoint {
                for live in &mut safepoint.live {
                    if *live == from {
                        *live = to;
                    }
                }
            }
        }
        for operand in block.terminator.operands_mut() {
            if *operand == from {
                *operand = to;
            }
        }
    }
}

/// Reorders `function`'s blocks into reverse postorder from its entry, unreachable ones last in
/// their old order. Codegen lowers blocks in index order and reads a value's definition from the
/// block that made it, so every definition must come before its uses — true of the frontend's
/// order, and of any order where a block follows its dominators.
fn renumber(function: &mut Function) {
    let count = function.blocks.len();
    let entry = function.entry.index() as usize;
    let mut seen = vec![false; count];
    let mut post = Vec::with_capacity(count);
    let mut stack: Vec<(usize, usize)> = vec![(entry, 0)];
    seen[entry] = true;
    while let Some((block, next)) = stack.last_mut() {
        let successors = function.blocks[*block].terminator.successors();
        if let Some(successor) = successors.get(*next) {
            *next += 1;
            let successor = successor.index() as usize;
            if successor < count && !seen[successor] {
                seen[successor] = true;
                stack.push((successor, 0));
            }
        } else {
            post.push(*block);
            stack.pop();
        }
    }
    post.reverse();
    let mut order = post;
    order.extend((0..count).filter(|block| !seen[*block]));
    let mut new_index = vec![0_u32; count];
    for (position, old) in order.iter().enumerate() {
        new_index[*old] = u32::try_from(position).unwrap_or(u32::MAX);
    }
    let map = |id: BlockId| BlockId::from_index(new_index[id.index() as usize]);
    let mut old_blocks: Vec<Option<Block>> = std::mem::take(&mut function.blocks)
        .into_iter()
        .map(Some)
        .collect();
    for old in order {
        let Some(mut block) = old_blocks[old].take() else {
            continue;
        };
        match &mut block.terminator {
            Terminator::Jump { target, .. } => *target = map(*target),
            Terminator::Branch {
                then_block,
                else_block,
                ..
            } => {
                *then_block = map(*then_block);
                *else_block = map(*else_block);
            }
            Terminator::Return(_) | Terminator::Throw(_) => {}
        }
        function.blocks.push(block);
    }
    function.entry = map(function.entry);
}

/// What one closure literal is used for, after inlining.
#[derive(Default)]
struct ClosureUses {
    /// The `name-closure` stamping it, with its name and length constants.
    naming: Option<(usize, usize)>,
    /// Guards and capture reads: (block, index).
    inlined: Vec<(usize, usize)>,
    /// Calls with it as the callee and nowhere else: (block, index).
    called: Vec<(usize, usize)>,
    /// Every other use: (block, index), `usize::MAX` for a terminator.
    other: Vec<(usize, usize)>,
}

/// Closures inlining left unobserved are made only where something still needs them (D-481).
///
/// A closure literal `L` of function `F` whose uses are its `name-closure`, guards and capture
/// reads of bodies inlined from it, calls of it (the guards' slow paths), and at most one other use
/// (an argument of a slow path's call, say): each guard asks only the realm (`L` is a closure of
/// `F`), each capture read is the captured value, and `L` itself is made again, with the same
/// captures, right before each remaining use instead of where it was written. Sound because:
/// - making a closure has no effect but the object, and its captures are SSA values, unchanged;
/// - the one other use runs at most once each time `L`'s definition does (it is checked to be on
///   no cycle that avoids the definition), so whoever receives it sees one closure as before;
/// - a call of `L` cannot tell which closure of `F` it is running: `F` has no `arguments`
///   (`callee`), records no activation (`caller`), and could reach its own closure otherwise only
///   through a binding that holds it — a use of `L` this pass would have counted as "other".
fn sink_closures(
    function: &mut Function,
    functions: &[Function],
    options: Options,
    bodies: &HashSet<u32>,
) {
    // Each closure literal: value -> (block, index).
    let mut closures: HashMap<ValueId, (usize, usize)> = HashMap::new();
    for (b, block) in function.blocks.iter().enumerate() {
        for (i, instruction) in block.instructions.iter().enumerate() {
            if let (Op::Closure { .. }, Some(result)) = (&instruction.op, instruction.result) {
                closures.insert(result, (b, i));
            }
        }
    }
    if closures.is_empty() {
        return;
    }
    let mut constants: HashMap<ValueId, (usize, usize)> = HashMap::new();
    let mut uses_of: HashMap<ValueId, usize> = HashMap::new();
    for (b, block) in function.blocks.iter().enumerate() {
        for (i, instruction) in block.instructions.iter().enumerate() {
            if let (Op::Const(_), Some(result)) = (&instruction.op, instruction.result) {
                constants.insert(result, (b, i));
            }
            for operand in instruction.op.operands() {
                *uses_of.entry(operand).or_default() += 1;
            }
        }
        for operand in block.terminator.operands() {
            *uses_of.entry(operand).or_default() += 1;
        }
    }
    let mut uses: HashMap<ValueId, ClosureUses> = HashMap::new();
    for (b, block) in function.blocks.iter().enumerate() {
        for (i, instruction) in block.instructions.iter().enumerate() {
            let operands = instruction.op.operands();
            for operand in operands.iter().copied().collect::<HashSet<_>>() {
                if !closures.contains_key(&operand) {
                    continue;
                }
                let entry = uses.entry(operand).or_default();
                match &instruction.op {
                    Op::NameClosure {
                        closure,
                        name,
                        length,
                    } if *closure == operand
                        && *name != operand
                        && *length != operand
                        && entry.naming.is_none()
                        && constants.contains_key(name)
                        && constants.contains_key(length) =>
                    {
                        entry.naming = Some((b, i));
                    }
                    Op::InlineGuard {
                        callee: Some(callee),
                        receiver,
                        ..
                    } if *callee == operand && *receiver != Some(operand) => {
                        entry.inlined.push((b, i));
                    }
                    Op::ClosureCapture { .. } => entry.inlined.push((b, i)),
                    Op::Call {
                        callee,
                        this_value,
                        args,
                    } if *callee == operand
                        && *this_value != operand
                        && !args.contains(&operand) =>
                    {
                        entry.called.push((b, i));
                    }
                    _ => entry.other.push((b, i)),
                }
            }
        }
        for operand in block.terminator.operands() {
            if closures.contains_key(&operand) {
                uses.entry(operand).or_default().other.push((b, usize::MAX));
            }
        }
    }

    // The rewrites, gathered first and applied after.
    let mut guards: Vec<(usize, usize)> = Vec::new();
    let mut captures: HashMap<ValueId, ValueId> = HashMap::new();
    let mut remove: HashSet<(usize, usize)> = HashSet::new();
    // (block, index of the use, the closure instruction, the naming constants and op).
    let mut remake: Vec<(usize, usize, ValueId)> = Vec::new();
    // In program order, so the result does not depend on hashing.
    let mut ordered: Vec<(&ValueId, &(usize, usize))> = closures.iter().collect();
    ordered.sort_by_key(|(_, at)| **at);
    for (closure, (b, i)) in ordered {
        let Some(found) = uses.get(closure) else {
            continue;
        };
        // Only a closure inlining touched: its own guards or capture reads, or its slow paths.
        if found.inlined.is_empty() && found.called.is_empty() {
            continue;
        }
        let Op::Closure {
            function: id,
            captures: captured,
            ..
        } = &function.blocks[*b].instructions[*i].op
        else {
            continue;
        };
        // Guards and capture reads of a body inlined from this very closure.
        let mut own = true;
        for (ub, ui) in &found.inlined {
            match &function.blocks[*ub].instructions[*ui].op {
                Op::InlineGuard {
                    function: guarded, ..
                }
                | Op::ClosureCapture {
                    function: guarded, ..
                } if guarded == id => {}
                _ => own = false,
            }
        }
        if !own {
            continue;
        }
        for (ub, ui) in &found.inlined {
            let instruction = &function.blocks[*ub].instructions[*ui];
            match &instruction.op {
                Op::InlineGuard { .. } => guards.push((*ub, *ui)),
                Op::ClosureCapture { index, .. } => {
                    if let (Some(result), Some(value)) =
                        (instruction.result, captured.get(*index as usize))
                    {
                        captures.insert(result, *value);
                        remove.insert((*ub, *ui));
                    }
                }
                _ => {}
            }
        }
        // Can the closure itself be made later, only where it is still used?
        let Some(target) = functions.get(id.index() as usize) else {
            continue;
        };
        let unobservable = target.arguments_slot.is_none()
            && !(options.track_calls && target.legacy_reflection)
            && !bodies.contains(&id.index());
        let sinkable = found.naming.is_some_and(|(nb, ni)| {
            let Op::NameClosure { name, .. } = &function.blocks[nb].instructions[ni].op else {
                return false;
            };
            nb == *b && ni > *i && uses_of.get(name) == Some(&1)
        }) || found.naming.is_none();
        let single = match found.other.as_slice() {
            [] => true,
            [(ub, ui)] => *ui != usize::MAX && *ub != *b && !on_cycle_avoiding(function, *ub, *b),
            _ => false,
        };
        if !sinkable || !single || (!found.called.is_empty() && !unobservable) {
            continue;
        }
        remove.insert((*b, *i));
        if let Some((nb, ni)) = found.naming {
            remove.insert((nb, ni));
            if let Op::NameClosure { name, .. } = &function.blocks[nb].instructions[ni].op
                && let Some(&(cb, ci)) = constants.get(name)
            {
                remove.insert((cb, ci));
            }
        }
        for (ub, ui) in found.called.iter().chain(&found.other) {
            remake.push((*ub, *ui, *closure));
        }
    }

    // Guards on a proved closure ask only the realm.
    for (b, i) in guards {
        if let Op::InlineGuard { callee, .. } = &mut function.blocks[b].instructions[i].op {
            *callee = None;
        }
    }
    // The closure made again before each remaining use.
    let mut inserts: HashMap<(usize, usize), Vec<Instruction>> = HashMap::new();
    for (ub, ui, closure) in remake {
        let (b, i) = closures[&closure];
        let made = function.blocks[b].instructions[i].clone();
        let naming = uses
            .get(&closure)
            .and_then(|found| found.naming)
            .map(|(nb, ni)| function.blocks[nb].instructions[ni].clone());
        let fresh = function.value();
        let mut sequence = vec![Instruction {
            result: Some(fresh),
            ..made
        }];
        if let Some(Instruction {
            op: Op::NameClosure { name, length, .. },
            ..
        }) = naming
        {
            let name_op = constants
                .get(&name)
                .map(|&(cb, ci)| function.blocks[cb].instructions[ci].clone());
            let length_op = constants
                .get(&length)
                .map(|&(cb, ci)| function.blocks[cb].instructions[ci].clone());
            if let (Some(name_op), Some(length_op)) = (name_op, length_op) {
                let name_value = function.value();
                let length_value = function.value();
                sequence.push(Instruction {
                    result: Some(name_value),
                    ..name_op
                });
                sequence.push(Instruction {
                    result: Some(length_value),
                    ..length_op
                });
                sequence.push(instruction(
                    None,
                    Type::Undefined,
                    Op::NameClosure {
                        closure: fresh,
                        name: name_value,
                        length: length_value,
                    },
                ));
            }
        }
        let user = &mut function.blocks[ub].instructions[ui];
        for operand in user.op.operands_mut() {
            if *operand == closure {
                *operand = fresh;
            }
        }
        inserts.entry((ub, ui)).or_default().extend(sequence);
    }
    // Apply removals and insertions, block by block.
    for (b, block) in function.blocks.iter_mut().enumerate() {
        let old = std::mem::take(&mut block.instructions);
        for (i, instruction) in old.into_iter().enumerate() {
            if let Some(sequence) = inserts.remove(&(b, i)) {
                block.instructions.extend(sequence);
            }
            if !remove.contains(&(b, i)) {
                block.instructions.push(instruction);
            }
        }
    }
    // A capture read off a closure that was itself made from capture reads (a body inlined from
    // one inlined before it) names the value at the end of that chain.
    let mut renames: Vec<(ValueId, ValueId)> = captures
        .keys()
        .map(|&from| {
            let mut to = captures[&from];
            let mut steps = 0;
            while let Some(&next) = captures.get(&to) {
                to = next;
                steps += 1;
                if steps > captures.len() {
                    break;
                }
            }
            (from, to)
        })
        .collect();
    renames.sort_by_key(|(from, _)| from.index());
    for (from, to) in renames {
        rename(function, from, to);
    }
}

/// Whether block `start` can reach itself again without passing through `avoid`.
fn on_cycle_avoiding(function: &Function, start: usize, avoid: usize) -> bool {
    let count = function.blocks.len();
    let mut seen = vec![false; count];
    let mut stack: Vec<usize> = function.blocks[start]
        .terminator
        .successors()
        .iter()
        .map(|target| target.index() as usize)
        .collect();
    while let Some(block) = stack.pop() {
        if block >= count || block == avoid || seen[block] {
            continue;
        }
        if block == start {
            return true;
        }
        seen[block] = true;
        stack.extend(
            function.blocks[block]
                .terminator
                .successors()
                .iter()
                .map(|target| target.index() as usize),
        );
    }
    false
}

//! `crisol build` — source to a native binary.
//!
//! §M13's acceptance is that a program "compiles to a standalone binary that runs and produces
//! correct output". This is the path that claim rests on, and it has four steps that can each
//! fail differently: parse, lower, compile, link.
//!
//! # Linking needs a C entry point
//!
//! The generated object exports the program as a function; something has to call it. That
//! something is a five-line C `main`, written to a temporary file and compiled by the host's
//! `cc`, rather than a Rust one — a Rust `main` would drag in `std`'s runtime initialisation
//! and make the binary's contents depend on a Rust version rather than on what was compiled.
//!
//! It calls the runtime's `crisol_print` rather than decoding the value itself, because the
//! NaN-box layout is the runtime's business and putting a copy of it in generated C would be a
//! second place for it to drift.

use std::path::{Path, PathBuf};
use std::process::Command;

use crisol_codegen::{Backend as _, Cranelift};

/// Why a build stopped.
///
/// Each variant is a different *stage*, because "it did not build" is not an actionable
/// message — the interesting part is always which of parse, lower, compile or link gave up.
#[derive(Debug)]
pub enum BuildError {
    /// The source could not be read.
    Unreadable {
        /// Which file.
        path: PathBuf,
        /// What the filesystem said.
        message: String,
    },
    /// The source did not parse.
    Parse {
        /// What the parser said.
        messages: Vec<String>,
    },
    /// The source parsed but used something the lowering does not handle.
    ///
    /// Separate from [`BuildError::Parse`] because the fix is entirely different: a parse error
    /// is a mistake in the program, and this is a gap in the compiler.
    Unsupported {
        /// What it was.
        constructs: Vec<String>,
    },
    /// The IR was malformed, which is a bug here rather than in the program.
    Malformed {
        /// What the verifier said.
        message: String,
    },
    /// Code generation refused something.
    Codegen {
        /// What it said.
        message: String,
    },
    /// The link step failed.
    Link {
        /// What the linker said.
        message: String,
    },
    /// A module graph could not be resolved or parsed (D-294).
    Module {
        /// What went wrong.
        message: String,
    },
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable { path, message } => {
                write!(f, "cannot read {}: {message}", path.display())
            }
            Self::Parse { messages } => {
                write!(f, "the source did not parse:\n  {}", messages.join("\n  "))
            }
            Self::Unsupported { constructs } => write!(
                f,
                "the compiler does not handle these yet:\n  {}",
                constructs.join("\n  ")
            ),
            Self::Malformed { message } => {
                write!(
                    f,
                    "produced malformed IR, which is a bug in crisol: {message}"
                )
            }
            Self::Codegen { message } => write!(f, "cannot generate code: {message}"),
            Self::Link { message } => write!(f, "cannot link: {message}"),
            Self::Module { message } => write!(f, "cannot build the module graph: {message}"),
        }
    }
}

/// Compiles `source` to a native executable at `output`.
///
/// `runtime` is the static library providing the ABI the generated code calls.
///
/// # Errors
///
/// [`BuildError`], naming the stage that stopped.
pub fn build(source: &Path, output: &Path, runtime: &Path) -> Result<(), BuildError> {
    build_with(source, output, runtime, false)
}

/// [`build`] for an ECMAScript **Script** (D-446), as test262 runs its cases: a `return` outside
/// every function is the `SyntaxError` it is in the language. [`build`] keeps reading a program file
/// as a function body (as Node reads CommonJS), so a top-level `return` ends the program with its
/// value — which the acceptance tests rely on.
///
/// # Errors
///
/// [`BuildError`], naming the stage that stopped.
pub fn build_script(source: &Path, output: &Path, runtime: &Path) -> Result<(), BuildError> {
    build_mode(source, output, runtime, false, true)
}

/// [`build`], with `dynamic_code` forcing the run-time compiler in even where the program does not
/// visibly refer to `eval` or `Function` (D-382) — for code that reaches them indirectly, such as
/// `(function () {}).constructor("…")`.
///
/// # Errors
///
/// [`BuildError`], naming the stage that stopped.
pub fn build_with(
    source: &Path,
    output: &Path,
    runtime: &Path,
    dynamic_code: bool,
) -> Result<(), BuildError> {
    build_mode(source, output, runtime, dynamic_code, false)
}

fn build_mode(
    source: &Path,
    output: &Path,
    runtime: &Path,
    dynamic_code: bool,
    script: bool,
) -> Result<(), BuildError> {
    let text = std::fs::read_to_string(source).map_err(|error| BuildError::Unreadable {
        path: source.to_path_buf(),
        message: error.to_string(),
    })?;

    // **A script that calls `import()` builds through the module machinery** (D-411): every module
    // it can import is compiled in as a lazily evaluated module. Any other script lowers exactly as
    // it always has.
    let lower_text = |text: &str| {
        if crisol_frontend::uses_dynamic_import(text) {
            if script {
                crisol_frontend::refuse_top_level_return(text).map_err(|error| {
                    BuildError::Parse {
                        messages: error.errors,
                    }
                })?;
            }
            crisol_frontend::lower_script_graph(source, text)
        } else if script {
            crisol_frontend::lower_program("crisol_program", text)
        } else {
            crisol_frontend::lower("crisol_program", text)
        }
        .map_err(|error| BuildError::Parse {
            messages: error.errors,
        })
    };
    let mut lowered = lower_text(&text)?;
    // **A program that names `document` gets the DOM** (D-468): its JavaScript half is compiled in
    // ahead of the program's own code, and the runtime's native half is linked (below, through
    // the extension table). Every other program lowers exactly as before.
    if needs_dom(&lowered) {
        lowered = lower_text(&with_dom_prelude(&text))?;
    }

    // `ShadowRealm.prototype.importValue` resolves specifiers against the source's directory
    // (D-438).
    let base = source
        .canonicalize()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.display().to_string()));
    compile_and_link(&lowered, output, runtime, true, dynamic_code, base)
}

/// The names whose use gives a program the DOM (D-468). Only `document`: the interfaces (`Node`,
/// `Event`, …) are reached through it in practice, and are common enough words — a linked list's
/// `Node` class — that naming one should not link a document.
const DOM_NAMES: &[&str] = &["document"];

/// The enable function of the DOM's native half (D-468).
const DOM: &str = "crisol_enable_dom";

/// Whether a lowered program names `document` (a global read, a property read, or the name as a
/// string): only then does it get the DOM (D-468).
#[must_use]
pub fn needs_dom(lowered: &crisol_frontend::Lowered) -> bool {
    names_any(lowered, DOM_NAMES)
}

/// `text` with the DOM's JavaScript half put ahead of the program's own code, after its hashbang
/// and directive prologue so a `"use strict"` keeps applying to the program (D-468). The leading
/// `;` ends a directive written without one, which the prelude's opening parenthesis would
/// otherwise call.
#[must_use]
pub fn with_dom_prelude(text: &str) -> String {
    let at = crisol_frontend::directive_prologue_end(text).min(text.len());
    let at = if text.is_char_boundary(at) { at } else { 0 };
    let mut out = String::with_capacity(text.len() + crisol_dom::PRELUDE.len() + 4);
    out.push_str(&text[..at]);
    out.push_str(";\n");
    out.push_str(crisol_dom::PRELUDE);
    out.push('\n');
    out.push_str(&text[at..]);
    out
}

/// Compiles an ES module and everything it statically imports to a native executable at `output`
/// (D-294). The whole graph lowers to one program — a driver that runs each module in dependency
/// order — so code generation and linking are exactly the single-file path's.
///
/// # Errors
///
/// [`BuildError`], naming the stage that stopped.
pub fn build_modules(entry: &Path, output: &Path, runtime: &Path) -> Result<(), BuildError> {
    let lowered = crisol_frontend::lower_modules(entry).map_err(|error| BuildError::Module {
        message: error.to_string(),
    })?;
    // A module program has no completion value — the driver returns `undefined` — so the entry does not
    // print its result, only drains the microtask queue (an async module settles there).
    let base = entry
        .canonicalize()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.display().to_string()));
    compile_and_link(&lowered, output, runtime, false, false, base)
}

/// Whether a lowered program can reach the run-time compiler: it reads the global `eval` or
/// `Function`, or a property of that name (`globalThis.eval`, `window.Function`) — or a realm's
/// `evalScript` (`$262.createRealm().evalScript(…)`, D-400), which is that realm's `eval`.
/// Reading the IR rather than the text means a local binding that shadows either name is
/// correctly not counted.
/// A `constructor` read off a generator or async function counts too (D-401). Other indirect routes
/// (`(function () {}).constructor`, a computed key) are invisible here, which is what
/// `--dynamic-code` is for.
#[must_use]
pub fn needs_dynamic_code(lowered: &crisol_frontend::Lowered) -> bool {
    reaches_a_function_kind_constructor(lowered)
        || reads_dynamic_globals(lowered)
        || starts_agents(lowered)
        || needs_shadow_realm(lowered)
}

/// The built-ins linked only into a program that names them (D-433): each one's enable function in
/// the runtime, and the names whose use — a global read, a property read, or the name as a string
/// (`Reflect.get(globalThis, "ShadowRealm")`, a descriptor read by name) — links it. A program that
/// can compile code at run time gets all of them, since that code may name anything.
const EXTENSIONS: &[(&str, &[&str])] = &[
    ("crisol_enable_shadow_realm", &["ShadowRealm"]),
    (
        "crisol_enable_legacy_regexp",
        &[
            // `"$" + i` reaches `RegExp.$1`–`$9` by computed name.
            "$",
            "$1",
            "$2",
            "$3",
            "$4",
            "$5",
            "$6",
            "$7",
            "$8",
            "$9",
            "input",
            "$_",
            "lastMatch",
            "$&",
            "lastParen",
            "$+",
            "leftContext",
            "$`",
            "rightContext",
            "$'",
            "compile",
        ],
    ),
    ("crisol_enable_sum_precise", &["sumPrecise"]),
    (
        "crisol_enable_weak_collections",
        &["WeakMap", "WeakSet", "WeakRef", "FinalizationRegistry"],
    ),
    (
        "crisol_enable_abstract_module_source",
        &["AbstractModuleSource"],
    ),
    ("crisol_enable_host_gc", &["gc"]),
    // The pattern rewrite for lone surrogates and braced escapes (D-437): anything that can build a
    // regular expression from a string — and every regular-expression literal, below.
    (
        REGEXP_REWRITE,
        &["RegExp", "match", "matchAll", "search", "compile"],
    ),
    // D-439. `JSON`'s methods are reached through `JSON` (the object is always there), so either
    // that name or a method's links them; `bind` and `Function.prototype[Symbol.hasInstance]` by
    // their names. Each is also reachable by listing the keys of the object it lives on, so these
    // three are linked as well when the program can list own keys ([`LISTS_OWN_KEYS`]).
    (
        JSON_METHODS,
        &["JSON", "parse", "stringify", "rawJSON", "isRawJSON"],
    ),
    (FUNCTION_BIND, &["bind"]),
    (HAS_INSTANCE, &["hasInstance"]),
    // `Date.parse`'s browser heuristics (D-451): a date is built from a string through `Date`.
    ("crisol_enable_date_heuristics", &["Date"]),
    // The timers and `queueMicrotask` (D-461); with them the entry point runs the event loop. The
    // animation frame globals run in that loop, so naming one links it too (D-465), as does the
    // DOM, whose mutations are rendered in frames (D-468).
    (
        TIMERS,
        &[
            "setTimeout",
            "setInterval",
            "clearTimeout",
            "clearInterval",
            "queueMicrotask",
            "requestAnimationFrame",
            "cancelAnimationFrame",
            "document",
        ],
    ),
    // `requestAnimationFrame` and `cancelAnimationFrame` (D-465), on the 60 Hz clock of a program
    // with no window. Its own slot, so a program with only timers links none of it. The DOM renders
    // in its frames (D-468).
    (
        "crisol_enable_animation_frames",
        &["requestAnimationFrame", "cancelAnimationFrame", "document"],
    ),
    // The DOM's native half (D-468): the document tree, its frame render, the host's event seam.
    (DOM, DOM_NAMES),
];

/// The enable function of the timers and `queueMicrotask` (D-461).
const TIMERS: &str = "crisol_enable_timers";

/// The enable function of `JSON`'s methods (D-439).
const JSON_METHODS: &str = "crisol_enable_json";
/// The enable function of `Function.prototype.bind` (D-439).
const FUNCTION_BIND: &str = "crisol_enable_function_bind";
/// The enable function of `Function.prototype[Symbol.hasInstance]` (D-439).
const HAS_INSTANCE: &str = "crisol_enable_has_instance";

/// The reflection that lists an object's own keys — non-enumerable ones included — and so can hand
/// a program a built-in method's name without the program spelling it (D-439). `Object.keys`,
/// `for-in`, spread and `Object.assign` see only enumerable properties, which no built-in method
/// is, so they do not count.
const LISTS_OWN_KEYS: &[&str] = &[
    "getOwnPropertyNames",
    "getOwnPropertySymbols",
    "getOwnPropertyDescriptors",
    "ownKeys",
];

/// The enable function of the RegExp pattern rewrite, also needed by any program with a
/// regular-expression literal.
const REGEXP_REWRITE: &str = "crisol_enable_regexp_rewrite";

/// Whether a lowered program names any of `names`: reads a global or a property of that name, or
/// holds the name as a string.
fn names_any(lowered: &crisol_frontend::Lowered, names: &[&str]) -> bool {
    use crisol_ir::Op;
    lowered.functions.iter().any(|function| {
        function.blocks.iter().any(|block| {
            block
                .instructions
                .iter()
                .any(|instruction| match &instruction.op {
                    Op::GlobalLoad { name } | Op::GlobalLoadOptional { name } => {
                        names.contains(&name.as_str())
                    }
                    Op::PropertyLoad { key, .. } => names.contains(&key.as_str()),
                    Op::Const(crisol_ir::Constant::String(text)) => names.contains(&text.as_str()),
                    // A string in a constant array's table is held as a string too (D-449).
                    Op::CreateConstantArray { elements } => {
                        let mut found = false;
                        crisol_ir::TableElement::strings(elements, &mut |text| {
                            found |= names.contains(&text);
                        });
                        found
                    }
                    _ => false,
                })
        })
    })
}

/// The enable function of `f.caller`/`f.arguments` (D-450).
const CALL_REFLECTION: &str = "crisol_enable_call_reflection";

/// Whether a lowered program can read `caller` or `arguments` off a function (D-450): it reads a
/// property by either name, or holds either as a string (`Reflect.get(f, "caller")`, a computed
/// key). A program that can compile code at run time also counts when one of its strings merely
/// *contains* `caller` or `.arguments` — the text it hands `eval` or `Function` is usually such a
/// string. Only such a program has its sloppy functions record their activations; every other one
/// compiles exactly as before and links none of it.
#[must_use]
pub fn needs_call_tracking(lowered: &crisol_frontend::Lowered, dynamic_code: bool) -> bool {
    use crisol_ir::Op;
    names_any(lowered, &["caller", "arguments"])
        || (dynamic_code
            && lowered.functions.iter().any(|function| {
                function.blocks.iter().any(|block| {
                    block.instructions.iter().any(|instruction| {
                        matches!(&instruction.op, Op::Const(crisol_ir::Constant::String(text))
                            if text.contains("caller") || text.contains(".arguments"))
                    })
                })
            }))
}

/// The enable functions of the link-on-use built-ins a lowered program needs (D-433).
#[must_use]
pub fn needed_extensions(
    lowered: &crisol_frontend::Lowered,
    dynamic_code: bool,
) -> Vec<&'static str> {
    let lists_own_keys = names_any(lowered, LISTS_OWN_KEYS);
    EXTENSIONS
        .iter()
        .filter(|(enable, names)| {
            // Not the DOM: code compiled at run time never gets its JavaScript half (D-468).
            (dynamic_code && *enable != DOM)
                || names_any(lowered, names)
                || (*enable == REGEXP_REWRITE && has_regexp_literal(lowered))
                || (lists_own_keys && [JSON_METHODS, FUNCTION_BIND, HAS_INSTANCE].contains(enable))
        })
        .map(|(enable, _)| *enable)
        .collect()
}

/// Whether a lowered program evaluates a regular-expression literal.
fn has_regexp_literal(lowered: &crisol_frontend::Lowered) -> bool {
    lowered.functions.iter().any(|function| {
        function.blocks.iter().any(|block| {
            block
                .instructions
                .iter()
                .any(|instruction| matches!(instruction.op, crisol_ir::Op::CreateRegExp { .. }))
        })
    })
}

/// Whether a lowered program can reach `ShadowRealm` (D-433). Only then does the entry point install
/// it — with the realm machinery and the run-time compiler its `evaluate` runs on — so every other
/// program dead-strips all three.
#[must_use]
pub fn needs_shadow_realm(lowered: &crisol_frontend::Lowered) -> bool {
    names_any(lowered, &["ShadowRealm"])
}

/// Whether the program reads `start` off something it read as `agent` — `$262.agent.start(source)`,
/// which compiles `source` at run time in a new agent (D-422).
fn starts_agents(lowered: &crisol_frontend::Lowered) -> bool {
    use crisol_ir::Op;
    lowered.functions.iter().any(|function| {
        let instructions = || function.blocks.iter().flat_map(|block| &block.instructions);
        let agents: std::collections::HashSet<_> = instructions()
            .filter(|instruction| {
                matches!(&instruction.op, Op::PropertyLoad { key, .. } if key.as_str() == "agent")
            })
            .filter_map(|instruction| instruction.result)
            .collect();
        !agents.is_empty()
            && instructions().any(|instruction| {
                matches!(&instruction.op, Op::PropertyLoad { object, key }
                    if key.as_str() == "start" && agents.contains(object))
            })
    })
}

/// Whether the program reads `constructor` off a function, or off what a call given one answered —
/// `(function* () {}).constructor` and `Object.getPrototypeOf(async function () {}).constructor` are
/// `%GeneratorFunction%` and its siblings, and a plain function's is `Function`; all compile source
/// text (D-401). Only that shape counts: a `constructor` read anywhere else links nothing.
///
/// **A function is followed through the bindings that hold it** (D-448): `async function f() {}
/// … Object.getPrototypeOf(f).constructor` reads it back from a slot, a captured slot or a shared
/// variable's cell, and `o.m = function* () {}; o.m.constructor` from a property. A slot is unified
/// with every slot it is copied to — a closure's capture with the slot it fills in the callee — and a
/// cell's contents count as its slot's, so the walk is a small fixpoint over the whole program. A
/// property counts by name alone, over-approximating, which can only link the compiler into a program
/// that might need it.
fn reaches_a_function_kind_constructor(lowered: &crisol_frontend::Lowered) -> bool {
    use crisol_ir::{Op, ValueId};
    use std::collections::{HashMap, HashSet};

    let functions = &lowered.functions;
    fn instructions(
        function: &crisol_ir::Function,
    ) -> impl Iterator<Item = &crisol_ir::Instruction> {
        function.blocks.iter().flat_map(|block| &block.instructions)
    }
    // What each value is a plain `Load` of, per function.
    let loads: Vec<HashMap<ValueId, u32>> = functions
        .iter()
        .map(|function| {
            instructions(function)
                .filter_map(|instruction| match (&instruction.op, instruction.result) {
                    (Op::Load { slot }, Some(result)) => Some((result, *slot)),
                    _ => None,
                })
                .collect()
        })
        .collect();
    let mut slots = SlotClasses::default();
    for (index, function) in functions.iter().enumerate() {
        for instruction in instructions(function) {
            match &instruction.op {
                Op::Store { slot, value } => {
                    if let Some(source) = loads[index].get(value) {
                        slots.union((index, *slot), (index, *source));
                    }
                }
                Op::Closure {
                    function: callee,
                    captures,
                    ..
                } => {
                    let callee = callee.index() as usize;
                    for (position, value) in captures.iter().enumerate() {
                        if let (Some(source), Some(slot)) = (
                            loads[index].get(value),
                            functions
                                .get(callee)
                                .and_then(|function| function.captures.get(position)),
                        ) {
                            slots.union((callee, *slot), (index, *source));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut held_slots: HashSet<(usize, u32)> = HashSet::new();
    let mut held_keys: HashSet<String> = HashSet::new();
    let mut held_globals: HashSet<String> = HashSet::new();
    let mut kinded: Vec<HashSet<ValueId>> = vec![HashSet::new(); functions.len()];
    loop {
        let mut changed = false;
        for (index, function) in functions.iter().enumerate() {
            for instruction in instructions(function) {
                let set = &mut kinded[index];
                let holds_slot = |slots: &mut SlotClasses, held: &HashSet<(usize, u32)>, slot| {
                    held.contains(&slots.find((index, slot)))
                };
                let hit = match &instruction.op {
                    // Any function's `constructor` — its own, or its prototype's — is `Function`
                    // itself: `new (Object.getPrototypeOf(() => {}).constructor)()` compiles source.
                    Op::Closure { .. } => true,
                    Op::FunctionKind { closure, .. } => {
                        changed |= set.insert(*closure);
                        false
                    }
                    Op::Call { args, .. } => args.iter().any(|arg| set.contains(arg)),
                    Op::Load { slot } => holds_slot(&mut slots, &held_slots, *slot),
                    Op::Store { slot, value } => {
                        if set.contains(value) {
                            changed |= held_slots.insert(slots.find((index, *slot)));
                        }
                        false
                    }
                    // A cell's contents count as its slot's.
                    Op::CellLoad { cell } => loads[index]
                        .get(cell)
                        .is_some_and(|slot| holds_slot(&mut slots, &held_slots, *slot)),
                    Op::CellStore { cell, value } => {
                        if set.contains(value)
                            && let Some(slot) = loads[index].get(cell)
                        {
                            changed |= held_slots.insert(slots.find((index, *slot)));
                        }
                        false
                    }
                    Op::PropertyLoad { key, .. } => held_keys.contains(key.as_str()),
                    Op::PropertyStore { key, value, .. }
                    | Op::PropertyDefine { key, value, .. } => {
                        if set.contains(value) {
                            changed |= held_keys.insert(key.as_str().to_owned());
                        }
                        false
                    }
                    Op::GlobalLoad { name } | Op::GlobalLoadOptional { name } => {
                        held_globals.contains(name.as_str())
                    }
                    Op::GlobalStore { name, value, .. } => {
                        if set.contains(value) {
                            changed |= held_globals.insert(name.as_str().to_owned());
                        }
                        false
                    }
                    Op::BindGlobal {
                        name,
                        function: true,
                        ..
                    } => {
                        changed |= held_globals.insert(name.as_str().to_owned());
                        false
                    }
                    _ => false,
                };
                if hit && let Some(result) = instruction.result {
                    changed |= set.insert(result);
                }
            }
        }
        if !changed {
            break;
        }
    }
    functions.iter().enumerate().any(|(index, function)| {
        instructions(function).any(|instruction| {
            matches!(&instruction.op, Op::PropertyLoad { object, key }
                if key.as_str() == "constructor" && kinded[index].contains(object))
        })
    })
}

/// Union-find over `(function, slot)`: a slot and every slot a copy of it reaches (D-448).
#[derive(Default)]
struct SlotClasses(std::collections::HashMap<(usize, u32), (usize, u32)>);

impl SlotClasses {
    fn find(&mut self, node: (usize, u32)) -> (usize, u32) {
        let mut root = node;
        while let Some(&up) = self.0.get(&root) {
            if up == root {
                break;
            }
            root = up;
        }
        if root != node {
            self.0.insert(node, root);
        }
        root
    }

    fn union(&mut self, a: (usize, u32), b: (usize, u32)) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0.insert(a, b);
        }
    }
}

/// Whether the program can hand source text to the global `eval`/`Function` (D-382/D-383).
fn reads_dynamic_globals(lowered: &crisol_frontend::Lowered) -> bool {
    use crisol_ir::{BinaryOp, Op};
    let dynamic = |name: &str| matches!(name, "eval" | "Function" | "evalScript");
    lowered.functions.iter().any(|function| {
        // The values in this function that *are* the global `eval`/`Function`.
        let mut held = std::collections::HashSet::new();
        for block in &function.blocks {
            for instruction in &block.instructions {
                match &instruction.op {
                    Op::GlobalLoad { name } | Op::GlobalLoadOptional { name }
                        if dynamic(name.as_str()) =>
                    {
                        if let Some(result) = instruction.result {
                            held.insert(result);
                        }
                    }
                    // `globalThis.eval`, `window.Function`: the value is reached by name.
                    Op::PropertyLoad { key, .. } if dynamic(key.as_str()) => return true,
                    // A direct `eval` of computed text compiles it at run time (D-437).
                    Op::PrecompiledDynamic { kind: 3.., .. } => return true,
                    _ => {}
                }
            }
        }
        if held.is_empty() {
            return false;
        }
        // **Only a use that can lead to a call counts.** Reading a property of it
        // (`Function.prototype.call`), `x instanceof Function`, `typeof eval` or comparing it cannot
        // compile anything; storing it, passing it, returning it or calling it can (D-383).
        let harmless = |op: &Op, value: crisol_ir::ValueId| match op {
            Op::PropertyLoad { object, .. } => *object == value,
            Op::Binary {
                op: BinaryOp::InstanceOf,
                right,
                ..
            } => *right == value,
            Op::Unary { .. } | Op::Compare { .. } => true,
            _ => false,
        };
        // The unwind block of each `propagate` check on a held value: its `return` hands back the
        // exception sentinel the load produced, not the function.
        let mut checks = std::collections::HashSet::new();
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let Op::Unary {
                    op: crisol_ir::UnaryOp::IsException,
                    operand,
                } = &instruction.op
                    && held.contains(operand)
                    && let Some(result) = instruction.result
                {
                    checks.insert(result);
                }
            }
        }
        let mut unwinding = std::collections::HashSet::new();
        for block in &function.blocks {
            if let crisol_ir::Terminator::Branch {
                condition,
                then_block,
                ..
            } = &block.terminator
                && checks.contains(condition)
            {
                unwinding.insert(then_block.index());
            }
        }
        function.blocks.iter().enumerate().any(|(index, block)| {
            let unwind = u32::try_from(index).is_ok_and(|index| unwinding.contains(&index));
            block.instructions.iter().any(|instruction| {
                instruction
                    .op
                    .operands()
                    .into_iter()
                    .any(|operand| held.contains(&operand) && !harmless(&instruction.op, operand))
            }) || (!unwind
                && block
                    .terminator
                    .operands()
                    .into_iter()
                    .any(|operand| held.contains(&operand)))
        })
    })
}

/// Whether a lowered program can make a realm: it reads a property named `createRealm`
/// (`$262.createRealm()`). Only then does the entry point install the realm machinery (D-400), so
/// every other program leaves it to dead stripping. A program that can compile source at run time
/// gets it too, since that source may name `createRealm` where this cannot see it.
#[must_use]
pub fn needs_realms(lowered: &crisol_frontend::Lowered) -> bool {
    use crisol_ir::Op;
    lowered.functions.iter().any(|function| {
        function.blocks.iter().any(|block| {
            block.instructions.iter().any(|instruction| {
                matches!(
                    &instruction.op,
                    Op::PropertyLoad { key, .. } if key.as_str() == "createRealm"
                )
            })
        })
    })
}

/// The names whose use links `Intl` in (D-426): the global itself, and the methods whose answer
/// depends on locale data — `toLocaleString` and its date/time siblings, `localeCompare`, and the
/// locale-sensitive case mappings.
const INTL_NAMES: &[&str] = &[
    "Intl",
    "toLocaleString",
    "toLocaleDateString",
    "toLocaleTimeString",
    "localeCompare",
    "toLocaleUpperCase",
    "toLocaleLowerCase",
];

/// Whether a lowered program can reach `Intl` or a locale-sensitive method: it reads the global
/// `Intl`, or a property of one of the locale-sensitive names. Only then does the entry point install `Intl`
/// (D-426), so every other program leaves ICU4X and its data to dead stripping. A program that can
/// compile source at run time gets it too, since that source may name it where this cannot see.
#[must_use]
pub fn needs_intl(lowered: &crisol_frontend::Lowered) -> bool {
    use crisol_ir::Op;
    lowered.functions.iter().any(|function| {
        function.blocks.iter().any(|block| {
            block
                .instructions
                .iter()
                .any(|instruction| match &instruction.op {
                    Op::GlobalLoad { name } | Op::GlobalLoadOptional { name } => {
                        name.as_str() == "Intl"
                    }
                    Op::PropertyLoad { key, .. } => INTL_NAMES.contains(&key.as_str()),
                    _ => false,
                })
        })
    })
}

/// Whether a lowered program can reach `Temporal` (D-425): it reads the global `Temporal`, or a
/// property of that name (`globalThis.Temporal`). Only then does the entry point install it, so
/// every other program leaves `temporal_rs` and its data to dead stripping. A program that can
/// compile source at run time gets it too, since that source may name `Temporal` where this cannot
/// see it.
#[must_use]
pub fn needs_temporal(lowered: &crisol_frontend::Lowered) -> bool {
    use crisol_ir::Op;
    lowered.functions.iter().any(|function| {
        function.blocks.iter().any(|block| {
            block
                .instructions
                .iter()
                .any(|instruction| match &instruction.op {
                    Op::GlobalLoad { name } | Op::GlobalLoadOptional { name } => {
                        name.as_str() == "Temporal"
                    }
                    // `Date.prototype.toTemporalInstant` answers a `Temporal.Instant`.
                    Op::PropertyLoad { key, .. } => {
                        matches!(key.as_str(), "Temporal" | "toTemporalInstant")
                    }
                    _ => false,
                })
        })
    })
}

/// Verifies, generates code for, and links a lowered program — shared by the single-file and module
/// paths, which differ only in how they produce the [`crisol_frontend::Lowered`] and whether the
/// entry prints the program's result (a script's last value; a module has none).
/// `base` is the program's source directory, for `ShadowRealm.prototype.importValue` (D-438).
fn compile_and_link(
    lowered: &crisol_frontend::Lowered,
    output: &Path,
    runtime: &Path,
    print_result: bool,
    dynamic_code: bool,
    base: Option<String>,
) -> Result<(), BuildError> {
    let dynamic_code = dynamic_code || needs_dynamic_code(lowered);
    if !lowered.is_faithful() {
        // Refused rather than compiled, because a program that silently omits what the
        // compiler did not understand is worse than one that does not build (D-59).
        return Err(BuildError::Unsupported {
            constructs: lowered
                .unsupported
                .iter()
                .map(|note| format!("{} (byte {})", note.what, note.at))
                .collect(),
        });
    }

    crisol_ir::verify_module(&lowered.functions).map_err(|errors| BuildError::Malformed {
        message: errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; "),
    })?;

    let mut backend = Cranelift::new(host_triple()).map_err(|error| BuildError::Codegen {
        message: error.to_string(),
    })?;
    // `f.caller`/`f.arguments` of an active call (D-450): only a program that can read them
    // compiles its sloppy functions to record their activations.
    let track_calls = needs_call_tracking(lowered, dynamic_code);
    backend.set_call_tracking(track_calls);
    // The typer (D-475) and interprocedural specialisation (D-479) work on copies: the build's
    // other questions read the IR as lowered.
    let options = crisol_opt::Options { track_calls };
    // Small known callees are inlined first (D-481), and the result typed and specialised.
    // `CRISOL_INLINE=0` builds without inlining, for measuring what it is worth.
    let inlined = if std::env::var_os("CRISOL_INLINE").is_some_and(|value| value == "0") {
        lowered.functions.clone()
    } else {
        crisol_opt::inline_program(&lowered.functions, options)
    };
    let program = crisol_opt::optimize_program(&inlined, options);
    if std::env::var_os("CRISOL_DUMP_IR").is_some() {
        for (function, _) in &program.generic {
            eprintln!("{function}");
        }
    }
    let codegen = |name: &str, error: crisol_codegen::CodegenError| BuildError::Codegen {
        message: format!("{name}: {error}"),
    };
    let mut special: Vec<&crisol_opt::Special> = program.special.values().collect();
    special.sort_by_key(|entry| entry.function.id.index());
    for entry in &special {
        backend
            .declare_specialised(&entry.function, &entry.params)
            .map_err(|error| codegen(&entry.function.name, error))?;
    }
    for (function, facts) in &program.generic {
        backend
            .compile_with_facts(function, Some(facts))
            .map_err(|error| codegen(&function.name, error))?;
    }
    for entry in special {
        backend
            .compile_specialised(&entry.function, &entry.facts)
            .map_err(|error| codegen(&entry.function.name, error))?;
    }
    let object = backend.finish().map_err(|error| BuildError::Codegen {
        message: error.to_string(),
    })?;

    let realms = dynamic_code || needs_realms(lowered);
    let intl = dynamic_code || needs_intl(lowered);
    let temporal = dynamic_code || needs_temporal(lowered);
    let mut extensions = needed_extensions(lowered, dynamic_code);
    if track_calls {
        extensions.push(CALL_REFLECTION);
    }
    // **The source table only when the program wrote a function** (D-431): every function the
    // program creates can reach `Function.prototype.toString` (any string conversion of it does),
    // so no narrower rule is sound — but a program with none, a hello world, links no table.
    let sources = lowered
        .functions
        .iter()
        .any(|function| function.source.is_some());
    let entry = Entry {
        print_result,
        dynamic_code,
        sources,
        realms,
        intl,
        temporal,
        // Only a program that can reach `ShadowRealm` registers its source directory (D-438).
        module_base: base.filter(|_| extensions.contains(&"crisol_enable_shadow_realm")),
        event_loop: extensions.contains(&TIMERS),
        extensions,
        async_entry: lowered.async_entry,
    };
    link(&object, output, runtime, &entry)
}

/// What the C entry point does besides running the program.
struct Entry {
    /// Print the program's result (a script's).
    print_result: bool,
    /// Install the run-time compiler (D-382).
    dynamic_code: bool,
    /// Register the function source table (D-431): the program wrote at least one function.
    sources: bool,
    /// Install the realm machinery (D-400).
    realms: bool,
    /// Install `Intl` (D-426).
    intl: bool,
    /// Install `Temporal` (D-425).
    temporal: bool,
    /// The enable functions of the link-on-use built-ins to call (D-433).
    extensions: Vec<&'static str>,
    /// The program's source directory, for `ShadowRealm.prototype.importValue` (D-438).
    module_base: Option<String>,
    /// Run the event loop rather than only the microtasks: the program can set a timer (D-461).
    event_loop: bool,
    /// The result may be the promise of an entry module that awaits at top level (D-411): once the
    /// microtask queue is drained, a rejection of it is an uncaught error.
    async_entry: bool,
}

/// The triple this build is running on.
const fn host_triple() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-pc-windows-msvc"
    }
}

/// Links the object, a C entry point and the runtime into an executable.
/// The stack the program's thread is made with (D-435): eight times a usual main thread's, and
/// as deep as an agent's.
const PROGRAM_STACK: usize = 64 << 20;

fn link(object: &[u8], output: &Path, runtime: &Path, entry: &Entry) -> Result<(), BuildError> {
    let Entry {
        print_result,
        dynamic_code,
        sources,
        realms,
        intl,
        temporal,
        ref extensions,
        ref module_base,
        event_loop,
        async_entry,
    } = *entry;
    let directory = output.parent().unwrap_or(Path::new(".")).to_path_buf();
    let object_path = directory.join("crisol-program.o");
    let entry_path = directory.join("crisol-entry.c");

    std::fs::write(&object_path, object).map_err(|error| BuildError::Link {
        message: format!("cannot write the object file: {error}"),
    })?;
    std::fs::write(
        &entry_path,
        // The program hands its stack map table to the runtime before running anything. The
        // runtime cannot look the symbol up itself: an `extern` reference in `crisol-abi`
        // would make that crate fail to link anywhere the symbol does not exist, including
        // its own tests.
        //
        // Element 0 is the row count and the rows begin at element 1 — the layout the backend
        // writes (D-90). Registering *before* `crisol_program` runs is the whole point: a
        // collection can happen on the first allocation.
        format!(
            // `crisol_program` takes the five operands every compiled function takes
            // (closure, this, new.target, argc, argv), because a call site cannot know which
            // function it is reaching. The program itself is called with none: no closure, no
            // `this` yet, no `new.target`, no arguments.
            //
            // `argv` still points at a real slot. A parameter is read under a select rather
            // than a branch, so the load happens even for an argument that was not passed and
            // has to be in bounds — `ARGV_MIN_SLOTS` is that guarantee, and this honours it.
            //
            // The `undefined` bit pattern is interpolated from the Rust constant rather than
            // written out here, so the NaN-box layout stays in one place.
            //
            // **The result goes into the drain and comes back out.** It lives in a C local,
            // which no stack map describes, and draining the microtask queue allocates — so
            // a collection there freed the very value about to be printed. Handing it to the
            // runtime is how it gets rooted for the one call that can collect after the
            // program has returned.
            "extern unsigned long long crisol_stack_maps[];\n\
             extern unsigned long long crisol_functions[];\n\
             extern void crisol_register_functions(const void *table, unsigned long long count);\n\
             extern void crisol_register_stack_maps(const void *rows, unsigned long long count);\n\
             extern unsigned long long crisol_program(unsigned long long closure,\n\
                 unsigned long long this_value, unsigned long long new_target,\n\
                 unsigned long long argc, unsigned long long *argv);\n\
             extern void crisol_print(unsigned long long);\n\
             extern void crisol_report_uncaught(void);\n\
             extern unsigned long long crisol_global_object(void);\n\
             extern unsigned long long {drain}(unsigned long long keep);\n\
             {dynamic_decl}\
             {sources_decl}\
             {settle_decl}\
             {realms_decl}\
             {intl_decl}\
             {temporal_decl}\
             {shadow_decl}\
             static int crisol_main(void) {{\n\
                 unsigned long long argv[{slots}] = {{ {undefined}ULL }};\n\
                 {intl_call}\
                 {temporal_call}\
                 {shadow_call}\
                 crisol_register_stack_maps(&crisol_stack_maps[1], crisol_stack_maps[0]);\n\
                 crisol_register_functions(&crisol_functions[1], crisol_functions[0]);\n\
                 {sources_call}\
                 {dynamic_call}\
                 {realms_call}\
                 unsigned long long result =\n\
                     crisol_program(0ULL, crisol_global_object(), {undefined}ULL, 0ULL, argv);\n\
                 result = {drain}(result);\n\
                 {settle_call}\
                 if (result == {exception}ULL) {{\n\
                     crisol_report_uncaught();\n\
                     return 1;\n\
                 }}\n\
                 {print}\
                 return 0;\n\
             }}\n\
             #ifdef _WIN32\n\
             int main(void) {{ return crisol_main(); }}\n\
             #else\n\
             #include <pthread.h>\n\
             static void *crisol_thread(void *status) {{\n\
                 *(int *)status = crisol_main();\n\
                 return 0;\n\
             }}\n\
             int main(void) {{\n\
                 int status = 1;\n\
                 pthread_attr_t attributes;\n\
                 pthread_t thread;\n\
                 if (pthread_attr_init(&attributes) == 0\n\
                     && pthread_attr_setstacksize(&attributes, {stack}ULL) == 0\n\
                     && pthread_create(&thread, &attributes, crisol_thread, &status) == 0) {{\n\
                     pthread_join(thread, 0);\n\
                     return status;\n\
                 }}\n\
                 return crisol_main();\n\
             }}\n\
             #endif\n",
            // **The program runs on a thread of its own, with a 64 MiB stack** (D-435): reserved, not
            // committed, so it costs address space rather than memory. A process's main thread gets
            // what the shell's limit says — 8 MiB, usually — and once deep recursion became a
            // catchable `RangeError` at a limit just above the stack's end, whatever that limit
            // left was all a program could recurse. Agents' threads are as deep (`AGENT_STACK`). If
            // the thread cannot be made the program runs on the main thread, as it always did.
            stack = PROGRAM_STACK,
            undefined = crisol_value::Value::UNDEFINED.to_bits(),
            slots = crisol_codegen::ARGV_MIN_SLOTS,
            // **The run-time compiler is referenced only from here, and only when needed** (D-382):
            // without this call nothing reaches it and dead stripping removes it from the binary.
            dynamic_decl = if dynamic_code {
                "extern void crisol_enable_dynamic_code(void);\n"
            } else {
                ""
            },
            sources_decl = if sources {
                "extern unsigned long long crisol_function_sources[];\n\
                 extern void crisol_register_function_sources(const void *table);\n"
            } else {
                ""
            },
            sources_call = if sources {
                "crisol_register_function_sources(crisol_function_sources);\n                 "
            } else {
                ""
            },
            dynamic_call = if dynamic_code {
                "crisol_enable_dynamic_code();\n                 "
            } else {
                ""
            },
            // **The realm machinery likewise** (D-400): installed only for a program that can
            // make a realm, and otherwise unreferenced and stripped.
            realms_decl = if realms {
                "extern void crisol_enable_realms(void);\n"
            } else {
                ""
            },
            realms_call = if realms {
                "crisol_enable_realms();\n                 "
            } else {
                ""
            },
            // **`Intl` likewise** (D-426), and first: the realm is built on first use of the
            // runtime, and it builds `Intl` only if this has run by then.
            intl_decl = if intl {
                "extern void crisol_enable_intl(void);\n"
            } else {
                ""
            },
            intl_call = if intl {
                "crisol_enable_intl();\n                 "
            } else {
                ""
            },
            // **`Temporal` likewise** (D-425): installed before anything builds the runtime, so
            // the realm's global object is made with it — and only for a program that can reach it.
            temporal_decl = if temporal {
                "extern void crisol_enable_temporal(void);\n"
            } else {
                ""
            },
            temporal_call = if temporal {
                "crisol_enable_temporal();\n                 "
            } else {
                ""
            },
            // **The link-on-use built-ins likewise** (D-433): before the runtime is built, so every
            // realm is made with them.
            shadow_decl = extensions
                .iter()
                .map(|enable| format!("extern void {enable}(void);\n"))
                .chain(module_base.iter().map(|_| {
                    "extern void crisol_shadow_realm_module_base(const char *path, \
                     unsigned long long length);\n"
                        .to_owned()
                }))
                .collect::<String>(),
            shadow_call = extensions
                .iter()
                .map(|enable| format!("{enable}();\n                 "))
                .chain(module_base.iter().map(|base| {
                    let escaped: String =
                        base.bytes().map(|byte| format!("\\x{byte:02x}")).collect();
                    format!(
                        "crisol_shadow_realm_module_base(\"{escaped}\", {}ULL);\n                 ",
                        base.len()
                    )
                }))
                .collect::<String>(),
            // **An entry module that awaited reports its rejection** (D-411): referenced only by a
            // program whose startup graph awaits at top level.
            settle_decl = if async_entry {
                "extern unsigned long long crisol_entry_settled(unsigned long long result);\n"
            } else {
                ""
            },
            settle_call = if async_entry {
                "result = crisol_entry_settled(result);\n                 "
            } else {
                ""
            },
            exception = crisol_value::Value::EXCEPTION.to_bits(),
            // **A program that can set a timer runs the event loop** (D-461): the microtasks, then
            // every timer as it comes due. Every other one only drains, and links none of the loop.
            drain = if event_loop {
                "crisol_run_event_loop"
            } else {
                "crisol_run_microtasks"
            },
            // A script prints its completion value; a module has none (its driver returns `undefined`),
            // so it only drains and checks for an uncaught throw (D-294).
            print = if print_result {
                "crisol_print(result);\n                 "
            } else {
                ""
            },
        ),
    )
    .map_err(|error| BuildError::Link {
        message: format!("cannot write the entry point: {error}"),
    })?;

    let compiler = std::env::var("CC").unwrap_or_else(|_| "cc".to_owned());
    let mut command = Command::new(&compiler);
    command
        .arg(&entry_path)
        .arg(&object_path)
        .arg(runtime)
        .arg("-o")
        .arg(output);
    // **The Rust runtime archive needs these named on Linux and not on macOS**, which is the
    // whole reason this worked here and linked nothing in CI. A Rust `staticlib` leaves its
    // dependencies on the system allocator, threads and `dlopen` for the final link to
    // resolve; macOS's driver supplies them implicitly and GNU ld does not. Every test262
    // case failed at the link step, and the failure was recorded as the word "link" with the
    // message discarded — so the run reported twelve thousand refusals and no reason.
    if cfg!(target_os = "linux") {
        command.args(["-lpthread", "-ldl", "-lm"]);
        // **`-no-pie` so the stack map's function pointers bind at link time.** The table holds an
        // absolute (`R_AARCH64_ABS64` / `R_X86_64_64`) relocation per compiled function, and the
        // collector matches a frame when `row.function + code_offset` equals a return address read
        // off the live stack. GCC defaults to a PIE on Linux, where that absolute relocation is
        // satisfied by a load-time dynamic fixup that does not land on the function's executed entry
        // — so no row ever matched and GC under stress freed every value held in a compiled frame
        // (D-371). Making the symbols `Hidden` fixed the Windows PE and left macOS (Mach-O) correct,
        // but the ELF PIE path needed the link mode too: a non-PIE binds the relocation to the real
        // absolute address at static-link time. The compiled code is position-independent and links
        // into a non-PIE without issue.
        command.arg("-no-pie");
    }
    // **Unreferenced code is dropped at link time.** The runtime archive carries the run-time
    // compiler (oxc and Cranelift, D-381) and every built-in, and without this a program linked all
    // of it whether reachable or not — 45 MB for a debug build of a three-line program, against 26 MB
    // with it. Everything the program can reach is referenced (the stack map and function tables
    // relocate against each compiled function), so nothing it needs is a candidate.
    if cfg!(target_os = "macos") {
        command.arg("-Wl,-dead_strip");
    } else if cfg!(target_os = "linux") {
        command.arg("-Wl,--gc-sections");
    }
    // **No debug info and no symbol table in the program** (D-460). The runtime archive carries
    // DWARF even from a release build: Rust's prebuilt `std`, `core` and `alloc` are compiled with
    // it, and the archive holds their objects as they are. GNU ld copies the `.debug_*` sections of
    // every object it keeps into the executable — `--gc-sections` collects only loaded sections —
    // and that was 4 MB of a 7 MB hello world on Linux. ld64 leaves DWARF out but still writes a
    // debug map and every local symbol. Nothing reads either at run time: the
    // stack map and function tables are bound through relocations at link time (D-371), and the
    // run-time compiler finds runtime functions through a table of addresses, not by name
    // (`runtime/abi/src/jit.rs`). `CRISOL_KEEP_SYMBOLS` keeps both, for a debugger.
    if std::env::var_os("CRISOL_KEEP_SYMBOLS").is_none() {
        if cfg!(target_os = "macos") {
            command.args(["-Wl,-S", "-Wl,-x"]);
        } else if cfg!(target_os = "linux") {
            command.arg("-Wl,--strip-all");
        }
    }
    let result = command.output().map_err(|error| BuildError::Link {
        message: format!("cannot run {compiler}: {error}"),
    })?;

    if !result.status.success() {
        return Err(BuildError::Link {
            message: String::from_utf8_lossy(&result.stderr).trim().to_owned(),
        });
    }
    Ok(())
}

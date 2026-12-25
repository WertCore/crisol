//! Compiling source text at run time — indirect `eval` and `new Function` (D-381).
//!
//! The ahead-of-time pipeline, unchanged, pointed at memory instead of an object file: the frontend
//! lowers the text to IR, the Cranelift backend compiles every function of it into executable pages
//! through `cranelift-jit`, and the program it produced is called like any compiled function. There
//! is no interpreter; run-time code is native code exactly as the program's is.
//!
//! # What makes it the same as ahead-of-time code
//!
//! - **The runtime symbols are this binary's.** Generated code calls `crisol_*` helpers by name; a
//!   linker resolves those for the program, and here `runtime_symbols` does — a table of every
//!   name the backend can emit ([`crisol_codegen::runtime_symbols`]) against the address of the
//!   function in this crate, checked before the first compile so a missing entry is a refusal
//!   rather than a call to address zero.
//! - **Its safepoints are registered with the collector.** Every row the backend reports is entered
//!   into `ROWS` in the `StackMapRow` form the program's own table uses (function address, offset
//!   of the safepoint, SP-relative slot offset, frame span — D-371), and `compiled_roots` consults
//!   it alongside the program's table. The JIT keeps frame pointers on, so the frame walk passes
//!   through run-time frames rather than stopping at them.
//! - **Its closures carry function indices of their own.** A unit's `FunctionId`s are offset into a
//!   range starting at [`JIT_FUNCTION_BASE`], and `crisol_closure_code` resolves an index there
//!   through [`code`] — the program's table is never touched.
//!
//! Compiled code is **never freed**: a closure over it can be stored anywhere and called at any
//! time, and nothing tracks when the last one dies.

use std::cell::RefCell;
use std::collections::HashMap;

use crisol_value::Value;

/// The first function index a closure over run-time-compiled code carries.
///
/// Far above any program's function count, and exactly representable in the `f64` a closure keeps its
/// index in. Indices below it name the program's own functions; from it upwards, [`code`]'s table.
pub const JIT_FUNCTION_BASE: u32 = crisol_codegen::JIT_FUNCTION_BASE;

/// How many run-time-compiled functions [`TABLE`] holds — the ones generated code calls without
/// asking the runtime for their code (D-478). Functions past it still run, through
/// `crisol_closure_code`.
const TABLE_ROWS: usize = 4096;

thread_local! {
    /// The JIT, made on first use. The runtime is per-thread, and so is the code it compiles.
    static JIT: RefCell<Option<crisol_codegen::Jit>> = const { RefCell::new(None) };
    /// Every run-time-compiled function's entry, indexed by its function index minus
    /// [`JIT_FUNCTION_BASE`].
    static CODE: RefCell<Vec<*const u8>> = const { RefCell::new(Vec::new()) };
    /// The first [`TABLE_ROWS`] of `CODE` as generated code reads them (D-478): the count, then the
    /// entries — the program's function table's layout. Allocated once at its full size, so the
    /// address the JIT was given never moves; made with the JIT and dropped with the thread, as
    /// the code that reads it is.
    static TABLE: Box<[std::cell::Cell<u64>]> =
        std::iter::repeat_with(|| std::cell::Cell::new(0)).take(TABLE_ROWS + 1).collect();
    /// The realm each run-time-compiled function was compiled in, parallel to `CODE` (D-400): a
    /// closure over one belongs to that realm, so `new other.Function()` makes a function of
    /// `other`'s realm. Filled only once a later realm compiles something; an index past its end
    /// is the first realm's.
    static REALMS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    /// Every run-time safepoint: return address → `(frame_offset, frame_size)` for each live slot.
    ///
    /// Keyed by the return address rather than scanned like the program's table, because the
    /// collector asks once per frame per collection and this table only grows.
    static ROWS: RefCell<HashMap<usize, Vec<(u32, u32)>>> = RefCell::new(HashMap::new());
}

/// The address of every runtime symbol generated code can call, by name.
///
/// A table rather than a `dlsym`: an executable does not export its symbols by default, and this
/// one is linked from an archive that may have been stripped — the addresses taken here are the
/// functions themselves, whatever the binary looks like.
fn runtime_symbols() -> Vec<(&'static str, *const u8)> {
    macro_rules! table {
        ($($name:ident),* $(,)?) => {
            vec![$((stringify!($name), super::$name as *const u8)),*]
        };
    }
    let mut table = table![
        crisol_add,
        crisol_concat,
        crisol_subtract,
        crisol_multiply,
        crisol_divide,
        crisol_remainder,
        crisol_exponent,
        crisol_bit_and,
        crisol_bit_or,
        crisol_bit_xor,
        crisol_shift_left,
        crisol_shift_right,
        crisol_unsigned_shift_right,
        crisol_instanceof,
        crisol_loose_equal,
        crisol_loose_not_equal,
        crisol_in,
        crisol_create_object,
        crisol_create_literal,
        crisol_literal_fill,
        crisol_create_literal_at,
        crisol_create_cell_at,
        crisol_create_array_of,
        crisol_write_barrier,
        crisol_construct_this_at,
        crisol_computed_store_ic,
        crisol_computed_store_strict_ic,
        crisol_property_store,
        crisol_define_accessor,
        crisol_computed_define_accessor,
        crisol_property_load,
        crisol_property_load_ic,
        crisol_global_load_ic,
        crisol_namespace_load_ic,
        crisol_getter_of_ic,
        crisol_property_store_ic,
        crisol_property_store_ic_strict,
        crisol_closure_capture,
        crisol_create_closure,
        crisol_create_named_closure,
        crisol_create_cell,
        crisol_closure_set_capture,
        crisol_closure_code,
        crisol_construct_this,
        crisol_construct_code,
        crisol_construct_result,
        crisol_create_array,
        crisol_computed_load,
        crisol_computed_store,
        crisol_strict_equal,
        crisol_throw,
        crisol_pending_exception,
        crisol_create_string,
        crisol_create_bigint,
        crisol_truthy,
        crisol_global_load,
        crisol_delete,
        crisol_set_prototype,
        crisol_name_closure,
        crisol_name_computed,
        crisol_make_generator,
        crisol_enumerate,
        crisol_iterate,
        crisol_iterate_open,
        crisol_iterate_step,
        crisol_iterate_close,
        crisol_create_regexp,
        crisol_array_extend,
        crisol_object_spread,
        crisol_object_rest,
        crisol_apply,
        crisol_apply_new_target,
        crisol_sloppy_this,
        crisol_super_result,
        crisol_hide_members,
        crisol_property_define,
        crisol_computed_define,
        crisol_precompiled_dynamic,
        crisol_array_initialize,
        crisol_create_constant_array,
        crisol_rest_from,
        crisol_call_enter,
        crisol_call_leave,
        crisol_create_arguments,
        crisol_param_get,
        crisol_param_set,
        crisol_global_load_optional,
        crisol_relational,
        crisol_property_store_strict,
        crisol_computed_store_strict,
        crisol_delete_strict,
        crisol_global_store_strict,
        crisol_negate,
        crisol_bit_not,
        crisol_global_store,
        crisol_bind_global_var,
        crisol_bind_global_function,
        crisol_function_kind,
        crisol_to_number,
        crisol_to_numeric,
        crisol_increment,
        crisol_decrement,
        crisol_class_heritage,
        crisol_not,
        crisol_typeof,
        crisol_async_start,
        crisol_async_generator,
        crisol_async_from_sync_iterator,
        crisol_is_intrinsic_eval,
        crisol_global_shape,
        crisol_global_store_resolved,
        crisol_generator_frame,
        crisol_to_object,
        crisol_throw_const_assign,
        crisol_throw_uninitialized,
        crisol_with_has,
        crisol_private_names,
        crisol_to_property_key,
        crisol_to_key,
        crisol_template_cached,
        crisol_template_object,
        crisol_throw_reference_error,
        crisol_private_get,
        crisol_private_set,
        crisol_private_add,
        crisol_private_in,
        crisol_throw_type_error,
        crisol_using_add,
        crisol_await_using_add,
        crisol_dispose,
        crisol_dispose_async,
        crisol_enumerate_live,
        crisol_super_base,
        crisol_super_constructor,
        crisol_super_load,
        crisol_super_store,
        crisol_super_store_strict,
        crisol_stack_overflow,
        // Direct calls of String.prototype methods and fused `+` chains (D-485); only program
        // code makes them.
        crisol_concat_parts,
        crisol_create_string_at,
        crisol_string_char_code_at,
        crisol_string_char_at,
        crisol_string_index_of,
        crisol_string_slice,
        crisol_string_substring,
        crisol_string_starts_with,
        crisol_string_includes,
        crisol_string_code_point_at,
    ];
    // Data, not a function: this thread's stack limit, which the code it compiles runs on (D-435).
    table.push(("crisol_stack_limit", super::stack::thread_limit_address()));
    table.push(("crisol_stack_span", super::stack::thread_span_address()));
    // Data too: the cell chunk directory inline caches read (D-463).
    table.push((
        "crisol_cell_chunks",
        crisol_gc::cell::CELL_CHUNKS.as_ptr().cast::<u8>(),
    ));
    // The chain records' gate and the prototype epoch (D-476).
    table.push((
        "crisol_sole_runtime",
        std::ptr::from_ref(&super::SOLE_RUNTIME).cast::<u8>(),
    ));
    // The run of free cells inline allocation takes from (D-480).
    table.push((
        "crisol_alloc_free",
        std::ptr::from_ref(&crisol_gc::inline::INLINE_FREE).cast::<u8>(),
    ));
    table.push((
        "crisol_proto_epoch",
        std::ptr::from_ref(&crisol_gc::cell::PROTO_EPOCH).cast::<u8>(),
    ));
    // The watched-slot records' epoch (D-483).
    table.push((
        "crisol_watch_epoch",
        std::ptr::from_ref(&crisol_gc::cell::WATCH_EPOCH).cast::<u8>(),
    ));
    // The built-ins a call computes inline (D-479).
    table.push((
        "crisol_intrinsic_ids",
        super::INTRINSIC_IDS.as_ptr().cast::<u8>(),
    ));
    // The String.prototype methods a call makes directly (D-485).
    table.push(("crisol_string_ids", super::STRING_IDS.as_ptr().cast::<u8>()));
    // And the realm gate a direct call checks (D-463), which run-time code's calls check too (D-478).
    table.push((
        "crisol_multi_realm",
        std::ptr::from_ref(&super::MULTI_REALM).cast::<u8>(),
    ));
    // And this thread's table of run-time code, which a call reads its callee's code from (D-478).
    table.push((
        crisol_codegen::JIT_FUNCTION_TABLE_SYMBOL,
        TABLE.with(|table| table.as_ptr().cast::<u8>()),
    ));
    table
}

/// The names generated code calls that `runtime_symbols` has no address for — empty unless the
/// backend grew a helper this table was not told about.
#[must_use]
pub fn missing_symbols() -> Vec<&'static str> {
    let table = runtime_symbols();
    crisol_codegen::runtime_symbols()
        .into_iter()
        .filter(|name| !table.iter().any(|(known, _)| known == name))
        .collect()
}

/// Why run-time code did not run.
#[derive(Debug)]
pub enum Refusal {
    /// The source is not a valid program — a `SyntaxError`.
    Syntax(String),
    /// It is valid, and uses something this compiler does not handle yet.
    Unsupported(String),
}

/// Compiles a lowered program into memory and registers it, returning the entry of function 0.
fn compile(lowered: &crisol_frontend::Lowered) -> Result<*const u8, Refusal> {
    if !lowered.is_faithful() {
        return Err(Refusal::Unsupported(format!(
            "cannot compile at run time: {}",
            lowered
                .unsupported
                .iter()
                .map(|note| note.what.clone())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    crisol_ir::verify_module(&lowered.functions).map_err(|errors| {
        Refusal::Unsupported(format!(
            "run-time code lowered to malformed IR: {}",
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        ))
    })?;
    let base = CODE.with(|code| {
        u32::try_from(code.borrow().len())
            .ok()
            .and_then(|used| used.checked_add(JIT_FUNCTION_BASE))
    });
    let Some(base) = base else {
        return Err(Refusal::Unsupported(
            "too many functions compiled at run time".to_owned(),
        ));
    };
    let compiled = JIT.with(|jit| {
        let mut jit = jit.borrow_mut();
        if jit.is_none() {
            let missing = missing_symbols();
            if !missing.is_empty() {
                return Err(format!(
                    "the runtime has no address for {}",
                    missing.join(", ")
                ));
            }
            *jit = Some(
                crisol_codegen::Jit::new(&runtime_symbols()).map_err(|error| error.to_string())?,
            );
        }
        let Some(jit) = jit.as_mut() else {
            return Err("no JIT".to_owned());
        };
        // A program built tracking calls tracks the functions it compiles at run time too (D-450).
        jit.set_call_tracking(super::reflection::tracking());
        jit.compile_unit(&lowered.functions, base)
            .map_err(|error| error.to_string())
    });
    let compiled = compiled.map_err(Refusal::Unsupported)?;
    // Registered before anything runs: the first allocation the code makes may collect.
    ROWS.with(|rows| {
        let mut rows = rows.borrow_mut();
        for function in &compiled {
            for safepoint in &function.report.safepoints {
                let at = (function.address as usize).wrapping_add(safepoint.code_offset as usize);
                let live = rows.entry(at).or_default();
                for offset in &safepoint.live_offsets {
                    live.push((*offset, safepoint.span));
                }
            }
        }
    });
    CODE.with(|code| {
        let mut code = code.borrow_mut();
        let first = code.len();
        code.extend(compiled.iter().map(|function| function.address));
        TABLE.with(|table| {
            let rows = code.len().min(TABLE_ROWS);
            for (entry, address) in table[1..].iter().zip(&code[..rows]).skip(first) {
                entry.set(address.expose_provenance() as u64);
            }
            // Entries first, then the count that admits them.
            table[0].set(rows as u64);
        });
    });
    // Each function's `[[SourceText]]`, for `Function.prototype.toString` (D-431).
    for (offset, function) in (0u32..).zip(&lowered.functions) {
        if let Some(source) = &function.source {
            super::register_dynamic_source(base + offset, source.slice());
        }
    }
    // Only a function of a later realm is recorded; one missing from the table is the first realm's,
    // so a program that never makes a realm keeps the table empty.
    let realm = super::current_realm();
    if realm != 0 {
        let first = (base - JIT_FUNCTION_BASE) as usize;
        REALMS.with(|realms| {
            let mut realms = realms.borrow_mut();
            realms.resize(first, 0);
            realms.extend(std::iter::repeat_n(realm, compiled.len()));
        });
    }
    compiled
        .first()
        .map(|function| function.address)
        .ok_or_else(|| Refusal::Unsupported("run-time code compiled to nothing".to_owned()))
}

/// The first thing the parser said, as a `SyntaxError` message.
fn syntax(failed: &crisol_frontend::ParseFailed) -> Refusal {
    Refusal::Syntax(
        failed
            .errors
            .first()
            .map_or_else(|| "invalid source text".to_owned(), Clone::clone),
    )
}

/// Runs `source` as an indirect `eval`'s global script, answering its completion value or the
/// exception signal.
///
/// # Errors
///
/// [`Refusal`] when it does not parse or cannot be compiled; nothing has run then.
pub fn eval(source: &str) -> Result<u64, Refusal> {
    indirect(source, false)
}

/// [`eval`] and [`eval_escaped`]: the unit takes the global lexical environment (D-438).
fn indirect(source: &str, escaped: bool) -> Result<u64, Refusal> {
    crisol_frontend::begin_run_time_compilation();
    let (lexical, names) = super::global_lexical_environment();
    let lowered = crisol_frontend::lower_indirect_eval("eval", source, escaped, names)
        .map_err(|failed| syntax(&failed))?;
    run_with(&lowered, &[lexical])
}

/// Compiles the module graph rooted at `path` and evaluates it in the current realm (D-438), for
/// `ShadowRealm.prototype.importValue`: the answer is `[evaluation, namespace]` (or the exception
/// signal if evaluating threw).
///
/// # Errors
///
/// [`Refusal::Syntax`] when a module cannot be read, parsed or linked; as [`run`] otherwise.
pub fn import_module(path: &std::path::Path) -> Result<u64, Refusal> {
    crisol_frontend::begin_run_time_compilation();
    let lowered = crisol_frontend::lower_module_namespace(path)
        .map_err(|error| Refusal::Syntax(error.to_string()))?;
    run(&lowered)
}

/// Runs `source` as a **Script** for `$262.evalScript` (D-438): its top-level lexical declarations
/// join the global lexical environment, its `var`s and functions are global bindings, and the
/// answer is its completion value or the exception signal.
///
/// # Errors
///
/// As [`eval`]; a declaration that conflicts with the global lexical environment is a `SyntaxError`.
pub fn eval_script(source: &str) -> Result<u64, Refusal> {
    crisol_frontend::begin_run_time_compilation();
    let (lexical, names) = super::global_lexical_environment();
    let lowered = crisol_frontend::lower_script("evalScript", source, names)
        .map_err(|failed| syntax(&failed))?;
    run_with(&lowered, &[lexical])
}

/// [`eval`] of source that held a lone surrogate, handed over in the parser's escape (D-437).
///
/// # Errors
///
/// As [`eval`].
pub fn eval_escaped(source: &str) -> Result<u64, Refusal> {
    indirect(source, true)
}

/// A run-time direct eval (D-437): `source` compiled with the call site's environment object — the
/// caller's bindings as accessors — as its first scope, then the `with` objects around the call
/// and the caller's eval-variables object (D-438), and run with the caller's `this`.
///
/// # Errors
///
/// As [`eval`].
pub fn eval_direct(source: &str, call: &super::DirectCall) -> Result<u64, Refusal> {
    crisol_frontend::begin_run_time_compilation();
    let (lexical, names) = super::global_lexical_environment();
    let scope = crisol_frontend::DirectEval {
        strict: call.strict,
        escaped: call.escaped,
        global: call.global,
        variables: call.variables.is_some(),
        own: call.own.clone(),
        blocked: call.blocked.clone(),
        withs: call.withs.len(),
        lexical: Some(names),
        environment: call.names.clone(),
    };
    let lowered = crisol_frontend::lower_eval_direct("eval", source, &scope)
        .map_err(|failed| syntax(&failed))?;
    // Literals only — the per-code-point lexer loops' `eval("/" + c + "/")` — need no compiling.
    if let Some(value) = run_straight_line(&lowered) {
        return Ok(value);
    }
    let entry = compile(&lowered)?;
    // SAFETY: as in `run` — function 0 of the unit just compiled, with the uniform signature.
    let program = unsafe { std::mem::transmute::<*const u8, Compiled>(entry) };
    // The environment object is made only now (D-438): the call site hands over a function that
    // makes it, so an eval that never reaches the compiler — the literal-only text of a lexer loop —
    // allocates no accessor per binding.
    let environment = super::call_value(call.environment, Value::UNDEFINED.to_bits(), &[]);
    if Value::from_bits(environment).is_exception() {
        return Ok(environment);
    }
    // **Sealed: the caller's bindings are not the eval's to delete** (D-450). Each accessor stands
    // for a declarative binding of the caller — a parameter, a `var`, a script's top-level `var` —
    // and `delete x` of one is `false`, not the removal of the accessor (after which `x` would
    // resolve past it, to a global). Sealing keeps every accessor working and `arguments` writable.
    let _ = super::with_rooted(&[environment], || {
        super::set_integrity_level(environment, false)
    });
    let mut argv = vec![environment];
    argv.extend(call.variables);
    argv.extend(call.withs.iter().copied());
    argv.push(lexical);
    let count = argv.len() as u64;
    argv.resize(
        argv.len().max(crisol_codegen::ARGV_MIN_SLOTS),
        Value::UNDEFINED.to_bits(),
    );
    Ok(program(
        0,
        call.this_value,
        Value::UNDEFINED.to_bits(),
        count,
        argv.as_ptr(),
    ))
}

/// Compiles the function `new Function(parameters…, body)` describes and answers the closure, in the
/// global scope.
///
/// # Errors
///
/// [`Refusal`] when the text is not one function's parameters and body, or cannot be compiled.
///
/// `kind` is 0 for `Function`, 1 `GeneratorFunction`, 2 `AsyncFunction`, 3
/// `AsyncGeneratorFunction` (D-401).
pub fn dynamic_function(kind: u8, parameters: &str, body: &str) -> Result<u64, Refusal> {
    let kind = match kind {
        1 => crisol_frontend::DynamicFunctionKind::Generator,
        2 => crisol_frontend::DynamicFunctionKind::Async,
        3 => crisol_frontend::DynamicFunctionKind::AsyncGenerator,
        _ => crisol_frontend::DynamicFunctionKind::Normal,
    };
    crisol_frontend::begin_run_time_compilation();
    let (lexical, names) = super::global_lexical_environment();
    let lowered = crisol_frontend::lower_dynamic_function_with(kind, parameters, body, Some(names))
        .map_err(|failed| syntax(&failed))?;
    run_with(&lowered, &[lexical])
}

/// The uniform signature of every compiled function: `(closure, this, new.target, argc, argv)`.
type Compiled = extern "C" fn(u64, u64, u64, u64, *const u64) -> u64;

/// Compiles `lowered` and runs its program with `this` the global object, answering what it
/// returned — a value, or the exception signal if it threw.
///
/// # Errors
///
/// [`Refusal::Unsupported`] when the program cannot be compiled; nothing has run then.
pub fn run(lowered: &crisol_frontend::Lowered) -> Result<u64, Refusal> {
    run_with(lowered, &[])
}

/// [`run`], passing `parameters` to function 0 (D-438).
///
/// # Errors
///
/// As [`run`].
pub fn run_with(lowered: &crisol_frontend::Lowered, parameters: &[u64]) -> Result<u64, Refusal> {
    if let Some(value) = run_straight_line(lowered) {
        return Ok(value);
    }
    let entry = compile(lowered)?;
    // SAFETY: `entry` is function 0 of the unit just compiled, which the backend defined with the
    // uniform signature every compiled function has (`push_fixed_params`), and its code is never
    // freed.
    let program = unsafe { std::mem::transmute::<*const u8, Compiled>(entry) };
    // `argv` has at least its one readable slot (`ARGV_MIN_SLOTS`).
    let mut argv = parameters.to_vec();
    argv.resize(
        argv.len().max(crisol_codegen::ARGV_MIN_SLOTS),
        Value::UNDEFINED.to_bits(),
    );
    Ok(program(
        0,
        super::crisol_global_object(),
        Value::UNDEFINED.to_bits(),
        parameters.len() as u64,
        argv.as_ptr(),
    ))
}

/// Runs a program that is nothing but literals, its completion slot and regular-expression
/// literals **without compiling it** (D-433) — `eval("/*…*/")`, `eval("/x/")`, `eval("'s'")`.
///
/// Compiling costs a Cranelift module per call, a fraction of a millisecond that dominates a loop
/// of tens of thousands of such evals (test262's per-code-point lexer cases). Such a program has
/// no effect but making its values, so walking its IR directly is the same program; anything else
/// — a call, a property, a loop, a second function — answers `None` before anything has run, and
/// goes to the compiler as before.
fn run_straight_line(lowered: &crisol_frontend::Lowered) -> Option<u64> {
    use crisol_ir::{Constant, Op, Terminator, UnaryOp};
    let [function] = lowered.functions.as_slice() else {
        return None;
    };
    let mut width = 0;
    for block in &function.blocks {
        for instruction in &block.instructions {
            let allowed = matches!(
                &instruction.op,
                Op::Const(
                    Constant::Undefined
                        | Constant::Null
                        | Constant::Bool(_)
                        | Constant::Number(_)
                        | Constant::String(_)
                ) | Op::Load { .. }
                    | Op::Store { .. }
                    | Op::CreateRegExp { .. }
                    | Op::Unary {
                        op: UnaryOp::IsException,
                        ..
                    }
            );
            if !allowed {
                return None;
            }
            if let Some(result) = instruction.result {
                width = width.max(result.index() as usize + 1);
            }
        }
        if !block.params.is_empty() || matches!(block.terminator, Terminator::Throw(_)) {
            return None;
        }
    }
    let mut values = vec![Value::UNDEFINED.to_bits(); width];
    let mut slots: Vec<(u32, u64)> = Vec::new();
    let mut block = crisol_ir::BlockId::ENTRY;
    // Straight-line code visits each block at most once; more steps than blocks is a loop.
    for _ in 0..=function.blocks.len() {
        let current = function.blocks.get(block.index() as usize)?;
        for instruction in &current.instructions {
            let produced = match &instruction.op {
                Op::Const(constant) => match constant {
                    Constant::Null => Value::NULL.to_bits(),
                    Constant::Bool(flag) => {
                        if *flag {
                            Value::TRUE.to_bits()
                        } else {
                            Value::FALSE.to_bits()
                        }
                    }
                    Constant::Number(number) => Value::number(*number).to_bits(),
                    Constant::String(text) => {
                        super::with_rooted(&values, || super::new_string(text))
                    }
                    _ => Value::UNDEFINED.to_bits(),
                },
                // A slot this run has not stored holds something from outside it — `this`, a
                // parameter — so the program goes to the compiler after all. Nothing observable has
                // happened yet: only values, and regular expressions nothing has seen, were made.
                Op::Load { slot } => slots
                    .iter()
                    .find(|(held, _)| held == slot)
                    .map(|(_, value)| *value)?,
                Op::Store { slot, value } => {
                    let value = values[value.index() as usize];
                    slots.retain(|(held, _)| held != slot);
                    slots.push((*slot, value));
                    continue;
                }
                Op::CreateRegExp {
                    source,
                    flags,
                    escaped,
                } => super::with_rooted(&values, || {
                    super::initialize_regexp(
                        None,
                        super::literal_pattern(source, *escaped),
                        flags.clone(),
                        true,
                    )
                }),
                Op::Unary { operand, .. } => {
                    if Value::from_bits(values[operand.index() as usize]).is_exception() {
                        Value::TRUE.to_bits()
                    } else {
                        Value::FALSE.to_bits()
                    }
                }
                _ => return None,
            };
            if let Some(result) = instruction.result {
                values[result.index() as usize] = produced;
            }
        }
        block = match &current.terminator {
            Terminator::Return(value) => {
                return Some(value.map_or(Value::UNDEFINED.to_bits(), |value| {
                    values[value.index() as usize]
                }));
            }
            Terminator::Jump { target, .. } => *target,
            Terminator::Branch {
                condition,
                then_block,
                else_block,
                ..
            } => {
                if values[condition.index() as usize] == Value::TRUE.to_bits() {
                    *then_block
                } else {
                    *else_block
                }
            }
            Terminator::Throw(_) => return None,
        };
    }
    None
}

/// The entry of run-time-compiled function `index` (counted from [`JIT_FUNCTION_BASE`]), if there
/// is one.
#[must_use]
pub fn code(index: usize) -> Option<*const u8> {
    let offset = index.checked_sub(JIT_FUNCTION_BASE as usize)?;
    CODE.with(|code| code.try_borrow().ok()?.get(offset).copied())
}

/// The realm run-time-compiled function `index` (counted from [`JIT_FUNCTION_BASE`]) belongs to, if
/// it is one (D-400) — the first realm unless the table records a later one.
#[must_use]
pub fn realm(index: usize) -> Option<u32> {
    let offset = index.checked_sub(JIT_FUNCTION_BASE as usize)?;
    Some(REALMS.with(|realms| {
        realms
            .try_borrow()
            .ok()
            .and_then(|realms| realms.get(offset).copied())
            .unwrap_or(0)
    }))
}

/// Every `(frame_offset, frame_size)` live at `return_address` in run-time-compiled code.
///
/// `try_borrow` because this runs inside a collection, which nothing here triggers while the table
/// is borrowed — but a panic in the collector is the worst place to find out otherwise.
#[must_use]
pub fn live_at(return_address: *const u8) -> Vec<(u32, u32)> {
    ROWS.with(|rows| {
        rows.try_borrow()
            .ok()
            .and_then(|rows| rows.get(&(return_address as usize)).cloned())
            .unwrap_or_default()
    })
}

/// Whether any run-time code has been registered — lets the frame walk skip the lookup entirely in
/// a program that never compiled any.
#[must_use]
pub fn has_code() -> bool {
    CODE.with(|code| code.try_borrow().is_ok_and(|code| !code.is_empty()))
}

//! Backend trait, and the Cranelift implementation.
//!
//! ROADMAP §M13. §4 names Cranelift, and the deciding feature is **stack maps**: §M11 made
//! safepoints explicit in the IR precisely so that codegen could tell the collector which
//! machine locations hold live references at each one. A backend that could not emit stack maps
//! would make the whole safepoint apparatus decorative.
//!
//! # Values are one 64-bit word
//!
//! A JavaScript value is NaN-boxed into 64 bits (D-53), so Cranelift sees `I64` everywhere and
//! a number is reached by bitcasting. There is no separate float register class in the calling
//! convention and no boxing at a call boundary.
//!
//! # `+` needs a helper and the other operators do not
//!
//! This is D-79 arriving in the machine code. Every arithmetic operator except `+` coerces with
//! `ToNumber` and produces a number, so the IR types it `Number` and this lowers it to a native
//! `f64` instruction. `+` may concatenate, so the IR types it `Unknown` — and **an `Unknown`
//! cannot be lowered to a float add**, because the operands might be strings.
//!
//! So `Add` becomes a call to a runtime helper. That is not a shortcoming to be embarrassed
//! about: it is what every engine does before type feedback narrows the operands, and the
//! alternative — emitting a float add anyway — is a miscompilation. Narrowing it is M20's job,
//! and the IR already carries the type that would let a pass do so.

#![doc(html_root_url = "https://docs.rs/crisol-codegen/0.0.0")]

use std::collections::HashMap;

mod alloc;
mod collections;
mod concat;
mod fast;
mod inline;

use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData, Value as ClifValue, types};
use cranelift_codegen::settings::{self, Configurable as _};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{Linkage, Module as _};
use cranelift_object::{ObjectBuilder, ObjectModule};
use crisol_ir::{BinaryOp, CompareOp, Constant, Function, Op, Terminator};

mod numeric;
mod strings;

/// Why a function could not be compiled.
///
/// Every variant is a **refusal**, never a silent approximation. A backend that guessed at an
/// operation it did not implement would emit machine code that runs and is wrong, which cannot
/// be distinguished from correct code by testing the compiler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodegenError {
    /// An IR operation this backend does not lower yet.
    Unsupported {
        /// What it was.
        operation: String,
    },
    /// The target triple is not one this build can emit for.
    UnknownTarget {
        /// What was asked for.
        triple: String,
    },
    /// Cranelift rejected something, which is a bug here rather than in the input.
    Backend {
        /// What it said.
        message: String,
    },
}

impl std::fmt::Display for CodegenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported { operation } => {
                write!(f, "cannot compile {operation} yet")
            }
            Self::UnknownTarget { triple } => write!(f, "no backend for target {triple}"),
            Self::Backend { message } => write!(f, "backend error: {message}"),
        }
    }
}

impl std::error::Error for CodegenError {}

/// Where a live value sits in a frame at one safepoint.
///
/// Cranelift **spills every live value to the frame** before a safepoint, which is the detail
/// that makes precise collection tractable here: the collector needs to read stack slots and
/// nothing else. Go's collector needed register maps as well, but only once it began preempting
/// goroutines *mid-function* — safepoints at calls and allocations stay in the simpler regime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafepointMap {
    /// Offset of the safepoint from the start of the function's machine code.
    ///
    /// The collector has a **return address**, so it looks up the instruction *after* the call.
    /// This is that offset.
    pub code_offset: u32,
    /// How many bytes of stack this map covers.
    ///
    /// **Not a frame size, and not the distance from the frame pointer to the stack pointer.**
    /// Cranelift calls this a span and measures every live offset from **SP**, so this cannot
    /// be used to reach a slot from a frame pointer — the collector finds SP from the frame
    /// chain instead. It is carried because a map covering no bytes describes nothing, which
    /// is worth being able to see.
    pub span: u32,
    /// Byte offsets within the frame holding live values.
    pub live_offsets: Vec<u32>,
}

/// What compiling one function produced.
///
/// `stack_map_entries` exists because §M13's deliverable is *"stack map emission at
/// safepoints"*, and a test that only checks the function compiled does not verify emission at
/// all. Counting the entries makes the deliverable measurable rather than asserted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Every safepoint in the function, with what is live at it.
    ///
    /// This is the table a precise collector needs. Extracting it is the whole reason D-87's
    /// note — "`cranelift-object` does not write stack maps into a section" — is a statement
    /// about the *writer* rather than about the information being unavailable: the compiled
    /// buffer exposes it, and carrying it across is this crate's job.
    pub safepoints: Vec<SafepointMap>,
    /// How many values were declared live across a safepoint.
    ///
    /// **This counts what was handed to Cranelift, not what reached the object file.**
    /// `cranelift-object` does not write stack maps into a section — they live in the compiled
    /// code's metadata — so M13's GC integration will have to carry them out of band. Saying
    /// "stack maps are emitted" without that distinction would be the kind of claim that looks
    /// true until someone goes looking for the section.
    pub stack_map_entries: usize,
}

/// What a code generator has to be able to do.
///
/// A trait rather than a concrete type because §M13 lists four targets and §M22 adds mobile
/// ones, and because M14's differential testing needs a second implementation to compare
/// against — a design with one hard-coded backend cannot be differentially tested at all.
pub trait Backend {
    /// Compiles one function, appending it to the module being built.
    ///
    /// # Errors
    ///
    /// [`CodegenError`] naming what it refused, rather than emitting an approximation.
    fn compile(&mut self, function: &Function) -> Result<Report, CodegenError>;

    /// Finishes the module and returns an object file.
    ///
    /// # Errors
    ///
    /// [`CodegenError::Backend`] if the module cannot be written.
    fn finish(self) -> Result<Vec<u8>, CodegenError>;
}

/// Cranelift's optimisation level, for the program ahead of time and for run-time code alike
/// (D-456).
///
/// `"speed"` runs Cranelift's e-graph pass (GVN, constant folding, LICM, alias analysis) before
/// lowering; `"none"`, Cranelift's default, skips it. `"speed_and_size"` is the same pipeline in
/// this Cranelift version, so it is not a separate choice. The pass is safe for the collector's
/// stack maps because they are explicit by the time it runs: `finalize` has already spilled every
/// value declared with `declare_value_needs_stack_map` to a stack slot before each safepoint and
/// reloaded it after, and a call observes and fences all memory in its alias analysis — no spill
/// is dropped and no reload is forwarded across one. The collector does not move cells, so a
/// value kept in a register across a call is still the same object afterwards.
const OPT_LEVEL: &str = "speed";

/// Which runtime symbol each operator calls.
///
/// The names are the contract with `crisol-abi`, and **nothing connects the two sides until
/// link time** — a typo on either is silent through every compiler test. `crisol-abi::SYMBOLS`
/// is the defining list and a test here checks this against it.
const HELPER_SYMBOLS: &[(BinaryOp, &str)] = &[
    (BinaryOp::Add, "crisol_add"),
    // Subtract, multiply and divide are inlined as `f64` when the IR proves both operands
    // numeric; these are the fallback for operands it cannot, where a BigInt or a coercion may
    // be involved.
    (BinaryOp::Subtract, "crisol_subtract"),
    (BinaryOp::Multiply, "crisol_multiply"),
    (BinaryOp::Divide, "crisol_divide"),
    (BinaryOp::Remainder, "crisol_remainder"),
    (BinaryOp::Exponent, "crisol_exponent"),
    (BinaryOp::BitAnd, "crisol_bit_and"),
    (BinaryOp::BitOr, "crisol_bit_or"),
    (BinaryOp::BitXor, "crisol_bit_xor"),
    (BinaryOp::ShiftLeft, "crisol_shift_left"),
    (BinaryOp::ShiftRight, "crisol_shift_right"),
    (BinaryOp::UnsignedShiftRight, "crisol_unsigned_shift_right"),
    (BinaryOp::InstanceOf, "crisol_instanceof"),
    (BinaryOp::LooseEqual, "crisol_loose_equal"),
    (BinaryOp::LooseNotEqual, "crisol_loose_not_equal"),
    (BinaryOp::In, "crisol_in"),
    (BinaryOp::Concat, "crisol_concat"),
    // Private elements (D-417).
    (BinaryOp::PrivateGet, "crisol_private_get"),
    (BinaryOp::PrivateIn, "crisol_private_in"),
    (BinaryOp::TemplateObject, "crisol_template_object"),
    // Explicit resource management (D-419).
    (BinaryOp::UsingAdd, "crisol_using_add"),
    (BinaryOp::AwaitUsingAdd, "crisol_await_using_add"),
    (BinaryOp::Dispose, "crisol_dispose"),
    (BinaryOp::DisposeAsync, "crisol_dispose_async"),
    // A for-in step skips a name deleted before its turn (D-437).
    (BinaryOp::EnumerateLive, "crisol_enumerate_live"),
];

/// The runtime symbols an object operation calls.
///
/// Separate from [`HELPER_SYMBOLS`] because these do not share the two-in-one-out shape of a
/// binary operator: allocation takes nothing, a store takes four words and returns nothing.
const CREATE_OBJECT_SYMBOL: &str = "crisol_create_object";
const PROPERTY_STORE_SYMBOL: &str = "crisol_property_store";
const DEFINE_ACCESSOR_SYMBOL: &str = "crisol_define_accessor";
const COMPUTED_DEFINE_ACCESSOR_SYMBOL: &str = "crisol_computed_define_accessor";
const PROPERTY_LOAD_SYMBOL: &str = "crisol_property_load";
/// The inline-cache entry points and the chunk directory (D-463).
const PROPERTY_LOAD_IC_SYMBOL: &str = "crisol_property_load_ic";
const PROPERTY_STORE_IC_SYMBOL: &str = "crisol_property_store_ic";
const PROPERTY_STORE_IC_STRICT_SYMBOL: &str = "crisol_property_store_ic_strict";
const CELL_CHUNKS_SYMBOL: &str = "crisol_cell_chunks";
/// `crisol_create_named_closure(function, captures, name, length, js_length) -> closure` (D-478).
const CREATE_NAMED_CLOSURE_SYMBOL: &str = "crisol_create_named_closure";
/// `crisol_create_cell() -> cell` (D-478).
const CREATE_CELL_SYMBOL: &str = "crisol_create_cell";
/// The property a captured variable's cell holds it in (D-478): what `Op::CellLoad` and
/// `Op::CellStore` read and write when the cell cannot be reached in place.
const CELL_KEY: &str = "value";
/// Set once a second realm exists, when a call must go through `crisol_closure_code` (D-463).
const MULTI_REALM_SYMBOL: &str = "crisol_multi_realm";
const CLOSURE_CAPTURE_SYMBOL: &str = "crisol_closure_capture";
const CREATE_CLOSURE_SYMBOL: &str = "crisol_create_closure";
const SET_CAPTURE_SYMBOL: &str = "crisol_closure_set_capture";
const CLOSURE_CODE_SYMBOL: &str = "crisol_closure_code";
const CONSTRUCT_THIS_SYMBOL: &str = "crisol_construct_this";
const CONSTRUCT_CODE_SYMBOL: &str = "crisol_construct_code";
const CONSTRUCT_RESULT_SYMBOL: &str = "crisol_construct_result";
const CREATE_ARRAY_SYMBOL: &str = "crisol_create_array";
const COMPUTED_LOAD_SYMBOL: &str = "crisol_computed_load";
const COMPUTED_STORE_SYMBOL: &str = "crisol_computed_store";
const STRICT_EQUAL_SYMBOL: &str = "crisol_strict_equal";
const THROW_SYMBOL: &str = "crisol_throw";
const PENDING_EXCEPTION_SYMBOL: &str = "crisol_pending_exception";
const CREATE_STRING_SYMBOL: &str = "crisol_create_string";
const CREATE_BIGINT_SYMBOL: &str = "crisol_create_bigint";
const TRUTHY_SYMBOL: &str = "crisol_truthy";
const GLOBAL_LOAD_SYMBOL: &str = "crisol_global_load";
/// `crisol_global_load_ic`, in `crisol-abi`'s `SYMBOLS` (D-479).
const GLOBAL_LOAD_IC_SYMBOL: &str = "crisol_global_load_ic";
/// The words of a global read's site record: the global object's cell, the epoch, the slot's
/// address (`crisol_abi::ic::GLOBAL_SITE_WORDS`).
const GLOBAL_SITE_WORDS: usize = 3;
/// `crisol_namespace_load_ic`, in `crisol-abi`'s `SYMBOLS` (D-479).
const NAMESPACE_LOAD_IC_SYMBOL: &str = "crisol_namespace_load_ic";
/// `crisol_getter_of_ic`, in `crisol-abi`'s `SYMBOLS` (D-486).
const GETTER_OF_IC_SYMBOL: &str = "crisol_getter_of_ic";
/// The globals whose members are read through a watched slot (D-479): built-in namespaces whose
/// properties a program reads in loops and practically never adds to.
/// `crisol_intrinsic_ids`, in `crisol-abi`'s `SYMBOLS` (D-479).
const INTRINSIC_IDS_SYMBOL: &str = "crisol_intrinsic_ids";
/// The built-ins a call computes inline (D-479), in the order of `crisol_abi::INTRINSICS`, which
/// `crisol_intrinsic_ids` follows.
const INTRINSICS: [&str; 8] = [
    "imul", "sqrt", "floor", "ceil", "trunc", "abs", "min", "max",
];

/// The words of `function`'s short string literals (D-485), made once per text for the module,
/// and `crisol_create_string_at`; `None` when it has none.
#[expect(clippy::type_complexity, reason = "a map and a function reference")]
fn literal_words<M: cranelift_module::Module>(
    module: &mut M,
    words: &mut HashMap<String, cranelift_module::DataId>,
    function: &Function,
    func: &mut cranelift_codegen::ir::Function,
) -> Result<
    Option<(
        HashMap<String, cranelift_codegen::ir::GlobalValue>,
        cranelift_codegen::ir::FuncRef,
    )>,
    CodegenError,
> {
    let backend = |error: cranelift_module::ModuleError| CodegenError::Backend {
        message: error.to_string(),
    };
    let mut local = HashMap::new();
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        let Op::Const(Constant::String(text)) = &instruction.op else {
            continue;
        };
        if text.len() > crisol_gc::cell::SHORT_TEXT_BYTES || local.contains_key(text.as_str()) {
            continue;
        }
        let id = match words.get(text.as_str()) {
            Some(id) => *id,
            None => {
                let mut description = cranelift_module::DataDescription::new();
                description.set_align(8);
                description.define_zeroinit(8);
                let id = module
                    .declare_data(
                        &format!("crisol_lit_{}", words.len()),
                        Linkage::Local,
                        true,
                        false,
                    )
                    .map_err(backend)?;
                module.define_data(id, &description).map_err(backend)?;
                words.insert(text.clone(), id);
                id
            }
        };
        local.insert(text.clone(), module.declare_data_in_func(id, func));
    }
    if local.is_empty() {
        return Ok(None);
    }
    let pointer = module.target_config().pointer_type();
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(pointer));
    signature.params.push(AbiParam::new(types::I64));
    signature.params.push(AbiParam::new(pointer));
    signature.returns.push(AbiParam::new(types::I64));
    let id = module
        .declare_function(CREATE_STRING_AT_SYMBOL, Linkage::Import, &signature)
        .map_err(backend)?;
    Ok(Some((local, module.declare_func_in_func(id, func))))
}

/// Values `function` reads as a property named like an intrinsic, with the intrinsic's position.
fn intrinsic_callees(function: &Function) -> HashMap<u32, usize> {
    function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter_map(|instruction| match &instruction.op {
            Op::PropertyLoad { key, .. } => {
                let position = INTRINSICS.iter().position(|name| *name == key.as_str())?;
                Some((instruction.result?.index(), position))
            }
            _ => None,
        })
        .collect()
}

/// `crisol_concat_parts(parts, count) -> string`, in `crisol-abi`'s `SYMBOLS` (D-485).
const CONCAT_PARTS_SYMBOL: &str = "crisol_concat_parts";
/// `crisol_create_string_at(text, length, word) -> string`, in `crisol-abi`'s `SYMBOLS` (D-485).
const CREATE_STRING_AT_SYMBOL: &str = "crisol_create_string_at";
/// `crisol_string_ids`, in `crisol-abi`'s `SYMBOLS` (D-485).
const STRING_IDS_SYMBOL: &str = "crisol_string_ids";
/// The `String.prototype` methods a call makes directly (D-485), in the order of
/// `crisol_abi::string_calls::DIRECT_METHODS`, which `crisol_string_ids` follows: the property
/// name, how many arguments the entry takes, and the entry's symbol.
const STRING_METHODS: [(&str, usize, &str); 8] = [
    ("charCodeAt", 1, "crisol_string_char_code_at"),
    ("charAt", 1, "crisol_string_char_at"),
    ("indexOf", 2, "crisol_string_index_of"),
    ("slice", 2, "crisol_string_slice"),
    ("substring", 2, "crisol_string_substring"),
    ("startsWith", 2, "crisol_string_starts_with"),
    ("includes", 2, "crisol_string_includes"),
    ("codePointAt", 1, "crisol_string_code_point_at"),
];

const NAMESPACE_GLOBALS: &[&str] = &["Math", "JSON", "Reflect", "Atomics", "Number", "Object"];
const DELETE_SYMBOL: &str = "crisol_delete";
const SET_PROTOTYPE_SYMBOL: &str = "crisol_set_prototype";
const NAME_CLOSURE_SYMBOL: &str = "crisol_name_closure";
const NAME_COMPUTED_SYMBOL: &str = "crisol_name_computed";
const MAKE_GENERATOR_SYMBOL: &str = "crisol_make_generator";
const ENUMERATE_SYMBOL: &str = "crisol_enumerate";
const ITERATE_SYMBOL: &str = "crisol_iterate";
const ITERATE_OPEN_SYMBOL: &str = "crisol_iterate_open";
const FUNCTION_KIND_SYMBOL: &str = "crisol_function_kind";
const ITERATE_STEP_SYMBOL: &str = "crisol_iterate_step";
const ITERATE_CLOSE_SYMBOL: &str = "crisol_iterate_close";
const CREATE_REGEXP_SYMBOL: &str = "crisol_create_regexp";
const ARRAY_EXTEND_SYMBOL: &str = "crisol_array_extend";
const OBJECT_SPREAD_SYMBOL: &str = "crisol_object_spread";
const OBJECT_REST_SYMBOL: &str = "crisol_object_rest";
const APPLY_SYMBOL: &str = "crisol_apply";
const APPLY_NEW_TARGET_SYMBOL: &str = "crisol_apply_new_target";
const SLOPPY_THIS_SYMBOL: &str = "crisol_sloppy_this";
const SUPER_RESULT_SYMBOL: &str = "crisol_super_result";
const HIDE_MEMBERS_SYMBOL: &str = "crisol_hide_members";
const PROPERTY_DEFINE_SYMBOL: &str = "crisol_property_define";
const PRECOMPILED_DYNAMIC_SYMBOL: &str = "crisol_precompiled_dynamic";
const ARRAY_INITIALIZE_SYMBOL: &str = "crisol_array_initialize";
// A constant array literal, built from a table (D-449).
const CREATE_CONSTANT_ARRAY_SYMBOL: &str = "crisol_create_constant_array";
const COMPUTED_DEFINE_SYMBOL: &str = "crisol_computed_define";
const CREATE_ARGUMENTS_SYMBOL: &str = "crisol_create_arguments";
// A mapped-`arguments` function's parameter reads and writes (D-399).
const PARAM_GET_SYMBOL: &str = "crisol_param_get";
const PARAM_SET_SYMBOL: &str = "crisol_param_set";
const REST_FROM_SYMBOL: &str = "crisol_rest_from";
// A tracked sloppy function's activation record, pushed on entry and dropped on return (D-450).
const CALL_ENTER_SYMBOL: &str = "crisol_call_enter";
const CALL_LEAVE_SYMBOL: &str = "crisol_call_leave";
const GLOBAL_LOAD_OPTIONAL_SYMBOL: &str = "crisol_global_load_optional";
const RELATIONAL_SYMBOL: &str = "crisol_relational";
// The strict-code variants of the stores and `delete` (D-385): same signatures as the sloppy ones,
// chosen when the IR is built, so a sloppy store calls exactly what it always called.
const PROPERTY_STORE_STRICT_SYMBOL: &str = "crisol_property_store_strict";
const COMPUTED_STORE_STRICT_SYMBOL: &str = "crisol_computed_store_strict";
const DELETE_STRICT_SYMBOL: &str = "crisol_delete_strict";
const GLOBAL_STORE_STRICT_SYMBOL: &str = "crisol_global_store_strict";
/// A strict assignment resolved before its right side ran (D-451).
const GLOBAL_STORE_RESOLVED_SYMBOL: &str = "crisol_global_store_resolved";
const GLOBAL_STORE_SYMBOL: &str = "crisol_global_store";
// A script's top-level `var` and function bindings, published on the global object (D-406).
const BIND_GLOBAL_VAR_SYMBOL: &str = "crisol_bind_global_var";
const BIND_GLOBAL_FUNCTION_SYMBOL: &str = "crisol_bind_global_function";
/// The bit of a global binding's name length that marks a sloppy eval's binding (D-431): the same
/// two helpers serve both, so a program with no eval imports nothing more. The runtime's
/// `EVAL_BINDING` is the same bit.
const EVAL_BINDING_FLAG: i64 = 1 << 62;
// Whether an identifier inside a `with` body resolves on the statement's object (D-405).
const WITH_HAS_SYMBOL: &str = "crisol_with_has";
// A private element's `PrivateSet` and `PrivateFieldAdd` (D-417).
const PRIVATE_SET_SYMBOL: &str = "crisol_private_set";
const PRIVATE_ADD_SYMBOL: &str = "crisol_private_add";
// A `super` property read and write (D-430).
const SUPER_LOAD_SYMBOL: &str = "crisol_super_load";
const SUPER_STORE_SYMBOL: &str = "crisol_super_store";
const SUPER_STORE_STRICT_SYMBOL: &str = "crisol_super_store_strict";
// The stack guard every compiled function's prologue runs (D-435): the lowest stack address the
// thread's compiled code may run at — a data symbol, a `usize` — and the call that raises the
// `RangeError` when the stack pointer is below it.
const STACK_LIMIT_SYMBOL: &str = "crisol_stack_limit";
/// How far above the limit the stack reaches (D-472): the guard's other bound.
const STACK_SPAN_SYMBOL: &str = "crisol_stack_span";
const STACK_OVERFLOW_SYMBOL: &str = "crisol_stack_overflow";

/// The runtime symbol each unary operator calls when its operand's type is not known.
///
/// A table rather than fields, because these all share one shape — one value in, one out — and
/// the backend picks by operator exactly as it does for the binary helpers.
const UNARY_SYMBOLS: &[(crisol_ir::UnaryOp, &str)] = &[
    (crisol_ir::UnaryOp::Negate, "crisol_negate"),
    (crisol_ir::UnaryOp::BitNot, "crisol_bit_not"),
    (crisol_ir::UnaryOp::ToNumber, "crisol_to_number"),
    (crisol_ir::UnaryOp::Not, "crisol_not"),
    (crisol_ir::UnaryOp::TypeOf, "crisol_typeof"),
    (crisol_ir::UnaryOp::AsyncStart, "crisol_async_start"),
    (crisol_ir::UnaryOp::AsyncGenerator, "crisol_async_generator"),
    (crisol_ir::UnaryOp::GeneratorFrame, "crisol_generator_frame"),
    (crisol_ir::UnaryOp::ToObject, "crisol_to_object"),
    (
        crisol_ir::UnaryOp::ThrowConstAssign,
        "crisol_throw_const_assign",
    ),
    (
        crisol_ir::UnaryOp::ThrowUninitialized,
        "crisol_throw_uninitialized",
    ),
    (crisol_ir::UnaryOp::PrivateNames, "crisol_private_names"),
    (crisol_ir::UnaryOp::ToPropertyKey, "crisol_to_property_key"),
    (crisol_ir::UnaryOp::ToNumeric, "crisol_to_numeric"),
    (crisol_ir::UnaryOp::Increment, "crisol_increment"),
    (crisol_ir::UnaryOp::Decrement, "crisol_decrement"),
    (crisol_ir::UnaryOp::ClassHeritage, "crisol_class_heritage"),
    (crisol_ir::UnaryOp::ToKey, "crisol_to_key"),
    (crisol_ir::UnaryOp::TemplateCached, "crisol_template_cached"),
    (
        crisol_ir::UnaryOp::ThrowReferenceError,
        "crisol_throw_reference_error",
    ),
    (crisol_ir::UnaryOp::SuperBase, "crisol_super_base"),
    (
        crisol_ir::UnaryOp::SuperConstructor,
        "crisol_super_constructor",
    ),
    (
        crisol_ir::UnaryOp::AsyncFromSyncIterator,
        "crisol_async_from_sync_iterator",
    ),
    (
        crisol_ir::UnaryOp::IsIntrinsicEval,
        "crisol_is_intrinsic_eval",
    ),
    (
        crisol_ir::UnaryOp::ThrowTypeError,
        "crisol_throw_type_error",
    ),
    (crisol_ir::UnaryOp::GlobalShape, "crisol_global_shape"),
];

/// The symbol holding the addresses of the program's compiled functions.
pub const FUNCTION_TABLE_SYMBOL: &str = "crisol_functions";

/// The first function index a closure over code compiled at run time carries (D-381): far above
/// any program's function count, and exact in the `f64` a closure keeps its index in.
pub const JIT_FUNCTION_BASE: u32 = 1 << 24;

/// The symbol a JIT resolves to its thread's table of run-time-compiled functions (D-478): laid out
/// as [`FUNCTION_TABLE_SYMBOL`] is — the count, then the entries — indexed from
/// [`JIT_FUNCTION_BASE`], so run-time code calls run-time closures without `crisol_closure_code`.
pub const JIT_FUNCTION_TABLE_SYMBOL: &str = "crisol_jit_functions";

/// Set in `crisol_create_closure`'s capture count for a closure without `[[Construct]]` (D-428);
/// the runtime's `CLOSURE_NON_CONSTRUCTOR` is the same bit.
const NON_CONSTRUCTOR_FLAG: i64 = 1 << 32;

/// The bit of `crisol_create_closure`'s capture count that marks a sloppy-mode ordinary function
/// (D-431); the runtime's `CLOSURE_SLOPPY` is the same bit.
const SLOPPY_FLAG: i64 = 1 << 33;

/// The runtime entry points objects and closures need, as declared in a module.
#[derive(Clone, Debug)]
struct ObjectHelpers<T> {
    /// `crisol_create_object() -> value`
    create: T,
    /// `crisol_property_store(object, key, length, value)`
    store: T,
    /// `crisol_property_load(object, key, length) -> value`
    load: T,
    /// `crisol_define_accessor(object, key, length, getter, setter) -> undefined or the signal`
    define_accessor: T,
    /// `crisol_computed_define_accessor(object, key, getter, setter) -> undefined or the signal`
    computed_define_accessor: T,
    /// `crisol_closure_capture(closure, index) -> value`
    capture: T,
    /// `crisol_create_closure(function, captures) -> closure`
    create_closure: T,
    /// `crisol_closure_set_capture(closure, index, value)`
    set_capture: T,
    /// `crisol_closure_code(closure) -> address`
    code: T,
    /// `crisol_construct_this(callee) -> object or the exception signal`
    construct_this: T,
    /// `crisol_construct_code(callee, this) -> address`
    construct_code: T,
    /// `crisol_construct_result(this, returned) -> value`
    construct_result: T,
    /// `crisol_create_array(length) -> array`
    create_array: T,
    /// `crisol_computed_load(object, key) -> value`
    computed_load: T,
    /// `crisol_computed_store(object, key, value)`
    computed_store: T,
    /// `crisol_strict_equal(left, right) -> boolean`
    strict_equal: T,
    /// `crisol_throw(value) -> exception signal`
    throw: T,
    /// `crisol_pending_exception() -> value`
    pending: T,
    /// `crisol_create_string(text, length) -> string`
    create_string: T,
    /// `crisol_create_bigint(digits, length) -> bigint`
    create_bigint: T,
    /// One per unary operator that needs a runtime coercion.
    unary: Vec<(crisol_ir::UnaryOp, T)>,
    /// `crisol_truthy(value) -> boolean`
    truthy: T,
    /// `crisol_global_load(name, length) -> value`
    global_load: T,
    /// `crisol_delete(object, key) -> boolean`
    delete: T,
    /// `crisol_set_prototype(object, prototype) -> object`
    set_prototype: T,
    /// `crisol_name_closure(closure, name, length)`
    name_closure: T,
    /// `crisol_name_computed(closure, key)`
    name_computed: T,
    /// `crisol_make_generator(body, this, function) -> generator object`
    make_generator: T,
    /// `crisol_enumerate(object) -> array of names`
    enumerate: T,
    /// `crisol_iterate(value) -> something indexable`
    iterate: T,
    /// `crisol_iterate_open(value) -> record` — `for-of`'s `GetIterator` (D-392)
    iterate_open: T,
    /// `crisol_function_kind(closure, kind)` — a generator/async function's prototype (D-401)
    function_kind: T,
    /// `crisol_iterate_step(record, index) -> value | hole`
    iterate_step: T,
    /// `crisol_iterate_close(record, suppress)`
    iterate_close: T,
    /// `crisol_create_regexp(source, source_len, flags, flags_len) -> object`
    create_regexp: T,
    /// `crisol_array_extend(array, value, spread) -> exception or undefined`
    array_extend: T,
    /// `crisol_object_spread(object, source) -> exception or undefined` — `{ ...source }`
    object_spread: T,
    /// `crisol_object_rest(object, source, excluded) -> exception or undefined` — an object rest
    /// element's copy (D-446)
    object_rest: T,
    /// `crisol_apply(callee, this, arguments) -> value` — a spread call `f(...xs)`
    apply: T,
    /// `crisol_apply_new_target(callee, this, new_target, arguments) -> value` — `super(...xs)`
    apply_new_target: T,
    /// `crisol_sloppy_this(this) -> this` — a sloppy function's `this` binding
    sloppy_this: T,
    /// `crisol_super_result(callee, receiver, result) -> this` — the `this` after `super(...)`
    super_result: T,
    /// `crisol_hide_members(object, lock_prototype) -> undefined` — finishes a class body
    hide_members: T,
    /// `crisol_property_define(object, key, len, value)` — an object literal's `{ x: v }`
    property_define: T,
    /// `crisol_precompiled_dynamic(kind, entry, arguments)` — build-time-compiled `Function`/`eval`
    precompiled_dynamic: T,
    /// `crisol_array_initialize(array, index, value)` — an array literal's element, defined (D-388).
    array_initialize: T,
    /// `crisol_create_constant_array(table, length) -> array` — a constant array literal built from
    /// its table (D-449)
    create_constant_array: T,
    /// `crisol_computed_define(object, key, value)` — an object literal's `{ [k]: v }`
    computed_define: T,
    /// `crisol_private_set(object, name, value)` — `PrivateSet` of a private field (D-417)
    private_set: T,
    /// `crisol_private_add(object, name, value)` — `PrivateFieldAdd` (D-417)
    private_add: T,
    /// `crisol_super_load(base, key, receiver)` — a `super` property read (D-430)
    super_load: T,
    /// `crisol_super_store(base, key, value, receiver)` — a sloppy `super` property write (D-430)
    super_store: T,
    /// `crisol_super_store_strict(base, key, value, receiver)` — a strict one
    super_store_strict: T,
    /// `crisol_create_arguments(argc, argv, callee, mode) -> arguments object` — `mode` 0 sloppy
    /// unmapped, 1 strict (throwing `callee`), `2 + n` mapped over `n` parameters (D-399)
    create_arguments: T,
    /// `crisol_param_get(arguments, index) -> value` — a mapped function's parameter read
    param_get: T,
    /// `crisol_param_set(arguments, index, value)` — a mapped function's parameter write
    param_set: T,
    /// `crisol_rest_from(argc, argv, start) -> array` — a rest parameter
    rest_from: T,
    /// `crisol_call_enter(closure, argc, argv, frame)` — records a sloppy function's activation for
    /// `f.caller`/`f.arguments` (D-450), only in a program that tracks calls
    call_enter: T,
    /// `crisol_call_leave(frame)` — drops it again on return
    call_leave: T,
    /// `crisol_global_load_optional(name, length) -> value or undefined`
    global_load_optional: T,
    /// `crisol_relational(left, right, which) -> boolean`
    relational: T,
    /// `crisol_property_store_strict(object, key, length, value)` — a strict-code store
    store_strict: T,
    /// `crisol_computed_store_strict(object, key, value)` — a strict-code computed store
    computed_store_strict: T,
    /// `crisol_delete_strict(object, key) -> boolean` — a strict-code `delete`
    delete_strict: T,
    /// `crisol_global_store_strict(name, length, value)` — a strict assignment to an unresolved name
    global_store_strict: T,
    /// `crisol_global_store_resolved(name, length, value, shape)` — a strict assignment to an
    /// unresolved name, resolved before its right side ran (D-451)
    global_store_resolved: T,
    /// `crisol_global_store(name, length, value)` — a sloppy assignment to an unresolved name: the
    /// implicit global (D-403)
    global_store: T,
    /// `crisol_bind_global_var(name, length, cell)` — a script's top-level `var` (D-406)
    bind_global_var: T,
    /// `crisol_bind_global_function(name, length, cell)` — a script's top-level function (D-406)
    bind_global_function: T,
    /// `crisol_with_has(object, name, length) -> boolean` — a `with` body's identifier (D-405)
    with_has: T,
    /// `crisol_stack_overflow() -> exception signal` — the stack guard's cold path (D-435)
    stack_overflow: T,
}

/// Declares the object helpers as imports in `module`.
///
/// Shared by both backends rather than written twice: the two lists drifting apart would mean
/// a program that compiles to an object file and one that runs in-process disagree about what
/// the runtime provides, and only one of them would be tested.
fn declare_object_helpers<M: cranelift_module::Module>(
    module: &mut M,
) -> Result<ObjectHelpers<cranelift_module::FuncId>, CodegenError> {
    let pointer = module.target_config().pointer_type();

    let mut create = module.make_signature();
    create.returns.push(AbiParam::new(types::I64));

    let mut store = module.make_signature();
    store.params.push(AbiParam::new(types::I64));
    store.params.push(AbiParam::new(pointer));
    store.params.push(AbiParam::new(types::I64));
    store.params.push(AbiParam::new(types::I64));
    store.returns.push(AbiParam::new(types::I64));

    let mut define_accessor = module.make_signature();
    define_accessor.params.push(AbiParam::new(types::I64));
    define_accessor.params.push(AbiParam::new(pointer));
    define_accessor.params.push(AbiParam::new(types::I64));
    define_accessor.params.push(AbiParam::new(types::I64));
    define_accessor.params.push(AbiParam::new(types::I64));
    define_accessor.returns.push(AbiParam::new(types::I64));

    // `crisol_computed_define_accessor(object, key, getter, setter)` — the key is a value, not an
    // interned pointer-and-length, so there is no length argument (D-270).
    let mut computed_define_accessor = module.make_signature();
    computed_define_accessor
        .params
        .push(AbiParam::new(types::I64));
    computed_define_accessor
        .params
        .push(AbiParam::new(types::I64));
    computed_define_accessor
        .params
        .push(AbiParam::new(types::I64));
    computed_define_accessor
        .params
        .push(AbiParam::new(types::I64));
    computed_define_accessor
        .returns
        .push(AbiParam::new(types::I64));

    let mut load = module.make_signature();
    load.params.push(AbiParam::new(types::I64));
    load.params.push(AbiParam::new(pointer));
    load.params.push(AbiParam::new(types::I64));
    load.returns.push(AbiParam::new(types::I64));

    let mut capture = module.make_signature();
    capture.params.push(AbiParam::new(types::I64));
    capture.params.push(AbiParam::new(types::I64));
    capture.returns.push(AbiParam::new(types::I64));

    let mut create_closure = module.make_signature();
    create_closure.params.push(AbiParam::new(types::I64));
    create_closure.params.push(AbiParam::new(types::I64));
    create_closure.returns.push(AbiParam::new(types::I64));

    let mut set_capture = module.make_signature();
    set_capture.params.push(AbiParam::new(types::I64));
    set_capture.params.push(AbiParam::new(types::I64));
    set_capture.params.push(AbiParam::new(types::I64));

    let mut code = module.make_signature();
    code.params.push(AbiParam::new(types::I64));
    code.returns.push(AbiParam::new(pointer));

    let mut construct_this = module.make_signature();
    construct_this.params.push(AbiParam::new(types::I64));
    construct_this.returns.push(AbiParam::new(types::I64));

    let mut construct_code = module.make_signature();
    construct_code.params.push(AbiParam::new(types::I64));
    construct_code.params.push(AbiParam::new(types::I64));
    construct_code.returns.push(AbiParam::new(pointer));

    let mut construct_result = module.make_signature();
    construct_result.params.push(AbiParam::new(types::I64));
    construct_result.params.push(AbiParam::new(types::I64));
    construct_result.returns.push(AbiParam::new(types::I64));

    let mut create_array = module.make_signature();
    create_array.params.push(AbiParam::new(types::I64));
    create_array.returns.push(AbiParam::new(types::I64));

    let mut computed_load = module.make_signature();
    computed_load.params.push(AbiParam::new(types::I64));
    computed_load.params.push(AbiParam::new(types::I64));
    computed_load.returns.push(AbiParam::new(types::I64));

    let mut computed_store = module.make_signature();
    computed_store.params.push(AbiParam::new(types::I64));
    computed_store.params.push(AbiParam::new(types::I64));
    computed_store.params.push(AbiParam::new(types::I64));
    computed_store.returns.push(AbiParam::new(types::I64));

    let mut strict_equal = module.make_signature();
    strict_equal.params.push(AbiParam::new(types::I64));
    strict_equal.params.push(AbiParam::new(types::I64));
    strict_equal.returns.push(AbiParam::new(types::I64));

    let mut throw = module.make_signature();
    throw.params.push(AbiParam::new(types::I64));
    throw.returns.push(AbiParam::new(types::I64));

    let mut pending = module.make_signature();
    pending.returns.push(AbiParam::new(types::I64));

    let mut create_string = module.make_signature();
    create_string.params.push(AbiParam::new(pointer));
    create_string.params.push(AbiParam::new(types::I64));
    create_string.returns.push(AbiParam::new(types::I64));

    // `crisol_create_bigint` takes the same (pointer, length) as `create_string` — the digits are
    // base-10 text — and returns a BigInt-tagged value.
    let mut create_bigint = module.make_signature();
    create_bigint.params.push(AbiParam::new(pointer));
    create_bigint.params.push(AbiParam::new(types::I64));
    create_bigint.returns.push(AbiParam::new(types::I64));

    let mut truthy = module.make_signature();
    truthy.params.push(AbiParam::new(types::I64));
    truthy.returns.push(AbiParam::new(types::I64));

    let mut global_load = module.make_signature();
    global_load.params.push(AbiParam::new(pointer));
    global_load.params.push(AbiParam::new(types::I64));
    global_load.returns.push(AbiParam::new(types::I64));

    let mut delete = module.make_signature();
    delete.params.push(AbiParam::new(types::I64));
    delete.params.push(AbiParam::new(types::I64));
    delete.returns.push(AbiParam::new(types::I64));

    let mut set_prototype = module.make_signature();
    set_prototype.params.push(AbiParam::new(types::I64));
    set_prototype.params.push(AbiParam::new(types::I64));
    set_prototype.returns.push(AbiParam::new(types::I64));

    let mut name_closure = module.make_signature();
    name_closure.params.push(AbiParam::new(types::I64));
    name_closure.params.push(AbiParam::new(types::I64));
    name_closure.params.push(AbiParam::new(types::I64));

    let mut name_computed = module.make_signature();
    name_computed.params.push(AbiParam::new(types::I64));
    name_computed.params.push(AbiParam::new(types::I64));

    let mut make_generator = module.make_signature();
    make_generator.params.push(AbiParam::new(types::I64));
    make_generator.params.push(AbiParam::new(types::I64));
    make_generator.params.push(AbiParam::new(types::I64));
    make_generator.returns.push(AbiParam::new(types::I64));

    let mut enumerate = module.make_signature();
    enumerate.params.push(AbiParam::new(types::I64));
    enumerate.returns.push(AbiParam::new(types::I64));

    let mut iterate = module.make_signature();
    iterate.params.push(AbiParam::new(types::I64));
    iterate.returns.push(AbiParam::new(types::I64));

    let mut relational = module.make_signature();
    relational.params.push(AbiParam::new(types::I64));
    relational.params.push(AbiParam::new(types::I64));
    relational.params.push(AbiParam::new(types::I64));
    relational.returns.push(AbiParam::new(types::I64));

    let mut global_store = module.make_signature();
    global_store.params.push(AbiParam::new(pointer));
    global_store.params.push(AbiParam::new(types::I64));
    global_store.params.push(AbiParam::new(types::I64));
    global_store.returns.push(AbiParam::new(types::I64));

    let mut global_store_resolved = module.make_signature();
    global_store_resolved.params.push(AbiParam::new(pointer));
    global_store_resolved.params.push(AbiParam::new(types::I64));
    global_store_resolved.params.push(AbiParam::new(types::I64));
    global_store_resolved.params.push(AbiParam::new(types::I64));
    global_store_resolved
        .returns
        .push(AbiParam::new(types::I64));

    let mut global_load_optional = module.make_signature();
    global_load_optional.params.push(AbiParam::new(pointer));
    global_load_optional.params.push(AbiParam::new(types::I64));
    global_load_optional.returns.push(AbiParam::new(types::I64));

    let mut create_arguments = module.make_signature();
    create_arguments.params.push(AbiParam::new(types::I64));
    create_arguments.params.push(AbiParam::new(pointer));
    create_arguments.params.push(AbiParam::new(types::I64));
    create_arguments.params.push(AbiParam::new(types::I64));
    create_arguments.returns.push(AbiParam::new(types::I64));

    let mut call_enter = module.make_signature();
    call_enter.params.push(AbiParam::new(types::I64));
    call_enter.params.push(AbiParam::new(types::I64));
    call_enter.params.push(AbiParam::new(pointer));
    call_enter.params.push(AbiParam::new(pointer));
    let mut call_leave = module.make_signature();
    call_leave.params.push(AbiParam::new(pointer));

    let mut rest_from = module.make_signature();
    rest_from.params.push(AbiParam::new(types::I64));
    rest_from.params.push(AbiParam::new(pointer));
    rest_from.params.push(AbiParam::new(types::I64));
    rest_from.returns.push(AbiParam::new(types::I64));

    let mut array_extend = module.make_signature();
    array_extend.params.push(AbiParam::new(types::I64));
    array_extend.params.push(AbiParam::new(types::I64));
    array_extend.params.push(AbiParam::new(types::I64));
    array_extend.returns.push(AbiParam::new(types::I64));

    // `crisol_object_spread` takes the object under construction and a source; returns an
    // exception or undefined.
    let mut object_spread = module.make_signature();
    object_spread.params.push(AbiParam::new(types::I64));
    object_spread.params.push(AbiParam::new(types::I64));
    object_spread.returns.push(AbiParam::new(types::I64));
    let mut object_rest = module.make_signature();
    for _ in 0..3 {
        object_rest.params.push(AbiParam::new(types::I64));
    }
    object_rest.returns.push(AbiParam::new(types::I64));

    // `crisol_apply` takes callee, `this` and an arguments array; returns the call's value.
    let mut apply = module.make_signature();
    apply.params.push(AbiParam::new(types::I64));
    apply.params.push(AbiParam::new(types::I64));
    apply.params.push(AbiParam::new(types::I64));
    apply.returns.push(AbiParam::new(types::I64));

    // `crisol_apply_new_target` adds the `new.target` a `super(...xs)` forwards.
    let mut apply_new_target = module.make_signature();
    for _ in 0..4 {
        apply_new_target.params.push(AbiParam::new(types::I64));
    }
    apply_new_target.returns.push(AbiParam::new(types::I64));

    // `crisol_sloppy_this` maps a sloppy function's incoming `this` (nullish → global, primitive →
    // wrapper).
    let mut sloppy_this = module.make_signature();
    sloppy_this.params.push(AbiParam::new(types::I64));
    sloppy_this.returns.push(AbiParam::new(types::I64));

    // `crisol_super_result` decides the derived `this` from what the parent constructor returned.
    let mut super_result = module.make_signature();
    for _ in 0..3 {
        super_result.params.push(AbiParam::new(types::I64));
    }
    super_result.returns.push(AbiParam::new(types::I64));

    let mut hide_members = module.make_signature();
    hide_members.params.push(AbiParam::new(types::I64));
    hide_members.params.push(AbiParam::new(types::I64));
    hide_members.returns.push(AbiParam::new(types::I64));

    let mut create_regexp = module.make_signature();
    create_regexp.params.push(AbiParam::new(pointer));
    create_regexp.params.push(AbiParam::new(types::I64));
    create_regexp.params.push(AbiParam::new(pointer));
    create_regexp.params.push(AbiParam::new(types::I64));
    create_regexp.returns.push(AbiParam::new(types::I64));

    let mut unary_signature = module.make_signature();
    unary_signature.params.push(AbiParam::new(types::I64));
    unary_signature.returns.push(AbiParam::new(types::I64));
    let mut unary = Vec::with_capacity(UNARY_SYMBOLS.len());
    for (op, symbol) in UNARY_SYMBOLS {
        unary.push((
            *op,
            module
                .declare_function(symbol, Linkage::Import, &unary_signature)
                .map_err(|error| CodegenError::Backend {
                    message: error.to_string(),
                })?,
        ));
    }

    let mut declare = |symbol: &str, signature: &cranelift_codegen::ir::Signature| {
        module
            .declare_function(symbol, Linkage::Import, signature)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })
    };
    Ok(ObjectHelpers {
        create: declare(CREATE_OBJECT_SYMBOL, &create)?,
        store: declare(PROPERTY_STORE_SYMBOL, &store)?,
        define_accessor: declare(DEFINE_ACCESSOR_SYMBOL, &define_accessor)?,
        computed_define_accessor: declare(
            COMPUTED_DEFINE_ACCESSOR_SYMBOL,
            &computed_define_accessor,
        )?,
        load: declare(PROPERTY_LOAD_SYMBOL, &load)?,
        capture: declare(CLOSURE_CAPTURE_SYMBOL, &capture)?,
        create_closure: declare(CREATE_CLOSURE_SYMBOL, &create_closure)?,
        set_capture: declare(SET_CAPTURE_SYMBOL, &set_capture)?,
        code: declare(CLOSURE_CODE_SYMBOL, &code)?,
        construct_this: declare(CONSTRUCT_THIS_SYMBOL, &construct_this)?,
        construct_code: declare(CONSTRUCT_CODE_SYMBOL, &construct_code)?,
        construct_result: declare(CONSTRUCT_RESULT_SYMBOL, &construct_result)?,
        create_array: declare(CREATE_ARRAY_SYMBOL, &create_array)?,
        computed_load: declare(COMPUTED_LOAD_SYMBOL, &computed_load)?,
        computed_store: declare(COMPUTED_STORE_SYMBOL, &computed_store)?,
        strict_equal: declare(STRICT_EQUAL_SYMBOL, &strict_equal)?,
        throw: declare(THROW_SYMBOL, &throw)?,
        pending: declare(PENDING_EXCEPTION_SYMBOL, &pending)?,
        create_string: declare(CREATE_STRING_SYMBOL, &create_string)?,
        create_bigint: declare(CREATE_BIGINT_SYMBOL, &create_bigint)?,
        truthy: declare(TRUTHY_SYMBOL, &truthy)?,
        global_load: declare(GLOBAL_LOAD_SYMBOL, &global_load)?,
        delete: declare(DELETE_SYMBOL, &delete)?,
        set_prototype: declare(SET_PROTOTYPE_SYMBOL, &set_prototype)?,
        name_closure: declare(NAME_CLOSURE_SYMBOL, &name_closure)?,
        name_computed: declare(NAME_COMPUTED_SYMBOL, &name_computed)?,
        make_generator: declare(MAKE_GENERATOR_SYMBOL, &make_generator)?,
        enumerate: declare(ENUMERATE_SYMBOL, &enumerate)?,
        iterate: declare(ITERATE_SYMBOL, &iterate)?,
        iterate_open: declare(ITERATE_OPEN_SYMBOL, &iterate)?,
        function_kind: declare(FUNCTION_KIND_SYMBOL, &computed_load)?,
        iterate_step: declare(ITERATE_STEP_SYMBOL, &computed_load)?,
        iterate_close: declare(ITERATE_CLOSE_SYMBOL, &computed_load)?,
        create_regexp: declare(CREATE_REGEXP_SYMBOL, &create_regexp)?,
        array_extend: declare(ARRAY_EXTEND_SYMBOL, &array_extend)?,
        object_spread: declare(OBJECT_SPREAD_SYMBOL, &object_spread)?,
        object_rest: declare(OBJECT_REST_SYMBOL, &object_rest)?,
        apply: declare(APPLY_SYMBOL, &apply)?,
        apply_new_target: declare(APPLY_NEW_TARGET_SYMBOL, &apply_new_target)?,
        sloppy_this: declare(SLOPPY_THIS_SYMBOL, &sloppy_this)?,
        super_result: declare(SUPER_RESULT_SYMBOL, &super_result)?,
        hide_members: declare(HIDE_MEMBERS_SYMBOL, &hide_members)?,
        // Same signatures as the store counterparts.
        property_define: declare(PROPERTY_DEFINE_SYMBOL, &store)?,
        // (kind, entry, arguments) -> value: the computed-store shape.
        precompiled_dynamic: declare(PRECOMPILED_DYNAMIC_SYMBOL, &computed_store)?,
        array_initialize: declare(ARRAY_INITIALIZE_SYMBOL, &computed_store)?,
        // (text, length) -> value: the string constant's shape.
        create_constant_array: declare(CREATE_CONSTANT_ARRAY_SYMBOL, &create_string)?,
        computed_define: declare(COMPUTED_DEFINE_SYMBOL, &computed_store)?,
        private_set: declare(PRIVATE_SET_SYMBOL, &computed_store)?,
        private_add: declare(PRIVATE_ADD_SYMBOL, &computed_store)?,
        super_load: declare(SUPER_LOAD_SYMBOL, &computed_store)?,
        super_store: declare(SUPER_STORE_SYMBOL, &computed_define_accessor)?,
        super_store_strict: declare(SUPER_STORE_STRICT_SYMBOL, &computed_define_accessor)?,
        create_arguments: declare(CREATE_ARGUMENTS_SYMBOL, &create_arguments)?,
        // (arguments, index) -> value and (arguments, index, value): the computed load/store shapes.
        param_get: declare(PARAM_GET_SYMBOL, &computed_load)?,
        param_set: declare(PARAM_SET_SYMBOL, &computed_store)?,
        rest_from: declare(REST_FROM_SYMBOL, &rest_from)?,
        call_enter: declare(CALL_ENTER_SYMBOL, &call_enter)?,
        call_leave: declare(CALL_LEAVE_SYMBOL, &call_leave)?,
        global_load_optional: declare(GLOBAL_LOAD_OPTIONAL_SYMBOL, &global_load_optional)?,
        relational: declare(RELATIONAL_SYMBOL, &relational)?,
        store_strict: declare(PROPERTY_STORE_STRICT_SYMBOL, &store)?,
        computed_store_strict: declare(COMPUTED_STORE_STRICT_SYMBOL, &computed_store)?,
        delete_strict: declare(DELETE_STRICT_SYMBOL, &delete)?,
        global_store_strict: declare(GLOBAL_STORE_STRICT_SYMBOL, &global_store)?,
        global_store_resolved: declare(GLOBAL_STORE_RESOLVED_SYMBOL, &global_store_resolved)?,
        global_store: declare(GLOBAL_STORE_SYMBOL, &global_store)?,
        bind_global_var: declare(BIND_GLOBAL_VAR_SYMBOL, &global_store)?,
        bind_global_function: declare(BIND_GLOBAL_FUNCTION_SYMBOL, &global_store)?,
        // (object, name, length) -> boolean: the property load's shape.
        with_has: declare(WITH_HAS_SYMBOL, &load)?,
        // () -> exception signal: the allocation helper's shape.
        stack_overflow: declare(STACK_OVERFLOW_SYMBOL, &create)?,
        unary,
    })
}

/// What a named property access's inline cache needs (D-463): the runtime's miss entry points and
/// the cell chunk directory.
#[derive(Clone, Copy, Debug)]
struct Caches<F, D> {
    /// `crisol_property_load_ic(object, key, length, site) -> value`
    load: F,
    /// `crisol_property_store_ic(object, key, length, value, site) -> undefined or the signal`
    store: F,
    /// The same, in strict code.
    store_strict: F,
    /// `crisol_cell_chunks`, the directory of cell chunks.
    chunks: D,
    /// `crisol_create_named_closure(function, captures, name, length, js_length) -> closure`: a
    /// closure made at its final shape and named in one call (D-478).
    create_named_closure: F,
    /// `crisol_create_cell() -> cell`: a captured variable's cell (D-478).
    create_cell: F,
    /// `crisol_sole_runtime`, the gate on the chain records (D-476).
    sole: D,
    /// `crisol_proto_epoch`, what a chain record was filled under (D-476).
    epoch: D,
    /// `crisol_watch_epoch`, what a watched-slot record was filled under (D-483).
    watch_epoch: D,
    /// `crisol_create_literal(table, length) -> object` — an object literal at its final shape
    /// (D-476).
    create_literal: F,
    /// `crisol_literal_fill(object, values, count)` — a literal's slots past the body (D-476).
    literal_fill: F,
    /// `crisol_computed_store_ic(object, key, value, site)` — an element store's miss (D-476).
    element_store: F,
    /// The same, in strict code.
    element_store_strict: F,
    /// `crisol_alloc_free`, the run of free cells generated code allocates from (D-480).
    alloc_free: D,
    /// `crisol_create_literal_at(table, length, site) -> object` (D-480).
    create_literal_at: F,
    /// `crisol_create_cell_at(site) -> cell` (D-480).
    create_cell_at: F,
    /// `crisol_create_array_of(values, count) -> array` (D-480).
    create_array_of: F,
    /// `crisol_write_barrier(object, value)` (D-480).
    write_barrier: F,
    /// `crisol_construct_this_at(callee, site) -> receiver` (D-480).
    construct_this_at: F,
    /// `crisol_global_load_ic(name, length, site) -> value` — a global read's miss (D-479).
    global_load: F,
    /// `crisol_multi_realm`, set once a second realm exists: a global read's record then never
    /// hits (D-479).
    realms: D,
    /// `crisol_namespace_load_ic(object, key, length, site) -> value` — a namespace member
    /// read's miss (D-479).
    namespace_load: F,
    /// `crisol_getter_of_ic(object, key, length, site) -> getter or undefined` — a getter read's
    /// miss (D-486).
    getter_of: F,
    /// `crisol_intrinsic_ids`: the internal-0 word of each built-in a call computes inline
    /// (D-479), in [`INTRINSICS`] order.
    intrinsics: D,
}

/// Declares the inline-cache imports in `module`.
fn declare_caches<M: cranelift_module::Module>(
    module: &mut M,
) -> Result<Caches<cranelift_module::FuncId, cranelift_module::DataId>, CodegenError> {
    let pointer = module.target_config().pointer_type();
    let mut load = module.make_signature();
    load.params.push(AbiParam::new(types::I64));
    load.params.push(AbiParam::new(pointer));
    load.params.push(AbiParam::new(types::I64));
    load.params.push(AbiParam::new(pointer));
    load.returns.push(AbiParam::new(types::I64));
    let mut store = module.make_signature();
    store.params.push(AbiParam::new(types::I64));
    store.params.push(AbiParam::new(pointer));
    store.params.push(AbiParam::new(types::I64));
    store.params.push(AbiParam::new(types::I64));
    store.params.push(AbiParam::new(pointer));
    store.returns.push(AbiParam::new(types::I64));
    let backend = |error: cranelift_module::ModuleError| CodegenError::Backend {
        message: error.to_string(),
    };
    Ok(Caches {
        load: module
            .declare_function(PROPERTY_LOAD_IC_SYMBOL, Linkage::Import, &load)
            .map_err(backend)?,
        store: module
            .declare_function(PROPERTY_STORE_IC_SYMBOL, Linkage::Import, &store)
            .map_err(backend)?,
        store_strict: module
            .declare_function(PROPERTY_STORE_IC_STRICT_SYMBOL, Linkage::Import, &store)
            .map_err(backend)?,
        chunks: module
            .declare_data(CELL_CHUNKS_SYMBOL, Linkage::Import, true, false)
            .map_err(backend)?,
        create_named_closure: {
            let mut signature = module.make_signature();
            signature.params.push(AbiParam::new(types::I64));
            signature.params.push(AbiParam::new(types::I64));
            signature.params.push(AbiParam::new(pointer));
            signature.params.push(AbiParam::new(types::I64));
            signature.params.push(AbiParam::new(types::I64));
            signature.returns.push(AbiParam::new(types::I64));
            module
                .declare_function(CREATE_NAMED_CLOSURE_SYMBOL, Linkage::Import, &signature)
                .map_err(backend)?
        },
        create_cell: {
            let mut signature = module.make_signature();
            signature.returns.push(AbiParam::new(types::I64));
            module
                .declare_function(CREATE_CELL_SYMBOL, Linkage::Import, &signature)
                .map_err(backend)?
        },
        sole: module
            .declare_data(fast::SOLE_RUNTIME_SYMBOL, Linkage::Import, true, false)
            .map_err(backend)?,
        epoch: module
            .declare_data(fast::PROTO_EPOCH_SYMBOL, Linkage::Import, true, false)
            .map_err(backend)?,
        watch_epoch: module
            .declare_data(fast::WATCH_EPOCH_SYMBOL, Linkage::Import, true, false)
            .map_err(backend)?,
        create_literal: module
            .declare_function(fast::CREATE_LITERAL_SYMBOL, Linkage::Import, &{
                let mut signature = module.make_signature();
                signature.params.push(AbiParam::new(pointer));
                signature.params.push(AbiParam::new(types::I64));
                signature.returns.push(AbiParam::new(types::I64));
                signature
            })
            .map_err(backend)?,
        literal_fill: module
            .declare_function(fast::LITERAL_FILL_SYMBOL, Linkage::Import, &{
                let mut signature = module.make_signature();
                signature.params.push(AbiParam::new(types::I64));
                signature.params.push(AbiParam::new(pointer));
                signature.params.push(AbiParam::new(types::I64));
                signature
            })
            .map_err(backend)?,
        element_store: module
            .declare_function(fast::ELEMENT_STORE_SYMBOL, Linkage::Import, &{
                let mut signature = module.make_signature();
                signature.params.extend([AbiParam::new(types::I64); 3]);
                signature.params.push(AbiParam::new(pointer));
                signature.returns.push(AbiParam::new(types::I64));
                signature
            })
            .map_err(backend)?,
        element_store_strict: module
            .declare_function(fast::ELEMENT_STORE_STRICT_SYMBOL, Linkage::Import, &{
                let mut signature = module.make_signature();
                signature.params.extend([AbiParam::new(types::I64); 3]);
                signature.params.push(AbiParam::new(pointer));
                signature.returns.push(AbiParam::new(types::I64));
                signature
            })
            .map_err(backend)?,
        alloc_free: module
            .declare_data(alloc::ALLOC_FREE_SYMBOL, Linkage::Import, true, false)
            .map_err(backend)?,
        create_literal_at: module
            .declare_function(alloc::CREATE_LITERAL_AT_SYMBOL, Linkage::Import, &{
                let mut signature = module.make_signature();
                signature.params.push(AbiParam::new(pointer));
                signature.params.push(AbiParam::new(types::I64));
                signature.params.push(AbiParam::new(pointer));
                signature.returns.push(AbiParam::new(types::I64));
                signature
            })
            .map_err(backend)?,
        create_cell_at: module
            .declare_function(alloc::CREATE_CELL_AT_SYMBOL, Linkage::Import, &{
                let mut signature = module.make_signature();
                signature.params.push(AbiParam::new(pointer));
                signature.returns.push(AbiParam::new(types::I64));
                signature
            })
            .map_err(backend)?,
        construct_this_at: module
            .declare_function(alloc::CONSTRUCT_THIS_AT_SYMBOL, Linkage::Import, &{
                let mut signature = module.make_signature();
                signature.params.push(AbiParam::new(types::I64));
                signature.params.push(AbiParam::new(pointer));
                signature.returns.push(AbiParam::new(types::I64));
                signature
            })
            .map_err(backend)?,
        write_barrier: module
            .declare_function(alloc::WRITE_BARRIER_SYMBOL, Linkage::Import, &{
                let mut signature = module.make_signature();
                signature.params.push(AbiParam::new(types::I64));
                signature.params.push(AbiParam::new(types::I64));
                signature
            })
            .map_err(backend)?,
        create_array_of: module
            .declare_function(alloc::CREATE_ARRAY_OF_SYMBOL, Linkage::Import, &{
                let mut signature = module.make_signature();
                signature.params.push(AbiParam::new(pointer));
                signature.params.push(AbiParam::new(types::I64));
                signature.returns.push(AbiParam::new(types::I64));
                signature
            })
            .map_err(backend)?,
        global_load: module
            .declare_function(GLOBAL_LOAD_IC_SYMBOL, Linkage::Import, &{
                let mut signature = module.make_signature();
                signature.params.push(AbiParam::new(pointer));
                signature.params.push(AbiParam::new(types::I64));
                signature.params.push(AbiParam::new(pointer));
                signature.returns.push(AbiParam::new(types::I64));
                signature
            })
            .map_err(backend)?,
        realms: module
            .declare_data(MULTI_REALM_SYMBOL, Linkage::Import, true, false)
            .map_err(backend)?,
        namespace_load: module
            .declare_function(NAMESPACE_LOAD_IC_SYMBOL, Linkage::Import, &load)
            .map_err(backend)?,
        getter_of: module
            .declare_function(GETTER_OF_IC_SYMBOL, Linkage::Import, &load)
            .map_err(backend)?,
        intrinsics: module
            .declare_data(INTRINSIC_IDS_SYMBOL, Linkage::Import, false, false)
            .map_err(backend)?,
    })
}

/// [`declare_caches`]'s imports, resolved into `func`, and a site record for every named
/// property load and store and every computed store `function` makes, keyed by the instruction
/// (D-463, D-476).
fn caches_in_func<M: cranelift_module::Module>(
    module: &mut M,
    caches: Caches<cranelift_module::FuncId, cranelift_module::DataId>,
    function: &Function,
    made: &mut u64,
    func: &mut cranelift_codegen::ir::Function,
) -> Result<CachesInFunc, CodegenError> {
    let mut sites = HashMap::new();
    let mut namespace = std::collections::HashSet::new();
    // The values a function reads out of a namespace global — `Math`, `JSON`, … (D-479).
    let namespaces: std::collections::HashSet<u32> = function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter_map(|instruction| match &instruction.op {
            Op::GlobalLoad { name } if NAMESPACE_GLOBALS.contains(&name.as_str()) => {
                instruction.result.map(|result| result.index())
            }
            _ => None,
        })
        .collect();
    let intrinsics = intrinsic_callees(function);
    for block in &function.blocks {
        for instruction in &block.instructions {
            // A call of an intrinsic's name (D-487): one word, the bits of the last callee found
            // to be the built-in, first a value no callee can be (the exception signal).
            let guarded = match &instruction.op {
                Op::Call { callee, .. } => intrinsics.contains_key(&callee.index()),
                Op::IntrinsicGuard { .. } => true,
                _ => false,
            };
            if guarded {
                let mut description = cranelift_module::DataDescription::new();
                description.set_align(8);
                description.define(
                    crisol_value::Value::EXCEPTION
                        .to_bits()
                        .to_le_bytes()
                        .to_vec()
                        .into_boxed_slice(),
                );
                let id = module
                    .declare_data(&format!("crisol_ic_{made}"), Linkage::Local, true, false)
                    .map_err(|error| CodegenError::Backend {
                        message: error.to_string(),
                    })?;
                *made += 1;
                module
                    .define_data(id, &description)
                    .map_err(|error| CodegenError::Backend {
                        message: error.to_string(),
                    })?;
                sites.insert(
                    std::ptr::from_ref(instruction) as usize,
                    module.declare_data_in_func(id, func),
                );
                continue;
            }
            let bytes = match &instruction.op {
                // A member of a namespace global — `Math.imul` — reads through a watched slot
                // (D-479); `length` and `prototype`-like keys take the ordinary cache.
                Op::PropertyLoad { object, key }
                    if namespaces.contains(&object.index()) && key.as_str() != "length" =>
                {
                    namespace.insert(std::ptr::from_ref(instruction) as usize);
                    8 * GLOBAL_SITE_WORDS
                }
                Op::PropertyLoad { .. } | Op::PropertyStore { .. } | Op::GetterOf { .. } => {
                    crisol_gc::cell::IC_SITE_BYTES
                }
                // An element store's site (D-476): its first word is the header of a receiver
                // whose present elements may be overwritten in place.
                Op::ComputedStore { .. } => fast::ELEMENT_SITE_BYTES,
                // A global read's site (D-479).
                Op::GlobalLoad { .. } => 8 * GLOBAL_SITE_WORDS,
                // An allocation site's record (D-480).
                op if alloc::has_alloc_site(op) => alloc::ALLOC_SITE_BYTES,
                _ => continue,
            };
            let mut description = cranelift_module::DataDescription::new();
            description.set_align(8);
            description.define_zeroinit(bytes);
            let id = module
                .declare_data(&format!("crisol_ic_{made}"), Linkage::Local, true, false)
                .map_err(|error| CodegenError::Backend {
                    message: error.to_string(),
                })?;
            *made += 1;
            module
                .define_data(id, &description)
                .map_err(|error| CodegenError::Backend {
                    message: error.to_string(),
                })?;
            sites.insert(
                std::ptr::from_ref(instruction) as usize,
                module.declare_data_in_func(id, func),
            );
        }
    }
    Ok(CachesInFunc {
        helpers: Caches {
            load: module.declare_func_in_func(caches.load, func),
            store: module.declare_func_in_func(caches.store, func),
            store_strict: module.declare_func_in_func(caches.store_strict, func),
            chunks: module.declare_data_in_func(caches.chunks, func),
            create_named_closure: module.declare_func_in_func(caches.create_named_closure, func),
            create_cell: module.declare_func_in_func(caches.create_cell, func),
            sole: module.declare_data_in_func(caches.sole, func),
            epoch: module.declare_data_in_func(caches.epoch, func),
            watch_epoch: module.declare_data_in_func(caches.watch_epoch, func),
            create_literal: module.declare_func_in_func(caches.create_literal, func),
            literal_fill: module.declare_func_in_func(caches.literal_fill, func),
            element_store: module.declare_func_in_func(caches.element_store, func),
            element_store_strict: module.declare_func_in_func(caches.element_store_strict, func),
            alloc_free: module.declare_data_in_func(caches.alloc_free, func),
            create_literal_at: module.declare_func_in_func(caches.create_literal_at, func),
            create_cell_at: module.declare_func_in_func(caches.create_cell_at, func),
            create_array_of: module.declare_func_in_func(caches.create_array_of, func),
            write_barrier: module.declare_func_in_func(caches.write_barrier, func),
            construct_this_at: module.declare_func_in_func(caches.construct_this_at, func),
            global_load: module.declare_func_in_func(caches.global_load, func),
            realms: module.declare_data_in_func(caches.realms, func),
            namespace_load: module.declare_func_in_func(caches.namespace_load, func),
            getter_of: module.declare_func_in_func(caches.getter_of, func),
            intrinsics: module.declare_data_in_func(caches.intrinsics, func),
        },
        sites,
        namespace,
        intrinsics,
        fusion: closure_fusion(function),
    })
}

/// The closures a function makes and names in one runtime call (D-478).
///
/// The frontend lowers a function expression as `Closure`, a string constant for its name, a number
/// for its `length`, and `NameClosure` (D-298): an allocation, a string allocation and a call that
/// transitions the closure twice. When those four sit together in one block — nothing between them
/// that could see the closure unnamed — and the name constant is used by nothing else, the closure
/// is made at its final shape with both properties written, by `crisol_create_named_closure`, and
/// the name constant and `NameClosure` are not lowered at all.
#[derive(Debug, Default)]
struct Fusion {
    /// By the closure's IR value: its name and `length`.
    named: HashMap<u32, (String, f64)>,
    /// The instructions the fused call stands in for, by address.
    skip: std::collections::HashSet<usize>,
}

/// Finds [`Fusion`]'s closures in `function`.
fn closure_fusion(function: &Function) -> Fusion {
    let mut uses: HashMap<u32, usize> = HashMap::new();
    for block in &function.blocks {
        let operands = block
            .instructions
            .iter()
            .flat_map(|instruction| instruction.op.operands())
            .chain(block.terminator.operands());
        for operand in operands {
            *uses.entry(operand.index()).or_default() += 1;
        }
    }
    let mut fusion = Fusion::default();
    for block in &function.blocks {
        // The closure made last in this block, while only constants have followed it.
        let mut fresh: Option<u32> = None;
        let mut strings: HashMap<u32, (&str, usize)> = HashMap::new();
        let mut numbers: HashMap<u32, f64> = HashMap::new();
        for instruction in &block.instructions {
            let address = std::ptr::from_ref(instruction) as usize;
            let result = instruction.result.map(|result| result.index());
            match &instruction.op {
                Op::Closure { .. } => fresh = result,
                Op::Const(Constant::String(text)) => {
                    if let Some(result) = result {
                        strings.insert(result, (text.as_str(), address));
                    }
                }
                Op::Const(Constant::Number(number)) => {
                    if let Some(result) = result {
                        numbers.insert(result, *number);
                    }
                }
                Op::Const(_) => {}
                Op::NameClosure {
                    closure,
                    name,
                    length,
                } if fresh == Some(closure.index()) => {
                    if let (Some((text, constant)), Some(number)) =
                        (strings.get(&name.index()), numbers.get(&length.index()))
                        && uses.get(&name.index()) == Some(&1)
                    {
                        fusion
                            .named
                            .insert(closure.index(), ((*text).to_owned(), *number));
                        fusion.skip.insert(*constant);
                        fusion.skip.insert(address);
                    }
                    fresh = None;
                }
                _ => fresh = None,
            }
        }
    }
    fusion
}

/// The inline caches of one function being lowered (D-463).
struct CachesInFunc {
    helpers: Caches<cranelift_codegen::ir::FuncRef, cranelift_codegen::ir::GlobalValue>,
    /// Each named load's and store's site record, by the instruction's address.
    sites: HashMap<usize, cranelift_codegen::ir::GlobalValue>,
    /// The named loads whose site is a watched-slot record: members of a namespace global
    /// (D-479), by the instruction's address.
    namespace: std::collections::HashSet<usize>,
    /// Values read as a property named like an intrinsic (`x.imul`), by IR value: the position in
    /// [`INTRINSICS`] (D-479).
    intrinsics: HashMap<u32, usize>,
    /// The closures made and named in one call (D-478).
    fusion: Fusion,
}

/// Declares the stack limit (D-435) and its span (D-472) as imported data symbols in `module`.
fn declare_stack_limit<M: cranelift_module::Module>(
    module: &mut M,
) -> Result<(cranelift_module::DataId, cranelift_module::DataId), CodegenError> {
    let backend = |error: cranelift_module::ModuleError| CodegenError::Backend {
        message: error.to_string(),
    };
    Ok((
        module
            .declare_data(STACK_LIMIT_SYMBOL, Linkage::Import, true, false)
            .map_err(backend)?,
        module
            .declare_data(STACK_SPAN_SYMBOL, Linkage::Import, true, false)
            .map_err(backend)?,
    ))
}

/// Appends the five operands every compiled function takes.
///
/// One function rather than written out at each backend, because the two must agree exactly:
/// a mismatch would be a call frame read with the wrong layout, which is not a crash but a
/// wrong value.
fn push_fixed_params(signature: &mut cranelift_codegen::ir::Signature, pointer: types::Type) {
    signature.params.push(AbiParam::new(types::I64)); // closure
    signature.params.push(AbiParam::new(types::I64)); // this
    signature.params.push(AbiParam::new(types::I64)); // new.target
    signature.params.push(AbiParam::new(types::I64)); // argc
    signature.params.push(AbiParam::new(pointer)); // argv
    debug_assert_eq!(signature.params.len(), FIXED_PARAMS);
}

/// The linker symbol for a function.
///
/// Derived from the id, not the name. Source names are neither unique nor valid identifiers:
/// two `function (x) {...}` expressions are both "anonymous", a method is "C.method", and a
/// compiler temporary is " tmp0". Naming symbols after them made a program with two anonymous
/// functions fail to compile with a duplicate-symbol error — and a program with two functions
/// of the *same* source name would have been worse, because one would silently win.
///
/// Function zero keeps the name the C entry point calls. The rest carry their source name only
/// as a suffix, so a disassembly is still readable.
fn symbol_name(function: &Function) -> String {
    if function.id.index() == 0 {
        return function.name.clone();
    }
    let readable: String = function
        .name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("crisol_fn{}_{readable}", function.id.index())
}

/// Every piece of text a function names, in the order first seen.
///
/// Property keys **and** string literals, because both become bytes in the object's data
/// section and are reached the same way. Collected before lowering because defining data needs
/// the module, which the lowering deliberately does not hold.
fn keys_of(function: &Function) -> Vec<String> {
    let mut keys = Vec::new();
    // Seen texts by hash (D-449): a scan of `keys` per text was quadratic in the distinct texts a
    // function names, which a generated table of 65,536 strings made billions of comparisons.
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    // Constant-array tables (D-449), which are made here rather than borrowed from `function`.
    let mut tables: std::collections::HashSet<String> = std::collections::HashSet::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            let key = match &instruction.op {
                Op::PropertyLoad { key, .. }
                | Op::PropertyStore { key, .. }
                | Op::PropertyDefine { key, .. }
                | Op::DefineAccessor { key, .. }
                | Op::GlobalLoad { name: key }
                | Op::GlobalStore { name: key, .. }
                | Op::BindGlobal { name: key, .. }
                | Op::GlobalLoadOptional { name: key }
                | Op::WithHas { name: key, .. } => key.as_str(),
                Op::CellLoad { .. } | Op::CellStore { .. } => CELL_KEY,
                Op::Const(Constant::String(text) | Constant::EscapedString(text)) => text.as_str(),
                // A BigInt literal's digits are baked and interned exactly like a string's: the
                // runtime takes a pointer and a length and parses them into a heap cell.
                Op::Const(Constant::BigInt(digits)) => digits.as_str(),
                // A pattern and its flags are interned the same way, so the data section holds
                // one copy of each however often the literal appears.
                Op::CreateRegExp { source, flags, .. } => {
                    for text in [source, flags] {
                        if seen.insert(text.as_str()) {
                            keys.push(text.clone());
                        }
                    }
                    continue;
                }
                // An object literal's key table (D-476), likewise.
                Op::CreateLiteral { keys: names, .. } => {
                    let table = crisol_ir::literal_key_table(names);
                    if !seen.contains(table.as_str()) && tables.insert(table.clone()) {
                        keys.push(table);
                    }
                    continue;
                }
                // A constant array literal's table (D-449) is interned as one text.
                Op::CreateConstantArray { elements } => {
                    if let Some(table) = crisol_ir::TableElement::encode_table(elements)
                        && !seen.contains(table.as_str())
                        && tables.insert(table.clone())
                    {
                        keys.push(table);
                    }
                    continue;
                }
                _ => continue,
            };
            if seen.insert(key) {
                keys.push(key.to_owned());
            }
        }
    }
    keys
}

/// Emits a constant for every key `function` names that has not been emitted already.
///
/// The keys are `Local`, so two modules can each define their own `"length"` without the
/// linker having to pick one. They are not NUL-terminated: the runtime takes a pointer *and* a
/// length, which is what lets a key contain a NUL at all — `obj["a\0b"]` is a legal property
/// name, and a C string could not express it.
fn intern_keys<M: cranelift_module::Module>(
    module: &mut M,
    interned: &mut HashMap<String, cranelift_module::DataId>,
    function: &Function,
) -> Result<(), CodegenError> {
    for text in keys_of(function) {
        if interned.contains_key(&text) {
            continue;
        }
        let mut description = cranelift_module::DataDescription::new();
        description.define(text.as_bytes().to_vec().into_boxed_slice());
        // Numbered rather than named after the key: a property name is any UTF-16 string, and
        // most of them are not legal symbol names.
        let symbol = format!("crisol_key_{}", interned.len());
        let id = module
            .declare_data(&symbol, Linkage::Local, false, false)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        module
            .define_data(id, &description)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        interned.insert(text, id);
    }
    Ok(())
}

/// How many operands every compiled function takes before its JavaScript arguments.
///
/// `(closure, this, new.target, argc, argv)`. **Every** function takes exactly these, whatever
/// its source arity, so a call site never has to know which function it is reaching — which it
/// cannot know for a callback passed to `arr.map`. A convention with the arity baked into the
/// signature cannot express a first-class function at all.
///
/// These five land in registers on all four targets simply by being the first parameters; that
/// is the platform's own convention doing the work, not a choice made here.
const FIXED_PARAMS: usize = 5;

/// The smallest `argv` a caller may pass, in slots.
///
/// Public because the C entry point has to honour it, and it lives in another crate — a second
/// copy of the number is a second thing to keep in step.
///
/// One, and it matters. A parameter is read as `argv[min(i, argc - 1 ... )]` guarded by
/// `i < argc`, and the guard is a *select* rather than a branch — so the load happens either
/// way and has to be in bounds even when the answer is discarded. Clamping the index to zero
/// makes it in bounds for every arity, provided there is always a slot zero to read.
///
/// So a call passing no arguments still reserves one slot. That costs eight bytes of stack and
/// removes a branch from every parameter of every function.
pub const ARGV_MIN_SLOTS: usize = 1;

/// Whether a value of this type could be a reference the collector must trace.
///
/// The slots are declared unconditionally because nothing there knows what they hold. Here the
/// IR does, so a number or a boolean is left out — and that is a real narrowing rather than a
/// guess: these are the types the lattice states, not an inference about bit patterns.
///
/// `Unknown` counts, because it means exactly that.
const fn may_hold_a_reference(ty: crisol_ir::Type) -> bool {
    match ty {
        crisol_ir::Type::Never
        | crisol_ir::Type::Undefined
        | crisol_ir::Type::Null
        | crisol_ir::Type::Bool
        | crisol_ir::Type::Number => false,
        crisol_ir::Type::String | crisol_ir::Type::Object(_) | crisol_ir::Type::Unknown => true,
    }
}

/// A borrowed piece of interned text, so the two lookups read the same.
struct TextRef<'a>(&'a str);

/// What both emitted tables are aligned to.
///
/// They are arrays of 8-byte values — addresses and counts — and the runtime reads them as
/// such. Eight rather than the natural alignment of a row so the count at element zero is
/// aligned too.
const TABLE_ALIGN: u64 = 8;

/// The symbol holding the stack map table a compiled program's collector reads.
pub const STACK_MAP_SYMBOL: &str = "crisol_stack_maps";

/// The data symbol holding every function's source text (D-431), for
/// `Function.prototype.toString`.
pub const SOURCE_TABLE_SYMBOL: &str = "crisol_function_sources";

/// The source table's bytes (D-431). Little-endian `u64` words: the row count `n`, then `n` rows
/// indexed by `FunctionId`, each `offset << 32 | length` into the text that follows the rows (all
/// ones for a function with no source text), then the text — each unit's source **once**, however
/// many functions are ranges of it.
#[must_use]
pub fn source_table(sources: &[(u32, crisol_ir::SourceText)]) -> Vec<u8> {
    let width = sources
        .iter()
        .map(|(index, _)| *index as usize + 1)
        .max()
        .unwrap_or(0);
    let mut rows = vec![u64::MAX; width];
    let mut text: Vec<u8> = Vec::new();
    let mut placed: Vec<(*const u8, usize)> = Vec::new();
    for (index, source) in sources {
        // The runtime reads a row's bytes back unchecked, so a range outside its own text is never
        // written: that function prints as native code instead.
        if source.start > source.end || source.end as usize > source.text.len() {
            continue;
        }
        let key = source.text.as_ptr();
        let base = if let Some((_, base)) = placed.iter().find(|(seen, _)| *seen == key) {
            *base
        } else {
            let base = text.len();
            text.extend_from_slice(source.text.as_bytes());
            placed.push((key, base));
            base
        };
        let start = base + source.start as usize;
        let length = source.end.saturating_sub(source.start) as usize;
        if let (Ok(start), Ok(length)) = (u32::try_from(start), u32::try_from(length)) {
            rows[*index as usize] = (u64::from(start) << 32) | u64::from(length);
        }
    }
    let mut bytes = Vec::with_capacity(8 + width * 8 + text.len());
    bytes.extend_from_slice(&(width as u64).to_le_bytes());
    for row in rows {
        bytes.extend_from_slice(&row.to_le_bytes());
    }
    bytes.extend_from_slice(&text);
    bytes
}

/// Reads the safepoint tables out of a compiled function.
///
/// Read after compilation rather than from the IR, because the offsets only exist once
/// registers have been allocated and live values spilled — the IR knows *which* values are
/// live, and only the machine code knows *where*.
fn read_safepoints(context: &cranelift_codegen::Context) -> Vec<SafepointMap> {
    let Some(compiled) = context.compiled_code() else {
        return Vec::new();
    };
    compiled
        .buffer
        .user_stack_maps()
        .iter()
        .map(|(code_offset, span, map)| SafepointMap {
            code_offset: *code_offset,
            span: *span,
            live_offsets: map.entries().map(|(_, offset)| offset).collect(),
        })
        .collect()
}

/// The runtime symbols the backend emits calls to.
///
/// Exposed so a test can check them against what `crisol-abi` defines. The two sides are
/// connected **only by name**, so a typo on either is silent through every compiler test and
/// fails when someone tries to link a binary.
#[must_use]
pub fn helper_symbols() -> Vec<&'static str> {
    HELPER_SYMBOLS.iter().map(|(_, symbol)| *symbol).collect()
}

/// **Every** runtime symbol generated code may call — the operators, the object helpers and the
/// unary coercions.
///
/// What a JIT has to be handed ([`Jit::new`]): code compiled at run time cannot be linked, so each
/// of these needs an address the caller looked up (D-381). A name missing from what it supplies is
/// a call to address zero, so the runtime checks this list against its table before compiling.
#[must_use]
pub fn runtime_symbols() -> Vec<&'static str> {
    let mut symbols = helper_symbols();
    symbols.extend([
        CREATE_OBJECT_SYMBOL,
        PROPERTY_STORE_SYMBOL,
        DEFINE_ACCESSOR_SYMBOL,
        COMPUTED_DEFINE_ACCESSOR_SYMBOL,
        PROPERTY_LOAD_SYMBOL,
        CLOSURE_CAPTURE_SYMBOL,
        CREATE_CLOSURE_SYMBOL,
        SET_CAPTURE_SYMBOL,
        CLOSURE_CODE_SYMBOL,
        CONSTRUCT_THIS_SYMBOL,
        CONSTRUCT_CODE_SYMBOL,
        CONSTRUCT_RESULT_SYMBOL,
        CREATE_ARRAY_SYMBOL,
        COMPUTED_LOAD_SYMBOL,
        COMPUTED_STORE_SYMBOL,
        STRICT_EQUAL_SYMBOL,
        THROW_SYMBOL,
        PENDING_EXCEPTION_SYMBOL,
        CREATE_STRING_SYMBOL,
        CREATE_BIGINT_SYMBOL,
        TRUTHY_SYMBOL,
        GLOBAL_LOAD_SYMBOL,
        GLOBAL_LOAD_IC_SYMBOL,
        NAMESPACE_LOAD_IC_SYMBOL,
        GETTER_OF_IC_SYMBOL,
        INTRINSIC_IDS_SYMBOL,
        DELETE_SYMBOL,
        SET_PROTOTYPE_SYMBOL,
        NAME_CLOSURE_SYMBOL,
        NAME_COMPUTED_SYMBOL,
        MAKE_GENERATOR_SYMBOL,
        ENUMERATE_SYMBOL,
        ITERATE_SYMBOL,
        ITERATE_OPEN_SYMBOL,
        FUNCTION_KIND_SYMBOL,
        ITERATE_STEP_SYMBOL,
        ITERATE_CLOSE_SYMBOL,
        CREATE_REGEXP_SYMBOL,
        ARRAY_EXTEND_SYMBOL,
        OBJECT_SPREAD_SYMBOL,
        OBJECT_REST_SYMBOL,
        APPLY_SYMBOL,
        APPLY_NEW_TARGET_SYMBOL,
        SLOPPY_THIS_SYMBOL,
        SUPER_RESULT_SYMBOL,
        HIDE_MEMBERS_SYMBOL,
        PROPERTY_DEFINE_SYMBOL,
        COMPUTED_DEFINE_SYMBOL,
        PRECOMPILED_DYNAMIC_SYMBOL,
        ARRAY_INITIALIZE_SYMBOL,
        CREATE_CONSTANT_ARRAY_SYMBOL,
        REST_FROM_SYMBOL,
        CALL_ENTER_SYMBOL,
        CALL_LEAVE_SYMBOL,
        CREATE_ARGUMENTS_SYMBOL,
        PARAM_GET_SYMBOL,
        PARAM_SET_SYMBOL,
        GLOBAL_LOAD_OPTIONAL_SYMBOL,
        RELATIONAL_SYMBOL,
        PROPERTY_STORE_STRICT_SYMBOL,
        COMPUTED_STORE_STRICT_SYMBOL,
        DELETE_STRICT_SYMBOL,
        GLOBAL_STORE_STRICT_SYMBOL,
        GLOBAL_STORE_RESOLVED_SYMBOL,
        GLOBAL_STORE_SYMBOL,
        BIND_GLOBAL_VAR_SYMBOL,
        BIND_GLOBAL_FUNCTION_SYMBOL,
        WITH_HAS_SYMBOL,
        PRIVATE_SET_SYMBOL,
        PRIVATE_ADD_SYMBOL,
        SUPER_LOAD_SYMBOL,
        SUPER_STORE_SYMBOL,
        SUPER_STORE_STRICT_SYMBOL,
        STACK_LIMIT_SYMBOL,
        STACK_SPAN_SYMBOL,
        STACK_OVERFLOW_SYMBOL,
        PROPERTY_LOAD_IC_SYMBOL,
        PROPERTY_STORE_IC_SYMBOL,
        PROPERTY_STORE_IC_STRICT_SYMBOL,
        CELL_CHUNKS_SYMBOL,
        MULTI_REALM_SYMBOL,
        JIT_FUNCTION_TABLE_SYMBOL,
        CREATE_NAMED_CLOSURE_SYMBOL,
        CREATE_CELL_SYMBOL,
        fast::CREATE_LITERAL_SYMBOL,
        fast::LITERAL_FILL_SYMBOL,
        fast::ELEMENT_STORE_SYMBOL,
        fast::ELEMENT_STORE_STRICT_SYMBOL,
        fast::SOLE_RUNTIME_SYMBOL,
        fast::PROTO_EPOCH_SYMBOL,
        fast::WATCH_EPOCH_SYMBOL,
    ]);
    symbols.extend(UNARY_SYMBOLS.iter().map(|(_, symbol)| *symbol));
    symbols.push(CONCAT_PARTS_SYMBOL);
    symbols.push(CREATE_STRING_AT_SYMBOL);
    symbols.push(STRING_IDS_SYMBOL);
    symbols.extend(STRING_METHODS.iter().map(|(_, _, symbol)| *symbol));
    symbols
}

/// The Cranelift backend.
///
/// `Debug` reports what it is targeting and nothing else: an `ObjectModule` holds every
/// function emitted so far, and printing that would bury a test failure under a megabyte of
/// machine code.
pub struct Cranelift {
    triple: String,
    /// One row per live value at one safepoint, accumulated until [`Backend::finish`] can
    /// write them out with relocations.
    rows: Vec<(cranelift_module::FuncId, u32, u32, u32)>,
    module: ObjectModule,
    context: FunctionBuilderContext,
    /// The runtime helpers, one per operator that cannot be a native instruction.
    ///
    /// One symbol each rather than a single `crisol_binary(op, a, b)`: an opcode passed at
    /// runtime would be a branch the linker cannot see through, and a separate symbol is what
    /// lets a later pass replace an individual operator without touching the others.
    helpers: HashMap<BinaryOp, cranelift_module::FuncId>,
    /// The object helpers, declared once for the module.
    objects: ObjectHelpers<cranelift_module::FuncId>,
    /// Property keys already emitted as data, so a key used twice is one constant.
    keys: HashMap<String, cranelift_module::DataId>,
    /// The stack limit every prologue compares against (D-435), and its span (D-472).
    stack_limit: (cranelift_module::DataId, cranelift_module::DataId),
    /// The inline-cache imports (D-463).
    caches: Caches<cranelift_module::FuncId, cranelift_module::DataId>,
    /// Inline-cache site records made so far, which names the next.
    sites: u64,
    /// The word each short string literal's text keeps its last string in (D-485), shared by
    /// every site of the same text.
    literal_words: HashMap<String, cranelift_module::DataId>,
    /// The program's function table and the multi-realm flag, which calls read directly (D-463).
    direct: (cranelift_module::DataId, cranelift_module::DataId),
    /// Each compiled function against the `FunctionId` it answers to.
    ///
    /// Kept by id rather than by compile order: `finish` writes them into a table the runtime
    /// indexes with the id a closure carries, so the two have to agree on more than sequence.
    functions: Vec<(u32, cranelift_module::FuncId)>,
    /// Each compiled function's `[[SourceText]]`, against its `FunctionId` (D-431).
    sources: Vec<(u32, crisol_ir::SourceText)>,
    /// Whether sloppy functions record their activations (D-450): see
    /// [`Cranelift::set_call_tracking`].
    track_calls: bool,
    /// Each specialised entry (D-479), by the function index it specialises: its symbol and the
    /// facts its parameters arrive with.
    special: HashMap<u32, (cranelift_module::FuncId, Vec<crisol_opt::Fact>)>,
}

impl std::fmt::Debug for Cranelift {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cranelift")
            .field("triple", &self.triple)
            .finish_non_exhaustive()
    }
}

impl Cranelift {
    /// A backend emitting for `triple`.
    ///
    /// # Errors
    ///
    /// [`CodegenError::UnknownTarget`] when the triple is not one Cranelift can target here.
    pub fn new(triple: &str) -> Result<Self, CodegenError> {
        let parsed: target_lexicon::Triple =
            triple.parse().map_err(|_| CodegenError::UnknownTarget {
                triple: triple.to_owned(),
            })?;

        // Stack maps are **not** a global flag in this version of Cranelift — they are
        // requested per value, via `declare_value_needs_stack_map`. That turns out to be the
        // better fit: §M11 made safepoints carry an explicit live set, and this API wants
        // exactly that set rather than a whole-function switch. Asking for a flag named
        // `enable_safepoints` fails, which is how this was found.
        // Position-independent code, because the object has to *call* the runtime helpers.
        // Without this the linker refuses with "illegal text-relocations" on macOS and
        // silently produces a non-PIE elsewhere — the first program that used `+` failed to
        // link, while one using only `-` succeeded, because only the former emits a call.
        let mut flags = settings::builder();
        flags
            .set("is_pic", "true")
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        // Frame pointers, because the collector walks native frames to find return addresses
        // and there is no other portable way to do it. Off by default — a frame pointer costs
        // a register, which matters for code that is never unwound and does not matter at all
        // for code that must be.
        flags
            .set("preserve_frame_pointers", "true")
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        flags
            .set("opt_level", OPT_LEVEL)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        let isa = cranelift_codegen::isa::lookup(parsed.clone())
            .map_err(|_| CodegenError::UnknownTarget {
                triple: triple.to_owned(),
            })?
            .finish(settings::Flags::new(flags))
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;

        let builder = ObjectBuilder::new(isa, "crisol", cranelift_module::default_libcall_names())
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        let mut module = ObjectModule::new(builder);

        // Every operator that is not a native instruction is a call, declared as an import so
        // the runtime supplies it at link time.
        //
        // `+` because it may concatenate (D-79). `%` and `**` because they are libm calls.
        // The bitwise operators because `ToInt32` wraps **modulo 2^32** — Cranelift's
        // float-to-int conversion saturates, so `1e10 | 0` would come out clamped rather than
        // wrapped, which is a wrong number rather than a slow one.
        let mut signature = module.make_signature();
        signature.params.push(AbiParam::new(types::I64));
        signature.params.push(AbiParam::new(types::I64));
        signature.returns.push(AbiParam::new(types::I64));
        let mut helpers = HashMap::new();
        for (op, symbol) in HELPER_SYMBOLS {
            let id = module
                .declare_function(symbol, Linkage::Import, &signature)
                .map_err(|error| CodegenError::Backend {
                    message: error.to_string(),
                })?;
            helpers.insert(*op, id);
        }
        let objects = declare_object_helpers(&mut module)?;
        let stack_limit = declare_stack_limit(&mut module)?;
        let caches = declare_caches(&mut module)?;
        let backend = |error: cranelift_module::ModuleError| CodegenError::Backend {
            message: error.to_string(),
        };
        let direct = (
            module
                .declare_data(FUNCTION_TABLE_SYMBOL, Linkage::Export, false, false)
                .map_err(backend)?,
            module
                .declare_data(MULTI_REALM_SYMBOL, Linkage::Import, true, false)
                .map_err(backend)?,
        );

        Ok(Self {
            caches,
            sites: 0,
            literal_words: HashMap::new(),
            direct,
            triple: triple.to_owned(),
            rows: Vec::new(),
            module,
            context: FunctionBuilderContext::new(),
            helpers,
            objects,
            keys: HashMap::new(),
            stack_limit,
            functions: Vec::new(),
            sources: Vec::new(),
            track_calls: false,
            special: HashMap::new(),
        })
    }

    /// Declares the specialised entry of `function` (D-479), whose parameters arrive with the
    /// facts `params` — an int32 as an `i32`, any other number as an `f64`, anything else boxed —
    /// after the closure and `this`. Every specialised entry is declared before any function is
    /// compiled, so a call site can reach one compiled later.
    ///
    /// # Errors
    ///
    /// [`CodegenError::Backend`] when the module refuses the declaration.
    pub fn declare_specialised(
        &mut self,
        function: &Function,
        params: &[crisol_opt::Fact],
    ) -> Result<(), CodegenError> {
        let signature = self.special_signature(params);
        let id = self
            .module
            .declare_function(
                &format!("{}_special", symbol_name(function)),
                Linkage::Local,
                &signature,
            )
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        self.special
            .insert(function.id.index(), (id, params.to_vec()));
        Ok(())
    }

    /// A specialised entry's signature: closure, `this`, then each parameter in its
    /// representation; a boxed result.
    fn special_signature(&self, params: &[crisol_opt::Fact]) -> cranelift_codegen::ir::Signature {
        let mut signature = self.module.make_signature();
        signature.params.push(AbiParam::new(types::I64));
        signature.params.push(AbiParam::new(types::I64));
        for param in params {
            signature
                .params
                .push(AbiParam::new(numeric::abi_repr(*param).clif_type()));
        }
        signature.returns.push(AbiParam::new(types::I64));
        signature
    }

    /// Makes every sloppy ordinary function compiled from now on record its activation — its
    /// closure, its arguments and its frame — on entry, and drop it on return (D-450), which is what
    /// `f.caller` and `f.arguments` read. Off by default: a program that never reads either pays
    /// nothing, not even the two calls.
    pub fn set_call_tracking(&mut self, on: bool) {
        self.track_calls = on;
    }
}

impl Cranelift {
    /// Writes the stack map table into the object as a data symbol.
    ///
    /// **One row per live value per safepoint**, flat, rather than a nested structure with
    /// variable-length lists. A flat table costs a few bytes and needs no length-prefix parsing
    /// in the runtime — and the runtime reading it will be walking a stack at a moment when the
    /// heap is mid-collection, which is the worst possible place for a parser bug.
    ///
    /// The function address in each row is a **relocation**: the linker fills it in, because
    /// nothing here knows where the code will land. That is the same job Go's linker does for
    /// `pclntab`.
    ///
    /// Little-endian is written explicitly rather than using native byte order: the object is
    /// for the *target*, which need not be the host. All four targets are little-endian today,
    /// so this cannot currently be observed — which is exactly why it would be a difficult bug
    /// to find later.
    /// Writes the addresses of the compiled functions into the object as a data symbol.
    ///
    /// Indexed by `FunctionId`, because that is what a closure carries. A gap — an id nothing
    /// compiled — stays zero rather than being left out, so the index still lines up; the
    /// runtime turns a zero entry into `crisol_not_a_function`, which makes a hole a defined
    /// outcome rather than a jump to address zero.
    ///
    /// Same layout as the stack map table: element zero is the count, the rows follow.
    fn emit_function_table(&mut self) -> Result<(), CodegenError> {
        let width = self
            .functions
            .iter()
            .map(|(index, _)| *index as usize + 1)
            .max()
            .unwrap_or(0);

        let mut description = cranelift_module::DataDescription::new();
        description.set_align(TABLE_ALIGN);
        let mut bytes = Vec::with_capacity(8 + width * 8);
        bytes.extend_from_slice(&(width as u64).to_le_bytes());
        bytes.extend_from_slice(&vec![0u8; width * 8]);
        description.define(bytes.into_boxed_slice());

        for (index, function) in &self.functions {
            let at = 8 + *index as usize * 8;
            let reference = self
                .module
                .declare_func_in_data(*function, &mut description);
            description.write_function_addr(u32::try_from(at).unwrap_or(u32::MAX), reference);
        }

        let id = self
            .module
            .declare_data(FUNCTION_TABLE_SYMBOL, Linkage::Export, false, false)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        self.module
            .define_data(id, &description)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        Ok(())
    }

    /// Writes every function's source text into the object as a data symbol (D-431) —
    /// [`SOURCE_TABLE_SYMBOL`], laid out as [`source_table`] describes.
    fn emit_source_table(&mut self) -> Result<(), CodegenError> {
        let mut description = cranelift_module::DataDescription::new();
        description.set_align(TABLE_ALIGN);
        description.define(source_table(&self.sources).into_boxed_slice());
        let id = self
            .module
            .declare_data(SOURCE_TABLE_SYMBOL, Linkage::Export, false, false)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        self.module
            .define_data(id, &description)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        Ok(())
    }

    fn emit_stack_map_table(&mut self) -> Result<(), CodegenError> {
        let mut description = cranelift_module::DataDescription::new();
        // **Without this the symbol may land at an odd address.** Cranelift defaults a data
        // object to no declared alignment, and both tables are read as arrays of 8-byte
        // values — so the runtime's `from_raw_parts` asserts on a misaligned pointer, even for
        // an empty table. It happened to land aligned for every program until one did not,
        // which is the worst way for this to be found.
        description.set_align(TABLE_ALIGN);
        let count = u64::try_from(self.rows.len()).unwrap_or(0);
        // **Twenty-four bytes per row**, matching `StackMapRow`'s `#[repr(C)]`: an eight-byte
        // function pointer, three `u32`s (code offset, frame offset, frame size), and four bytes of
        // padding so the next row's pointer stays eight-aligned.
        let mut bytes = Vec::with_capacity(8 + self.rows.len() * 24);
        bytes.extend_from_slice(&count.to_le_bytes());

        // The function addresses are written as zeroes and then relocated; the offsets are
        // known now.
        let mut relocations = Vec::with_capacity(self.rows.len());
        for (index, (function, code_offset, frame_offset, frame_size)) in
            self.rows.iter().enumerate()
        {
            let at = 8 + index * 24;
            bytes.extend_from_slice(&0u64.to_le_bytes());
            bytes.extend_from_slice(&code_offset.to_le_bytes());
            bytes.extend_from_slice(&frame_offset.to_le_bytes());
            bytes.extend_from_slice(&frame_size.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            relocations.push((u32::try_from(at).unwrap_or(u32::MAX), *function));
        }

        description.define(bytes.into_boxed_slice());
        for (at, function) in relocations {
            let reference = self.module.declare_func_in_data(function, &mut description);
            description.write_function_addr(at, reference);
        }

        let id = self
            .module
            .declare_data(STACK_MAP_SYMBOL, Linkage::Export, false, false)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        self.module
            .define_data(id, &description)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        Ok(())
    }
}

impl Backend for Cranelift {
    fn compile(&mut self, function: &Function) -> Result<Report, CodegenError> {
        self.compile_with_facts(function, None)
    }

    fn finish(self) -> Result<Vec<u8>, CodegenError> {
        self.finish_module()
    }
}

impl Cranelift {
    /// [`Backend::compile`] with what the typer (`crisol_opt`, D-475) found in `function`: its
    /// int32 and number values get native registers and its number-only slots leave the stack
    /// maps. `None` compiles exactly as [`Backend::compile`] does.
    ///
    /// # Errors
    ///
    /// As [`Backend::compile`].
    pub fn compile_with_facts(
        &mut self,
        function: &Function,
        facts: Option<&crisol_opt::Facts>,
    ) -> Result<Report, CodegenError> {
        self.compile_entry(function, facts, None)
    }

    /// Compiles the specialised entry [`Cranelift::declare_specialised`] declared for `function`
    /// (D-479), from the IR and facts the typer found for it with its parameters' facts.
    ///
    /// # Errors
    ///
    /// As [`Backend::compile`], and [`CodegenError::Backend`] for an entry never declared.
    pub fn compile_specialised(
        &mut self,
        function: &Function,
        facts: &crisol_opt::Facts,
    ) -> Result<Report, CodegenError> {
        let params = self
            .special
            .get(&function.id.index())
            .map(|(_, params)| params.clone())
            .ok_or_else(|| CodegenError::Backend {
                message: format!("{}: no specialised entry declared", function.name),
            })?;
        self.compile_entry(function, Some(facts), Some(&params))
    }

    fn compile_entry(
        &mut self,
        function: &Function,
        facts: Option<&crisol_opt::Facts>,
        special: Option<&[crisol_opt::Fact]>,
    ) -> Result<Report, CodegenError> {
        let signature = if let Some(params) = special {
            self.special_signature(params)
        } else {
            let mut signature = self.module.make_signature();
            push_fixed_params(&mut signature, self.module.target_config().pointer_type());
            signature.returns.push(AbiParam::new(types::I64));
            signature
        };

        // **`Hidden`, not `Export`** — the stack map table holds a relocated pointer to each
        // function, and `row.function + code_offset` must equal the *return address* the collector
        // reads off a live frame. `Export` makes the symbol a preemptible global: in a PIE (the
        // default link on Linux, and mandatory for a Windows PE), the absolute relocation that fills
        // the table binds to the symbol's *dynamic* definition — a canonical/PLT address that is not
        // where the function actually executes — so no row ever matches a frame and every value a
        // running program held in a compiled frame is freed under GC stress (D-371). Mach-O's
        // two-level namespace binds the same relocation locally, which is why macOS never saw it.
        // `Hidden` keeps the symbol visible to the static linker (the C entry shim calls
        // `crisol_program` by name) but non-preemptible and out of the dynamic table, so the
        // relocation resolves to the real entry on every format.
        let id = if special.is_some() {
            self.special[&function.id.index()].0
        } else {
            self.module
                .declare_function(&symbol_name(function), Linkage::Hidden, &signature)
                .map_err(|error| CodegenError::Backend {
                    message: error.to_string(),
                })?
        };

        let mut context = cranelift_codegen::Context::new();
        context.func.signature = signature;
        let frontend_config = self.module.target_config();
        let helpers: HashMap<BinaryOp, cranelift_codegen::ir::FuncRef> = self
            .helpers
            .iter()
            .map(|(op, id)| {
                (
                    *op,
                    self.module.declare_func_in_func(*id, &mut context.func),
                )
            })
            .collect();
        intern_keys(&mut self.module, &mut self.keys, function)?;
        let interned: Vec<(String, cranelift_module::DataId)> = keys_of(function)
            .into_iter()
            .map(|text| {
                let id = self.keys[&text];
                (text, id)
            })
            .collect();
        let keys: HashMap<String, cranelift_codegen::ir::GlobalValue> = interned
            .into_iter()
            .map(|(text, id)| {
                (
                    text,
                    self.module.declare_data_in_func(id, &mut context.func),
                )
            })
            .collect();
        let stack_limit = (
            self.module
                .declare_data_in_func(self.stack_limit.0, &mut context.func),
            self.module
                .declare_data_in_func(self.stack_limit.1, &mut context.func),
        );
        let caches = caches_in_func(
            &mut self.module,
            self.caches,
            function,
            &mut self.sites,
            &mut context.func,
        )?;
        let collections =
            collections::collection_calls(&mut self.module, function, &mut context.func)?;
        let strings = strings::string_calls(&mut self.module, function, &mut context.func)?;
        // Chains of string `+` joined in one call (D-485), where the typer ran.
        let concat = if facts.is_some() {
            concat::plan(function)
        } else {
            concat::ConcatPlan::default()
        };
        let concat_parts = if concat.ends.is_empty() {
            None
        } else {
            let mut signature = self.module.make_signature();
            signature
                .params
                .push(AbiParam::new(frontend_config.pointer_type()));
            signature.params.push(AbiParam::new(types::I64));
            signature.returns.push(AbiParam::new(types::I64));
            let id = self
                .module
                .declare_function(CONCAT_PARTS_SYMBOL, Linkage::Import, &signature)
                .map_err(|error| CodegenError::Backend {
                    message: error.to_string(),
                })?;
            Some(self.module.declare_func_in_func(id, &mut context.func))
        };
        let literals = literal_words(
            &mut self.module,
            &mut self.literal_words,
            function,
            &mut context.func,
        )?;
        let direct = Some((
            self.module
                .declare_data_in_func(self.direct.0, &mut context.func),
            self.module
                .declare_data_in_func(self.direct.1, &mut context.func),
            0,
        ));
        let objects = ObjectHelpers {
            create: self
                .module
                .declare_func_in_func(self.objects.create, &mut context.func),
            store: self
                .module
                .declare_func_in_func(self.objects.store, &mut context.func),
            define_accessor: self
                .module
                .declare_func_in_func(self.objects.define_accessor, &mut context.func),
            computed_define_accessor: self
                .module
                .declare_func_in_func(self.objects.computed_define_accessor, &mut context.func),
            load: self
                .module
                .declare_func_in_func(self.objects.load, &mut context.func),
            capture: self
                .module
                .declare_func_in_func(self.objects.capture, &mut context.func),
            create_closure: self
                .module
                .declare_func_in_func(self.objects.create_closure, &mut context.func),
            set_capture: self
                .module
                .declare_func_in_func(self.objects.set_capture, &mut context.func),
            code: self
                .module
                .declare_func_in_func(self.objects.code, &mut context.func),
            construct_this: self
                .module
                .declare_func_in_func(self.objects.construct_this, &mut context.func),
            construct_code: self
                .module
                .declare_func_in_func(self.objects.construct_code, &mut context.func),
            construct_result: self
                .module
                .declare_func_in_func(self.objects.construct_result, &mut context.func),
            create_array: self
                .module
                .declare_func_in_func(self.objects.create_array, &mut context.func),
            computed_load: self
                .module
                .declare_func_in_func(self.objects.computed_load, &mut context.func),
            computed_store: self
                .module
                .declare_func_in_func(self.objects.computed_store, &mut context.func),
            strict_equal: self
                .module
                .declare_func_in_func(self.objects.strict_equal, &mut context.func),
            throw: self
                .module
                .declare_func_in_func(self.objects.throw, &mut context.func),
            pending: self
                .module
                .declare_func_in_func(self.objects.pending, &mut context.func),
            create_string: self
                .module
                .declare_func_in_func(self.objects.create_string, &mut context.func),
            create_bigint: self
                .module
                .declare_func_in_func(self.objects.create_bigint, &mut context.func),
            truthy: self
                .module
                .declare_func_in_func(self.objects.truthy, &mut context.func),
            global_load: self
                .module
                .declare_func_in_func(self.objects.global_load, &mut context.func),
            delete: self
                .module
                .declare_func_in_func(self.objects.delete, &mut context.func),
            set_prototype: self
                .module
                .declare_func_in_func(self.objects.set_prototype, &mut context.func),
            name_closure: self
                .module
                .declare_func_in_func(self.objects.name_closure, &mut context.func),
            name_computed: self
                .module
                .declare_func_in_func(self.objects.name_computed, &mut context.func),
            make_generator: self
                .module
                .declare_func_in_func(self.objects.make_generator, &mut context.func),
            enumerate: self
                .module
                .declare_func_in_func(self.objects.enumerate, &mut context.func),
            iterate: self
                .module
                .declare_func_in_func(self.objects.iterate, &mut context.func),
            iterate_open: self
                .module
                .declare_func_in_func(self.objects.iterate_open, &mut context.func),
            function_kind: self
                .module
                .declare_func_in_func(self.objects.function_kind, &mut context.func),
            iterate_step: self
                .module
                .declare_func_in_func(self.objects.iterate_step, &mut context.func),
            iterate_close: self
                .module
                .declare_func_in_func(self.objects.iterate_close, &mut context.func),
            create_regexp: self
                .module
                .declare_func_in_func(self.objects.create_regexp, &mut context.func),
            array_extend: self
                .module
                .declare_func_in_func(self.objects.array_extend, &mut context.func),
            object_spread: self
                .module
                .declare_func_in_func(self.objects.object_spread, &mut context.func),
            object_rest: self
                .module
                .declare_func_in_func(self.objects.object_rest, &mut context.func),
            apply: self
                .module
                .declare_func_in_func(self.objects.apply, &mut context.func),
            apply_new_target: self
                .module
                .declare_func_in_func(self.objects.apply_new_target, &mut context.func),
            sloppy_this: self
                .module
                .declare_func_in_func(self.objects.sloppy_this, &mut context.func),
            super_result: self
                .module
                .declare_func_in_func(self.objects.super_result, &mut context.func),
            hide_members: self
                .module
                .declare_func_in_func(self.objects.hide_members, &mut context.func),
            property_define: self
                .module
                .declare_func_in_func(self.objects.property_define, &mut context.func),
            precompiled_dynamic: self
                .module
                .declare_func_in_func(self.objects.precompiled_dynamic, &mut context.func),
            array_initialize: self
                .module
                .declare_func_in_func(self.objects.array_initialize, &mut context.func),
            create_constant_array: self
                .module
                .declare_func_in_func(self.objects.create_constant_array, &mut context.func),
            computed_define: self
                .module
                .declare_func_in_func(self.objects.computed_define, &mut context.func),
            private_set: self
                .module
                .declare_func_in_func(self.objects.private_set, &mut context.func),
            private_add: self
                .module
                .declare_func_in_func(self.objects.private_add, &mut context.func),
            super_load: self
                .module
                .declare_func_in_func(self.objects.super_load, &mut context.func),
            super_store: self
                .module
                .declare_func_in_func(self.objects.super_store, &mut context.func),
            super_store_strict: self
                .module
                .declare_func_in_func(self.objects.super_store_strict, &mut context.func),
            create_arguments: self
                .module
                .declare_func_in_func(self.objects.create_arguments, &mut context.func),
            param_get: self
                .module
                .declare_func_in_func(self.objects.param_get, &mut context.func),
            param_set: self
                .module
                .declare_func_in_func(self.objects.param_set, &mut context.func),
            rest_from: self
                .module
                .declare_func_in_func(self.objects.rest_from, &mut context.func),
            call_enter: self
                .module
                .declare_func_in_func(self.objects.call_enter, &mut context.func),
            call_leave: self
                .module
                .declare_func_in_func(self.objects.call_leave, &mut context.func),
            global_load_optional: self
                .module
                .declare_func_in_func(self.objects.global_load_optional, &mut context.func),
            relational: self
                .module
                .declare_func_in_func(self.objects.relational, &mut context.func),
            store_strict: self
                .module
                .declare_func_in_func(self.objects.store_strict, &mut context.func),
            computed_store_strict: self
                .module
                .declare_func_in_func(self.objects.computed_store_strict, &mut context.func),
            delete_strict: self
                .module
                .declare_func_in_func(self.objects.delete_strict, &mut context.func),
            global_store_strict: self
                .module
                .declare_func_in_func(self.objects.global_store_strict, &mut context.func),
            global_store_resolved: self
                .module
                .declare_func_in_func(self.objects.global_store_resolved, &mut context.func),
            global_store: self
                .module
                .declare_func_in_func(self.objects.global_store, &mut context.func),
            bind_global_var: self
                .module
                .declare_func_in_func(self.objects.bind_global_var, &mut context.func),
            bind_global_function: self
                .module
                .declare_func_in_func(self.objects.bind_global_function, &mut context.func),
            with_has: self
                .module
                .declare_func_in_func(self.objects.with_has, &mut context.func),
            stack_overflow: self
                .module
                .declare_func_in_func(self.objects.stack_overflow, &mut context.func),
            unary: self
                .objects
                .unary
                .iter()
                .map(|(op, id)| {
                    (
                        *op,
                        self.module.declare_func_in_func(*id, &mut context.func),
                    )
                })
                .collect(),
        };
        // The specialised entries this function's calls can reach directly (D-479).
        let mut direct_entries = HashMap::new();
        if let Some(facts) = facts {
            for block in &function.blocks {
                for instruction in &block.instructions {
                    if let Op::Call { callee, .. } = &instruction.op
                        && let Some((target, _)) = crisol_opt::direct_callee(facts, *callee)
                        && let Some((entry, params)) = self.special.get(&target)
                        && !direct_entries.contains_key(&target)
                    {
                        let entry = self.module.declare_func_in_func(*entry, &mut context.func);
                        direct_entries.insert(target, (entry, params.clone()));
                    }
                }
            }
        }
        let pointer = frontend_config.pointer_type();
        // Every indirect call goes through this one signature. That it is the *same* signature
        // every compiled function is defined with is the whole point of the convention — the
        // two are built by `push_fixed_params` so they cannot drift apart.
        let mut uniform = self.module.make_signature();
        push_fixed_params(&mut uniform, pointer);
        uniform.returns.push(AbiParam::new(types::I64));
        let uniform = context.func.import_signature(uniform);
        let builder = FunctionBuilder::new(&mut context.func, &mut self.context);
        let mut lowering = Lowering {
            builder,
            slots: HashMap::new(),
            values: HashMap::new(),
            closure: None,
            types: HashMap::new(),
            holes: std::collections::HashSet::new(),
            blocks: HashMap::new(),
            helpers,
            objects,
            keys,
            stack_limit,
            caches,
            collections,
            strings,
            concat,
            concat_parts,
            literals,
            direct,
            pointer,
            uniform,
            // Ahead of time a closure names its function by its own id: the table the program
            // registers is indexed exactly that way.
            function_base: 0,
            track_calls: self.track_calls,
            facts,
            unboxed: HashMap::new(),
            reference_slots: std::collections::HashSet::new(),
            direct_entries,
            special,
        };
        lowering.lower(function)?;
        // `finalize` needs the target's frontend config in this version — it is what decides
        // pointer width for the safepoint spill slots it inserts.
        lowering.builder.finalize(frontend_config);
        warm_large_layout(&mut context.func);

        // Counted before `define_function` consumes the context. Read from the DFG, which is
        // where `declare_value_needs_stack_map` actually records them.
        let stack_map_entries: usize = context
            .func
            .layout
            .blocks()
            .flat_map(|block| context.func.layout.block_insts(block))
            .filter_map(|inst| context.func.dfg.user_stack_map_entries(inst))
            .map(<[_]>::len)
            .sum();

        self.module
            .define_function(id, &mut context)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        // Only the generic entry is in the function table a closure's calls index.
        if special.is_none() {
            self.functions.push((function.id.index(), id));
            if let Some(source) = &function.source {
                self.sources.push((function.id.index(), source.clone()));
            }
        }
        let safepoints = read_safepoints(&context);
        // `map.span` is the size of the stack region the safepoint's offsets are measured within —
        // the function's frame size. It rides into each row so the collector can reach a live slot
        // from this function's own frame pointer (`fp + 16 - span + frame_offset`) rather than its
        // callee's, which on aarch64-linux does not keep its frame record at the top of its frame
        // (D-371/D-144).
        for map in &safepoints {
            for offset in &map.live_offsets {
                self.rows.push((id, map.code_offset, *offset, map.span));
            }
        }
        Ok(Report {
            safepoints,
            stack_map_entries,
        })
    }

    fn finish_module(mut self) -> Result<Vec<u8>, CodegenError> {
        self.emit_stack_map_table()?;
        self.emit_function_table()?;
        // Only a program that wrote a function has source text to keep (D-431); the entry point
        // registers the table under the same condition.
        if !self.sources.is_empty() {
            self.emit_source_table()?;
        }
        self.module
            .finish()
            .emit()
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })
    }
}

/// One function's worth of lowering state.
struct Lowering<'a> {
    builder: FunctionBuilder<'a>,
    /// IR slot to Cranelift variable.
    slots: HashMap<u32, Variable>,
    /// IR value to Cranelift value.
    values: HashMap<u32, ClifValue>,
    /// IR value to the type the IR gave it.
    ///
    /// Carried because several lowerings are only correct for a *known* type. `===` is the
    /// clearest case: on two numbers it is `f64` equality, and on boxed values of unknown type
    /// it is not. Without this the backend would have to refuse both.
    types: HashMap<u32, crisol_ir::Type>,
    /// The IR values that are the array-hole constant: `CreateArray` leaves those elements as the
    /// holes a fresh array already has instead of writing them (D-449).
    holes: std::collections::HashSet<u32>,
    /// IR block to Cranelift block.
    blocks: HashMap<u32, cranelift_codegen::ir::Block>,
    /// The function's own closure, as it arrived — what a generator's outer stub hands
    /// `crisol_make_generator` so the generator inherits the function's `prototype` (D-401).
    closure: Option<ClifValue>,
    /// The declared helpers, resolved into this function.
    helpers: HashMap<BinaryOp, cranelift_codegen::ir::FuncRef>,
    /// The object helpers, resolved into this function.
    objects: ObjectHelpers<cranelift_codegen::ir::FuncRef>,
    /// Each property key this function names, as the address of its constant.
    keys: HashMap<String, cranelift_codegen::ir::GlobalValue>,
    /// The address of the stack limit the prologue compares the stack pointer against (D-435).
    stack_limit: (
        cranelift_codegen::ir::GlobalValue,
        cranelift_codegen::ir::GlobalValue,
    ),
    /// The inline caches' imports and site records (D-463).
    caches: CachesInFunc,
    /// The direct-call imports of `Map`/`Set` methods, when this function may make one (D-484).
    collections: Option<collections::CollectionCalls>,
    /// The direct-call imports of `String.prototype` methods, when this function may make one
    /// (D-485).
    strings: Option<strings::StringCalls>,
    /// The chains of string `+` joined in one call (D-485).
    concat: concat::ConcatPlan,
    /// `crisol_concat_parts`, when [`Lowering::concat`] has a chain.
    concat_parts: Option<cranelift_codegen::ir::FuncRef>,
    /// Each short string literal's word (D-485) and `crisol_create_string_at`, when the function
    /// has one.
    literals: Option<(
        HashMap<String, cranelift_codegen::ir::GlobalValue>,
        cranelift_codegen::ir::FuncRef,
    )>,
    /// The function table and the multi-realm flag, when calls read a closure's code directly,
    /// and the function index the table's first entry has: zero for the program's table,
    /// [`JIT_FUNCTION_BASE`] for the thread's table of run-time code (D-478).
    direct: Option<(
        cranelift_codegen::ir::GlobalValue,
        cranelift_codegen::ir::GlobalValue,
        u32,
    )>,
    /// The target's pointer type, for materialising those addresses.
    pointer: cranelift_codegen::ir::Type,
    /// The signature every indirect call goes through.
    uniform: cranelift_codegen::ir::SigRef,
    /// Added to every `FunctionId` a closure names. Zero ahead of time; for code compiled at run
    /// time it moves the unit's functions into an index space of their own, so a closure the JIT
    /// makes never names one of the program's functions (D-381).
    function_base: u32,
    /// Record each sloppy function's activation for `f.caller`/`f.arguments` (D-450).
    track_calls: bool,
    /// What the typer found (D-475), when the function went through it.
    facts: Option<&'a crisol_opt::Facts>,
    /// IR values that also exist unboxed — an `i32` or an `f64` — beside their boxed form in
    /// `values` (D-475). The boxed form of a value defined unboxed is a conversion Cranelift drops
    /// when nothing uses it.
    unboxed: HashMap<u32, (numeric::Repr, ClifValue)>,
    /// Slots that can hold a reference: filled by the prologue, or stored a value of a type that
    /// can be one. Only these are in the stack maps (D-475).
    reference_slots: std::collections::HashSet<u32>,
    /// The specialised entries (D-479) this function's calls can reach, by function index: each
    /// one's reference and the facts its parameters must satisfy.
    direct_entries: HashMap<u32, (cranelift_codegen::ir::FuncRef, Vec<crisol_opt::Fact>)>,
    /// When this is a specialised entry: its parameters' facts, which say how each arrives.
    special: Option<&'a [crisol_opt::Fact]>,
}

impl Lowering<'_> {
    /// The stack guard (D-435): one load, one compare and a branch to a cold block that raises the
    /// `RangeError` and returns its exception signal, so deep recursion throws instead of running
    /// off the end of the stack.
    ///
    /// The stack pointer is read once Cranelift's own prologue has set up the frame — this frame
    /// included — and compared with the thread's limit, which the runtime places far enough above
    /// the real end of the stack for the native code a call reaches (and the throw itself) to run.
    /// A limit of zero, which a thread the runtime never set up has, never trips. Nothing is live
    /// yet, so the cold call carries no stack map and the frame walk passes it like any other.
    fn stack_guard(&mut self) {
        let address = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.stack_limit.0);
        let limit = self
            .builder
            .ins()
            .load(self.pointer, MemFlagsData::trusted(), address, 0);
        let address = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.stack_limit.1);
        let span = self
            .builder
            .ins()
            .load(self.pointer, MemFlagsData::trusted(), address, 0);
        let stack = self.builder.ins().get_stack_pointer(self.pointer);
        // Within `[limit, limit + span)` is the main thread with room to spare, decided here. Below
        // the limit (the difference wraps) or above the main stack (another thread's stack, which
        // the shared limit says nothing about) asks the runtime, which checks the thread's own
        // limit and answers the exception signal or `undefined` (D-472).
        let above = self.builder.ins().isub(stack, limit);
        let outside = self.builder.ins().icmp(
            cranelift_codegen::ir::condcodes::IntCC::UnsignedGreaterThanOrEqual,
            above,
            span,
        );
        let overflow = self.builder.create_block();
        let thrown = self.builder.create_block();
        let body = self.builder.create_block();
        self.builder.ins().brif(outside, overflow, &[], body, &[]);
        self.builder.set_cold_block(overflow);
        self.builder.set_cold_block(thrown);
        self.builder.switch_to_block(overflow);
        let call = self.builder.ins().call(self.objects.stack_overflow, &[]);
        let signal = self.builder.inst_results(call)[0];
        let failed = self.builder.ins().icmp_imm_u(
            cranelift_codegen::ir::condcodes::IntCC::Equal,
            signal,
            crisol_value::Value::EXCEPTION.to_bits() as i64,
        );
        self.builder.ins().brif(failed, thrown, &[], body, &[]);
        self.builder.switch_to_block(thrown);
        self.builder.ins().return_(&[signal]);
        self.builder.switch_to_block(body);
    }

    fn lower(&mut self, function: &Function) -> Result<(), CodegenError> {
        self.prepare(function);
        // Every IR block gets a Cranelift block up front, because a jump may target a block
        // that has not been lowered yet.
        for index in 0..function.blocks.len() {
            let block = self.builder.create_block();
            self.blocks
                .insert(u32::try_from(index).unwrap_or(u32::MAX), block);
        }
        // A block's parameters (the frontend makes none; an inlined call's continuation takes the
        // value it answers, D-481) are boxed values, made up front: a jump may pass them before
        // their block is lowered, and every use is in a block the parameter's block dominates.
        for (index, block) in function.blocks.iter().enumerate() {
            let clif = self.block(u32::try_from(index).unwrap_or(u32::MAX));
            for (param, ty) in &block.params {
                let value = self.builder.append_block_param(clif, types::I64);
                if may_hold_a_reference(*ty) {
                    self.builder.declare_value_needs_stack_map(value);
                }
                self.values.insert(param.index(), value);
                self.types.insert(param.index(), *ty);
            }
        }

        // The prologue gets a block of its own, ahead of the IR's entry block.
        //
        // It cannot share one. Unpacking arguments emits real instructions, and the loop below
        // walks the IR's blocks in index order — which need not start at the entry — so it
        // would switch away from a half-filled block. Cranelift rejects that, and it is right
        // to: the instructions would be stranded in a block nothing branches to.
        let prologue = self.builder.create_block();
        self.builder
            .append_block_params_for_function_params(prologue);
        self.builder.switch_to_block(prologue);
        self.stack_guard();

        // The five fixed operands arrive as block parameters; everything else is unpacked. A
        // specialised entry (D-479) takes the closure, `this` and its parameters instead.
        let incoming: Vec<ClifValue> = self.builder.block_params(prologue).to_vec();
        if let Some(params) = self.special {
            return self.specialised_prologue(function, &incoming, params);
        }
        let closure = incoming[0];
        // A generator's outer stub reads its own closure again at `MakeGenerator`, after
        // allocations, so the collector has to see it there. So does a function with a **rest
        // parameter** (D-457): its prologue allocates the rest array before reading its captures
        // out of the closure, and the caller need not keep a closure alive past the call it makes
        // — `mk(5)(1)` holds it nowhere else — so under GC stress every capture read `undefined`.
        if function.rest.is_some()
            || function.blocks.iter().any(|block| {
                block
                    .instructions
                    .iter()
                    .any(|instruction| matches!(instruction.op, Op::MakeGenerator { .. }))
            })
        {
            self.builder.declare_value_needs_stack_map(closure);
        }
        self.closure = Some(closure);
        let argc = incoming[3];
        let argv = incoming[4];
        // **A tracked sloppy function records its activation** (D-450): its closure, arguments and
        // frame pointer, which `f.caller`/`f.arguments` look up. After the stack guard, so a call
        // that overflows records nothing; every `return` drops it again.
        // From here on `track_calls` means "this function records", which every `return` asks.
        self.track_calls &= function.legacy_reflection;
        if self.track_calls {
            let frame = self.builder.ins().get_frame_pointer(self.pointer);
            self.builder
                .ins()
                .call(self.objects.call_enter, &[closure, argc, argv, frame]);
        }
        // `this` goes to the slot the function says holds it. An arrow has none: it captures
        // the enclosing `this` instead, so the value arrives as a capture below and the one
        // passed here is ignored.
        if let Some(slot) = function.this_slot {
            // A sloppy function's `this` is coerced on entry (`OrdinaryCallBindThis`): nullish is
            // the global object and a primitive is boxed. A strict one binds the value as passed.
            // **Only when something reads the binding** (D-462). The coercion has no effect a
            // program can see except through `this` itself, and every read of it — the body's, an
            // arrow's capture, a generator's frame, a direct eval's — is a `Load` of this slot. A
            // function with none (`fib`, `add`) keeps the value as passed and skips the call.
            let read = function.blocks.iter().any(|block| {
                block.instructions.iter().any(
                    |instruction| matches!(instruction.op, Op::Load { slot: read } if read == slot),
                )
            });
            let this_value = if function.sloppy_this && read {
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.sloppy_this, &[incoming[1]]);
                self.builder.inst_results(call)[0]
            } else {
                incoming[1]
            };
            let variable = self.variable(slot);
            self.builder.def_var(variable, this_value);
        }
        // `incoming[2]` is `new.target` — the constructor for a `new` call, `undefined` otherwise.
        // Bound only for a function whose body reads it, the same deal `this_slot` gets.
        if let Some(slot) = function.new_target_slot {
            let variable = self.variable(slot);
            self.builder.def_var(variable, incoming[2]);
        }

        // `arguments`, built here because this is where `argc` and `argv` are. Only for a
        // function whose body actually named it — the frontend leaves the slot unset otherwise,
        // so nothing else pays an allocation in its prologue.
        //
        // An ordinary object, not an array (§10.4.4.6): its own indices, `length`,
        // `Symbol.iterator`, and `callee` — the closure itself, or a thrower for a strict
        // function or a non-simple parameter list.
        //
        // `mode` 0 is the sloppy unmapped object, 1 the strict one, and `2 + n` the **mapped** one over
        // the first `n` parameters (D-399) — a constant, so an unmapped function's prologue is the
        // call it always was.
        if let Some(slot) = function.arguments_slot {
            let mode = if function.strict_arguments {
                1
            } else if function.mapped_parameters != 0 {
                2 + i64::from(function.mapped_parameters)
            } else {
                0
            };
            let mode = self.builder.ins().iconst(types::I64, mode);
            let call = self
                .builder
                .ins()
                .call(self.objects.create_arguments, &[argc, argv, closure, mode]);
            let built = self.builder.inst_results(call)[0];
            let variable = self.variable(slot);
            self.builder.def_var(variable, built);
        }
        // A rest parameter — or an implicit derived constructor's forwarded arguments — gathered
        // straight from `argv` into a fresh `Array`, independent of the `arguments` object.
        if let Some(rest) = function.rest {
            let start = self.builder.ins().iconst(types::I64, i64::from(rest.start));
            let call = self
                .builder
                .ins()
                .call(self.objects.rest_from, &[argc, argv, start]);
            let built = self.builder.inst_results(call)[0];
            let variable = self.variable(rest.slot);
            self.builder.def_var(variable, built);
        }

        let undefined = self
            .builder
            .ins()
            .iconst(types::I64, crisol_value::Value::UNDEFINED.to_bits() as i64);

        // A parameter the caller did not pass is `undefined` — `f(1)` on `function f(a, b)`
        // binds `b` to `undefined`, it is not an error. So each one is read under a guard.
        //
        // The guard is a pair of selects rather than a branch: the index is clamped to zero so
        // the load is in bounds whatever the arity, the load always happens, and its result is
        // then discarded if the parameter was never passed. `ARGV_MIN_SLOTS` is what makes the
        // clamped load safe.
        for (index, slot) in function.parameters.iter().enumerate() {
            let position = i64::try_from(index).unwrap_or(i64::MAX);
            let position = self.builder.ins().iconst(types::I64, position);
            let passed = self.builder.ins().icmp(
                cranelift_codegen::ir::condcodes::IntCC::UnsignedLessThan,
                position,
                argc,
            );
            let zero = self.builder.ins().iconst(types::I64, 0);
            let safe = self.builder.ins().select(passed, position, zero);
            let byte_offset = self.builder.ins().imul_imm_u(safe, 8);
            let address = self.builder.ins().iadd(argv, byte_offset);
            let loaded = self
                .builder
                .ins()
                .load(types::I64, MemFlagsData::trusted(), address, 0);
            let value = self.builder.ins().select(passed, loaded, undefined);
            let variable = self.variable(*slot);
            self.builder.def_var(variable, value);
        }

        // Captures come out of the closure, not off the argument list. They are positional and
        // the pairing with `Op::Closure`'s `captures` is by index, which `verify_module` checks
        // — it is the one rule that cannot be checked from a single function.
        let captured = self.read_captures(closure, function.captures.len());
        for (slot, value) in function.captures.iter().zip(captured) {
            let variable = self.variable(*slot);
            self.builder.def_var(variable, value);
        }
        self.body(function)
    }

    /// The prologue of a specialised entry (D-479): the closure and `this` as the generic entry
    /// binds them, each parameter from its register in the representation its fact chose, no
    /// `new.target` (a plain call's is `undefined`), and the captures. The function has no
    /// `arguments`, rest parameter or activation record — the typer specialises no other kind.
    fn specialised_prologue(
        &mut self,
        function: &Function,
        incoming: &[ClifValue],
        params: &[crisol_opt::Fact],
    ) -> Result<(), CodegenError> {
        let closure = incoming[0];
        self.closure = Some(closure);
        self.track_calls = false;
        if let Some(slot) = function.this_slot {
            let read = function.blocks.iter().any(|block| {
                block.instructions.iter().any(
                    |instruction| matches!(instruction.op, Op::Load { slot: read } if read == slot),
                )
            });
            let this_value = if function.sloppy_this && read {
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.sloppy_this, &[incoming[1]]);
                self.builder.inst_results(call)[0]
            } else {
                incoming[1]
            };
            let variable = self.variable(slot);
            self.builder.def_var(variable, this_value);
        }
        if let Some(slot) = function.new_target_slot {
            let undefined = self.undefined();
            let variable = self.variable(slot);
            self.builder.def_var(variable, undefined);
        }
        for (index, slot) in function.parameters.iter().enumerate() {
            let from = params
                .get(index)
                .map_or(numeric::Repr::Boxed, |fact| numeric::abi_repr(*fact));
            let value = incoming[2 + index];
            let to = self.slot_repr(*slot);
            let converted = self.convert(value, from, to);
            let variable = self.variable(*slot);
            self.builder.def_var(variable, converted);
        }
        let captured = self.read_captures(closure, function.captures.len());
        for (slot, value) in function.captures.iter().zip(captured) {
            let variable = self.variable(*slot);
            self.builder.def_var(variable, value);
        }
        self.body(function)
    }

    /// Jumps from the prologue to the entry block and lowers every block.
    fn body(&mut self, function: &Function) -> Result<(), CodegenError> {
        let entry = self.block(function.entry.index());
        self.builder.ins().jump(entry, &[]);

        for (index, block) in function.blocks.iter().enumerate() {
            let clif = self.block(u32::try_from(index).unwrap_or(u32::MAX));
            self.builder.switch_to_block(clif);
            for instruction in &block.instructions {
                self.instruction(instruction)?;
            }
            self.terminator(&block.terminator)?;
        }

        self.builder.seal_all_blocks();
        Ok(())
    }

    /// The `count` captured values of `closure`, the function's own closure, in order.
    ///
    /// Read straight from the cell when it is a compiled closure with exactly this many internals,
    /// all in its body — what `crisol_create_closure` makes for a function with these captures —
    /// like a V8 context slot: a tag test, the chunk load, a header compare and one load per capture
    /// (D-478). Anything else asks `crisol_closure_capture` for each, as every prologue did before.
    fn read_captures(&mut self, closure: ClifValue, count: usize) -> Vec<ClifValue> {
        use cranelift_codegen::ir::condcodes::IntCC;
        use crisol_gc::cell::{BODY_WORDS, CLOSURE_CAPTURES_AT, INTERNAL_ZERO_OFFSET};
        const OBJECT_TAG: u64 = 0x7FFC_8000_0000_0000;
        let slow_reads = |lowering: &mut Self| -> Vec<ClifValue> {
            (0..count)
                .map(|index| {
                    let position = i64::try_from(index).unwrap_or(i64::MAX);
                    let position = lowering.builder.ins().iconst(types::I64, position);
                    let call = lowering
                        .builder
                        .ins()
                        .call(lowering.objects.capture, &[closure, position]);
                    lowering.builder.inst_results(call)[0]
                })
                .collect()
        };
        let internals = count + CLOSURE_CAPTURES_AT;
        if count == 0 || internals > BODY_WORDS {
            return slow_reads(self);
        }
        let flags = MemFlagsData::trusted();
        let tagged = self.builder.create_block();
        let found = self.builder.create_block();
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        for _ in 0..count {
            self.builder.append_block_param(join, types::I64);
        }
        self.builder.set_cold_block(slow);

        let tag = self.builder.ins().ushr_imm_u(closure, 47);
        let is_object = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, tag, (OBJECT_TAG >> 47) as i64);
        self.builder.ins().brif(is_object, tagged, &[], slow, &[]);

        self.builder.switch_to_block(tagged);
        let (chunk, cell) = self.chunk_and_cell(closure);
        self.builder.ins().brif(chunk, found, &[], slow, &[]);

        // The layout byte: the `CLOSURE` bit and the count of internals kept in the body, with the
        // "internals out of line" bit clear (D-463).
        self.builder.switch_to_block(found);
        let header = self.builder.ins().load(types::I64, flags, cell, 0);
        let layout = self.builder.ins().ushr_imm_u(header, 40);
        let layout = self.builder.ins().band_imm_u(layout, 0x8F);
        let expected = 0x80 | i64::try_from(internals).unwrap_or(0);
        let matches = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, layout, expected);
        self.builder.ins().brif(matches, fast, &[], slow, &[]);

        self.builder.switch_to_block(fast);
        let loaded: Vec<cranelift_codegen::ir::BlockArg> = (0..count)
            .map(|index| {
                let offset = INTERNAL_ZERO_OFFSET - 8 * (CLOSURE_CAPTURES_AT + index);
                cranelift_codegen::ir::BlockArg::Value(self.builder.ins().load(
                    types::I64,
                    flags,
                    cell,
                    i32::try_from(offset).unwrap_or(i32::MAX),
                ))
            })
            .collect();
        self.builder.ins().jump(join, &loaded);

        self.builder.switch_to_block(slow);
        let called: Vec<cranelift_codegen::ir::BlockArg> = slow_reads(self)
            .into_iter()
            .map(cranelift_codegen::ir::BlockArg::Value)
            .collect();
        self.builder.ins().jump(join, &called);

        self.builder.switch_to_block(join);
        self.builder.block_params(join).to_vec()
    }

    fn block(&self, index: u32) -> cranelift_codegen::ir::Block {
        *self.blocks.get(&index).expect("every block was created")
    }

    /// The variable backing an IR slot, declared on first use.
    ///
    /// Cranelift's variables do the `mem2reg` this IR has not done yet (D-59) — which is why
    /// slots can be lowered directly instead of needing SSA construction first.
    fn variable(&mut self, slot: u32) -> Variable {
        if let Some(variable) = self.slots.get(&slot) {
            return *variable;
        }
        // Cranelift hands out the variable; it is not constructed from the slot number. A slot
        // the typer proved holds only int32s or only numbers is an `i32` or `f64` variable, and
        // in no stack map: it never holds a reference (D-475).
        let repr = self.slot_repr(slot);
        let variable = self.builder.declare_var(repr.clif_type());
        if repr != numeric::Repr::Boxed || !self.reference_slots.contains(&slot) {
            self.slots.insert(slot, variable);
            return variable;
        }
        // **Every slot is declared as needing a stack map**, because any of them may hold a
        // reference and nothing here knows which. That sounds conservative and is not: a
        // NaN-boxed value carries its own tag (D-53), so the collector reads each slot and
        // asks what it is. A number in a slot is reported and then ignored — precisely, not
        // heuristically, which is the difference from scanning the stack for things that look
        // like pointers (ROADMAP §2.1).
        //
        // The cost is that every slot is spilled at every safepoint. Narrowing that needs the
        // IR to carry which slots can hold references, which is M20's.
        self.builder.declare_var_needs_stack_map(variable);
        self.slots.insert(slot, variable);
        variable
    }

    /// Whether the IR proved this value is a number.
    ///
    /// `Type::Number` and nothing weaker: `Unknown` may be a string, and lowering a float
    /// instruction for one would be a miscompilation rather than a slow path.
    fn is_number(&self, id: crisol_ir::ValueId) -> bool {
        self.types.get(&id.index()) == Some(&crisol_ir::Type::Number)
    }

    /// Whether the IR proved this value is a boolean.
    fn is_boolean(&self, id: crisol_ir::ValueId) -> bool {
        self.types.get(&id.index()) == Some(&crisol_ir::Type::Bool)
    }

    /// Whether the IR proved this value is one whose `===` is its bits (D-487): `undefined` (or
    /// the TDZ's `empty`, which the IR types alike), `null`, a boolean or an object.
    fn has_identity_bits(&self, id: crisol_ir::ValueId) -> bool {
        matches!(
            self.types.get(&id.index()),
            Some(
                crisol_ir::Type::Undefined
                    | crisol_ir::Type::Null
                    | crisol_ir::Type::Bool
                    | crisol_ir::Type::Object(_)
            )
        )
    }

    /// How an element access can read its key without the boxed checks (D-487): the `i32` or
    /// `f64` a value the typer proved a number was defined as, when there is one.
    fn element_key(&self, id: crisol_ir::ValueId) -> Option<fast::ElementKey> {
        if !self.is_number(id) {
            return None;
        }
        match self.unboxed.get(&id.index()).copied() {
            Some((numeric::Repr::Int32, value)) => Some(fast::ElementKey::Int32(value)),
            Some((numeric::Repr::Float, value)) => Some(fast::ElementKey::Float(value)),
            _ => None,
        }
    }

    fn value(&self, id: crisol_ir::ValueId) -> ClifValue {
        *self
            .values
            .get(&id.index())
            .expect("the verifier proved every use is dominated by its definition")
    }

    /// Unpacks a NaN-boxed value into an `f64`.
    ///
    /// A bitcast and nothing more: a number is stored as its own bits (D-53), so there is no
    /// unmasking step. Only sound for a value the IR typed `Number`.
    fn as_f64(&mut self, value: ClifValue) -> ClifValue {
        self.builder
            .ins()
            .bitcast(types::F64, MemFlagsData::new(), value)
    }

    /// Re-boxes an `f64`: its bits, with any NaN made the canonical one (D-479).
    ///
    /// **A NaN's payload is not ours to keep.** Arithmetic can make a NaN with any sign and payload
    /// (`fneg` flips the sign; x86 makes the negative default NaN; an operand's payload can
    /// propagate), and a NaN-boxed value's tags are NaN payloads: a raw NaN could read back as an
    /// object or a string. One compare and a select, on a path that already did float arithmetic.
    ///
    /// Named `box_*` rather than `from_*` because these take `self` — clippy is right that a
    /// `from_` taking a receiver reads as a conversion *of* the receiver.
    fn box_f64(&mut self, value: ClifValue) -> ClifValue {
        use cranelift_codegen::ir::condcodes::FloatCC;
        let bits = self
            .builder
            .ins()
            .bitcast(types::I64, MemFlagsData::new(), value);
        let nan = self.builder.ins().fcmp(FloatCC::Unordered, value, value);
        #[expect(clippy::cast_possible_wrap, reason = "a bit pattern")]
        let canonical = self.builder.ins().iconst(
            types::I64,
            crisol_value::Value::number(f64::NAN).to_bits() as i64,
        );
        self.builder.ins().select(nan, canonical, bits)
    }

    /// Boxes an `f64` that cannot be a NaN — one converted from an integer: just its bits.
    fn box_f64_exact(&mut self, value: ClifValue) -> ClifValue {
        self.builder
            .ins()
            .bitcast(types::I64, MemFlagsData::new(), value)
    }

    /// A boxed boolean from a Cranelift condition.
    fn box_condition(&mut self, condition: ClifValue) -> ClifValue {
        let yes = self
            .builder
            .ins()
            .iconst(types::I64, crisol_value::Value::TRUE.to_bits() as i64);
        let no = self
            .builder
            .ins()
            .iconst(types::I64, crisol_value::Value::FALSE.to_bits() as i64);
        self.builder.ins().select(condition, yes, no)
    }

    fn instruction(&mut self, instruction: &crisol_ir::Instruction) -> Result<(), CodegenError> {
        // A closure's name constant and `NameClosure`, done by the call that made it (D-478).
        if self
            .caches
            .fusion
            .skip
            .contains(&(std::ptr::from_ref(instruction) as usize))
        {
            return Ok(());
        }
        // The live set the IR recorded at this safepoint is exactly what Cranelift needs, so
        // it is handed over verbatim. This is the whole reason §M11 insisted safepoints be
        // explicit rather than inferred: without it there would be nothing to declare, and a
        // collection during an allocation would miss live references (§3.1).
        if let Some(safepoint) = &instruction.safepoint {
            for live in &safepoint.live {
                // A value proved a number or a boolean is never a reference (D-475).
                if self
                    .types
                    .get(&live.index())
                    .is_some_and(|ty| !may_hold_a_reference(*ty))
                {
                    continue;
                }
                if let Some(value) = self.values.get(&live.index()).copied() {
                    self.builder.declare_value_needs_stack_map(value);
                }
            }
        }

        let produced = if let Some(produced) = self.concat_part(instruction) {
            produced
        } else if let Some(produced) = self.numeric(instruction) {
            produced
        } else {
            self.general(instruction)?
        };
        self.record(instruction, produced);
        Ok(())
    }

    /// The lowering of every operation [`Lowering::numeric`] did not take.
    fn general(
        &mut self,
        instruction: &crisol_ir::Instruction,
    ) -> Result<Option<ClifValue>, CodegenError> {
        let produced = match &instruction.op {
            Op::Const(Constant::Number(number)) => {
                let bits = crisol_value::Value::number(*number).to_bits();
                #[expect(
                    clippy::cast_possible_wrap,
                    reason = "iconst takes an i64 and the bit pattern is what matters"
                )]
                Some(self.builder.ins().iconst(types::I64, bits as i64))
            }
            Op::Const(Constant::String(text))
                if self
                    .literals
                    .as_ref()
                    .is_some_and(|(words, _)| words.contains_key(text.as_str())) =>
            {
                Some(self.literal_site(text)?)
            }
            Op::Const(Constant::String(text)) => {
                // A call rather than a constant: a string is a heap cell, so it has to be
                // allocated. The bytes are already in the data section — the same constant a
                // property key of the same text would use, interned once.
                let (pointer, length) = self.text_operands(text)?;
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.create_string, &[pointer, length]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::Const(Constant::EscapedString(text)) => {
                // A literal with a lone surrogate (D-395): the same call, with the length's top
                // bit set to say the bytes are the parser's escape rather than plain UTF-8. No
                // second entry point, and the ordinary literal pays nothing for the case.
                let (pointer, length) = self.text_operands(text)?;
                let flagged = self.builder.ins().bor_imm_s(length, i64::MIN);
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.create_string, &[pointer, flagged]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::Const(Constant::BigInt(digits)) => {
                // Same shape as a string constant: the digits are interned in the data section,
                // and the runtime parses them into a heap cell.
                let (pointer, length) = self.text_operands(digits)?;
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.create_bigint, &[pointer, length]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::Const(Constant::Undefined) => Some(
                self.builder
                    .ins()
                    .iconst(types::I64, crisol_value::Value::UNDEFINED.to_bits() as i64),
            ),
            // The array-hole marker (D-282). Only ever written into an array element, where the
            // reads and the hole-aware methods tell it from a stored `undefined`.
            Op::Const(Constant::Empty) => {
                if let Some(result) = instruction.result {
                    self.holes.insert(result.index());
                }
                Some(
                    self.builder
                        .ins()
                        .iconst(types::I64, crisol_value::Value::EMPTY.to_bits() as i64),
                )
            }
            Op::Const(Constant::Null) => Some(
                self.builder
                    .ins()
                    .iconst(types::I64, crisol_value::Value::NULL.to_bits() as i64),
            ),
            Op::Const(Constant::Bool(flag)) => {
                let boxed = if *flag {
                    crisol_value::Value::TRUE
                } else {
                    crisol_value::Value::FALSE
                };
                Some(
                    self.builder
                        .ins()
                        .iconst(types::I64, boxed.to_bits() as i64),
                )
            }
            Op::Load { slot } => {
                let variable = self.variable(*slot);
                Some(self.builder.use_var(variable))
            }
            Op::Store { slot, value } => {
                let variable = self.variable(*slot);
                let value = self.value(*value);
                self.builder.def_var(variable, value);
                None
            }
            Op::Binary { op, left, right }
                if matches!(
                    op,
                    BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply | BinaryOp::Divide
                ) && self.is_number(*left)
                    && self.is_number(*right) =>
            {
                // **Only when both operands are proven numbers.** A bitcast of a BigInt or a
                // string to `f64` is a nonsense number rather than a coercion, so anything the IR
                // cannot type falls through to the runtime helper below (which handles BigInt and
                // `ToNumber`). `+` on two proven numbers cannot concatenate, so it is a float add
                // too (D-462).
                let left = self.value(*left);
                let right = self.value(*right);
                let left = self.as_f64(left);
                let right = self.as_f64(right);
                let result = match op {
                    BinaryOp::Add => self.builder.ins().fadd(left, right),
                    BinaryOp::Subtract => self.builder.ins().fsub(left, right),
                    BinaryOp::Multiply => self.builder.ins().fmul(left, right),
                    BinaryOp::Divide => self.builder.ins().fdiv(left, right),
                    // Unreachable: the guard above admits exactly these four.
                    _ => unreachable!("guarded to the four with native instructions"),
                };
                Some(self.box_f64(result))
            }
            Op::Binary { op, left, right } => {
                // Everything not handled above is a call. D-79 in the machine code for `+`;
                // a libm call for `%` and `**`; and modular `ToInt32` for the bitwise family,
                // which Cranelift's saturating conversion cannot express.
                let Some(helper) = self.helpers.get(op).copied() else {
                    return Err(CodegenError::Unsupported {
                        operation: format!("binary operator {}", op.symbol()),
                    });
                };
                let left = self.value(*left);
                let right = self.value(*right);
                let call = self.builder.ins().call(helper, &[left, right]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::Unary { op, operand } => {
                let value = self.value(*operand);
                match op {
                    // Negation on a known number is one instruction. On anything else it needs
                    // `ToNumber` first, which is a call.
                    crisol_ir::UnaryOp::Negate if self.is_number(*operand) => {
                        let unpacked = self.as_f64(value);
                        let negated = self.builder.ins().fneg(unpacked);
                        Some(self.box_f64(negated))
                    }
                    // A key known to be a number is already what a keyed access wants (D-432).
                    crisol_ir::UnaryOp::ToKey if self.is_number(*operand) => Some(value),
                    // `+x` on a number is the identity — `ToNumber` of a number is itself.
                    crisol_ir::UnaryOp::ToNumber if self.is_number(*operand) => Some(value),
                    // `ToNumeric` of a number is itself, and a number's `++`/`--` is one add (D-427).
                    crisol_ir::UnaryOp::ToNumeric if self.is_number(*operand) => Some(value),
                    crisol_ir::UnaryOp::Increment | crisol_ir::UnaryOp::Decrement
                        if self.is_number(*operand) =>
                    {
                        let unpacked = self.as_f64(value);
                        let delta = if matches!(op, crisol_ir::UnaryOp::Increment) {
                            1.0
                        } else {
                            -1.0
                        };
                        let one = self.builder.ins().f64const(delta);
                        let stepped = self.builder.ins().fadd(unpacked, one);
                        Some(self.box_f64(stepped))
                    }
                    // `void x` evaluates its operand and gives `undefined`. The operand was
                    // already emitted above, so its side effects have happened.
                    crisol_ir::UnaryOp::Throw => {
                        let call = self.builder.ins().call(self.objects.throw, &[value]);
                        Some(self.builder.inst_results(call)[0])
                    }
                    // A plain bit comparison, and correct because the signal is a singleton —
                    // none of `===`'s difficulties apply, since it is not a number and there
                    // is exactly one of it.
                    // `??`/`?.`: exactly `null` or `undefined`, two compares and no call (D-428).
                    crisol_ir::UnaryOp::IsNullish => {
                        let null = self
                            .builder
                            .ins()
                            .iconst(types::I64, crisol_value::Value::NULL.to_bits() as i64);
                        let undefined = self
                            .builder
                            .ins()
                            .iconst(types::I64, crisol_value::Value::UNDEFINED.to_bits() as i64);
                        let is_null = self.builder.ins().icmp(
                            cranelift_codegen::ir::condcodes::IntCC::Equal,
                            value,
                            null,
                        );
                        let is_undefined = self.builder.ins().icmp(
                            cranelift_codegen::ir::condcodes::IntCC::Equal,
                            value,
                            undefined,
                        );
                        let either = self.builder.ins().bor(is_null, is_undefined);
                        Some(self.box_condition(either))
                    }
                    crisol_ir::UnaryOp::IsException => {
                        let sentinel = self
                            .builder
                            .ins()
                            .iconst(types::I64, crisol_value::Value::EXCEPTION.to_bits() as i64);
                        let is = self.builder.ins().icmp(
                            cranelift_codegen::ir::condcodes::IntCC::Equal,
                            value,
                            sentinel,
                        );
                        Some(self.box_condition(is))
                    }
                    crisol_ir::UnaryOp::Void => Some(
                        self.builder
                            .ins()
                            .iconst(types::I64, crisol_value::Value::UNDEFINED.to_bits() as i64),
                    ),
                    // `!x` on a boolean is a comparison against boxed `true`, inverted.
                    crisol_ir::UnaryOp::Not if self.is_boolean(*operand) => {
                        let boxed_true = self
                            .builder
                            .ins()
                            .iconst(types::I64, crisol_value::Value::TRUE.to_bits() as i64);
                        let is_true = self.builder.ins().icmp(
                            cranelift_codegen::ir::condcodes::IntCC::Equal,
                            value,
                            boxed_true,
                        );
                        let inverted = self.builder.ins().bxor_imm_u(is_true, 1);
                        Some(self.box_condition(inverted))
                    }
                    // Everything else is a call. The coercing forms of the above need
                    // `ToNumber` or `ToBoolean`, and `typeof` produces a string — none of
                    // which is an instruction. `~` is a call too: it needs modular `ToInt32`
                    // (D-87), and a BigInt's complement allocates.
                    other => {
                        let Some((_, helper)) =
                            self.objects.unary.iter().find(|(op, _)| *op == *other)
                        else {
                            return Err(CodegenError::Unsupported {
                                operation: format!("unary operator {}", other.symbol()),
                            });
                        };
                        let call = self.builder.ins().call(*helper, &[value]);
                        Some(self.builder.inst_results(call)[0])
                    }
                }
            }
            Op::Compare {
                op,
                left: left_id,
                right: right_id,
            } => {
                let left = self.value(*left_id);
                let right = self.value(*right_id);
                let relational = matches!(
                    op,
                    CompareOp::Less
                        | CompareOp::LessEqual
                        | CompareOp::Greater
                        | CompareOp::GreaterEqual
                );
                // A relational comparison of anything but two known numbers is a call: the answer
                // depends on both runtime types. Its result is already a boxed boolean — or the
                // exception signal, when `ToPrimitive` threw or a symbol met `ToNumeric` — so it
                // is handed on as it is, for the check the frontend placed after it.
                if relational && !(self.is_number(*left_id) && self.is_number(*right_id)) {
                    let which = match op {
                        CompareOp::Less => 0,
                        CompareOp::LessEqual => 1,
                        CompareOp::Greater => 2,
                        _ => 3,
                    };
                    let which = self.builder.ins().iconst(types::I64, which);
                    let call = self
                        .builder
                        .ins()
                        .call(self.objects.relational, &[left, right, which]);
                    Some(self.builder.inst_results(call)[0])
                } else {
                    let condition =
                        match op {
                            // **Only when both sides are known numbers** — the case above took the rest.
                            // Two strings compare lexicographically, and coercing them to `f64` made every
                            // string comparison a `NaN` comparison — false in both directions, so a sort
                            // comparator written the ordinary way answered `0` for every pair.
                            CompareOp::Less
                            | CompareOp::LessEqual
                            | CompareOp::Greater
                            | CompareOp::GreaterEqual => {
                                let left = self.as_f64(left);
                                let right = self.as_f64(right);
                                let cc = match op {
                            CompareOp::Less => cranelift_codegen::ir::condcodes::FloatCC::LessThan,
                            CompareOp::LessEqual => {
                                cranelift_codegen::ir::condcodes::FloatCC::LessThanOrEqual
                            }
                            CompareOp::Greater => {
                                cranelift_codegen::ir::condcodes::FloatCC::GreaterThan
                            }
                            _ => cranelift_codegen::ir::condcodes::FloatCC::GreaterThanOrEqual,
                        };
                                self.builder.ins().fcmp(cc, left, right)
                            }
                            // On **numbers**, `===` is exactly `f64` equality: `NaN === NaN` is false
                            // and `fcmp eq` on NaN is false; `+0 === -0` is true and `fcmp eq` on the
                            // two zeroes is true. The IR's type lattice is what makes that reachable —
                            // on boxed values of unknown type a bit comparison gets both of those
                            // wrong, which is D-53's whole subject, so that case is still refused.
                            CompareOp::StrictEqual | CompareOp::StrictNotEqual
                                if self.is_number(*left_id) && self.is_number(*right_id) =>
                            {
                                let left = self.as_f64(left);
                                let right = self.as_f64(right);
                                let cc = if matches!(op, CompareOp::StrictEqual) {
                                    cranelift_codegen::ir::condcodes::FloatCC::Equal
                                } else {
                                    cranelift_codegen::ir::condcodes::FloatCC::NotEqual
                                };
                                self.builder.ins().fcmp(cc, left, right)
                            }
                            // With one side `undefined`, `null`, a boolean or an object, `===` is
                            // bit equality (D-487): each of those has one boxed form per value (the
                            // TDZ's `empty` included), no number shares those bits, and the other
                            // side equals it only by being that very value. `NaN` and the two zeroes
                            // — what make bits wrong for numbers — cannot be on the side that decides.
                            CompareOp::StrictEqual | CompareOp::StrictNotEqual
                                if (self.has_identity_bits(*left_id)
                                    || self.has_identity_bits(*right_id))
                                    && self.builder.func.dfg.value_type(left) == types::I64
                                    && self.builder.func.dfg.value_type(right) == types::I64 =>
                            {
                                let cc = if matches!(op, CompareOp::StrictEqual) {
                                    cranelift_codegen::ir::condcodes::IntCC::Equal
                                } else {
                                    cranelift_codegen::ir::condcodes::IntCC::NotEqual
                                };
                                self.builder.ins().icmp(cc, left, right)
                            }
                            // On values of unknown type this is a call, for D-53's reasons: `NaN` has
                            // identical bits to itself and is not equal to itself, and `+0` and `-0`
                            // have different bits and are. A bit comparison gets both wrong.
                            CompareOp::StrictEqual | CompareOp::StrictNotEqual => {
                                let call = self
                                    .builder
                                    .ins()
                                    .call(self.objects.strict_equal, &[left, right]);
                                let equal = self.builder.inst_results(call)[0];
                                let boxed_true = self
                                    .builder
                                    .ins()
                                    .iconst(types::I64, crisol_value::Value::TRUE.to_bits() as i64);
                                let condition = if matches!(op, CompareOp::StrictEqual) {
                                    cranelift_codegen::ir::condcodes::IntCC::Equal
                                } else {
                                    cranelift_codegen::ir::condcodes::IntCC::NotEqual
                                };
                                self.builder.ins().icmp(condition, equal, boxed_true)
                            }
                        };
                    Some(self.box_condition(condition))
                }
            }
            Op::Closure {
                function,
                captures,
                constructor,
                sloppy,
            } => {
                // The captures are written one at a time rather than passed to the allocation.
                // A variadic C call would need the backend and the runtime to agree on how the
                // arguments were laid out, and those two only meet at link time — where a
                // disagreement is silent.
                let count = i64::try_from(captures.len()).unwrap_or(i64::MAX);
                // A non-constructor travels in the count's high bits (D-428): the runtime makes
                // it without `[[Construct]]` (or a `prototype` object), at no extra call.
                let count = if *constructor {
                    count
                } else {
                    count | NON_CONSTRUCTOR_FLAG
                };
                let count = if *sloppy { count | SLOPPY_FLAG } else { count };
                let index = self.builder.ins().iconst(
                    types::I64,
                    i64::from(function.index()) + i64::from(self.function_base),
                );
                let count_value = self.builder.ins().iconst(types::I64, count);
                let named = instruction
                    .result
                    .and_then(|result| self.caches.fusion.named.get(&result.index()).cloned());
                let call = match named {
                    // Made at its final shape and named in the same call (D-478).
                    Some((name, length)) => {
                        let (pointer, size) = self.text_operands(&name)?;
                        #[expect(
                            clippy::cast_possible_wrap,
                            reason = "iconst takes an i64 and the bit pattern is what matters"
                        )]
                        let length = self.builder.ins().iconst(
                            types::I64,
                            crisol_value::Value::number(length).to_bits() as i64,
                        );
                        self.builder.ins().call(
                            self.caches.helpers.create_named_closure,
                            &[index, count_value, pointer, size, length],
                        )
                    }
                    None => self
                        .builder
                        .ins()
                        .call(self.objects.create_closure, &[index, count_value]),
                };
                let closure = self.builder.inst_results(call)[0];

                if captures.len() + crisol_gc::cell::CLOSURE_CAPTURES_AT
                    <= crisol_gc::cell::BODY_WORDS
                {
                    // The internals of a fresh closure with this many captures are in its body
                    // (D-463), so each capture is one store at a fixed offset (D-478), with the
                    // write barrier (D-480). The closure need not be young: making it allocates
                    // twice (the function, then its `prototype` object), and a young collection
                    // in the second promotes the first. The captures were roots of that same
                    // collection, so they are old too and the barrier records nothing — but that
                    // holds only while every capture is live across the call, and the check is
                    // one header bit per capture, so it is not left to that argument.
                    let cell = self.cell_address(closure);
                    let header =
                        self.builder
                            .ins()
                            .load(types::I64, MemFlagsData::trusted(), cell, 0);
                    for (position, capture) in captures.iter().enumerate() {
                        let value = self.value(*capture);
                        let offset = crisol_gc::cell::INTERNAL_ZERO_OFFSET
                            - 8 * (crisol_gc::cell::CLOSURE_CAPTURES_AT + position);
                        self.builder.ins().store(
                            MemFlagsData::trusted(),
                            value,
                            cell,
                            i32::try_from(offset).unwrap_or(i32::MAX),
                        );
                        self.write_barrier(header, closure, value);
                    }
                } else {
                    for (position, capture) in captures.iter().enumerate() {
                        let value = self.value(*capture);
                        let position = i64::try_from(position).unwrap_or(i64::MAX);
                        let position = self.builder.ins().iconst(types::I64, position);
                        self.builder
                            .ins()
                            .call(self.objects.set_capture, &[closure, position, value]);
                    }
                }
                Some(closure)
            }
            Op::Call {
                callee,
                this_value,
                args,
            } => {
                let site = self
                    .caches
                    .sites
                    .get(&(std::ptr::from_ref(instruction) as usize))
                    .copied();
                if let Some(result) = self.intrinsic_call(*callee, *this_value, args, site) {
                    return Ok(Some(result));
                }
                if let Some(result) = self.collection_call(*callee, *this_value, args) {
                    return Ok(Some(result));
                }
                if let Some(result) = self.string_call(*callee, *this_value, args) {
                    return Ok(Some(result));
                }
                if let Some(result) = self.direct_call(*callee, *this_value, args) {
                    return Ok(Some(result));
                }
                let callee = self.value(*callee);
                let this_value = self.value(*this_value);

                let (argv, argc) = self.build_arguments(args);
                // `new.target` is `undefined` for an ordinary call — that is what distinguishes
                // `f()` from `new f()` inside the callee.
                let undefined = self.undefined();
                Some(self.call_through(callee, this_value, undefined, argc, argv))
            }
            Op::SuperCall {
                callee,
                this_value,
                new_target,
                args,
            } => {
                let callee = self.value(*callee);
                let this_value = self.value(*this_value);
                // The explicit `new.target` this call forwards — the derived class reached `super`
                // (D-284), rather than the `undefined` a plain call passes.
                let new_target = self.value(*new_target);
                let (argv, argc) = self.build_arguments(args);
                let result = self.call_through(callee, this_value, new_target, argc, argv);
                // The value of `super(...)` is the derived `this` it binds: the receiver, or the
                // object the parent returned instead (D-375).
                let bound = self
                    .builder
                    .ins()
                    .call(self.objects.super_result, &[callee, this_value, result]);
                Some(self.builder.inst_results(bound)[0])
            }
            Op::Construct { callee, args } => {
                let callee = self.value(*callee);
                // The receiver is allocated from `callee.prototype` before the constructor
                // runs, which is `OrdinaryCreateFromConstructor` — establishing the prototype
                // link here rather than in a separate step that could be omitted. It is also
                // where **not everything callable can be constructed** is decided, because
                // this is the last moment before the body could have side effects.
                // Inline when the site knows the constructor (D-480).
                let this_value = self.construct_receiver_at(instruction, callee);

                // **Resolved before the arguments are laid out, and the order matters.**
                // `argv` points into this frame, and the collector reaches those words only
                // while the callee holds them — a value written there and then left across
                // an allocation is invisible. Allocating the receiver first keeps every
                // argument a live SSA value over the one call that collects, which is what
                // the stack map does cover. Reversing these two made
                // `new P({y: 1}, {z: 2})` read `NaN` under stress.
                //
                // A refused `new` resolves to a body that runs nothing and hands the signal
                // back, so there is no branch here for it.
                let code = self
                    .builder
                    .ins()
                    .call(self.objects.construct_code, &[callee, this_value]);
                let code = self.builder.inst_results(code)[0];

                let (argv, argc) = self.build_arguments(args);
                // `new.target` is the constructor being invoked, which is what makes `new f()`
                // distinguishable from `f()` inside the body.
                let call = self.builder.ins().call_indirect(
                    self.uniform,
                    code,
                    &[callee, this_value, callee, argc, argv],
                );
                let returned = self.builder.inst_results(call)[0];

                // **A constructor returning an object replaces `this`; one returning a
                // primitive does not.** The runtime decides, so the rule lives in one place
                // rather than at every `new`.
                let result = self
                    .builder
                    .ins()
                    .call(self.objects.construct_result, &[this_value, returned]);
                Some(self.builder.inst_results(result)[0])
            }
            // Made with its elements in one call (D-480).
            Op::CreateArray { elements } if !elements.is_empty() => {
                Some(self.create_array_of(elements))
            }
            Op::CreateArray { elements } => {
                // Allocated at its final length and then filled, so the array never exists in
                // a half-built state across a safepoint — each element's evaluation can
                // allocate, and a shorter array would be a live object the collector traces
                // with fewer elements than the program thinks it has.
                let length = i64::try_from(elements.len()).unwrap_or(i64::MAX);
                let length = self.builder.ins().iconst(types::I64, length);
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.create_array, &[length]);
                let array = self.builder.inst_results(call)[0];

                for (position, element) in elements.iter().enumerate() {
                    // A fresh array is all holes, so a hole element needs no write (D-449).
                    if self.holes.contains(&element.index()) {
                        continue;
                    }
                    let value = self.value(*element);
                    let position = i64::try_from(position).unwrap_or(i64::MAX);
                    let index = self.builder.ins().iconst(types::I64, position);
                    // **Defined, not assigned** (`CreateDataProperty`, D-388): a literal's element
                    // is the array's own, whatever accessor `Array.prototype` has at that index —
                    // the `[[Set]]` this was let an inherited getter swallow the element. A direct
                    // element write, so it is also cheaper than the store's lookups; it cannot
                    // throw, and returns nothing to check.
                    self.builder
                        .ins()
                        .call(self.objects.array_initialize, &[array, index, value]);
                }
                Some(array)
            }
            Op::CreateConstantArray { elements } => {
                // One call over the literal's table (D-449), interned with the other texts.
                let Some(table) = crisol_ir::TableElement::encode_table(elements) else {
                    return Err(CodegenError::Unsupported {
                        operation: "a constant array table holding undefined or a BigInt"
                            .to_owned(),
                    });
                };
                let (pointer, length) = self.text_operands(&table)?;
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.create_constant_array, &[pointer, length]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::CreateRegExp {
                source,
                flags,
                escaped,
            } => {
                // Both halves are interned like any other constant text, so a pattern used
                // twice is stored once. An escaped pattern (D-437) sets the length's top bit, as
                // an escaped string literal does (D-395).
                let (source_pointer, source_length) = self.text_operands(source)?;
                let source_length = if *escaped {
                    self.builder.ins().bor_imm_s(source_length, i64::MIN)
                } else {
                    source_length
                };
                let (flags_pointer, flags_length) = self.text_operands(flags)?;
                let call = self.builder.ins().call(
                    self.objects.create_regexp,
                    &[source_pointer, source_length, flags_pointer, flags_length],
                );
                Some(self.builder.inst_results(call)[0])
            }
            Op::ArrayInitialize {
                array,
                index,
                value,
            } => {
                // The element write `CreateArray` makes for its own elements (D-388, D-449).
                let array = self.value(*array);
                let value = self.value(*value);
                let index = self.builder.ins().iconst(types::I64, i64::from(*index));
                self.builder
                    .ins()
                    .call(self.objects.array_initialize, &[array, index, value]);
                None
            }
            Op::ArrayExtend {
                array,
                value,
                spread,
            } => {
                let array = self.value(*array);
                let value = self.value(*value);
                let spread = self.builder.ins().iconst(types::I64, i64::from(*spread));
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.array_extend, &[array, value, spread]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::ObjectExtend { object, source } => {
                let object = self.value(*object);
                let source = self.value(*source);
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.object_spread, &[object, source]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::ObjectRest {
                object,
                source,
                excluded,
            } => {
                let object = self.value(*object);
                let source = self.value(*source);
                let excluded = self.value(*excluded);
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.object_rest, &[object, source, excluded]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::CallSpread {
                callee,
                this_value,
                arguments,
            } => {
                let callee = self.value(*callee);
                let this_value = self.value(*this_value);
                let arguments = self.value(*arguments);
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.apply, &[callee, this_value, arguments]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::SuperCallSpread {
                callee,
                this_value,
                new_target,
                arguments,
            } => {
                let callee = self.value(*callee);
                let this_value = self.value(*this_value);
                let new_target = self.value(*new_target);
                let arguments = self.value(*arguments);
                let call = self.builder.ins().call(
                    self.objects.apply_new_target,
                    &[callee, this_value, new_target, arguments],
                );
                Some(self.builder.inst_results(call)[0])
            }
            Op::Iterate { object } => {
                let object = self.value(*object);
                let call = self.builder.ins().call(self.objects.iterate, &[object]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::FunctionKind { closure, kind } => {
                let closure = self.value(*closure);
                let kind = self.builder.ins().iconst(types::I64, i64::from(*kind));
                self.builder
                    .ins()
                    .call(self.objects.function_kind, &[closure, kind]);
                None
            }
            Op::IterateOpen { object } => {
                let object = self.value(*object);
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.iterate_open, &[object]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::IterateStep { record, index } => {
                let record = self.value(*record);
                let index = self.value(*index);
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.iterate_step, &[record, index]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::IterateStepEntry { record, index } => {
                let record = self.value(*record);
                let index = self.value(*index);
                Some(self.iterate_step_entry(record, index))
            }
            Op::EntryPart { part } => Some(self.entry_part(*part)),
            Op::IterateClose { record, suppress } => {
                let record = self.value(*record);
                let suppress = self.builder.ins().iconst(types::I64, i64::from(*suppress));
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.iterate_close, &[record, suppress]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::Enumerate { object } => {
                let object = self.value(*object);
                let call = self.builder.ins().call(self.objects.enumerate, &[object]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::Delete {
                object,
                key,
                strict,
            } => {
                let object = self.value(*object);
                let key = self.value(*key);
                let helper = if *strict {
                    self.objects.delete_strict
                } else {
                    self.objects.delete
                };
                let call = self.builder.ins().call(helper, &[object, key]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::ParamGet { arguments, index } => {
                let arguments = self.value(*arguments);
                let index = self.builder.ins().iconst(types::I64, i64::from(*index));
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.param_get, &[arguments, index]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::ParamSet {
                arguments,
                index,
                value,
            } => {
                let arguments = self.value(*arguments);
                let index = self.builder.ins().iconst(types::I64, i64::from(*index));
                let value = self.value(*value);
                self.builder
                    .ins()
                    .call(self.objects.param_set, &[arguments, index, value]);
                None
            }
            Op::SetPrototype { object, prototype } => {
                let object = self.value(*object);
                let prototype = self.value(*prototype);
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.set_prototype, &[object, prototype]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::NameClosure {
                closure,
                name,
                length,
            } => {
                let closure = self.value(*closure);
                let name = self.value(*name);
                let length = self.value(*length);
                self.builder
                    .ins()
                    .call(self.objects.name_closure, &[closure, name, length]);
                None
            }
            Op::NameComputed { closure, key } => {
                let closure = self.value(*closure);
                let key = self.value(*key);
                self.builder
                    .ins()
                    .call(self.objects.name_computed, &[closure, key]);
                None
            }
            Op::MakeGenerator { body, this_value } => {
                let body = self.value(*body);
                let this_value = self.value(*this_value);
                let function = match self.closure {
                    Some(closure) => closure,
                    None => self
                        .builder
                        .ins()
                        .iconst(types::I64, crisol_value::Value::UNDEFINED.to_bits() as i64),
                };
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.make_generator, &[body, this_value, function]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::ComputedLoad {
                object,
                key: key_id,
            } => {
                let object = self.value(*object);
                let key = self.value(*key_id);
                let form = self.element_key(*key_id);
                Some(self.element_load(object, key, form))
            }
            Op::ComputedStore {
                object,
                key,
                value,
                strict,
            } if self
                .caches
                .sites
                .contains_key(&(std::ptr::from_ref(instruction) as usize)) =>
            {
                let object = self.value(*object);
                let form = self.element_key(*key);
                let key = self.value(*key);
                let value = self.value(*value);
                let site = self.caches.sites[&(std::ptr::from_ref(instruction) as usize)];
                Some(self.element_store(object, key, value, *strict, site, form))
            }
            Op::ComputedStore {
                object,
                key,
                value,
                strict,
            } => {
                let object = self.value(*object);
                let key = self.value(*key);
                let value = self.value(*value);
                let helper = if *strict {
                    self.objects.computed_store_strict
                } else {
                    self.objects.computed_store
                };
                let call = self.builder.ins().call(helper, &[object, key, value]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::SuperLoad {
                base,
                key,
                receiver,
            } => {
                let base = self.value(*base);
                let key = self.value(*key);
                let receiver = self.value(*receiver);
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.super_load, &[base, key, receiver]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::SuperStore {
                base,
                key,
                value,
                receiver,
                strict,
            } => {
                let base = self.value(*base);
                let key = self.value(*key);
                let value = self.value(*value);
                let receiver = self.value(*receiver);
                let helper = if *strict {
                    self.objects.super_store_strict
                } else {
                    self.objects.super_store
                };
                let call = self
                    .builder
                    .ins()
                    .call(helper, &[base, key, value, receiver]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::GlobalLoad { name } => {
                let site = self
                    .caches
                    .sites
                    .get(&(std::ptr::from_ref(instruction) as usize))
                    .copied();
                if let Some(site) = site {
                    Some(self.watched_load(None, name, site)?)
                } else {
                    let (pointer, length) = self.key_operands(name)?;
                    let call = self
                        .builder
                        .ins()
                        .call(self.objects.global_load, &[pointer, length]);
                    Some(self.builder.inst_results(call)[0])
                }
            }
            Op::GlobalStore {
                name,
                value,
                strict,
                resolved,
            } => {
                let value = self.value(*value);
                let (pointer, length) = self.key_operands(name)?;
                // Resolved before the right side ran (D-451): the shape then goes along.
                let call = if let Some(shape) = resolved {
                    let shape = self.value(*shape);
                    self.builder.ins().call(
                        self.objects.global_store_resolved,
                        &[pointer, length, value, shape],
                    )
                } else {
                    let helper = if *strict {
                        self.objects.global_store_strict
                    } else {
                        self.objects.global_store
                    };
                    self.builder.ins().call(helper, &[pointer, length, value])
                };
                Some(self.builder.inst_results(call)[0])
            }
            Op::BindGlobal {
                name,
                cell,
                function,
                eval,
            } => {
                let cell = self.value(*cell);
                let (pointer, length) = self.key_operands(name)?;
                let length = if *eval {
                    self.builder.ins().bor_imm_s(length, EVAL_BINDING_FLAG)
                } else {
                    length
                };
                let helper = if *function {
                    self.objects.bind_global_function
                } else {
                    self.objects.bind_global_var
                };
                let call = self.builder.ins().call(helper, &[pointer, length, cell]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::GlobalLoadOptional { name } => {
                let (pointer, length) = self.key_operands(name)?;
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.global_load_optional, &[pointer, length]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::WithHas { object, name } => {
                let object = self.value(*object);
                let (pointer, length) = self.key_operands(name)?;
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.with_has, &[object, pointer, length]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::CaughtValue => {
                let call = self.builder.ins().call(self.objects.pending, &[]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::CellCreate => Some(self.create_cell_at(instruction)),
            Op::InlineGuard {
                callee,
                function,
                receiver,
            } => Some(self.inline_guard(*callee, *function, *receiver, instruction.result)),
            Op::ClosureCapture { closure, index, .. } => {
                Some(self.closure_capture(*closure, *index))
            }
            Op::IntrinsicGuard {
                callee,
                intrinsic,
                args,
            } => {
                let site = self
                    .caches
                    .sites
                    .get(&(std::ptr::from_ref(instruction) as usize))
                    .copied();
                Some(self.intrinsic_guard(*callee, *intrinsic, args, site, instruction.result))
            }
            Op::Intrinsic { intrinsic, args } => {
                Some(self.intrinsic_value(*intrinsic, args, instruction.result))
            }
            Op::CellLoad { cell } => {
                let cell = self.value(*cell);
                Some(self.cell_access(cell, None)?)
            }
            Op::CellStore { cell, value } => {
                let cell = self.value(*cell);
                let value = self.value(*value);
                Some(self.cell_access(cell, Some(value))?)
            }
            Op::CreateLiteral { keys, values } => {
                Some(self.create_literal_at(instruction, keys, values)?)
            }
            Op::CreateObject { .. } => {
                // No shape argument: an object literal is empty until its first property is
                // stored, and the lowering says so by allocating at the root shape and then
                // emitting a `PropertyStore` per property (D-92). The `shape` the IR carries
                // is the root of a throwaway table, so passing it would mean nothing.
                let call = self.builder.ins().call(self.objects.create, &[]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::HideMembers {
                object,
                lock_prototype,
            } => {
                let object = self.value(*object);
                let lock = self
                    .builder
                    .ins()
                    .iconst(types::I64, i64::from(u8::from(*lock_prototype)));
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.hide_members, &[object, lock]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::PrecompiledDynamic {
                kind,
                entry,
                arguments,
            } => {
                let kind = self.builder.ins().iconst(types::I64, i64::from(*kind));
                let entry = self.value(*entry);
                let arguments = self.value(*arguments);
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.precompiled_dynamic, &[kind, entry, arguments]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::PropertyDefine { object, key, value } => {
                let object = self.value(*object);
                let value = self.value(*value);
                let (pointer, length) = self.key_operands(key)?;
                let call = self.builder.ins().call(
                    self.objects.property_define,
                    &[object, pointer, length, value],
                );
                Some(self.builder.inst_results(call)[0])
            }
            Op::ComputedDefine { object, key, value } => {
                let object = self.value(*object);
                let key = self.value(*key);
                let value = self.value(*value);
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.computed_define, &[object, key, value]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::PrivateStore {
                object,
                name,
                value,
                add,
            } => {
                let object = self.value(*object);
                let name = self.value(*name);
                let value = self.value(*value);
                let helper = if *add {
                    self.objects.private_add
                } else {
                    self.objects.private_set
                };
                let call = self.builder.ins().call(helper, &[object, name, value]);
                Some(self.builder.inst_results(call)[0])
            }
            Op::PropertyStore {
                object,
                key,
                value,
                strict,
            } if self
                .caches
                .sites
                .contains_key(&(std::ptr::from_ref(instruction) as usize)) =>
            {
                let object = self.value(*object);
                let value = self.value(*value);
                let site = self.caches.sites[&(std::ptr::from_ref(instruction) as usize)];
                Some(self.cached_access(object, key, site, Some((value, *strict)))?)
            }
            Op::PropertyStore {
                object,
                key,
                value,
                strict,
            } => {
                let object = self.value(*object);
                let value = self.value(*value);
                let (pointer, length) = self.key_operands(key)?;
                // The strictness was decided when the IR was built, so it picks the symbol here and
                // costs a sloppy store nothing at run time (D-385).
                let helper = if *strict {
                    self.objects.store_strict
                } else {
                    self.objects.store
                };
                let call = self
                    .builder
                    .ins()
                    .call(helper, &[object, pointer, length, value]);
                // A store answers with the exception signal or `undefined`, because writing a
                // property of `null` throws. The frontend checks it like any call.
                Some(self.builder.inst_results(call)[0])
            }
            Op::DefineAccessor {
                object,
                key,
                getter,
                setter,
            } => {
                let object = self.value(*object);
                let getter = self.value(*getter);
                let setter = self.value(*setter);
                let (pointer, length) = self.key_operands(key)?;
                let call = self.builder.ins().call(
                    self.objects.define_accessor,
                    &[object, pointer, length, getter, setter],
                );
                Some(self.builder.inst_results(call)[0])
            }
            Op::ComputedDefineAccessor {
                object,
                key,
                getter,
                setter,
            } => {
                let object = self.value(*object);
                let key = self.value(*key);
                let getter = self.value(*getter);
                let setter = self.value(*setter);
                let call = self.builder.ins().call(
                    self.objects.computed_define_accessor,
                    &[object, key, getter, setter],
                );
                Some(self.builder.inst_results(call)[0])
            }
            Op::GetterOf { object, key } => {
                let object = self.value(*object);
                let site = self.caches.sites[&(std::ptr::from_ref(instruction) as usize)];
                Some(self.getter_of(object, key, site)?)
            }
            Op::ConstructThis { callee } => {
                let callee = self.value(*callee);
                Some(self.construct_receiver_at(instruction, callee))
            }
            Op::ConstructResult {
                this_value,
                returned,
            } => {
                let this_value = self.value(*this_value);
                let returned = self.value(*returned);
                Some(self.construct_result(this_value, returned))
            }
            Op::PropertyLoad { object, key }
                if self
                    .caches
                    .namespace
                    .contains(&(std::ptr::from_ref(instruction) as usize)) =>
            {
                let object = self.value(*object);
                let site = self.caches.sites[&(std::ptr::from_ref(instruction) as usize)];
                Some(self.watched_load(Some(object), key, site)?)
            }
            Op::PropertyLoad { object, key }
                if self
                    .caches
                    .sites
                    .contains_key(&(std::ptr::from_ref(instruction) as usize)) =>
            {
                let object = self.value(*object);
                let site = self.caches.sites[&(std::ptr::from_ref(instruction) as usize)];
                Some(self.cached_access(object, key, site, None)?)
            }
            Op::PropertyLoad { object, key } => {
                let object = self.value(*object);
                let (pointer, length) = self.key_operands(key)?;
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.load, &[object, pointer, length]);
                Some(self.builder.inst_results(call)[0])
            }
            other => {
                return Err(CodegenError::Unsupported {
                    operation: format!("{other:?}")
                        .split_whitespace()
                        .next()
                        .unwrap_or("operation")
                        .to_owned(),
                });
            }
        };
        Ok(produced)
    }

    /// Records what an instruction produced: its boxed value, its type, and its stack-map need.
    fn record(&mut self, instruction: &crisol_ir::Instruction, produced: Option<ClifValue>) {
        if let (Some(result), Some(id)) = (produced, instruction.result) {
            // A value that may hold a reference has to be in the stack map too, not only the
            // slots. `[{v: 1}]` never stores the object in a slot — it is an SSA value used
            // directly as an element — so with only slots declared the collector could not see
            // it, and the allocation of the *array* freed it. Under stress every array of
            // objects came back with stale elements; without stress nothing failed at all.
            if may_hold_a_reference(instruction.ty) {
                self.builder.declare_value_needs_stack_map(result);
            }
            self.values.insert(id.index(), result);
            self.types.insert(id.index(), instruction.ty);
        }
    }

    /// Boxed `undefined`, which several lowerings need.
    fn undefined(&mut self) -> ClifValue {
        self.builder
            .ins()
            .iconst(types::I64, crisol_value::Value::UNDEFINED.to_bits() as i64)
    }

    /// Lays out `args` for a call, returning where they are and how many there are.
    ///
    /// They go in a slot of this function's own frame. Not a heap list: that would allocate on
    /// the hottest path in the language, and the arguments need no rooting of their own
    /// because they are still live values at the call and so are in its stack map (D-94).
    ///
    /// **That is about the values, not about the slot.** Nothing scans these words. It holds
    /// only because nothing allocates between filling them and the callee taking them — so
    /// anything that wants to allocate in that gap has to root what it wrote here first, and
    /// `Op::Construct` orders itself to avoid the gap entirely (D-208).
    ///
    /// Shared by `Op::Call` and `Op::Construct` rather than written twice. The two must agree
    /// with the *callee's* prologue about the layout, and three copies of one contract is two
    /// too many.
    fn build_arguments(&mut self, args: &[crisol_ir::ValueId]) -> (ClifValue, ClifValue) {
        let slots = args.len().max(ARGV_MIN_SLOTS);
        let size = u32::try_from(slots * 8).unwrap_or(u32::MAX);
        let argv_slot =
            self.builder
                .create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
                    cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                    size,
                    3,
                ));
        for (position, argument) in args.iter().enumerate() {
            let value = self.value(*argument);
            let offset = i32::try_from(position * 8).unwrap_or(i32::MAX);
            self.builder
                .ins()
                .stack_store(self.pointer, value, argv_slot, offset);
        }
        // Any slot past the last argument holds `undefined`. The callee never *uses* what it
        // reads there — its guard discards it — but it does read it, and leaving stack garbage
        // where a value belongs is how a later change that does trust it becomes very hard to
        // debug.
        let undefined = self.undefined();
        for position in args.len()..slots {
            let offset = i32::try_from(position * 8).unwrap_or(i32::MAX);
            self.builder
                .ins()
                .stack_store(self.pointer, undefined, argv_slot, offset);
        }
        let argv = self.builder.ins().stack_addr(self.pointer, argv_slot, 0);
        let argc = i64::try_from(args.len()).unwrap_or(i64::MAX);
        let argc = self.builder.ins().iconst(types::I64, argc);
        (argv, argc)
    }

    /// A call of a function with a specialised entry (D-479), straight to that entry with the
    /// arguments in registers, when the typer knows the function the callee is a closure of (or
    /// guesses it, which the call checks) and the arguments fit the entry's parameter facts.
    /// Anything else — a guess that is wrong, a second realm, whose calls switch realms through
    /// the runtime — takes the uniform call. `None` when the call has no such entry.
    fn direct_call(
        &mut self,
        callee_id: crisol_ir::ValueId,
        this_id: crisol_ir::ValueId,
        args: &[crisol_ir::ValueId],
    ) -> Option<ClifValue> {
        use cranelift_codegen::ir::condcodes::IntCC;
        use crisol_gc::cell::INTERNAL_ZERO_OFFSET;
        const OBJECT_TAG: u64 = 0x7FFC_8000_0000_0000;
        let facts = self.facts?;
        let (target, guessed) = crisol_opt::direct_callee(facts, callee_id)?;
        let (entry, params) = self.direct_entries.get(&target).cloned()?;
        let passed: Vec<crisol_opt::Fact> = args
            .iter()
            .map(|arg| facts.fact(*arg).unwrap_or(crisol_opt::Fact::UNKNOWN))
            .collect();
        if !crisol_opt::fits(&params, &passed) {
            return None;
        }
        let (table, realms, base) = self.direct?;
        if base != 0 {
            return None;
        }
        let callee = self.value(callee_id);
        let this_value = self.value(this_id);
        let flags = MemFlagsData::trusted();

        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(slow);

        // A guess is checked as `closure_code` reads a callee: an object, in a chunk, a compiled
        // closure with its internals in the body, whose internal 0 is this function's index.
        if guessed {
            let tagged = self.builder.create_block();
            let found = self.builder.create_block();
            let function = self.builder.create_block();
            let tag = self.builder.ins().ushr_imm_u(callee, 47);
            let is_object =
                self.builder
                    .ins()
                    .icmp_imm_u(IntCC::Equal, tag, (OBJECT_TAG >> 47) as i64);
            self.builder.ins().brif(is_object, tagged, &[], slow, &[]);

            self.builder.switch_to_block(tagged);
            let (chunk, cell) = self.chunk_and_cell(callee);
            self.builder.ins().brif(chunk, found, &[], slow, &[]);

            self.builder.switch_to_block(found);
            let header = self.builder.ins().load(types::I64, flags, cell, 0);
            let layout = self.builder.ins().ushr_imm_u(header, 40);
            let layout = self.builder.ins().band_imm_u(layout, 0x8F);
            let less = self.builder.ins().iadd_imm_s(layout, -0x81);
            let inline = self
                .builder
                .ins()
                .icmp_imm_u(IntCC::UnsignedLessThan, less, 5);
            self.builder.ins().brif(inline, function, &[], slow, &[]);

            self.builder.switch_to_block(function);
            let word =
                self.builder
                    .ins()
                    .load(types::I64, flags, cell, INTERNAL_ZERO_OFFSET as i32);
            #[expect(clippy::cast_possible_wrap, reason = "a bit pattern")]
            let expected = crisol_value::Value::number(f64::from(target)).to_bits() as i64;
            let same = self.builder.ins().icmp_imm_s(IntCC::Equal, word, expected);
            let realm = self.builder.create_block();
            self.builder.ins().brif(same, realm, &[], slow, &[]);
            self.builder.switch_to_block(realm);
        }
        // One realm: a second one's closures switch realms through the runtime's call path.
        let realm_flag = self.builder.ins().symbol_value(self.pointer, realms);
        let realm_flag = self.builder.ins().uload8(types::I64, flags, realm_flag, 0);
        self.builder.ins().brif(realm_flag, slow, &[], fast, &[]);

        self.builder.switch_to_block(fast);
        let mut operands = vec![callee, this_value];
        for (position, param) in params.iter().enumerate() {
            let repr = numeric::abi_repr(*param);
            let value = match args.get(position) {
                Some(arg) => self.value_as(*arg, repr),
                None => self.undefined(),
            };
            operands.push(value);
        }
        let call = self.builder.ins().call(entry, &operands);
        let result = self.builder.inst_results(call)[0];
        self.builder
            .ins()
            .jump(join, &[cranelift_codegen::ir::BlockArg::Value(result)]);

        self.builder.switch_to_block(slow);
        let (argv, argc) = self.build_arguments(args);
        let undefined = self.undefined();
        let code = self.closure_code(callee, table, realms, base);
        let call = self.builder.ins().call_indirect(
            self.uniform,
            code,
            &[callee, this_value, undefined, argc, argv],
        );
        let result = self.builder.inst_results(call)[0];
        self.builder
            .ins()
            .jump(join, &[cranelift_codegen::ir::BlockArg::Value(result)]);

        self.builder.switch_to_block(join);
        Some(self.builder.block_params(join)[0])
    }

    /// Calls whatever `callee` names, through the uniform convention.
    fn call_through(
        &mut self,
        callee: ClifValue,
        this_value: ClifValue,
        new_target: ClifValue,
        argc: ClifValue,
        argv: ClifValue,
    ) -> ClifValue {
        let code = match self.direct {
            Some((table, realms, base)) => self.closure_code(callee, table, realms, base),
            None => {
                let code = self.builder.ins().call(self.objects.code, &[callee]);
                self.builder.inst_results(code)[0]
            }
        };
        let call = self.builder.ins().call_indirect(
            self.uniform,
            code,
            &[callee, this_value, new_target, argc, argv],
        );
        self.builder.inst_results(call)[0]
    }

    /// A captured variable's read (`store` is `None`) or write, in place when `cell` is an object
    /// whose header is [`crisol_gc::cell::CELL_VARIABLE_HEADER`] — its `value` is a plain writable
    /// data property in body word 0 — and through the general property load or sloppy store of
    /// `value` otherwise (D-478). V8 reads a context slot with one load; this is a tag test, the
    /// chunk load, a header compare and the load. The hit makes no call, so it is no safepoint; a
    /// write is followed by the write barrier (D-480), as the cell may be old.
    fn cell_access(
        &mut self,
        cell: ClifValue,
        store: Option<ClifValue>,
    ) -> Result<ClifValue, CodegenError> {
        use cranelift_codegen::ir::condcodes::IntCC;
        use crisol_gc::cell::{BODY_OFFSET, CELL_VARIABLE_HEADER, CELL_VARIABLE_MASK};
        const OBJECT_TAG: u64 = 0x7FFC_8000_0000_0000;
        let flags = MemFlagsData::trusted();
        let tagged = self.builder.create_block();
        let found = self.builder.create_block();
        let hit = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(slow);

        let tag = self.builder.ins().ushr_imm_u(cell, 47);
        let is_object = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, tag, (OBJECT_TAG >> 47) as i64);
        self.builder.ins().brif(is_object, tagged, &[], slow, &[]);

        self.builder.switch_to_block(tagged);
        let (chunk, address) = self.chunk_and_cell(cell);
        self.builder.ins().brif(chunk, found, &[], slow, &[]);

        self.builder.switch_to_block(found);
        let header = self.builder.ins().load(types::I64, flags, address, 0);
        let masked = self
            .builder
            .ins()
            .band_imm_u(header, CELL_VARIABLE_MASK as i64);
        let same = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, masked, CELL_VARIABLE_HEADER as i64);
        self.builder.ins().brif(same, hit, &[], slow, &[]);

        self.builder.switch_to_block(hit);
        let offset = i32::try_from(BODY_OFFSET).unwrap_or(i32::MAX);
        let hit_result = match store {
            None => self.builder.ins().load(types::I64, flags, address, offset),
            Some(value) => {
                self.builder.ins().store(flags, value, address, offset);
                self.write_barrier(header, cell, value);
                self.undefined()
            }
        };
        self.builder
            .ins()
            .jump(join, &[cranelift_codegen::ir::BlockArg::Value(hit_result)]);

        self.builder.switch_to_block(slow);
        let (pointer, length) = self.text_operands(CELL_KEY)?;
        let call = match store {
            None => self
                .builder
                .ins()
                .call(self.objects.load, &[cell, pointer, length]),
            Some(value) => self
                .builder
                .ins()
                .call(self.objects.store, &[cell, pointer, length, value]),
        };
        let slow_result = self.builder.inst_results(call)[0];
        self.builder
            .ins()
            .jump(join, &[cranelift_codegen::ir::BlockArg::Value(slow_result)]);

        self.builder.switch_to_block(join);
        Ok(self.builder.block_params(join)[0])
    }

    /// The address of the cell an object-tagged `value` names, through the chunk directory (D-463):
    /// for a value known to be a live object, so no tag or chunk check (D-478).
    fn cell_address(&mut self, value: ClifValue) -> ClifValue {
        self.chunk_and_cell(value).1
    }

    /// [`Lowering::cell_address`], with the chunk's address too: null for a slot no chunk holds.
    fn chunk_and_cell(&mut self, value: ClifValue) -> (ClifValue, ClifValue) {
        use crisol_gc::cell::{CELL_BYTES, CHUNK_BITS, CHUNK_CELLS};
        let flags = MemFlagsData::trusted();
        let slot = self.builder.ins().band_imm_u(value, 0x7FFF_FFFF);
        let chunk_number = self.builder.ins().ushr_imm_u(slot, i64::from(CHUNK_BITS));
        let entry_offset = self.builder.ins().ishl_imm_u(chunk_number, 3);
        let directory = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.chunks);
        let entry = self.builder.ins().iadd(directory, entry_offset);
        let chunk = self.builder.ins().load(types::I64, flags, entry, 0);
        let index = self
            .builder
            .ins()
            .band_imm_u(slot, (CHUNK_CELLS - 1) as i64);
        let cell_offset = self
            .builder
            .ins()
            .ishl_imm_u(index, i64::from(CELL_BYTES.trailing_zeros()));
        (chunk, self.builder.ins().iadd(chunk, cell_offset))
    }

    /// The machine code `callee` runs, read from its cell where that is safe (D-463): an object
    /// whose internal 0 is in the body and is a non-negative number names one of this program's
    /// functions, whose address is that row of the function table. Anything else — a built-in, a
    /// proxy, a closure over code compiled at run time, a table hole, or any call once a second
    /// realm exists — asks `crisol_closure_code`, which is what every call did before. Neither
    /// arm allocates.
    fn closure_code(
        &mut self,
        callee: ClifValue,
        table: cranelift_codegen::ir::GlobalValue,
        realms: cranelift_codegen::ir::GlobalValue,
        base: u32,
    ) -> ClifValue {
        use cranelift_codegen::ir::condcodes::IntCC;
        use crisol_gc::cell::{CELL_BYTES, CHUNK_BITS, CHUNK_CELLS, INTERNAL_ZERO_OFFSET};
        const OBJECT_TAG: u64 = 0x7FFC_8000_0000_0000;
        /// The first boxed pattern that is not a finite non-negative number: `+Infinity`.
        const NOT_A_FINITE_INDEX: u64 = 0x7FF0_0000_0000_0000;
        let flags = MemFlagsData::trusted();

        let tagged = self.builder.create_block();
        let found = self.builder.create_block();
        let function = self.builder.create_block();
        let indexed = self.builder.create_block();
        let entry_block = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, self.pointer);
        self.builder.set_cold_block(slow);

        let tag = self.builder.ins().ushr_imm_u(callee, 47);
        let is_object = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, tag, (OBJECT_TAG >> 47) as i64);
        self.builder.ins().brif(is_object, tagged, &[], slow, &[]);

        self.builder.switch_to_block(tagged);
        let slot = self.builder.ins().band_imm_u(callee, 0x7FFF_FFFF);
        let chunk_number = self.builder.ins().ushr_imm_u(slot, i64::from(CHUNK_BITS));
        let entry_offset = self.builder.ins().ishl_imm_u(chunk_number, 3);
        let directory = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.chunks);
        let directory_entry = self.builder.ins().iadd(directory, entry_offset);
        let chunk = self
            .builder
            .ins()
            .load(types::I64, flags, directory_entry, 0);
        let index = self
            .builder
            .ins()
            .band_imm_u(slot, (CHUNK_CELLS - 1) as i64);
        let cell_offset = self
            .builder
            .ins()
            .ishl_imm_u(index, i64::from(CELL_BYTES.trailing_zeros()));
        let cell = self.builder.ins().iadd(chunk, cell_offset);
        self.builder.ins().brif(chunk, found, &[], slow, &[]);

        // A compiled closure (the `CLOSURE` bit, bit 7 of the layout byte) with its internals in
        // the body (the low nibble 1 to 5; bit 3 would say "in `Ext`"): the byte is 0x81 to 0x85.
        self.builder.switch_to_block(found);
        let header = self.builder.ins().load(types::I64, flags, cell, 0);
        let layout = self.builder.ins().ushr_imm_u(header, 40);
        let layout = self.builder.ins().band_imm_u(layout, 0x8F);
        let less = self.builder.ins().iadd_imm_s(layout, -0x81);
        let inline = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, less, 5);
        let realm_flag = self.builder.ins().symbol_value(self.pointer, realms);
        let realm_flag = self.builder.ins().uload8(types::I64, flags, realm_flag, 0);
        let one_realm = self.builder.ins().icmp_imm_u(IntCC::Equal, realm_flag, 0);
        let both = self.builder.ins().band(inline, one_realm);
        self.builder.ins().brif(both, function, &[], slow, &[]);

        self.builder.switch_to_block(function);
        let word = self
            .builder
            .ins()
            .load(types::I64, flags, cell, INTERNAL_ZERO_OFFSET as i32);
        let is_index =
            self.builder
                .ins()
                .icmp_imm_u(IntCC::UnsignedLessThan, word, NOT_A_FINITE_INDEX as i64);
        self.builder.ins().brif(is_index, indexed, &[], slow, &[]);

        self.builder.switch_to_block(indexed);
        let number = self
            .builder
            .ins()
            .bitcast(types::F64, MemFlagsData::new(), word);
        let mut row = self.builder.ins().fcvt_to_uint_sat(types::I64, number);
        if base != 0 {
            // An index below the table's first wraps past every count, to the slow path.
            row = self.builder.ins().iadd_imm_s(row, -i64::from(base));
        }
        let rows = self.builder.ins().symbol_value(self.pointer, table);
        let count = self.builder.ins().load(types::I64, flags, rows, 0);
        let within = self.builder.ins().icmp(IntCC::UnsignedLessThan, row, count);
        self.builder.ins().brif(within, entry_block, &[], slow, &[]);

        self.builder.switch_to_block(entry_block);
        let row_offset = self.builder.ins().ishl_imm_u(row, 3);
        let row_address = self.builder.ins().iadd(rows, row_offset);
        let code = self.builder.ins().load(self.pointer, flags, row_address, 8);
        self.builder.ins().brif(
            code,
            join,
            &[cranelift_codegen::ir::BlockArg::Value(code)],
            slow,
            &[],
        );

        self.builder.switch_to_block(slow);
        let call = self.builder.ins().call(self.objects.code, &[callee]);
        let code = self.builder.inst_results(call)[0];
        self.builder
            .ins()
            .jump(join, &[cranelift_codegen::ir::BlockArg::Value(code)]);

        self.builder.switch_to_block(join);
        self.builder.block_params(join)[0]
    }

    /// A named property load (`store` is `None`) or store through an inline cache (D-463).
    ///
    /// Inline: an object-tagged receiver's cell is found through the chunk directory, its header
    /// (masked as `crisol_gc::cell::CACHE_MASK`) compared with the site's first word, and on a
    /// match the slot at the site's second word is read or written — no call, so no safepoint.
    /// Anything else calls the runtime's entry point with the site, which checks its own channel,
    /// takes the general path and fills the site. Both arms meet in a block whose parameter is the
    /// result, which the caller declares to the stack map like any call result.
    fn cached_access(
        &mut self,
        object: ClifValue,
        key: &crisol_value::PropertyKey,
        site: cranelift_codegen::ir::GlobalValue,
        store: Option<(ClifValue, bool)>,
    ) -> Result<ClifValue, CodegenError> {
        use cranelift_codegen::ir::condcodes::IntCC;
        use crisol_gc::cell::{CACHE_MASK, CELL_BYTES, CHUNK_BITS, CHUNK_CELLS};
        const OBJECT_TAG: u64 = 0x7FFC_8000_0000_0000;
        const SLOT_MASK: i64 = 0x7FFF_FFFF;
        let flags = MemFlagsData::trusted();

        let tagged = self.builder.create_block();
        let found = self.builder.create_block();
        let hit = self.builder.create_block();
        let miss = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(miss);

        let tag = self.builder.ins().ushr_imm_u(object, 47);
        let is_object = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, tag, (OBJECT_TAG >> 47) as i64);
        if store.is_none() && key.as_str() == "length" {
            // A primitive string's `length` from its cell (D-477).
            let primitive = self.builder.create_block();
            self.builder
                .ins()
                .brif(is_object, tagged, &[], primitive, &[]);
            self.builder.switch_to_block(primitive);
            self.string_length(object, join, miss);
        } else if store.is_none()
            && let Some((_, realms, _)) = self.direct
        {
            // A primitive string's method load reads the same chain record an object's does
            // (D-477): its cell has a header and a prototype word like any object's.
            let primitive = self.builder.create_block();
            self.builder
                .ins()
                .brif(is_object, tagged, &[], primitive, &[]);
            self.builder.switch_to_block(primitive);
            self.string_receiver(object, realms, tagged, miss);
        } else {
            self.builder.ins().brif(is_object, tagged, &[], miss, &[]);
        }

        self.builder.switch_to_block(tagged);
        let slot = self.builder.ins().band_imm_u(object, SLOT_MASK);
        let chunk_number = self.builder.ins().ushr_imm_u(slot, i64::from(CHUNK_BITS));
        let entry_offset = self.builder.ins().ishl_imm_u(chunk_number, 3);
        let directory = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.chunks);
        let entry = self.builder.ins().iadd(directory, entry_offset);
        let chunk = self.builder.ins().load(types::I64, flags, entry, 0);
        let index = self
            .builder
            .ins()
            .band_imm_u(slot, (CHUNK_CELLS - 1) as i64);
        let cell_offset = self
            .builder
            .ins()
            .ishl_imm_u(index, i64::from(CELL_BYTES.trailing_zeros()));
        let cell = self.builder.ins().iadd(chunk, cell_offset);
        self.builder.ins().brif(chunk, found, &[], miss, &[]);

        self.builder.switch_to_block(found);
        let header = self.builder.ins().load(types::I64, flags, cell, 0);
        let masked = self.builder.ins().band_imm_u(header, CACHE_MASK as i64);
        // The site's first word: the expected header in the low 48 bits, the slot's byte offset in
        // the top 16 — one load, so it is one fill's pair even when threads share the code (D-469).
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let word = self.builder.ins().load(types::I64, flags, record, 0);
        let expected = self.builder.ins().band_imm_u(word, 0xFFFF_FFFF_FFFF);
        let same = self.builder.ins().icmp(IntCC::Equal, masked, expected);
        // A load not found in the receiver's body may be found up its chain: the site's chain
        // record is tried before the call (D-476). `length` sites answer from elements instead.
        if store.is_none() && key.as_str() != "length" {
            let chain = self.builder.create_block();
            self.builder.ins().brif(same, hit, &[], chain, &[]);
            self.builder.switch_to_block(chain);
            // A receiver neither record describes may be one of the runtime channel's (D-486).
            let poly = self.builder.create_block();
            self.builder.set_cold_block(poly);
            self.chain_load(cell, masked, site, join, poly);
            self.builder.switch_to_block(poly);
            self.poly_load(cell, masked, site, join, miss);
        } else if let Some((value, _)) = store {
            // A store that adds the property may move the receiver to its next shape inline
            // (D-480).
            let add = self.builder.create_block();
            self.builder.ins().brif(same, hit, &[], add, &[]);
            self.builder.switch_to_block(add);
            self.add_store(cell, header, masked, object, value, site, join, miss);
        } else {
            self.builder.ins().brif(same, hit, &[], miss, &[]);
        }

        self.builder.switch_to_block(hit);
        let hit_result = match store {
            // A `length` site's word describes an object answering from its element store
            // (D-476): the run's count, as a number.
            // A function's `length` is an own slot instead (D-478): its record carries the slot's
            // byte offset, where an element-store record carries 0 (the header).
            None if key.as_str() == "length" => {
                let offset = self.builder.ins().ushr_imm_u(word, 48);
                let slot = self.builder.create_block();
                let elements = self.builder.create_block();
                self.builder.ins().brif(offset, slot, &[], elements, &[]);
                self.builder.switch_to_block(slot);
                let address = self.builder.ins().iadd(cell, offset);
                let value = self.builder.ins().load(types::I64, flags, address, 0);
                self.builder
                    .ins()
                    .jump(join, &[cranelift_codegen::ir::BlockArg::Value(value)]);
                self.builder.switch_to_block(elements);
                self.element_length(cell, miss)
            }
            None => {
                let offset = self.builder.ins().ushr_imm_u(word, 48);
                let address = self.builder.ins().iadd(cell, offset);
                self.builder.ins().load(types::I64, flags, address, 0)
            }
            Some((value, _)) => {
                let offset = self.builder.ins().ushr_imm_u(word, 48);
                let address = self.builder.ins().iadd(cell, offset);
                self.builder.ins().store(flags, value, address, 0);
                self.write_barrier(header, object, value);
                self.undefined()
            }
        };
        self.builder
            .ins()
            .jump(join, &[cranelift_codegen::ir::BlockArg::Value(hit_result)]);

        self.builder.switch_to_block(miss);
        let (pointer, length) = self.key_operands(key)?;
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let call = match store {
            None => self
                .builder
                .ins()
                .call(self.caches.helpers.load, &[object, pointer, length, record]),
            Some((value, strict)) => {
                let helper = if strict {
                    self.caches.helpers.store_strict
                } else {
                    self.caches.helpers.store
                };
                self.builder
                    .ins()
                    .call(helper, &[object, pointer, length, value, record])
            }
        };
        let miss_result = self.builder.inst_results(call)[0];
        self.builder
            .ins()
            .jump(join, &[cranelift_codegen::ir::BlockArg::Value(miss_result)]);

        self.builder.switch_to_block(join);
        Ok(self.builder.block_params(join)[0])
    }

    /// A property key as the pair the runtime takes: where the constant is, and how long.
    ///
    /// The length is a separate operand rather than a NUL terminator because a property name
    /// may contain a NUL — `obj["a\0b"]` is legal — and scanning for one would truncate it.
    fn key_operands(
        &mut self,
        key: &crisol_value::PropertyKey,
    ) -> Result<(ClifValue, ClifValue), CodegenError> {
        self.text_operands(key.as_str())
    }

    /// Where a piece of interned text is, and how long.
    fn text_operands(&mut self, text: &str) -> Result<(ClifValue, ClifValue), CodegenError> {
        let key = TextRef(text);
        let Some(global) = self.keys.get(key.0).copied() else {
            // Unreachable unless `keys_of` and the lowering disagree about which operations
            // name a key, which is exactly the kind of drift worth failing loudly on.
            return Err(CodegenError::Backend {
                message: format!("the text {:?} was never interned", key.0),
            });
        };
        let address = self.builder.ins().symbol_value(self.pointer, global);
        let length = i64::try_from(key.0.len()).unwrap_or(i64::MAX);
        let length = self.builder.ins().iconst(types::I64, length);
        Ok((address, length))
    }

    fn terminator(&mut self, terminator: &Terminator) -> Result<(), CodegenError> {
        match terminator {
            Terminator::Jump { target, args } => {
                let block = self.block(target.index());
                let args: Vec<cranelift_codegen::ir::BlockArg> = args
                    .iter()
                    .map(|arg| cranelift_codegen::ir::BlockArg::Value(self.value(*arg)))
                    .collect();
                self.builder.ins().jump(block, &args);
            }
            Terminator::Branch {
                condition,
                then_block,
                then_args,
                else_block,
                else_args,
            } => {
                let then_args: Vec<cranelift_codegen::ir::BlockArg> = then_args
                    .iter()
                    .map(|arg| cranelift_codegen::ir::BlockArg::Value(self.value(*arg)))
                    .collect();
                let else_args: Vec<cranelift_codegen::ir::BlockArg> = else_args
                    .iter()
                    .map(|arg| cranelift_codegen::ir::BlockArg::Value(self.value(*arg)))
                    .collect();
                if let Some(is_true) = self.raw_condition(*condition) {
                    // A native comparison's own condition, or a number's truth: no boxed boolean
                    // and no call (D-475).
                    let then_clif = self.block(then_block.index());
                    let else_clif = self.block(else_block.index());
                    self.builder
                        .ins()
                        .brif(is_true, then_clif, &then_args, else_clif, &else_args);
                    return Ok(());
                }
                let known_boolean = self.is_boolean(*condition);
                let condition = self.value(*condition);
                // A bit comparison against boxed `true` is right **only** when the IR has
                // proved this is a boolean. On anything else every truthy value that is not
                // literally `true` — a non-empty string, a number, an object — would take the
                // false branch, so `if (name)` and `x || y` are a `ToBoolean` call.
                let condition = if known_boolean {
                    condition
                } else {
                    let call = self.builder.ins().call(self.objects.truthy, &[condition]);
                    self.builder.inst_results(call)[0]
                };
                let boxed_true = self
                    .builder
                    .ins()
                    .iconst(types::I64, crisol_value::Value::TRUE.to_bits() as i64);
                let is_true = self.builder.ins().icmp(
                    cranelift_codegen::ir::condcodes::IntCC::Equal,
                    condition,
                    boxed_true,
                );
                let then_clif = self.block(then_block.index());
                let else_clif = self.block(else_block.index());
                self.builder
                    .ins()
                    .brif(is_true, then_clif, &then_args, else_clif, &else_args);
            }
            Terminator::Return(value) => {
                let value = match value {
                    Some(id) => self.value(*id),
                    None => self
                        .builder
                        .ins()
                        .iconst(types::I64, crisol_value::Value::UNDEFINED.to_bits() as i64),
                };
                // A thrown exception leaves through here too (it is a returned signal), so this
                // is every way out of an activation that recorded itself (D-450).
                if self.track_calls {
                    let frame = self.builder.ins().get_frame_pointer(self.pointer);
                    self.builder.ins().call(self.objects.call_leave, &[frame]);
                }
                self.builder.ins().return_(&[value]);
            }
            Terminator::Throw(_) => {
                return Err(CodegenError::Unsupported {
                    operation: "throw".to_owned(),
                });
            }
        }
        Ok(())
    }
}

/// A backend that compiles into this process's memory and hands back callable addresses.
///
/// The object emitter proves a function *compiles*. This proves it **computes the right
/// answer**, which is a different claim and the one that was missing: `6 / 3` compiling says
/// nothing about whether it yields `2`.
///
/// §2.3's "no interpreter in shipped artifacts" is about the *application* binary.
/// `crisol-codegen` is a build-time crate, and M14's differential testing needs this same
/// ability — a design with only an object emitter cannot compare two backends' results without
/// a linker in the loop.
///
/// # Symbols are supplied by the caller
///
/// The helpers are **not** resolved from the host process automatically. A caller passes them
/// in, which keeps `crisol-codegen` free of a dependency on the runtime it generates calls to —
/// and makes the contract explicit at the point of use rather than implicit in a link order.
pub struct Jit {
    module: cranelift_jit::JITModule,
    context: FunctionBuilderContext,
    helpers: HashMap<BinaryOp, cranelift_module::FuncId>,
    objects: ObjectHelpers<cranelift_module::FuncId>,
    keys: HashMap<String, cranelift_module::DataId>,
    /// The stack limit every prologue compares against (D-435), and its span (D-472).
    stack_limit: (cranelift_module::DataId, cranelift_module::DataId),
    /// The inline-cache imports (D-463).
    caches: Caches<cranelift_module::FuncId, cranelift_module::DataId>,
    /// Inline-cache site records made so far, which names the next.
    sites: u64,
    /// The thread's table of run-time-compiled functions and the multi-realm flag, which calls
    /// read directly (D-478).
    direct: (cranelift_module::DataId, cranelift_module::DataId),
    compiled: HashMap<String, *const u8>,
    /// How many units [`Jit::compile_unit`] has compiled, which keeps their symbols distinct: every
    /// unit has a function 0, and the module outlives all of them.
    units: u32,
    /// Whether sloppy functions record their activations (D-450): see [`Jit::set_call_tracking`].
    track_calls: bool,
}

/// One function [`Jit::compile_unit`] put in memory.
#[derive(Clone, Debug)]
pub struct JitFunction {
    /// Where its machine code starts — what a stack map row's function address is.
    pub address: *const u8,
    /// Its safepoints, measured from `address`.
    pub report: Report,
}

impl std::fmt::Debug for Jit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jit")
            .field("compiled", &self.compiled.len())
            .finish_non_exhaustive()
    }
}

impl Jit {
    /// A JIT for the host, with `symbols` registered for the generated code to call.
    ///
    /// # Errors
    ///
    /// [`CodegenError`] when the host ISA cannot be determined or a symbol cannot be declared.
    pub fn new(symbols: &[(&str, *const u8)]) -> Result<Self, CodegenError> {
        // **Frame pointers, as ahead of time.** The collector finds the values a compiled frame
        // holds by walking the frame-pointer chain (`walk_frames`), and code compiled at run time
        // sits on the same stack as the program's — a frame without a record would end the walk
        // there and hide every frame above it (D-381).
        let mut flags = settings::builder();
        flags
            .set("preserve_frame_pointers", "true")
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        flags
            .set("opt_level", OPT_LEVEL)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        let isa = cranelift_native::builder()
            .map_err(|message| CodegenError::UnknownTarget {
                triple: message.to_owned(),
            })?
            .finish(settings::Flags::new(flags))
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        let mut builder =
            cranelift_jit::JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
        for (name, address) in symbols {
            builder.symbol(*name, *address);
        }
        let mut module = cranelift_jit::JITModule::new(builder);

        let mut signature = module.make_signature();
        signature.params.push(AbiParam::new(types::I64));
        signature.params.push(AbiParam::new(types::I64));
        signature.returns.push(AbiParam::new(types::I64));
        let mut helpers = HashMap::new();
        for (op, symbol) in HELPER_SYMBOLS {
            let id = module
                .declare_function(symbol, Linkage::Import, &signature)
                .map_err(|error| CodegenError::Backend {
                    message: error.to_string(),
                })?;
            helpers.insert(*op, id);
        }
        let objects = declare_object_helpers(&mut module)?;
        let stack_limit = declare_stack_limit(&mut module)?;
        let caches = declare_caches(&mut module)?;
        let backend = |error: cranelift_module::ModuleError| CodegenError::Backend {
            message: error.to_string(),
        };
        let direct = (
            module
                .declare_data(JIT_FUNCTION_TABLE_SYMBOL, Linkage::Import, false, false)
                .map_err(backend)?,
            module
                .declare_data(MULTI_REALM_SYMBOL, Linkage::Import, true, false)
                .map_err(backend)?,
        );

        Ok(Self {
            caches,
            sites: 0,
            direct,
            module,
            context: FunctionBuilderContext::new(),
            helpers,
            objects,
            keys: HashMap::new(),
            stack_limit,
            compiled: HashMap::new(),
            units: 0,
            track_calls: false,
        })
    }

    /// As [`Cranelift::set_call_tracking`], for code compiled at run time: on when the program was
    /// built tracking calls, so a run-time function's activations are seen as well (D-450).
    pub fn set_call_tracking(&mut self, on: bool) {
        self.track_calls = on;
    }

    /// Compiles a function and makes it callable.
    ///
    /// # Errors
    ///
    /// [`CodegenError`] naming what it refused.
    pub fn compile(&mut self, function: &Function) -> Result<Report, CodegenError> {
        let (id, report) = self.define(function, &symbol_name(function), 0)?;
        self.module
            .finalize_definitions()
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        self.compiled.insert(
            function.name.clone(),
            self.module.get_finalized_function(id),
        );
        Ok(report)
    }

    /// Compiles every function of one lowered program and makes them all callable (D-381).
    ///
    /// `function_base` is added to every `FunctionId` a closure in the unit names, so the runtime
    /// can tell the unit's functions from the program's and from every other unit's. The code is
    /// **never freed**: a closure over it can be held anywhere, for as long as the process runs.
    ///
    /// # Errors
    ///
    /// [`CodegenError`] naming what it refused. Nothing in the unit is callable then.
    pub fn compile_unit(
        &mut self,
        functions: &[Function],
        function_base: u32,
    ) -> Result<Vec<JitFunction>, CodegenError> {
        let unit = self.units;
        self.units += 1;
        let mut defined = Vec::with_capacity(functions.len());
        for function in functions {
            let symbol = format!("crisol_jit{unit}_{}", symbol_name(function));
            defined.push(self.define(function, &symbol, function_base)?);
        }
        self.module
            .finalize_definitions()
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        Ok(defined
            .into_iter()
            .map(|(id, report)| JitFunction {
                address: self.module.get_finalized_function(id),
                report,
            })
            .collect())
    }

    /// Lowers `function` into the module under `symbol`, without finalizing it.
    fn define(
        &mut self,
        function: &Function,
        symbol: &str,
        function_base: u32,
    ) -> Result<(cranelift_module::FuncId, Report), CodegenError> {
        let mut signature = self.module.make_signature();
        push_fixed_params(&mut signature, self.module.target_config().pointer_type());
        signature.returns.push(AbiParam::new(types::I64));

        let id = self
            .module
            .declare_function(symbol, Linkage::Hidden, &signature)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;

        let mut context = cranelift_codegen::Context::new();
        context.func.signature = signature;
        let frontend_config = self.module.target_config();
        let helpers: HashMap<BinaryOp, cranelift_codegen::ir::FuncRef> = self
            .helpers
            .iter()
            .map(|(op, id)| {
                (
                    *op,
                    self.module.declare_func_in_func(*id, &mut context.func),
                )
            })
            .collect();
        intern_keys(&mut self.module, &mut self.keys, function)?;
        let interned: Vec<(String, cranelift_module::DataId)> = keys_of(function)
            .into_iter()
            .map(|text| {
                let id = self.keys[&text];
                (text, id)
            })
            .collect();
        let keys: HashMap<String, cranelift_codegen::ir::GlobalValue> = interned
            .into_iter()
            .map(|(text, id)| {
                (
                    text,
                    self.module.declare_data_in_func(id, &mut context.func),
                )
            })
            .collect();
        let stack_limit = (
            self.module
                .declare_data_in_func(self.stack_limit.0, &mut context.func),
            self.module
                .declare_data_in_func(self.stack_limit.1, &mut context.func),
        );
        let caches = caches_in_func(
            &mut self.module,
            self.caches,
            function,
            &mut self.sites,
            &mut context.func,
        )?;
        let objects = ObjectHelpers {
            create: self
                .module
                .declare_func_in_func(self.objects.create, &mut context.func),
            store: self
                .module
                .declare_func_in_func(self.objects.store, &mut context.func),
            define_accessor: self
                .module
                .declare_func_in_func(self.objects.define_accessor, &mut context.func),
            computed_define_accessor: self
                .module
                .declare_func_in_func(self.objects.computed_define_accessor, &mut context.func),
            load: self
                .module
                .declare_func_in_func(self.objects.load, &mut context.func),
            capture: self
                .module
                .declare_func_in_func(self.objects.capture, &mut context.func),
            create_closure: self
                .module
                .declare_func_in_func(self.objects.create_closure, &mut context.func),
            set_capture: self
                .module
                .declare_func_in_func(self.objects.set_capture, &mut context.func),
            code: self
                .module
                .declare_func_in_func(self.objects.code, &mut context.func),
            construct_this: self
                .module
                .declare_func_in_func(self.objects.construct_this, &mut context.func),
            construct_code: self
                .module
                .declare_func_in_func(self.objects.construct_code, &mut context.func),
            construct_result: self
                .module
                .declare_func_in_func(self.objects.construct_result, &mut context.func),
            create_array: self
                .module
                .declare_func_in_func(self.objects.create_array, &mut context.func),
            computed_load: self
                .module
                .declare_func_in_func(self.objects.computed_load, &mut context.func),
            computed_store: self
                .module
                .declare_func_in_func(self.objects.computed_store, &mut context.func),
            strict_equal: self
                .module
                .declare_func_in_func(self.objects.strict_equal, &mut context.func),
            throw: self
                .module
                .declare_func_in_func(self.objects.throw, &mut context.func),
            pending: self
                .module
                .declare_func_in_func(self.objects.pending, &mut context.func),
            create_string: self
                .module
                .declare_func_in_func(self.objects.create_string, &mut context.func),
            create_bigint: self
                .module
                .declare_func_in_func(self.objects.create_bigint, &mut context.func),
            truthy: self
                .module
                .declare_func_in_func(self.objects.truthy, &mut context.func),
            global_load: self
                .module
                .declare_func_in_func(self.objects.global_load, &mut context.func),
            delete: self
                .module
                .declare_func_in_func(self.objects.delete, &mut context.func),
            set_prototype: self
                .module
                .declare_func_in_func(self.objects.set_prototype, &mut context.func),
            name_closure: self
                .module
                .declare_func_in_func(self.objects.name_closure, &mut context.func),
            name_computed: self
                .module
                .declare_func_in_func(self.objects.name_computed, &mut context.func),
            make_generator: self
                .module
                .declare_func_in_func(self.objects.make_generator, &mut context.func),
            enumerate: self
                .module
                .declare_func_in_func(self.objects.enumerate, &mut context.func),
            iterate: self
                .module
                .declare_func_in_func(self.objects.iterate, &mut context.func),
            iterate_open: self
                .module
                .declare_func_in_func(self.objects.iterate_open, &mut context.func),
            function_kind: self
                .module
                .declare_func_in_func(self.objects.function_kind, &mut context.func),
            iterate_step: self
                .module
                .declare_func_in_func(self.objects.iterate_step, &mut context.func),
            iterate_close: self
                .module
                .declare_func_in_func(self.objects.iterate_close, &mut context.func),
            create_regexp: self
                .module
                .declare_func_in_func(self.objects.create_regexp, &mut context.func),
            array_extend: self
                .module
                .declare_func_in_func(self.objects.array_extend, &mut context.func),
            object_spread: self
                .module
                .declare_func_in_func(self.objects.object_spread, &mut context.func),
            object_rest: self
                .module
                .declare_func_in_func(self.objects.object_rest, &mut context.func),
            apply: self
                .module
                .declare_func_in_func(self.objects.apply, &mut context.func),
            apply_new_target: self
                .module
                .declare_func_in_func(self.objects.apply_new_target, &mut context.func),
            sloppy_this: self
                .module
                .declare_func_in_func(self.objects.sloppy_this, &mut context.func),
            super_result: self
                .module
                .declare_func_in_func(self.objects.super_result, &mut context.func),
            hide_members: self
                .module
                .declare_func_in_func(self.objects.hide_members, &mut context.func),
            property_define: self
                .module
                .declare_func_in_func(self.objects.property_define, &mut context.func),
            precompiled_dynamic: self
                .module
                .declare_func_in_func(self.objects.precompiled_dynamic, &mut context.func),
            array_initialize: self
                .module
                .declare_func_in_func(self.objects.array_initialize, &mut context.func),
            create_constant_array: self
                .module
                .declare_func_in_func(self.objects.create_constant_array, &mut context.func),
            computed_define: self
                .module
                .declare_func_in_func(self.objects.computed_define, &mut context.func),
            private_set: self
                .module
                .declare_func_in_func(self.objects.private_set, &mut context.func),
            private_add: self
                .module
                .declare_func_in_func(self.objects.private_add, &mut context.func),
            super_load: self
                .module
                .declare_func_in_func(self.objects.super_load, &mut context.func),
            super_store: self
                .module
                .declare_func_in_func(self.objects.super_store, &mut context.func),
            super_store_strict: self
                .module
                .declare_func_in_func(self.objects.super_store_strict, &mut context.func),
            create_arguments: self
                .module
                .declare_func_in_func(self.objects.create_arguments, &mut context.func),
            param_get: self
                .module
                .declare_func_in_func(self.objects.param_get, &mut context.func),
            param_set: self
                .module
                .declare_func_in_func(self.objects.param_set, &mut context.func),
            rest_from: self
                .module
                .declare_func_in_func(self.objects.rest_from, &mut context.func),
            call_enter: self
                .module
                .declare_func_in_func(self.objects.call_enter, &mut context.func),
            call_leave: self
                .module
                .declare_func_in_func(self.objects.call_leave, &mut context.func),
            global_load_optional: self
                .module
                .declare_func_in_func(self.objects.global_load_optional, &mut context.func),
            relational: self
                .module
                .declare_func_in_func(self.objects.relational, &mut context.func),
            store_strict: self
                .module
                .declare_func_in_func(self.objects.store_strict, &mut context.func),
            computed_store_strict: self
                .module
                .declare_func_in_func(self.objects.computed_store_strict, &mut context.func),
            delete_strict: self
                .module
                .declare_func_in_func(self.objects.delete_strict, &mut context.func),
            global_store_strict: self
                .module
                .declare_func_in_func(self.objects.global_store_strict, &mut context.func),
            global_store_resolved: self
                .module
                .declare_func_in_func(self.objects.global_store_resolved, &mut context.func),
            global_store: self
                .module
                .declare_func_in_func(self.objects.global_store, &mut context.func),
            bind_global_var: self
                .module
                .declare_func_in_func(self.objects.bind_global_var, &mut context.func),
            bind_global_function: self
                .module
                .declare_func_in_func(self.objects.bind_global_function, &mut context.func),
            with_has: self
                .module
                .declare_func_in_func(self.objects.with_has, &mut context.func),
            stack_overflow: self
                .module
                .declare_func_in_func(self.objects.stack_overflow, &mut context.func),
            unary: self
                .objects
                .unary
                .iter()
                .map(|(op, id)| {
                    (
                        *op,
                        self.module.declare_func_in_func(*id, &mut context.func),
                    )
                })
                .collect(),
        };
        let pointer = frontend_config.pointer_type();
        // Every indirect call goes through this one signature. That it is the *same* signature
        // every compiled function is defined with is the whole point of the convention — the
        // two are built by `push_fixed_params` so they cannot drift apart.
        let mut uniform = self.module.make_signature();
        push_fixed_params(&mut uniform, pointer);
        uniform.returns.push(AbiParam::new(types::I64));
        let uniform = context.func.import_signature(uniform);
        let direct = Some((
            self.module
                .declare_data_in_func(self.direct.0, &mut context.func),
            self.module
                .declare_data_in_func(self.direct.1, &mut context.func),
            JIT_FUNCTION_BASE,
        ));
        let builder = FunctionBuilder::new(&mut context.func, &mut self.context);
        let mut lowering = Lowering {
            builder,
            slots: HashMap::new(),
            values: HashMap::new(),
            closure: None,
            types: HashMap::new(),
            holes: std::collections::HashSet::new(),
            blocks: HashMap::new(),
            helpers,
            objects,
            keys,
            stack_limit,
            caches,
            // Run-time code resolves imports by name in this process; it makes the uniform call.
            collections: None,
            strings: None,
            concat: concat::ConcatPlan::default(),
            concat_parts: None,
            literals: None,
            direct,
            pointer,
            uniform,
            function_base,
            track_calls: self.track_calls,
            facts: None,
            unboxed: HashMap::new(),
            reference_slots: std::collections::HashSet::new(),
            direct_entries: HashMap::new(),
            special: None,
        };
        lowering.lower(function)?;
        lowering.builder.finalize(frontend_config);
        warm_large_layout(&mut context.func);

        let stack_map_entries: usize = context
            .func
            .layout
            .blocks()
            .flat_map(|block| context.func.layout.block_insts(block))
            .filter_map(|inst| context.func.dfg.user_stack_map_entries(inst))
            .map(<[_]>::len)
            .sum();

        self.module
            .define_function(id, &mut context)
            .map_err(|error| CodegenError::Backend {
                message: error.to_string(),
            })?;
        let safepoints = read_safepoints(&context);
        Ok((
            id,
            Report {
                safepoints,
                stack_map_entries,
            },
        ))
    }

    /// The address of a compiled function, if it was compiled.
    #[must_use]
    pub fn address(&self, name: &str) -> Option<*const u8> {
        self.compiled.get(name).copied()
    }
}

/// A function with more Cranelift instructions than this is laid out with no block cold (D-481).
///
/// Cold blocks are emitted after the whole function, so every branch to one stays an unresolved
/// fixup until the end. Cranelift's island check assumes each pending fixup may need a 20-byte
/// veneer; once a function nears the ±32 KiB reach of AArch64's `tbz`/`tbnz`, that estimate
/// passes the nearest deadline after every instruction, and it emits an island — with a jump
/// around it — after each one, which also stops it folding branches. On `bench/js/objects.js`
/// the top level crossed that size once calls were inlined into it and ran 12% more cycles on
/// fewer instructions; laid out in order it ran 6% fewer cycles than before inlining. Below this
/// size moving slow paths out of line is what pays, so it stays.
const COLD_LAYOUT_MAX_INSTRUCTIONS: usize = 7_500;

/// Clears every cold mark when `func` is larger than [`COLD_LAYOUT_MAX_INSTRUCTIONS`]: the layout
/// is rebuilt in the same order, since Cranelift can set the mark but not clear it.
fn warm_large_layout(func: &mut cranelift_codegen::ir::Function) {
    if func.dfg.num_insts() <= COLD_LAYOUT_MAX_INSTRUCTIONS {
        return;
    }
    let old = std::mem::replace(&mut func.layout, cranelift_codegen::ir::Layout::new());
    for block in old.blocks() {
        func.layout.append_block(block);
        for inst in old.block_insts(block) {
            func.layout.append_inst(inst, block);
        }
    }
}

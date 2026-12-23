//! Compiling IR to object code.
//!
//! The assertions are about **what the backend refuses** as much as what it emits. A code
//! generator that guessed at an operation it had not implemented would produce machine code that
//! runs and is wrong — and that cannot be distinguished from correct code by testing the
//! compiler, only by running the program and noticing the answer.

use crisol_codegen::{Backend, CodegenError, Cranelift};
use crisol_ir::{
    BinaryOp, BlockId, CompareOp, Constant, Function, Instruction, Op, Safepoint, Terminator, Type,
    ValueId,
};

/// The host, so the tests exercise a real ISA rather than a cross-target stub.
fn host() -> Cranelift {
    Cranelift::new(current_platform_triple()).expect("the host is a supported target")
}

fn current_platform_triple() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else {
        "x86_64-unknown-linux-gnu"
    }
}

fn number(result: ValueId, value: f64) -> Instruction {
    Instruction {
        result: Some(result),
        ty: Type::Number,
        op: Op::Const(Constant::Number(value)),
        safepoint: None,
    }
}

/// `kept = <parameter 0>` — a value of unknown type, which may be a reference, so a safepoint it
/// is live across has to record it. A number would not be (D-475).
fn parameter(function: &mut Function, result: ValueId) -> Instruction {
    function.parameters = vec![0];
    Instruction {
        result: Some(result),
        ty: Type::Unknown,
        op: Op::Load { slot: 0 },
        safepoint: None,
    }
}

/// `function f() { return <value>; }`
fn returns_constant(value: f64) -> Function {
    let mut function = Function::new("returns_constant");
    let id = function.value();
    let entry = function.get_mut(BlockId::ENTRY).expect("entry");
    entry.instructions = vec![number(id, value)];
    entry.terminator = Terminator::Return(Some(id));
    function
}

/// Two constants combined with `op`.
fn arithmetic(op: BinaryOp) -> Function {
    let mut function = Function::new("arithmetic");
    let left = function.value();
    let right = function.value();
    let result = function.value();
    let numeric = op.is_always_numeric();
    let entry = function.get_mut(BlockId::ENTRY).expect("entry");
    entry.instructions = vec![
        number(left, 6.0),
        number(right, 3.0),
        Instruction {
            result: Some(result),
            ty: if numeric { Type::Number } else { Type::Unknown },
            op: Op::Binary { op, left, right },
            // Every binary operator can collect: ToPrimitive calls user code and BigInt arithmetic
            // allocates (D-79).
            safepoint: Some(Safepoint::default()),
        },
    ];
    entry.terminator = Terminator::Return(Some(result));
    function
}

// ---- what it emits -----------------------------------------------------------------------

#[test]
fn a_function_returning_a_constant_compiles() {
    let mut backend = host();
    let _ = backend.compile(&returns_constant(42.0)).expect("compiles");
    let object = backend.finish().expect("emits");
    assert!(
        object.len() > 64,
        "an object file of {} bytes",
        object.len()
    );
}

#[test]
fn the_always_numeric_operators_become_native_instructions() {
    for op in [BinaryOp::Subtract, BinaryOp::Multiply, BinaryOp::Divide] {
        let mut backend = host();
        let _ = backend
            .compile(&arithmetic(op))
            .unwrap_or_else(|error| panic!("{} should compile: {error}", op.symbol()));
        assert!(backend.finish().expect("emits").len() > 64);
    }
}

#[test]
fn addition_becomes_a_call_and_not_a_float_add() {
    // D-79 arriving in the machine code. `+` may concatenate, so the IR types it `Unknown`,
    // and an `Unknown` cannot be a float add — the operands might be strings. A call to the
    // runtime is the correct lowering, not a fallback.
    //
    // Asserted by looking for the imported symbol in the object file: if this were lowered to
    // an `fadd` there would be no relocation to find.
    let mut backend = host();
    backend
        .compile(&arithmetic(BinaryOp::Add))
        .expect("compiles");
    let object = backend.finish().expect("emits");
    let bytes = object.as_slice();
    let needle = b"crisol_add";
    assert!(
        bytes.windows(needle.len()).any(|window| window == needle),
        "the object file should reference the runtime helper"
    );
}

#[test]
fn control_flow_compiles() {
    // A comparison, a branch, and two returns — the shape every `if` lowers to.
    let mut function = Function::new("branching");
    let left = function.value();
    let right = function.value();
    let condition = function.value();

    let yes = function.block(crisol_ir::Block {
        params: Vec::new(),
        instructions: Vec::new(),
        terminator: Terminator::Return(Some(left)),
    });
    let no = function.block(crisol_ir::Block {
        params: Vec::new(),
        instructions: Vec::new(),
        terminator: Terminator::Return(Some(right)),
    });

    let entry = function.get_mut(BlockId::ENTRY).expect("entry");
    entry.instructions = vec![
        number(left, 1.0),
        number(right, 2.0),
        Instruction {
            result: Some(condition),
            ty: Type::Bool,
            op: Op::Compare {
                op: CompareOp::Less,
                left,
                right,
            },
            safepoint: Some(Safepoint::default()),
        },
    ];
    entry.terminator = Terminator::Branch {
        condition,
        then_block: yes,
        then_args: Vec::new(),
        else_block: no,
        else_args: Vec::new(),
    };

    assert_eq!(crisol_ir::verify(&function), Ok(()), "{function}");
    let mut backend = host();
    let _ = backend.compile(&function).expect("compiles");
    assert!(backend.finish().expect("emits").len() > 64);
}

#[test]
fn slots_become_variables() {
    // Cranelift's variables do the `mem2reg` this IR has not done yet (D-59), which is why
    // slot-based IR can be lowered directly instead of needing SSA construction first.
    let mut function = Function::new("slots");
    let value = function.value();
    let loaded = function.value();
    let entry = function.get_mut(BlockId::ENTRY).expect("entry");
    entry.instructions = vec![
        number(value, 7.0),
        Instruction {
            result: None,
            ty: Type::Undefined,
            op: Op::Store { slot: 0, value },
            safepoint: None,
        },
        Instruction {
            result: Some(loaded),
            ty: Type::Number,
            op: Op::Load { slot: 0 },
            safepoint: None,
        },
    ];
    entry.terminator = Terminator::Return(Some(loaded));

    let mut backend = host();
    let _ = backend.compile(&function).expect("compiles");
    assert!(backend.finish().expect("emits").len() > 64);
}

// ---- what it refuses ---------------------------------------------------------------------

#[test]
fn strict_equality_on_numbers_is_float_equality() {
    // On numbers `===` is exactly `f64` equality: `NaN === NaN` is false and `fcmp eq` on NaN
    // is false; `+0 === -0` is true and `fcmp eq` on the two zeroes is true. The IR's type
    // lattice is what makes that reachable — the first version of this backend refused `===`
    // outright, which was over-cautious for the case the lattice had already proved.
    let mut function = Function::new("eq");
    let left = function.value();
    let right = function.value();
    let result = function.value();
    let entry = function.get_mut(BlockId::ENTRY).expect("entry");
    entry.instructions = vec![
        number(left, 1.0),
        number(right, 1.0),
        Instruction {
            result: Some(result),
            ty: Type::Bool,
            op: Op::Compare {
                op: CompareOp::StrictEqual,
                left,
                right,
            },
            safepoint: Some(Safepoint::default()),
        },
    ];
    entry.terminator = Terminator::Return(Some(result));

    let mut backend = host();
    let _ = backend.compile(&function).expect("compiles");
    assert!(backend.finish().expect("emits").len() > 64);
}

#[test]
fn strict_equality_on_unknown_values_becomes_a_call() {
    // On boxed values of unknown type a bit comparison gets `NaN` and `±0` wrong, which is
    // D-53's whole subject. The lattice has proved nothing here, so this is a call to the
    // runtime rather than an instruction — it used to be refused outright, and `switch` needs
    // it, since every case comparison is exactly this.
    let mut function = Function::new("eq_unknown");
    let left = function.value();
    let right = function.value();
    let result = function.value();
    let entry = function.get_mut(BlockId::ENTRY).expect("entry");
    entry.instructions = vec![
        Instruction {
            result: Some(left),
            ty: Type::Unknown,
            op: Op::Load { slot: 0 },
            safepoint: None,
        },
        Instruction {
            result: Some(right),
            ty: Type::Unknown,
            op: Op::Load { slot: 1 },
            safepoint: None,
        },
        Instruction {
            result: Some(result),
            ty: Type::Bool,
            op: Op::Compare {
                op: CompareOp::StrictEqual,
                left,
                right,
            },
            safepoint: Some(Safepoint::default()),
        },
    ];
    entry.terminator = Terminator::Return(Some(result));

    let mut backend = host();
    let _ = backend.compile(&function).expect("compiles");
    let object = backend.finish().expect("emits");
    let needle = b"crisol_strict_equal";
    assert!(
        object.windows(needle.len()).any(|window| window == needle),
        "it must reach the runtime rather than compare bits"
    );
}

#[test]
fn the_operators_without_a_native_instruction_become_calls() {
    // `%` and `**` are libm calls. The bitwise family needs `ToInt32`, which wraps **modulo
    // 2^32** — Cranelift's float-to-int conversion saturates, so `1e10 | 0` would come out
    // clamped rather than wrapped. A wrong number, not a slow one.
    for (op, symbol) in [
        (BinaryOp::Remainder, "crisol_remainder"),
        (BinaryOp::Exponent, "crisol_exponent"),
        (BinaryOp::BitAnd, "crisol_bit_and"),
        (BinaryOp::BitOr, "crisol_bit_or"),
        (BinaryOp::BitXor, "crisol_bit_xor"),
        (BinaryOp::ShiftLeft, "crisol_shift_left"),
        (BinaryOp::ShiftRight, "crisol_shift_right"),
        (BinaryOp::UnsignedShiftRight, "crisol_unsigned_shift_right"),
    ] {
        let mut backend = host();
        let _ = backend
            .compile(&arithmetic(op))
            .unwrap_or_else(|error| panic!("{} should compile: {error}", op.symbol()));
        let object = backend.finish().expect("emits");
        let needle = symbol.as_bytes();
        assert!(
            object.windows(needle.len()).any(|window| window == needle),
            "{} should reference {symbol}",
            op.symbol()
        );
    }
}

#[test]
fn a_safepoint_produces_stack_map_entries() {
    // §M13's deliverable is "stack map emission at safepoints", and a test that only checks
    // the function compiled verifies nothing about emission. §M11 made safepoints carry an
    // explicit live set precisely so this step had something to hand over.
    let mut function = Function::new("with_safepoint");
    let kept = function.value();
    let allocated = function.value();
    let after = function.value();
    let load = parameter(&mut function, kept);
    let entry = function.get_mut(BlockId::ENTRY).expect("entry");
    entry.instructions = vec![
        load,
        Instruction {
            result: Some(allocated),
            ty: Type::Unknown,
            op: Op::Binary {
                op: BinaryOp::Remainder,
                left: kept,
                right: kept,
            },
            safepoint: Some(Safepoint { live: vec![kept] }),
        },
        // **`kept` has to be used *after* the call**, or it is not live across it and
        // Cranelift is right to record nothing. An earlier version of this test returned the
        // call's own result and asserted one entry: the count was 0, and the test was wrong
        // rather than the backend.
        Instruction {
            result: Some(after),
            ty: Type::Number,
            op: Op::Binary {
                op: BinaryOp::Multiply,
                left: kept,
                right: allocated,
            },
            safepoint: None,
        },
    ];
    entry.terminator = Terminator::Return(Some(after));

    let mut backend = host();
    let report = backend.compile(&function).expect("compiles");
    assert!(
        report.stack_map_entries >= 1,
        "a value live across the safepoint should be declared, got {}",
        report.stack_map_entries
    );
}

#[test]
fn a_function_without_safepoints_declares_none() {
    // The other direction: a count that was always non-zero would prove nothing.
    let mut backend = host();
    let report = backend.compile(&returns_constant(1.0)).expect("compiles");
    assert_eq!(report.stack_map_entries, 0);
}

#[test]
fn every_symbol_the_backend_emits_is_one_the_runtime_defines() {
    // The backend declares imports by name and `crisol-abi` defines them by name, and
    // **nothing connects the two until link time**. A typo on either side is silent through
    // every test in this file — the object file still builds, with an undefined symbol in it —
    // and fails only when someone tries to produce a binary.
    for symbol in crisol_codegen::helper_symbols() {
        assert!(
            crisol_abi::SYMBOLS.contains(&symbol),
            "the backend emits {symbol}, which the runtime does not define"
        );
    }
}

#[test]
fn an_unknown_target_is_refused() {
    let error = Cranelift::new("not-a-real-triple").expect_err("refused");
    assert!(
        matches!(error, CodegenError::UnknownTarget { .. }),
        "{error:?}"
    );
}

#[test]
fn every_listed_target_can_be_constructed() {
    // §M13 names four. A backend that could only build for the host would pass every test here
    // and fail the acceptance, which is explicitly about all four.
    for triple in [
        "aarch64-apple-darwin",
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "x86_64-pc-windows-msvc",
    ] {
        assert!(
            Cranelift::new(triple).is_ok(),
            "{triple} should be constructible"
        );
    }
}
#[test]
fn a_safepoint_reports_where_live_values_sit() {
    // The table a precise collector needs: not "how many" but "at code offset X, live values
    // are at frame offsets Y". Cranelift spills every live value to the frame before a
    // safepoint, so stack slots are the whole story here.
    use crisol_ir::*;
    let mut function = Function::new("mapped");
    let kept = function.value();
    let called = function.value();
    let after = function.value();
    let load = parameter(&mut function, kept);
    let entry = function.get_mut(BlockId::ENTRY).expect("entry");
    entry.instructions = vec![
        load,
        Instruction {
            result: Some(called),
            ty: Type::Unknown,
            op: Op::Binary {
                op: BinaryOp::Remainder,
                left: kept,
                right: kept,
            },
            safepoint: Some(Safepoint { live: vec![kept] }),
        },
        Instruction {
            result: Some(after),
            ty: Type::Number,
            op: Op::Binary {
                op: BinaryOp::Multiply,
                left: kept,
                right: called,
            },
            safepoint: None,
        },
    ];
    entry.terminator = Terminator::Return(Some(after));

    let mut backend = Cranelift::new("aarch64-apple-darwin").expect("target");
    let report = backend.compile(&function).expect("compiles");
    assert_eq!(report.safepoints.len(), 1, "one call, one safepoint");
    let map = &report.safepoints[0];
    assert!(
        !map.live_offsets.is_empty(),
        "the live value needs a frame offset"
    );
    assert!(map.span > 0, "and a frame to be in");
}

#[test]
fn the_object_carries_a_stack_map_table() {
    // The table a compiled program's collector reads. It is emitted as a data symbol with a
    // relocation per row, because nothing here knows where the code will land — the same job
    // Go's linker does for `pclntab`.
    let mut function = Function::new("mapped");
    let kept = function.value();
    let called = function.value();
    let after = function.value();
    let load = parameter(&mut function, kept);
    let entry = function.get_mut(BlockId::ENTRY).expect("entry");
    entry.instructions = vec![
        load,
        Instruction {
            result: Some(called),
            ty: Type::Unknown,
            op: Op::Binary {
                op: BinaryOp::Remainder,
                left: kept,
                right: kept,
            },
            safepoint: Some(Safepoint { live: vec![kept] }),
        },
        Instruction {
            result: Some(after),
            ty: Type::Number,
            op: Op::Binary {
                op: BinaryOp::Multiply,
                left: kept,
                right: called,
            },
            safepoint: None,
        },
    ];
    entry.terminator = Terminator::Return(Some(after));

    let mut backend = host();
    let report = backend.compile(&function).expect("compiles");
    assert!(
        !report.safepoints.is_empty(),
        "the function has a safepoint"
    );

    let object = backend.finish().expect("emits");
    let needle = crisol_codegen::STACK_MAP_SYMBOL.as_bytes();
    assert!(
        object.windows(needle.len()).any(|window| window == needle),
        "the object should export {}",
        crisol_codegen::STACK_MAP_SYMBOL
    );
}

#[test]
fn a_program_with_no_safepoints_still_emits_a_table() {
    // An empty table rather than a missing symbol: the runtime looks the symbol up
    // unconditionally, and "absent" and "empty" would need different handling for no reason.
    let mut backend = host();
    let _ = backend.compile(&returns_constant(1.0)).expect("compiles");
    let object = backend.finish().expect("emits");
    let needle = crisol_codegen::STACK_MAP_SYMBOL.as_bytes();
    assert!(object.windows(needle.len()).any(|window| window == needle));
}

/// Every runtime function generated code can call is in `runtime_symbols()`, the list a JIT's
/// address table is checked against (D-381). A helper declared but left off it was not caught by
/// that check, and the first run-time code with a rest parameter panicked inside the JIT with
/// "can't resolve symbol crisol_rest_from".
#[test]
fn every_declared_runtime_symbol_is_listed() {
    let source = include_str!("../src/lib.rs");
    let listed = crisol_codegen::runtime_symbols();
    // Tables the program object defines itself, not functions anything is handed an address for.
    let data = [
        "crisol_functions",
        "crisol_stack_maps",
        "crisol_function_sources",
    ];
    let mut missing: Vec<&str> = Vec::new();
    for (at, _) in source.match_indices("\"crisol_") {
        let name = &source[at + 1..];
        let Some(end) = name.find('"') else { continue };
        let name = &name[..end];
        let plain = name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
        if plain && !data.contains(&name) && !listed.contains(&name) && !missing.contains(&name) {
            missing.push(name);
        }
    }
    assert!(
        missing.is_empty(),
        "declared but not in runtime_symbols(): {missing:?}"
    );
}

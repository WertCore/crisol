//! The typer (D-475) on real lowered programs: which slots it puts in registers, which values it
//! types, which exception checks it removes — and, as much, which it must leave alone.

use crisol_ir::{Function, Op, Terminator, Type, UnaryOp};
use crisol_opt::{Facts, SlotRepr, optimize};

/// The program's top-level function, typed.
fn typed(source: &str) -> (Function, Facts) {
    let lowered = crisol_frontend::lower_program("test", source).expect("parses");
    let mut function = lowered.functions[0].clone();
    let facts = optimize(&mut function);
    crisol_ir::verify(&function).expect("still well formed");
    (function, facts)
}

/// The representation of the slot the first `store` of a constant `marker` writes.
fn repr_of_slot_stored_with(function: &Function, facts: &Facts, marker: f64) -> SlotRepr {
    let mut constants = std::collections::HashMap::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            if let (Some(result), Op::Const(crisol_ir::Constant::Number(n))) =
                (instruction.result, &instruction.op)
            {
                constants.insert(result, *n);
            }
            if let Op::Store { slot, value } = instruction.op
                && constants.get(&value) == Some(&marker)
            {
                return facts.slot(slot);
            }
        }
    }
    panic!("no store of {marker}");
}

fn exception_checks(function: &Function) -> usize {
    function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter(|instruction| {
            matches!(
                instruction.op,
                Op::Unary {
                    op: UnaryOp::IsException,
                    ..
                }
            )
        })
        .count()
}

#[test]
fn a_bounded_counter_and_a_bitwise_accumulator_are_int32() {
    let (function, facts) = typed("let s = 11; for (let i = 7; i < 100; i++) { s = (s + i) | 0; }");
    assert_eq!(
        repr_of_slot_stored_with(&function, &facts, 7.0),
        SlotRepr::Int32
    );
    assert_eq!(
        repr_of_slot_stored_with(&function, &facts, 11.0),
        SlotRepr::Int32
    );
    // Every check in the loop is gone: `<`, `+`, `|` and `++` on int32s cannot throw.
    assert_eq!(exception_checks(&function), 0);
}

#[test]
fn an_unbounded_counter_is_a_double() {
    let (function, facts) = typed("let n = 3; while (true) { n++; if (n > 1e300) break; }");
    assert_eq!(
        repr_of_slot_stored_with(&function, &facts, 3.0),
        SlotRepr::Float
    );
}

#[test]
fn a_float_accumulator_is_a_double_and_a_string_one_is_boxed() {
    let (function, facts) =
        typed("let f = 0.5; let t = 'a'; for (let k = 0; k < 9; k++) { f = f * 1.5; t = t + k; }");
    assert_eq!(
        repr_of_slot_stored_with(&function, &facts, 0.5),
        SlotRepr::Float
    );
    assert!(
        function
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .any(|instruction| matches!(
                instruction.op,
                Op::Binary {
                    op: crisol_ir::BinaryOp::Add,
                    ..
                }
            ) && instruction.ty == Type::String),
        "a string plus a number is a string"
    );
}

#[test]
fn a_slot_that_ever_holds_a_non_number_stays_boxed() {
    let (function, facts) = typed("let v = 5; if (Math.random() > 2) v = 'x'; v = v + 1;");
    assert_eq!(
        repr_of_slot_stored_with(&function, &facts, 5.0),
        SlotRepr::Boxed
    );
}

#[test]
fn negative_zero_keeps_a_slot_off_int32() {
    let (function, facts) = typed("let z = 4; for (let i = 0; i < 3; i++) { z = i * -1; }");
    // `0 * -1` is `-0`, which an int32 register cannot hold.
    assert_eq!(
        repr_of_slot_stored_with(&function, &facts, 4.0),
        SlotRepr::Float
    );
}

#[test]
fn checks_on_untyped_operands_stay() {
    let lowered = crisol_frontend::lower_program("test", "function f(a, b) { return a - b; }")
        .expect("parses");
    let mut inner = lowered.functions[1].clone();
    let before = exception_checks(&inner);
    let _ = optimize(&mut inner);
    // `a - b` on parameters may call `valueOf`, which may throw.
    assert_eq!(exception_checks(&inner), before);
    assert!(before > 0);
}

#[test]
fn a_folded_check_becomes_a_jump() {
    let (function, _) = typed("let x = 1; x = x + 2;");
    let branches_on_constants = function.blocks.iter().filter(|block| {
        matches!(block.terminator, Terminator::Branch { condition, .. }
            if function.blocks.iter().flat_map(|b| &b.instructions).any(|i| i.result == Some(condition)
                && matches!(i.op, Op::Const(_))))
    });
    assert_eq!(branches_on_constants.count(), 0);
}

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

/// A value whose fact grows on a later visit of its block must reach every block that uses it,
/// even one whose entry state does not change (the lead's review of D-475): here `sum` feeds a
/// block whose state is identical on every visit, and the loop later passes a string around.
///
/// ```text
/// bb0:            v0 = 0;          jump bb1(v0)
/// bb1(p):         v1 = p + p;      v2 = true;  branch v2 -> bb3, bb2
/// bb2:            v3 = v1 + v1;    return v3
/// bb3:            v4 = "s";        jump bb1(v4)
/// ```
#[test]
fn a_grown_fact_reaches_every_use_d475() {
    use crisol_ir::{BinaryOp, Block, BlockId, Constant, Instruction, Safepoint};
    let mut function = Function::new("grown");
    let (v0, p, v1, v2, v3, v4) = (
        function.value(),
        function.value(),
        function.value(),
        function.value(),
        function.value(),
        function.value(),
    );
    let constant = |result, constant, ty| Instruction {
        result: Some(result),
        ty,
        op: Op::Const(constant),
        safepoint: None,
    };
    let add = |result, left, right| Instruction {
        result: Some(result),
        ty: Type::Unknown,
        op: Op::Binary {
            op: BinaryOp::Add,
            left,
            right,
        },
        safepoint: Some(Safepoint::default()),
    };
    let b1 = function.block(Block {
        params: vec![(p, Type::Unknown)],
        instructions: vec![
            add(v1, p, p),
            constant(v2, Constant::Bool(true), Type::Bool),
        ],
        terminator: Terminator::Return(None),
    });
    let b2 = function.block(Block {
        params: Vec::new(),
        instructions: vec![add(v3, v1, v1)],
        terminator: Terminator::Return(Some(v3)),
    });
    let b3 = function.block(Block {
        params: Vec::new(),
        instructions: vec![constant(v4, Constant::String("s".into()), Type::String)],
        terminator: Terminator::Jump {
            target: b1,
            args: vec![v4],
        },
    });
    function.get_mut(b1).expect("bb1").terminator = Terminator::Branch {
        condition: v2,
        then_block: b3,
        then_args: Vec::new(),
        else_block: b2,
        else_args: Vec::new(),
    };
    let entry = function.get_mut(BlockId::ENTRY).expect("entry");
    entry.instructions = vec![constant(v0, Constant::Number(0.0), Type::Number)];
    entry.terminator = Terminator::Jump {
        target: b1,
        args: vec![v0],
    };

    let facts = optimize(&mut function);
    for value in [p, v1, v3] {
        let fact = facts.fact(value).expect("reached");
        assert!(
            !fact.is_number(),
            "{value:?} can hold a string, but is typed {fact:?}"
        );
    }
}

/// A loop whose test is `k < 100 && other` keeps `k` an int32 (D-487): the edge on which
/// `k < 100` failed goes straight out of the loop instead of through the block that re-reads the
/// `&&`'s temporary, so the body sees only edges where the comparison held.
#[test]
fn a_counter_tested_under_and_is_int32() {
    let (function, facts) = typed(
        "let zr = 0.5; let k = 17; \
         while (k < 100 && zr * zr < 4.0) { zr = zr * 1.01; k++; }",
    );
    assert_eq!(
        repr_of_slot_stored_with(&function, &facts, 17.0),
        SlotRepr::Int32
    );
    // `||` and a chain of three threads the same way.
    let (function, facts) = typed(
        "let a = 0.5; let k = 19; \
         while (k < 50 && (a < 9 || a > 20) && a !== 3) { a = a + 0.25; k++; }",
    );
    assert_eq!(
        repr_of_slot_stored_with(&function, &facts, 19.0),
        SlotRepr::Int32
    );
}

/// Threading keeps what a short-circuit's value is when the program reads it, not only branches
/// on it: the temporary is still stored on every path.
#[test]
fn a_short_circuit_value_read_as_a_value_is_not_threaded_away() {
    let (function, _) = typed(
        "let k = 0; let seen = 0; \
         for (let i = 0; i < 10; i++) { const v = i < 5 && i; seen = seen + (v ? 1 : 0); k++; }",
    );
    crisol_ir::verify(&function).expect("well formed");
}

fn count_ops(function: &Function, matches: impl Fn(&Op) -> bool) -> usize {
    function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter(|instruction| matches(&instruction.op))
        .count()
}

/// A `Math` call in a loop gets a guard and a typed copy of what follows it (D-487): the inline
/// `imul` is an int32, so the `+` and `|` after it have no exception checks left in the copy,
/// while the call stays, unchanged, on the other side.
#[test]
fn a_math_call_in_a_loop_gets_a_typed_copy() {
    let (function, facts) =
        typed("let x = 1; for (let i = 0; i < 9; i++) { x = (Math.imul(x, 7) + i) | 0; }");
    assert_eq!(
        count_ops(&function, |op| matches!(op, Op::IntrinsicGuard { .. })),
        1
    );
    let calls = count_ops(&function, |op| matches!(op, Op::Call { .. }));
    assert_eq!(calls, 1);
    let mut typed_imul = false;
    for block in &function.blocks {
        for instruction in &block.instructions {
            if let (Op::Intrinsic { .. }, Some(result)) = (&instruction.op, instruction.result) {
                typed_imul = facts.is_int32(result);
            }
        }
    }
    assert!(typed_imul);
    // Outside a loop, and with arguments `min` does not take inline, nothing is copied.
    let (function, _) = typed(
        "let a = Math.floor(2.5); for (let i = 0; i < 3; i++) { a = a + Math.min(i, 1, 2); }",
    );
    assert_eq!(
        count_ops(&function, |op| matches!(op, Op::IntrinsicGuard { .. })),
        0
    );
}

/// The copies' budget (D-487) is spent to the instruction and never overdrawn: loops with many
/// `Math` calls, each copy a different size, fill it to exactly its cap with calls still pending,
/// and the next call must be refused rather than the remaining budget wrapping below zero. Every
/// function stays well formed and grows by at most the cap.
#[test]
fn intrinsic_copies_stop_at_their_budget() {
    for calls in 1..=40 {
        for padding in 0..4 {
            let mut body = String::new();
            for call in 0..calls {
                body.push_str(&format!("x = (Math.imul(x, {call}) + i) | 0; "));
                for _ in 0..(call % (padding + 1)) {
                    body.push_str("y = y + x; ");
                }
            }
            let source = format!("let x = 1, y = 0; for (let i = 0; i < 9; i++) {{ {body} }}");
            let lowered = crisol_frontend::lower_program("test", &source).expect("parses");
            let before: usize = lowered.functions[0]
                .blocks
                .iter()
                .map(|block| block.instructions.len() + 1)
                .sum();
            let (function, _) = typed(&source);
            let after: usize = function
                .blocks
                .iter()
                .map(|block| block.instructions.len() + 1)
                .sum();
            assert!(
                after <= before + 1600 + 64,
                "{calls} calls, padding {padding}: {after}"
            );
        }
    }
}

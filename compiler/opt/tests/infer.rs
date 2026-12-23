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

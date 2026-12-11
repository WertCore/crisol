//! Lowering source text handed over at run time — `eval` and `new Function` (D-381).

use crisol_frontend::{DynamicFunctionKind, lower_dynamic_function, lower_eval};
use crisol_ir::{Op, Terminator};

/// Whether function 0 ends in a `return` that carries a value — the completion value.
fn returns_a_value(lowered: &crisol_frontend::Lowered) -> bool {
    lowered
        .program()
        .blocks
        .iter()
        .any(|block| matches!(block.terminator, Terminator::Return(Some(_))))
}

#[test]
fn an_eval_script_returns_its_completion_value() {
    let lowered = lower_eval("eval", "1; 2 + 3").expect("parses");
    assert!(lowered.is_faithful());
    assert!(returns_a_value(&lowered));
    crisol_ir::verify_module(&lowered.functions).expect("well-formed");
}

#[test]
fn an_eval_script_may_not_return() {
    assert!(lower_eval("eval", "return 1").is_err());
    assert!(lower_eval("eval", "1 +").is_err());
}

#[test]
fn a_sloppy_eval_publishes_its_vars_and_a_strict_one_does_not() {
    let stores = |source: &str| {
        lower_eval("eval", source)
            .expect("parses")
            .program()
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .filter(|instruction| {
                // A sloppy eval's `var` is a deletable global binding, made on entry (D-431).
                matches!(&instruction.op, Op::BindGlobal { name, eval: true, .. } if name.as_str() == "x")
            })
            .count()
    };
    // One check, one binding.
    assert_eq!(stores("var x = 1;"), 2);
    assert_eq!(stores("'use strict'; var x = 1;"), 0);
}

#[test]
fn a_dynamic_function_is_one_function_expression() {
    let lowered = lower_dynamic_function(DynamicFunctionKind::Normal, "a, b", "return a + b")
        .expect("parses");
    assert!(lowered.is_faithful());
    assert!(returns_a_value(&lowered));
    assert_eq!(lowered.functions.len(), 2, "the program and the function");
    crisol_ir::verify_module(&lowered.functions).expect("well-formed");
}

#[test]
fn a_body_that_closes_the_function_early_is_refused() {
    for (parameters, body) in [
        ("", "}); (function () {"),
        ("a) {}; (function (", ""),
        ("", "})(); (function () {"),
        ("a,,", ""),
        ("", "return +"),
    ] {
        assert!(
            lower_dynamic_function(DynamicFunctionKind::Normal, parameters, body).is_err(),
            "{parameters:?} / {body:?} should not parse as one function"
        );
    }
}

#[test]
fn a_comment_at_the_end_of_the_parameters_or_body_is_closed_by_the_newline() {
    assert!(lower_dynamic_function(DynamicFunctionKind::Normal, "a // p", "return a // b").is_ok());
}

//! The inliner (D-481) on real lowered programs: which calls it inlines, which it must leave as
//! calls, and that every function it touches is still well formed.

use crisol_ir::{Function, Op};
use crisol_opt::{Options, inline_program};

/// Every function of `source`, after inlining.
fn inlined(source: &str) -> Vec<Function> {
    let lowered = crisol_frontend::lower_program("test", source).expect("parses");
    let functions = inline_program(&lowered.functions, Options { track_calls: false });
    for function in &functions {
        crisol_ir::verify(function).expect("still well formed");
    }
    functions
}

fn count(function: &Function, matches: impl Fn(&Op) -> bool) -> usize {
    function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter(|instruction| matches(&instruction.op))
        .count()
}

fn guards(function: &Function) -> usize {
    count(function, |op| matches!(op, Op::InlineGuard { .. }))
}

/// When activations are tracked, nothing is inlined into a tracked (sloppy ordinary) function:
/// `f.caller` answers it only when its frame is `f`'s direct parent.
#[test]
fn nothing_is_inlined_into_a_tracked_caller() {
    let source = "function f() { return f.caller; }
         function h() { \"use strict\"; return f(); }
         function c() { return h(); }
         function k() { \"use strict\"; return h(); }
         c(); k();";
    let lowered = crisol_frontend::lower_program("test", source).expect("parses");
    let tracked = inline_program(&lowered.functions, Options { track_calls: true });
    let c = tracked
        .iter()
        .find(|function| function.name == "c")
        .unwrap();
    assert!(c.legacy_reflection);
    assert_eq!(guards(c), 0);
    // A strict function is not tracked, so `h` is still inlined into `k`.
    let arrows = tracked
        .iter()
        .filter(|function| !function.legacy_reflection && function.name != "crisol_program")
        .map(guards)
        .sum::<usize>();
    assert!(arrows >= 1);
    // Without tracking, `c` is an ordinary caller.
    let untracked = inline_program(&lowered.functions, Options { track_calls: false });
    let c = untracked
        .iter()
        .find(|function| function.name == "c")
        .unwrap();
    assert!(guards(c) >= 1);
}

#[test]
fn a_small_function_called_in_a_loop_is_inlined() {
    let functions = inlined(
        "function add(a, b) { return a + b; }
         let s = 0; for (let i = 0; i < 10; i++) s = add(s, i);",
    );
    assert_eq!(guards(&functions[0]), 1);
}

#[test]
fn generators_arguments_rest_and_eval_are_not_inlined() {
    for source in [
        "function* g() { yield 1; } for (let i = 0; i < 3; i++) g();",
        "function f() { return arguments.length; } for (let i = 0; i < 3; i++) f(i);",
        "function f(...r) { return r.length; } for (let i = 0; i < 3; i++) f(i);",
        "function f(x) { return eval('x'); } for (let i = 0; i < 3; i++) f(i);",
        "async function f(x) { return x; } for (let i = 0; i < 3; i++) f(i);",
    ] {
        let functions = inlined(source);
        assert_eq!(guards(&functions[0]), 0, "{source}");
    }
}

#[test]
fn recursion_is_inlined_at_most_once_per_chain() {
    let functions = inlined("function f(n) { return n ? f(n - 1) : 0; } f(5);");
    // `f` into the top level, never `f` into itself through the copy.
    assert!(guards(&functions[0]) <= 1);
    let f = functions
        .iter()
        .find(|function| function.name == "f")
        .unwrap();
    assert_eq!(guards(f), 0);
}

#[test]
fn a_large_callee_is_left_a_call() {
    let body: String = (0..80).map(|i| format!("x = x * {i} + 1; ")).collect();
    let source = format!("function big(x) {{ {body} return x; }} big(1);");
    let functions = inlined(&source);
    assert_eq!(guards(&functions[0]), 0);
}

/// A body inlined from a body inlined before it reads its captures through the outer closure's;
/// sinking both closures must leave every capture naming the values they were made from.
#[test]
fn nested_inlined_closures_keep_their_captures() {
    for _ in 0..8 {
        inlined(
            "var a = 0, b, c;
             class C { static { (function (x = b = a) { c = a; })(); } }",
        );
    }
}

#[test]
fn a_closure_only_called_inline_is_not_made() {
    let functions = inlined(
        "function apply(f, x) { return f(x); }
         let s = 0; for (let i = 0; i < 10; i++) s += apply((v) => v + 1, i);",
    );
    let top = &functions[0];
    assert!(guards(top) >= 1);
    // The arrow is inlined through `apply`, so it is made only on the slow paths that still call:
    // every block that makes it also makes the call that needs it.
    let apply = functions
        .iter()
        .find(|function| function.name == "apply")
        .unwrap()
        .id;
    let mut arrows = 0;
    for block in &top.blocks {
        let makes = block.instructions.iter().any(|instruction| {
            matches!(instruction.op, Op::Closure { function, .. } if function != apply)
        });
        if makes {
            arrows += 1;
            assert!(
                block
                    .instructions
                    .iter()
                    .any(|instruction| matches!(instruction.op, Op::Call { .. })),
                "the arrow is made only where it is still called"
            );
        }
    }
    assert!(arrows >= 1);
}

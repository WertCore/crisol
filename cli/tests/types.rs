//! D-475: the typer (`crisol_opt`) and representation selection, end to end.
//!
//! Every program here runs twice, the second time collecting on every allocation: an int32 or
//! float register is in no stack map, so a value wrongly kept unboxed — or a reference wrongly
//! left out of a map — shows up as a wrong answer or a crash under stress. The expected outputs
//! are Node.js's.

use std::path::{Path, PathBuf};
use std::process::Command;

fn runtime() -> Option<PathBuf> {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    for profile in ["debug", "release"] {
        let candidate = target.join(profile).join("libcrisol_abi.a");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    assert!(
        std::env::var("CRISOL_REQUIRE_BUILD").is_err(),
        "CRISOL_REQUIRE_BUILD is set and libcrisol_abi.a was not found"
    );
    None
}

fn execute(name: &str, binary: &Path, stress: bool) -> String {
    let mut command = Command::new(binary);
    command.env("CRISOL_MAX_MEMORY", "1536");
    if stress {
        command.env("CRISOL_GC_STRESS", "1");
    }
    let output = command.output().expect("run the binary");
    assert!(
        output.status.success(),
        "{name} exited with {:?}{}: {}",
        output.status.code(),
        if stress { " under GC stress" } else { "" },
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Builds `source` (a function body: its `return` is printed), runs it plainly and under GC
/// stress, and requires `expected` both times.
fn check(name: &str, source: &str, expected: &str) {
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join(format!("crisol-types-{name}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime)
        .unwrap_or_else(|error| panic!("{name} should build: {error}"));
    assert_eq!(execute(name, &binary, false), expected, "{name}: {source}");
    assert_eq!(
        execute(name, &binary, true),
        expected,
        "{name} under GC stress: {source}"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn int32_loops_wrap_and_overflow_like_doubles_d475() {
    check(
        "int32-loops",
        "let s = 0; for (let i = 0; i < 1000; i++) { s = (s + i * 3) | 0; s ^= s << 3; } \
         let x = 1; for (let i = 0; i < 100; i++) { x = (Math.imul(x ^ (x >>> 15), 0x2c1b3c6d) + i) | 0; x ^= x << 7; } \
         let n = 0; for (let i = 2147483640; i < 2147483650; i++) n += i; \
         let h = 0x7fffffff; h = h + 1; let hw = h | 0; \
         let r = 0; for (let i = 0; i < 10; i++) r = (r - 2147483647) | 0; \
         let p = 1; for (let i = 0; i < 40; i++) p = p * 3; \
         let q = 0; for (let i = 0; i < 70000; i++) q = q + i * i; \
         let u = 100; for (let i = 0; i < 10; i++) u = u % 7 + i; \
         let c = 0; for (let i = 0; i <= 10; i++) { if (i) c++; } \
         let d = 10; while (d > -3) d--; \
         return [s, x, n, h, hw, r, p, q, u, c, d].join();",
        "272189844,1041178323,21474836445,2147483648,-2147483648,10,12157665459056929000,1143308833\
         45000,12,10,-3",
    );
}

#[test]
fn negative_zero_never_becomes_an_integer_d475() {
    check(
        "negative-zero",
        "let z = -0; let w = z * 1; let a = 5; a = -a; let b = 0; b = -b; \
         let neg = 0; for (let i = 0; i > -5; i--) neg = i * 0; \
         let m = -7 % 7; let k = 0; k = k * -1; \
         return [1 / w, 1 / (0 * -3), 1 / b, a, 1 / neg, 1 / m, 1 / k, 1 / (-0 % 5), Object.is(-1 * 0, -0)].join();",
        "-Infinity,-Infinity,-Infinity,-5,-Infinity,-Infinity,-Infinity,-Infinity,true",
    );
}

#[test]
fn to_int32_at_the_edges_d475() {
    check(
        "to-int32-edges",
        "const xs = [3e20, NaN, Infinity, -Infinity, 2 ** 63, 2 ** 63 + 2 ** 14, -(2 ** 64), 2 ** 53 + 2, \
                     -2147483649, 4294967297.5, -0.9, 0.9, -0]; \
         const out = []; \
         for (let i = 0; i < xs.length; i++) { const v = xs[i] * 1; out.push(v | 0, v >>> 0, v >> 1, ~v, v << 1, v & 255, v ^ -1); } \
         return out.join();",
        "691011584,691011584,345505792,-691011585,1382023168,0,-691011585,0,0,0,-1,0,0,-1,0,0,0,-1,\
         0,0,-1,0,0,0,-1,0,0,-1,0,0,0,-1,0,0,-1,16384,16384,8192,-16385,32768,0,-16385,0,0,0,-1,0,0\
         ,-1,2,2,1,-3,4,2,-3,2147483647,2147483647,1073741823,-2147483648,-2,255,-2147483648,1,1,0,\
         -2,2,1,-2,0,0,0,-1,0,0,-1,0,0,0,-1,0,0,-1,0,0,0,-1,0,0,-1",
    );
}

#[test]
fn untyped_operators_keep_their_coercions_d475() {
    check(
        "untyped-operators",
        "function f(a, b) { return [a + b, a - b, a * b, a / b, a | b, a & b, a ^ b, a << b, a >> b, a >>> b, a < b, a <= b, a > b, a >= b].join(' '); } \
         function g(a, b) { return [a + b, a - b, a * b, a | b, a < b].join(' '); } \
         function inc(x) { x++; return x; } \
         const log = []; const o = { valueOf() { log.push('vo'); return 7; } }; \
         let thrown = ''; try { f(1n, 2); } catch (e) { thrown = e.constructor.name; } \
         return [f(1, 2), f('3', 4), f(5.5, 'x'), f(-1, 31), f(null, undefined), f(true, [2]), f(o, 2), \
                 g(3n, 4n), inc(1), inc('5'), inc(2n), inc(undefined), thrown, log.length].join('|');",
        "3 -1 2 0.5 3 0 3 4 0 0 true true false false|34 -1 12 0.75 7 0 7 48 0 0 true true false fa\
         lse|5.5x NaN NaN NaN 5 0 5 5 5 5 false false false false|30 -32 -31 -0.03225806451612903 -\
         1 31 -32 -2147483648 -1 1 true true false false|NaN NaN NaN NaN 0 0 0 0 0 0 false false fa\
         lse false|true2 -1 2 0.5 3 0 3 4 0 0 true true false false|9 5 14 3.5 7 2 5 28 1 1 false f\
         alse true true|7 -1 12 7 true|2|6|3|NaN|TypeError|14",
    );
}

#[test]
fn truthiness_inline_matches_to_boolean_d475() {
    check(
        "truthiness",
        "const xs = [0, -0, NaN, 1, -1, 0.5, '', 'a', null, undefined, true, false, {}, [], 0n, 1n, Symbol()]; \
         let s = ''; for (let i = 0; i < xs.length; i++) { const v = xs[i]; s += (v ? 't' : 'f') + (!v ? 'n' : 'y'); \
         let w = 0; while (v && w < 1) w++; s += w; } return s;",
        "fn0fn0fn0ty1ty1ty1fn0ty1fn0fn0ty1fn0ty1ty1fn0ty1ty1",
    );
}

#[test]
fn numbers_and_references_share_loops_under_stress_d475() {
    // Number slots leave the stack maps; the objects beside them must not.
    check(
        "mixed-loop-stress",
        "let total = 0; let acc = 0.5; const keep = []; \
         for (let i = 0; i < 300; i++) { const o = { i, s: 'v' + i }; acc = acc * 1.0001 + i; \
           total = (total + o.i * 3) | 0; if (i % 50 === 0) keep.push(o); } \
         let names = ''; for (let j = 0; j < keep.length; j++) names += keep[j].s; \
         return [total, acc.toFixed(3), names].join();",
        "134550,45299.353,v0v50v100v150v200v250",
    );
}

#[test]
fn an_operand_held_across_a_conditional_keeps_its_late_type_d475() {
    // `x` is read before the conditional, overwritten in both arms (which allocate), and only on
    // the third trip round the loop holds a string or an object: the use after the conditional
    // must see that, stay boxed, and keep the reference in the stack map under stress.
    check(
        "held-operand-stress",
        "let x = 0; let z = 0; const out = []; \
         for (let i = 0; i < 8; i++) { \
           const y = x + (i & 1 ? ((x = 5), ('a' + i).length) : ((x = 5), [i, i].length)); \
           out.push(y); x = z; \
           z = i < 3 ? i : i === 4 ? 's' + i : { toString() { return 'o' + i; } }; } \
         return out.join();",
        "2,2,2,3,4,o32,s42,o52",
    );
}

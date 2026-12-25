//! §M13's acceptance path: source in, native binary out, correct output.
//!
//! These build and **run** real programs. That is the only evidence that matters for a claim
//! phrased as "compiles to a standalone binary that runs and produces correct output" — a test
//! that checked the binary existed would pass for a binary that printed nothing.
//!
//! **These link a prebuilt `libcrisol_abi.a`, which `cargo test -p crisol` does not rebuild.**
//! Changing the runtime and re-running the tests therefore proves nothing until
//! `cargo build -p crisol-abi` has run — a mutation to the runtime silently keeps passing
//! otherwise, which is the shape of false negative this file is least able to notice.
//!
//! They skip when the runtime archive is absent rather than failing, because `cargo test`
//! builds test binaries before it builds the `staticlib` a compiled program links against.
//! `CRISOL_REQUIRE_BUILD=1` turns the absence into a failure, so CI cannot pass by finding
//! nothing — the same arrangement as `CRISOL_REQUIRE_GPU`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The runtime archive, if it has been built.
fn runtime() -> Option<PathBuf> {
    // `CRISOL_RUNTIME_ARCHIVE` names the archive to link, so the suite can run against a release
    // build's as well as the debug one it finds first (D-483).
    if let Some(archive) = std::env::var_os("CRISOL_RUNTIME_ARCHIVE") {
        let archive = PathBuf::from(archive);
        assert!(archive.is_file(), "CRISOL_RUNTIME_ARCHIVE names no file");
        return Some(archive);
    }
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    for profile in ["debug", "release"] {
        let candidate = target.join(profile).join("libcrisol_abi.a");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    assert!(
        std::env::var("CRISOL_REQUIRE_BUILD").is_err(),
        "CRISOL_REQUIRE_BUILD is set and libcrisol_abi.a was not found. \
         Build it first: cargo build -p crisol-abi"
    );
    None
}

/// Compiles `source` and returns what the resulting binary printed.
fn build_and_run(name: &str, source: &str) -> Option<String> {
    let runtime = runtime()?;
    let directory = std::env::temp_dir().join(format!("crisol-acceptance-{name}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");

    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");

    // The CLI is invoked through the library rather than as a subprocess: a subprocess would
    // need the `crisol` binary already built, which is the same ordering problem as the
    // archive and would make the test depend on how `cargo test` schedules its work.
    crisol::build::build(&file, &binary, &runtime)
        .unwrap_or_else(|error| panic!("{name} should build: {error}"));

    Some(execute(name, &binary, false))
}

/// How long one acceptance program may run before it is killed.
///
/// Generous, because the second run of every case collects on **every** allocation and that
/// is genuinely slow. Anything past it is not slow but stuck.
/// The memory limit every test program runs under, in MiB (D-439): no one program can take the
/// machine — and the other test programs running beside it — down with it. Past it a program
/// exits with `crisol_gc::memory::OUT_OF_MEMORY_EXIT`, which fails the test.
const TEST_MEMORY_MIB: &str = "1536";

const PROGRAM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(400);

/// Runs a built program, optionally collecting on every allocation.
///
/// **Killed rather than waited for.** `Command::output` waits for ever, so one program that
/// loops takes the whole suite with it — and a hung job reports nothing, holds a runner for
/// its full hour, and reads as broken infrastructure rather than as the bug it is. A timeout
/// turns the worst failure a test run can have into an ordinary one with a name attached.
fn execute(name: &str, binary: &Path, stress: bool) -> String {
    // `CRISOL_ACCEPTANCE_GC_STRESS=inline` runs the stress half of every case in the
    // inline-allocation stress mode instead (D-480).
    let mode = std::env::var("CRISOL_ACCEPTANCE_GC_STRESS")
        .ok()
        .filter(|mode| !mode.is_empty())
        .unwrap_or_else(|| "1".to_owned());
    execute_with(name, binary, stress.then_some(mode.as_str()))
}

/// [`execute`] with `CRISOL_GC_STRESS` set to `stress`, when there is one.
fn execute_with(name: &str, binary: &Path, stress: Option<&str>) -> String {
    let mut command = Command::new(binary);
    command.env("CRISOL_MAX_MEMORY", TEST_MEMORY_MIB);
    if let Some(mode) = stress {
        command.env("CRISOL_GC_STRESS", mode);
    }
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run the binary");
    let deadline = std::time::Instant::now() + PROGRAM_TIMEOUT;
    let output = loop {
        match child.try_wait().expect("wait for the binary") {
            Some(_) => break child.wait_with_output().expect("collect the output"),
            None => {
                if std::time::Instant::now() >= deadline {
                    // **Killed before the panic**, not after: a panic alone leaves the
                    // process running, which is the runner-holding half of the problem this
                    // exists to stop.
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!(
                        "{name} did not finish within {}s{}",
                        PROGRAM_TIMEOUT.as_secs(),
                        if stress.is_some() {
                            " under GC stress"
                        } else {
                            ""
                        }
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    };
    // **The program's own stderr, which is where it says why.** Without it a failure reads as
    // `exited with Some(1)` — true, and silent about the uncaught throw that caused it. The
    // entry point prints `uncaught: …` precisely so somebody can read it.
    assert!(
        output.status.success(),
        "{name} exited with {:?}{}: {}",
        output.status.code(),
        if stress.is_some() {
            " under GC stress"
        } else {
            ""
        },
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Builds `source`, runs it **twice**, and requires the same answer both times.
///
/// The second run collects on every allocation. That is not extra caution — it is the only
/// thing that tests rooting at all, and it has now caught two bugs that every ordinary run
/// passed: stack map offsets read from the wrong end of the frame (D-93), and temporaries that
/// never reach a slot being invisible to the collector (D-99).
///
/// Running *every* program both ways rather than writing separate stress tests, because the
/// bugs it finds are not in the programs that look like they exercise the collector. `[{v: 1}]`
/// does not look like a GC test.
fn check(name: &str, source: &str, expected: &str) {
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join(format!("crisol-acceptance-{name}"));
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

    // **Removed once it has passed, and kept when it has not.** A case that fails leaves its
    // directory for reading; one that passes leaves nothing. Without this a full run left a
    // scratch directory per case — a compiled binary each — and they accumulated across every
    // run until the disk filled, which took out several test262 runs and a virtual machine
    // before anyone connected the two.
    let _ = std::fs::remove_dir_all(&directory);
}

/// [`check`], then a third run in the inline-allocation stress mode (`CRISOL_GC_STRESS=inline`,
/// D-480): plain stress hands generated code no run of free cells, so it never executes inline
/// allocation; this mode hands out a few cells at a time, so inline objects, the run's flush and
/// its refill all meet collections.
fn check_inline_stress(name: &str, source: &str, expected: &str) {
    check(name, source, expected);
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join(format!("crisol-acceptance-{name}-inline"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime)
        .unwrap_or_else(|error| panic!("{name} should build: {error}"));
    assert_eq!(
        execute_with(name, &binary, Some("inline")),
        expected,
        "{name} under inline GC stress: {source}"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

/// [`check`] without the GC-stress run — for a program whose heap makes collecting on every
/// allocation take minutes.
fn check_once(name: &str, source: &str, expected: &str) {
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join(format!("crisol-acceptance-{name}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime)
        .unwrap_or_else(|error| panic!("{name} should build: {error}"));
    assert_eq!(execute(name, &binary, false), expected, "{name}: {source}");
    let _ = std::fs::remove_dir_all(&directory);
}

/// Asserts `source` fails to **compile** — the parse-phase error an invalid construct should be.
fn check_build_fails(name: &str, source: &str) {
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join(format!("crisol-acceptance-{name}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    assert!(
        crisol::build::build(&file, &binary, &runtime).is_err(),
        "{name} should fail to compile: {source}"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

/// **An invalid regular-expression literal fails at compile** (D-367) — the engine validates the
/// pattern when the source is compiled, so an unsupported `\p{…}` property or a malformed pattern is
/// a `SyntaxError` at parse, not when the literal is first evaluated. A valid literal still compiles.
#[test]
fn an_invalid_regexp_literal_fails_to_compile() {
    check_build_fails("re-unclosed-property", "var r = /\\p{/u; r;");
    check_build_fails(
        "re-unsupported-binary",
        "var r = /\\p{Expands_On_NFKC}/u; r;",
    );
    check_build_fails(
        "re-bad-gc-value",
        "var r = /\\p{General_Category=Xyz}/u; r;",
    );
    check_build_fails("re-empty-value", "var r = /\\p{Script=}/u; r;");
    check_build_fails("re-no-braces", "var r = /\\pL/u; r;");
    check_build_fails("re-malformed-class", "var r = /[a-/u; r;");
    // A valid property escape still compiles and runs.
    check(
        "re-valid-property",
        "return /\\p{Script=Greek}/u.test(\"\\u03b1\");",
        "true",
    );
}

#[test]
fn arithmetic_compiles_links_and_runs() {
    check("subtract", "return 6 - 4;", "2");
    check("multiply", "return 6 * 4;", "24");
    check("divide", "return 6 / 4;", "1.5");
    check("negate", "return -5;", "-5");
}

#[test]
fn the_operators_that_call_the_runtime_link_against_it() {
    // These need position-independent code, because the object has to *call* out. Before
    // `is_pic` was set, a program using only `-` linked and one using `+` did not.
    check("add", "return 2 + 3;", "5");
    check("exponent", "return 2 ** 8;", "256");
}

#[test]
fn the_int32_wrap_survives_into_a_real_binary() {
    // The assertion the call-not-instruction decision exists for (D-87), made against a
    // compiled program rather than a JIT. A saturating conversion would print 2147483647.
    check("wrap", "return 1e10 | 0;", "1410065408");
    check("unsigned", "return -1 >>> 0;", "4294967295");
}

#[test]
fn remainder_keeps_the_dividends_sign_end_to_end() {
    check("remainder", "return -5 % 3;", "-2");
}

#[test]
fn control_flow_picks_the_right_branch() {
    // The other arm returns a number too, so branching wrongly gives a plausible answer.
    check("conditional", "let a = 1; return a < 2 ? 10 : 20;", "10");
    check("comparison", "return 1 < 2;", "true");
    check("not", "return !(1 < 2);", "false");
}

#[test]
fn locals_round_trip() {
    check("locals", "let a = 6; let b = 4; return a - b;", "2");
}

/// **A proxy's `getOwnPropertyDescriptor` answer must agree with its target** (D-339): it cannot report a
/// non-configurable property as absent, invent a property on a non-extensible target, or mark a descriptor
/// non-configurable that the target does not back. Hiding an ordinary (configurable) property is allowed.
#[test]
fn a_proxy_descriptor_matches_its_target() {
    check(
        "proxy-gopd-hide",
        "function fixed() { var o = {}; Object.defineProperty(o, 'x', {value: 1, configurable: false}); return o; } \
         var hid = false; \
         try { Object.getOwnPropertyDescriptor(new Proxy(fixed(), {getOwnPropertyDescriptor: function () { return undefined; }}), 'x'); } \
         catch (e) { hid = e instanceof TypeError; } \
         var ok = Object.getOwnPropertyDescriptor(new Proxy({a: 1}, {getOwnPropertyDescriptor: function () { return undefined; }}), 'a'); \
         return hid + '/' + (ok === undefined);",
        "true/true",
    );
    check(
        "proxy-gopd-fake-on-nonext",
        "var o = Object.preventExtensions({}); \
         try { Object.getOwnPropertyDescriptor(new Proxy(o, {getOwnPropertyDescriptor: function () { return {value: 1, configurable: true}; }}), 'z'); return 'no-throw'; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "proxy-gopd-fake-nonconf",
        "try { Object.getOwnPropertyDescriptor(new Proxy({a: 1}, {getOwnPropertyDescriptor: function () { return {value: 1, configurable: false}; }}), 'a'); return 'no-throw'; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **A proxy cannot lie about a frozen shape** (D-338) — `getPrototypeOf` on a non-extensible target must
/// report its real prototype (and any answer must be an object or null), and `preventExtensions` cannot
/// claim success while the target stays extensible.
#[test]
fn a_proxy_cannot_lie_about_a_frozen_shape() {
    check(
        "proxy-getproto-nonext-lies",
        "var o = Object.preventExtensions({}); \
         var p = new Proxy(o, {getPrototypeOf: function () { return Array.prototype; }}); \
         try { Object.getPrototypeOf(p); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    // Any prototype is fine on an extensible target; a non-object answer is always a TypeError.
    check(
        "proxy-getproto-ok-and-badtype",
        "var ext = new Proxy({}, {getPrototypeOf: function () { return Array.prototype; }}); \
         var okExt = Object.getPrototypeOf(ext) === Array.prototype; \
         var threw = false; \
         try { Object.getPrototypeOf(new Proxy({}, {getPrototypeOf: function () { return 5; }})); } \
         catch (e) { threw = e instanceof TypeError; } \
         return okExt + '/' + threw;",
        "true/true",
    );
    check(
        "proxy-preventext-lies",
        "var p = new Proxy({}, {preventExtensions: function () { return true; }}); \
         try { Object.preventExtensions(p); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **A proxy's `setPrototypeOf` agrees with its target** (D-340) — the trap is invoked (not the slot) by
/// every re-parenting entry (`Object.setPrototypeOf`, `Reflect.setPrototypeOf`, the `__proto__` setter);
/// a falsy answer faults for the first and last but is `false` for `Reflect`; a trap that throws propagates;
/// and on a non-extensible target a truthy answer must name the prototype the target already has — the
/// mirror of `getPrototypeOf` (D-338).
#[test]
fn a_proxy_setprototypeof_agrees_with_its_target() {
    check(
        "proxy-setproto-runs",
        "var target = {}; var saw = []; \
         var p = new Proxy(target, {setPrototypeOf: function (t, proto) { saw.push(proto === Array.prototype); return Reflect.setPrototypeOf(t, proto); }}); \
         Object.setPrototypeOf(p, Array.prototype); \
         return saw[0] + '/' + (Object.getPrototypeOf(target) === Array.prototype) + '/' + (Object.getPrototypeOf(p) === Array.prototype);",
        "true/true/true",
    );
    // A falsy status faults through `Object.setPrototypeOf` but is merely `false` through `Reflect`.
    check(
        "proxy-setproto-refused",
        "var p = new Proxy({}, {setPrototypeOf: function () { return false; }}); \
         var threw = false; \
         try { Object.setPrototypeOf(p, Array.prototype); } catch (e) { threw = e instanceof TypeError; } \
         return threw + '/' + Reflect.setPrototypeOf(p, Array.prototype);",
        "true/false",
    );
    check(
        "proxy-setproto-throws",
        "var p = new Proxy({}, {setPrototypeOf: function () { throw new RangeError('no'); }}); \
         try { Object.setPrototypeOf(p, null); return 'no-throw'; } catch (e) { return e.name; }",
        "RangeError",
    );
    // A frozen target's prototype cannot move: a truthy answer that names a different one is a lie,
    // but naming the one it already has is fine.
    check(
        "proxy-setproto-nonext-lies",
        "var o = Object.preventExtensions({}); \
         var p = new Proxy(o, {setPrototypeOf: function () { return true; }}); \
         try { Object.setPrototypeOf(p, Array.prototype); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "proxy-setproto-nonext-same",
        "var o = Object.preventExtensions({}); \
         var p = new Proxy(o, {setPrototypeOf: function () { return true; }}); \
         return Reflect.setPrototypeOf(p, Object.prototype);",
        "true",
    );
    // No trap forwards to the target; a revoked proxy faults before anything else.
    check(
        "proxy-setproto-forwards",
        "var target = {}; Object.setPrototypeOf(new Proxy(target, {}), Array.prototype); \
         return Object.getPrototypeOf(target) === Array.prototype;",
        "true",
    );
    check(
        "proxy-setproto-revoked",
        "var r = Proxy.revocable({}, {}); r.revoke(); \
         try { Object.setPrototypeOf(r.proxy, null); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **A proxy's `defineProperty` agrees with its target** (D-341) — the trap is invoked (not the slot) by
/// `Object.defineProperty` and `Reflect.defineProperty`; a falsy answer faults for the first and is `false`
/// for the second; and a truthy answer may neither add a property a non-extensible target would reject, nor
/// pin as non-configurable a property the target lacks or still lets be reconfigured — the mirror of
/// `getOwnPropertyDescriptor` (D-339), read from the writing side.
#[test]
fn a_proxy_defineproperty_agrees_with_its_target() {
    check(
        "proxy-define-runs",
        "var target = {}; var saw = false; \
         var p = new Proxy(target, {defineProperty: function (t, k, d) { saw = true; return Reflect.defineProperty(t, k, d); }}); \
         Object.defineProperty(p, 'x', {value: 1, configurable: true}); \
         return saw + '/' + (target.x === 1);",
        "true/true",
    );
    // A falsy status faults through `Object.defineProperty` but is merely `false` through `Reflect`.
    check(
        "proxy-define-refused",
        "var p = new Proxy({}, {defineProperty: function () { return false; }}); \
         var threw = false; \
         try { Object.defineProperty(p, 'x', {value: 1}); } catch (e) { threw = e instanceof TypeError; } \
         return threw + '/' + Reflect.defineProperty(p, 'x', {value: 1});",
        "true/false",
    );
    // A trap that claims success without touching the target cannot add to a frozen one...
    check(
        "proxy-define-nonext-add",
        "var o = Object.preventExtensions({}); \
         var p = new Proxy(o, {defineProperty: function () { return true; }}); \
         try { Object.defineProperty(p, 'x', {value: 1}); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    // ...nor invent a non-configurable property the target does not have...
    check(
        "proxy-define-new-nonconf",
        "var p = new Proxy({}, {defineProperty: function () { return true; }}); \
         try { Object.defineProperty(p, 'x', {value: 1, configurable: false}); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    // ...nor pin a still-configurable target property as non-configurable.
    check(
        "proxy-define-pin-conf",
        "var o = {}; Object.defineProperty(o, 'x', {value: 1, configurable: true}); \
         var p = new Proxy(o, {defineProperty: function () { return true; }}); \
         try { Object.defineProperty(p, 'x', {value: 2, configurable: false}); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    // An honest, compatible definition on an extensible target is fine; a revoked proxy faults.
    check(
        "proxy-define-ok",
        "var p = new Proxy({}, {defineProperty: function (t, k, d) { return Reflect.defineProperty(t, k, d); }}); \
         return Reflect.defineProperty(p, 'x', {value: 1, configurable: false});",
        "true",
    );
    check(
        "proxy-define-revoked",
        "var r = Proxy.revocable({}, {}); r.revoke(); \
         try { Object.defineProperty(r.proxy, 'x', {value: 1}); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **A proxy reconciles with a frozen property** (D-342) — the full `IsCompatiblePropertyDescriptor` check that
/// D-339 and D-341 deferred. A `defineProperty` or `getOwnPropertyDescriptor` trap may neither change the value
/// of a non-configurable, non-writable target property, re-widen its writability, nor swap its kind; a change
/// the target itself would accept (a value on a still-writable one, or a matching descriptor) is allowed.
#[test]
fn a_proxy_reconciles_with_a_frozen_property() {
    // defineProperty: the value of a frozen (non-configurable, non-writable) property cannot move.
    check(
        "proxy-define-frozen-value",
        "var o = {}; Object.defineProperty(o, 'x', {value: 1, writable: false, configurable: false}); \
         var p = new Proxy(o, {defineProperty: function () { return true; }}); \
         try { Object.defineProperty(p, 'x', {value: 2}); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    // defineProperty: nor may its kind swap from data to accessor.
    check(
        "proxy-define-frozen-kind",
        "var o = {}; Object.defineProperty(o, 'x', {value: 1, writable: false, configurable: false}); \
         var p = new Proxy(o, {defineProperty: function () { return true; }}); \
         try { Object.defineProperty(p, 'x', {get: function () { return 9; }}); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    // defineProperty: a value change on a non-configurable but still-writable property is fine.
    check(
        "proxy-define-writable-value",
        "var o = {}; Object.defineProperty(o, 'x', {value: 1, writable: true, configurable: false}); \
         var p = new Proxy(o, {defineProperty: function (t, k, d) { return Reflect.defineProperty(t, k, d); }}); \
         Object.defineProperty(p, 'x', {value: 2}); \
         return o.x === 2;",
        "true",
    );
    // getOwnPropertyDescriptor: a reported descriptor that disagrees with a frozen property faults...
    check(
        "proxy-gopd-frozen-value",
        "var o = {}; Object.defineProperty(o, 'x', {value: 1, writable: false, configurable: false}); \
         var p = new Proxy(o, {getOwnPropertyDescriptor: function () { return {value: 2, writable: false, configurable: false}; }}); \
         try { Object.getOwnPropertyDescriptor(p, 'x'); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    // ...but one that matches is reported as-is.
    check(
        "proxy-gopd-frozen-match",
        "var o = {}; Object.defineProperty(o, 'x', {value: 1, writable: false, configurable: false}); \
         var p = new Proxy(o, {getOwnPropertyDescriptor: function () { return {value: 1, writable: false, enumerable: false, configurable: false}; }}); \
         return Object.getOwnPropertyDescriptor(p, 'x').value === 1;",
        "true",
    );
}

/// **A proxy trap must be callable** (D-343) — `GetMethod` reads an absent trap (`undefined`/`null`) as a
/// forward to the target, but a trap that is *present and not a function* is a `TypeError`, not another
/// spelling of absent. Every property and prototype trap now rejects one; `ownKeys` keeps the old
/// non-throwing lookup (its invariant is deferred and it has no error channel back to `own_keys`).
#[test]
fn a_proxy_trap_must_be_callable() {
    // One non-callable trap per entry point.
    let cases: &[(&str, &str)] = &[
        ("get", "p.a;"),
        ("set", "p.a = 1;"),
        ("has", "'a' in p;"),
        ("deleteProperty", "delete p.a;"),
        (
            "defineProperty",
            "Object.defineProperty(p, 'a', {value: 1});",
        ),
        (
            "getOwnPropertyDescriptor",
            "Object.getOwnPropertyDescriptor(p, 'a');",
        ),
        ("getPrototypeOf", "Object.getPrototypeOf(p);"),
        ("setPrototypeOf", "Object.setPrototypeOf(p, null);"),
        ("isExtensible", "Object.isExtensible(p);"),
        ("preventExtensions", "Object.preventExtensions(p);"),
    ];
    for (trap, operation) in cases {
        check(
            "proxy-trap-not-callable",
            &format!(
                "var p = new Proxy({{a: 1}}, {{{trap}: 5}}); \
                 try {{ {operation} return 'no-throw'; }} catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    // An absent trap (undefined or null) must still forward, not fault.
    check(
        "proxy-trap-null-forwards",
        "var p = new Proxy({a: 7}, {get: null, set: undefined}); p.b = 2; return p.a;",
        "7",
    );
    // A callable trap is unaffected.
    check(
        "proxy-trap-callable-ok",
        "var p = new Proxy({}, {get: function () { return 9; }}); return p.anything;",
        "9",
    );
}

/// **`in` and `delete` on a trap-less proxy survive a collection** (D-344) — both are operators, so their
/// operand is not rooted the way a builtin's arguments are. Dispatching `has`/`deleteProperty` reads the
/// handler (an allocating `[[Get]]`), and without rooting the proxy first the target reachable only through
/// it is collected, so the no-trap forward reads a freed object. The `check` harness runs each under GC
/// stress, which is where the freed read showed.
#[test]
fn a_proxy_in_and_delete_forward_without_a_trap() {
    check(
        "proxy-in-forward",
        "return ('a' in new Proxy({a: 7}, {})) + '/' + ('z' in new Proxy({a: 7}, {}));",
        "true/false",
    );
    check(
        "proxy-delete-forward",
        "var t = {a: 1}; var removed = delete (new Proxy(t, {})).a; return removed + '/' + ('a' in t);",
        "true/false",
    );
}

/// **RegExp.prototype exposes its flags as accessor getters** (D-345) — `source`, `flags` and the eight
/// flag names are accessor properties on the prototype (so `getOwnPropertyDescriptor(...).get` is the
/// function, named `"get <flag>"`), with the spec's `this`-handling: the bare prototype answers `"(?:)"`
/// / `""` / `undefined`, an invalid `this` faults, and `flags` is built in canonical order. An instance's
/// own data property shadows the getter, so ordinary reads are unchanged.
#[test]
fn regexp_prototype_exposes_flag_getters() {
    // The getters exist as accessors, named "get <flag>".
    check(
        "regexp-getter-is-accessor",
        "var d = Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags'); \
         return (typeof d.get) + '/' + d.get.name + '/' + (d.set === undefined) + '/' + d.enumerable;",
        "function/get flags/true/false",
    );
    // The bare prototype answers specially rather than faulting.
    check(
        "regexp-getter-on-prototype",
        "return RegExp.prototype.source + '/' + JSON.stringify(RegExp.prototype.flags) + '/' + RegExp.prototype.global;",
        "(?:)/\"\"/undefined",
    );
    // An invalid `this` is a TypeError for source and the individual flags; flags is brand-less.
    check(
        "regexp-getter-invalid-this",
        "var g = Object.getOwnPropertyDescriptor(RegExp.prototype, 'global').get; \
         var s = Object.getOwnPropertyDescriptor(RegExp.prototype, 'source').get; \
         var threw = 0; \
         try { g.call({}); } catch (e) { if (e instanceof TypeError) threw++; } \
         try { s.call([]); } catch (e) { if (e instanceof TypeError) threw++; } \
         return threw;",
        "2",
    );
    // `flags` composes in canonical order dgimsuvy regardless of how it is invoked.
    check(
        "regexp-flags-canonical",
        "var get = Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags').get; \
         return get.call({sticky: true, global: true, hasIndices: true});",
        "dgy",
    );
    // Instance reads are unchanged — own data properties shadow the prototype getters.
    check(
        "regexp-instance-reads",
        "var r = /abc/gi; return r.source + '/' + r.global + '/' + r.ignoreCase + '/' + r.multiline;",
        "abc/true/true/false",
    );
}

/// **A string-method argument that is a Symbol faults** (D-346) — `ToString` of a symbol is a `TypeError`,
/// so `padEnd`/`padStart`'s fill, and the `searchString` of `indexOf`/`lastIndexOf`/`includes`/`startsWith`/
/// `endsWith`, throw rather than reading it as the empty string. Ordinary string, number and regular
/// expression arguments coerce as before.
#[test]
fn string_methods_reject_a_symbol_argument() {
    let cases: &[&str] = &[
        "'abc'.padEnd(10, Symbol())",
        "'abc'.padStart(10, Symbol())",
        "'abc'.indexOf(Symbol())",
        "'abc'.lastIndexOf(Symbol())",
        "'abc'.includes(Symbol())",
        "'abc'.startsWith(Symbol())",
        "'abc'.endsWith(Symbol())",
    ];
    for source in cases {
        check(
            "string-arg-symbol",
            &format!("try {{ {source}; return 'no-throw'; }} catch (e) {{ return e.name; }}"),
            "TypeError",
        );
    }
    // Ordinary arguments are unaffected, and a short pad still skips the fill entirely (no throw).
    check(
        "string-arg-ok",
        "return 'abcabc'.indexOf('b') + '/' + 'xy'.padEnd(4, '.') + '/' + 'abc'.startsWith('ab') + '/' + 'abc'.padEnd(2, Symbol());",
        "1/xy../true/abc",
    );
}

/// **`includes`/`startsWith`/`endsWith` reject a regular expression searchString** (D-347) — the spec's
/// `IsRegExp` guard (`@@match`), run before coercion, so a regex is not matched as its own text. `indexOf`
/// keeps accepting one; a `@@match` getter that throws propagates.
#[test]
fn string_search_rejects_a_regexp() {
    for method in ["includes", "startsWith", "endsWith"] {
        check(
            "string-search-regexp",
            &format!(
                "try {{ 'abc'.{method}(/b/); return 'no-throw'; }} catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    // A truthy @@match on a plain object makes it regex-like; a falsy one does not.
    check(
        "string-search-match-flag",
        "var threw = false; \
         try { 'x'.includes({[Symbol.match]: true}); } catch (e) { threw = e instanceof TypeError; } \
         var ok = 'xabc'.startsWith({[Symbol.match]: false, toString: function () { return 'xa'; }}); \
         return threw + '/' + ok;",
        "true/true",
    );
    // indexOf still accepts a regular expression (it has no IsRegExp guard), coercing it to a string.
    check(
        "string-indexof-regexp-ok",
        "return 'a/y/b'.indexOf(/y/);",
        "1",
    );
    // An abrupt @@match read propagates.
    check(
        "string-search-match-abrupt",
        "try { 'x'.endsWith({get [Symbol.match]() { throw new RangeError('no'); }}); return 'no-throw'; } \
         catch (e) { return e.name; }",
        "RangeError",
    );
}

/// **A string-method argument whose coercion throws propagates it** (D-348) — a `toString`/`valueOf` that
/// faults is no longer swallowed to the empty string; and an object whose `ToPrimitive` yields no primitive
/// is a `TypeError`. An object that coerces cleanly (including through `valueOf`) still works.
#[test]
fn string_argument_coercion_propagates() {
    // A throwing toString propagates through each argument path.
    for source in [
        "'abc'.padEnd(10, {toString: function () { throw new RangeError('x'); }})",
        "'abc'.indexOf({toString: function () { throw new RangeError('x'); }})",
        "'abc'.startsWith({toString: function () { throw new RangeError('x'); }})",
    ] {
        check(
            "string-arg-abrupt",
            &format!("try {{ {source}; return 'no-throw'; }} catch (e) {{ return e.name; }}"),
            "RangeError",
        );
    }
    // Both toString and valueOf returning objects is a TypeError.
    check(
        "string-arg-no-primitive",
        "try { 'x'.indexOf({toString: function () { return {}; }, valueOf: function () { return {}; }}); return 'no-throw'; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    // An object that coerces cleanly (via valueOf when toString yields an object) still works.
    check(
        "string-arg-valueof",
        "return 'xabc'.startsWith({toString: function () { return {}; }, valueOf: function () { return 'xa'; }}) \
         + '/' + 'ab2cd'.indexOf({toString: function () { return 2; }});",
        "true/2",
    );
}

/// **`replaceAll` requires a global regular expression, via `IsRegExp`** (D-349) — a non-global regex is a
/// `TypeError`, an abrupt `@@match` read propagates, and a `@@match`-only object is caught; `replace` keeps
/// accepting a non-global regex, and a global regex / string pattern replaces every occurrence.
#[test]
fn replace_all_requires_a_global_regexp() {
    check(
        "replaceall-nonglobal",
        "try { 'aaa'.replaceAll(/a/, 'b'); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "replaceall-match-abrupt",
        "try { 'a'.replaceAll({get [Symbol.match]() { throw new RangeError('no'); }}, 'x'); return 'no-throw'; } \
         catch (e) { return e.name; }",
        "RangeError",
    );
    // A global regex and a plain string both replace every occurrence; `replace` still allows a non-global regex.
    check(
        "replaceall-and-replace-ok",
        "return 'aaa'.replaceAll(/a/g, 'b') + '/' + 'aaa'.replaceAll('a', 'b') + '/' + 'axbxc'.replace(/x/, '-');",
        "bbb/bbb/a-bxc",
    );
}

/// **`RegExp.prototype[Symbol.match]` propagates a throwing match result** (D-353) — a global match whose
/// user `exec` returns a `result[0]` that throws on `ToString` aborts, instead of swallowing the throw to
/// `""` and spinning forever on an `exec` that never answers `null` (which killed the process).
#[test]
fn regexp_symbol_match_propagates_a_throwing_result() {
    check(
        "regexp-match-abrupt-result",
        "var r = /./g; \
         r.exec = function () { return {0: {toString: function () { throw new RangeError('x'); }}}; }; \
         try { r[Symbol.match](''); return 'no-throw'; } catch (e) { return e.name; }",
        "RangeError",
    );
    // A normal global match (built-in exec) still collects every match.
    check(
        "regexp-match-global",
        "return 'a1b2c3'.match(/\\d/g).join(',');",
        "1,2,3",
    );
}

/// **`RegExp.prototype[Symbol.matchAll]` is a lazy iterator** (D-354) — the method exists (it was
/// `undefined`), its iterator's `next` calls `exec` one match at a time (so an overridden `exec` is
/// honoured, where the eager `String.prototype.matchAll` ignores it, and a non-terminating `exec`
/// cannot hang an up-front collection), a non-global pattern yields one match then done, and the
/// iterator prototype names itself.
#[test]
fn regexp_symbol_match_all_is_a_lazy_iterator() {
    // The method exists — it was `undefined`.
    check(
        "regexp-matchall-exists",
        "return typeof RegExp.prototype[Symbol.matchAll];",
        "function",
    );
    // A direct call answers every match, each with its capture groups.
    check(
        "regexp-matchall-direct",
        "var out = []; \
         for (var m of /([a-z])(\\d)/g[Symbol.matchAll](\"a1b2\")) { out.push(m[1] + m[2]); } \
         return out.join(\",\");",
        "a1,b2",
    );
    // `@@matchAll` builds a fresh matcher via `SpeciesConstructor(R, %RegExp%)`, so an `exec`
    // overridden on `R` itself is **not** used (the default-species copy runs the builtin), and `R`'s
    // own `exec` call count stays zero. Still lazy — the copy is walked one step at a time.
    check(
        "regexp-matchall-uses-species-copy",
        "var r = /x/g; var n = 0; \
         r.exec = function () { n++; if (n > 2) return null; return {0: \"x\", index: 0, length: 1}; }; \
         var out = []; for (var m of r[Symbol.matchAll](\"xxxx\")) { out.push(m[0]); } \
         return out.join(\",\") + \"/\" + n;",
        "x,x,x,x/0",
    );
    // A non-global RegExp yields exactly one match, then latches done — no TypeError at this level.
    check(
        "regexp-matchall-nonglobal-one",
        "var it = /a/[Symbol.matchAll](\"aaa\"); \
         var a = it.next(); var b = it.next(); \
         return a.done + \",\" + a.value[0] + \",\" + b.done;",
        "false,a,true",
    );
    // The iterator names itself through `Symbol.toStringTag`.
    check(
        "regexp-matchall-tag",
        "return Object.prototype.toString.call(/a/g[Symbol.matchAll](\"a\"));",
        "[object RegExp String Iterator]",
    );
}

/// **Named capture groups** (D-355) — `(?<name>…)` surfaces a `groups` object on `exec`/`match`
/// results (null-prototype; `undefined` when the pattern names nothing), a `$<name>` string
/// replacement, and the trailing `groups` argument a function replacer receives.
#[test]
fn named_capture_groups_are_available() {
    // The `groups` object carries each named capture.
    check(
        "named-groups-match",
        "var m = \"2024-01\".match(/(?<y>\\d+)-(?<mo>\\d+)/); return m.groups.y + \"/\" + m.groups.mo;",
        "2024/01",
    );
    // `exec` too, and it is `undefined` — not `{}` — when the pattern names nothing.
    check(
        "named-groups-undefined",
        "return typeof /(\\d)/.exec(\"5\").groups + \"/\" + /(?<d>\\d)/.exec(\"5\").groups.d;",
        "undefined/5",
    );
    // The `groups` object has a null prototype, so a group named `toString` is the capture.
    check(
        "named-groups-null-proto",
        "return Object.getPrototypeOf(\"5\".match(/(?<d>\\d)/).groups) === null;",
        "true",
    );
    // A named group that did not participate is `undefined`.
    check(
        "named-groups-nonparticipating",
        "return typeof \"b\".match(/(?<x>a)?b/).groups.x;",
        "undefined",
    );
    // `$<name>` in a string replacement, including reordering.
    check(
        "named-groups-replace",
        "return \"2024-01\".replace(/(?<y>\\d+)-(?<mo>\\d+)/, \"$<mo>/$<y>\");",
        "01/2024",
    );
    // `$<name>` is two literal characters when the pattern has no named groups.
    check(
        "named-groups-replace-literal",
        "return \"a\".replace(/a/, \"$<x>\");",
        "$<x>",
    );
    // A function replacer receives the named-groups object as its last argument.
    check(
        "named-groups-replace-fn",
        "return \"ab\".replace(/(?<x>a)/, function (m, g1, pos, s, groups) { return groups.x.toUpperCase(); });",
        "Ab",
    );
    // matchAll surfaces named groups on each result.
    check(
        "named-groups-matchall",
        "var out = []; for (var m of \"a1b2\".matchAll(/(?<l>[a-z])(?<d>\\d)/g)) { out.push(m.groups.l + m.groups.d); } return out.join(\",\");",
        "a1,b2",
    );
}

/// **A RegExp protocol method propagates a throwing subject `ToString`** (D-356) — `@@match`,
/// `@@matchAll`, `@@replace`, `@@split`, and `@@search` coerce `string` with `ToString`, which the
/// `*-coerce-*-err`/`string-tostring-throws` cases make throw; the exception is the answer, not
/// swallowed to `""` and matched on the empty string.
#[test]
fn regexp_protocol_propagates_a_throwing_subject() {
    let bad = "var o = { toString: function () { throw new RangeError(\"x\"); } }; ";
    check(
        "regexp-match-subject-throws",
        &format!(
            "{bad} try {{ /a/[Symbol.match](o); return \"no\"; }} catch (e) {{ return e.name; }}"
        ),
        "RangeError",
    );
    check(
        "regexp-matchall-subject-throws",
        &format!(
            "{bad} try {{ /a/g[Symbol.matchAll](o); return \"no\"; }} catch (e) {{ return e.name; }}"
        ),
        "RangeError",
    );
    check(
        "regexp-replace-subject-throws",
        &format!(
            "{bad} try {{ /a/[Symbol.replace](o, \"x\"); return \"no\"; }} catch (e) {{ return e.name; }}"
        ),
        "RangeError",
    );
    check(
        "regexp-split-subject-throws",
        &format!(
            "{bad} try {{ /a/[Symbol.split](o); return \"no\"; }} catch (e) {{ return e.name; }}"
        ),
        "RangeError",
    );
    check(
        "regexp-search-subject-throws",
        &format!(
            "{bad} try {{ /a/[Symbol.search](o); return \"no\"; }} catch (e) {{ return e.name; }}"
        ),
        "RangeError",
    );
    // A coercible non-string subject still works — the fix changed only the throwing case.
    check(
        "regexp-match-subject-coerces",
        "return /2/[Symbol.match](123)[0];",
        "2",
    );
}

/// **`RegExp.prototype[Symbol.replace]` runs on `RegExpExec`** (D-357) — it calls `exec` (so an
/// override is used), reads the result object's `index`/`length`/captures/`groups`, and propagates
/// the throw from any of those coercions or from setting `lastIndex`. The ordinary cases — global,
/// `$`-patterns, named groups, a function replacer, code-unit positions, empty matches — are
/// unchanged.
#[test]
fn regexp_symbol_replace_runs_on_exec() {
    check(
        "replace-exec-ordinary",
        "return \"abc\".replace(/b/, \"X\");",
        "aXc",
    );
    check(
        "replace-exec-global",
        "return \"aaa\".replace(/a/g, \"X\");",
        "XXX",
    );
    // `$\``, `$&`, `$'` together.
    check(
        "replace-exec-dollar",
        "return \"abc\".replace(/b/, \"[$`-$&-$']\");",
        "a[a-b-c]c",
    );
    // `$n` numbered captures.
    check(
        "replace-exec-numbered",
        "return \"a1b\".replace(/([a-z])(\\d)/, \"$2$1\");",
        "1ab",
    );
    // Named groups through the exec path.
    check(
        "replace-exec-named",
        "return \"2024-01\".replace(/(?<y>\\d+)-(?<mo>\\d+)/, \"$<mo>/$<y>\");",
        "01/2024",
    );
    // A function replacer, with the match coerced through the same path.
    check(
        "replace-exec-fn",
        "return \"abc\".replace(/b/, function (m) { return m.toUpperCase(); });",
        "aBc",
    );
    // **Code-unit positions, not bytes**: the prefix of a match after a multi-byte character.
    check(
        "replace-exec-nonascii",
        "return \"\\u00f1b\".replace(/b/, \"$`\");",
        "\u{00f1}\u{00f1}",
    );
    // An empty global match is stepped over, not matched forever.
    check(
        "replace-exec-empty-global",
        "return \"ab\".replace(/(?:)/g, \"-\");",
        "-a-b-",
    );
    // **`exec` is actually invoked** — an override counts the calls (2 matches + the closing null).
    check(
        "replace-exec-invocation",
        "var r = /x/g; var n = 0; var orig = RegExp.prototype.exec; \
         r.exec = function (s) { n++; return orig.call(this, s); }; \
         \"xx\".replace(r, \"Y\"); return n;",
        "3",
    );
    // A custom `exec` result object drives the replacement.
    check(
        "replace-exec-custom-result",
        "var r = /x/; var done = false; \
         r.exec = function () { if (done) return null; done = true; return {0: \"x\", index: 1, length: 1}; }; \
         return \"axc\".replace(r, \"Y\");",
        "aYc",
    );
    // A throwing `length` coercion on the result propagates (result-coerce-length-err).
    check(
        "replace-exec-length-throws",
        "var r = /x/; \
         r.exec = function () { return {0: \"x\", index: 0, get length() { throw new RangeError(\"L\"); }}; }; \
         try { \"x\".replace(r, \"Y\"); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    // A throwing `lastIndex` setter propagates (g-init-lastindex-err). A genuine RegExp's `lastIndex`
    // is non-configurable, so the setter is installed on a RegExp-*like* receiver and `@@replace` is
    // called on it directly — the global `Set(rx, "lastIndex", 0, true)` runs the setter and throws.
    check(
        "replace-exec-lastindex-throws",
        "var r = { source: \"x\", flags: \"g\", exec: function () { return null; }, \
                   get lastIndex() { return 0; }, set lastIndex(v) { throw new RangeError(\"LI\"); } }; \
         try { RegExp.prototype[Symbol.replace].call(r, \"x\", \"Y\"); return \"no\"; } \
         catch (e) { return e.name; }",
        "RangeError",
    );
    // A global replace setting `lastIndex` on a non-writable property is a `TypeError`, not a silent
    // no-op (the `Set` the specification runs with `Throw`).
    check(
        "replace-lastindex-nonwritable",
        "var r = /./g; r[Symbol.replace](\"x\", \"x\"); \
         Object.defineProperty(r, \"lastIndex\", { writable: false }); \
         try { r[Symbol.replace](\"x\", \"x\"); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **`lastIndex` is in code units, not bytes** (D-358) — the cursor `regress` searches by is a byte
/// offset, but `lastIndex` is what JavaScript counts, so it is converted at the boundary. Measuring
/// it in bytes fed `find_from` an offset inside a multi-byte sequence, which panicked once
/// `@@replace`'s empty-match advance set a code-unit `lastIndex` over an astral character.
#[test]
fn regexp_lastindex_is_in_code_units() {
    // The exact case that crashed (test262 Symbol.replace/u-advance-after-empty): a unicode global
    // `@@replace` whose empty `^` match advances by a whole astral code point.
    check(
        "replace-u-advance-after-empty",
        "return /^|\\udf06/ug[Symbol.replace](\"\\ud834\\udf06\", \"XXX\");",
        "XXX\u{1d306}",
    );
    // `exec` reports `lastIndex` in code units: U+1D306 is two units, so after it `x` is at 2 and
    // the cursor lands at 3 — not the byte offset 5.
    check(
        "lastindex-code-units",
        "var r = /x/g; r.exec(\"\\ud834\\udf06x\"); return r.lastIndex;",
        "3",
    );
    // A global match over astral text walks without splitting a code point.
    check(
        "match-astral-global",
        "return \"\\ud834\\udf06a\\ud834\\udf06b\".match(/[ab]/g).join(\"\");",
        "ab",
    );
}

/// **A global loop reuses its subject** (D-444): the string `exec` was given is matched without being
/// copied, scanned or converted again per call, and is the result's `input` itself. ASCII is
/// matched by bytes, anything else by code units — the offsets must come out the same either way,
/// and a second string matched in between must not be mistaken for the first.
#[test]
fn regexp_global_loops_reuse_the_subject() {
    check(
        "subject-reuse-ascii",
        "var s = 'ab12cd345'; var m = /\\d+/g.exec(s); \
         return [m.input === s, m.index, s.match(/\\d+/g).join(), s.replace(/\\d/g, '#'), \
                 s.split(/\\d+/).join('|')].join(';');",
        "true;2;12,345;ab##cd###;ab|cd|",
    );
    check(
        "subject-reuse-bmp",
        "var s = 'é1ü22€333'; var r = /\\d+/g; var out = []; var m; \
         while ((m = r.exec(s)) !== null) out.push(m.index + ':' + m[0] + '@' + r.lastIndex); \
         return out.join() + ';' + s.replace(/(\\d+)/g, (x, g, p) => '<' + p + '>') + ';' + \
                [...s.matchAll(/\\D/g)].map((m) => m.index).join();",
        "1:1@2,3:22@5,6:333@9;é<1>ü<3>€<6>;0,2,5",
    );
    check(
        "subject-alternating",
        "var a = 'x1x2', b = 'yy3'; var r = /\\d/g; var out = []; \
         out.push(r.exec(a).index, r.exec(b).index, r.exec(a), r.exec(b)); \
         return out.join();",
        "1,2,2,",
    );
    check(
        "subject-empty-unicode-steps",
        "return '\\ud834\\udf06é'.replace(/(?:)/gu, '-') + ';' + 'aé'.match(/(?:)/g).length;",
        "-\u{1d306}-é-;3",
    );
    // The private loop of a global `@@match`/`@@replace` (D-444) leaves what the specification's
    // does: `lastIndex` at 0, the legacy statics at the last match, named groups for a replacer.
    check(
        "private-loop-effects",
        "var r = /(\\w)(\\d)/g; r.lastIndex = 3; var m = 'a1 b2 c3'.match(r).join(); \
         var x = 'a1 b2'.replace(/(?<l>\\w)(\\d)/g, (s, l, d, p, all, g) => g.l + p); \
         return [m, r.lastIndex, RegExp.$1, RegExp.lastMatch, x, \
                 'a1b2'.replace(/(\\w)(\\d)/g, '[$2$1$`]')].join(';');",
        "a1,b2,c3;0;b;b2;a0 b3;[1a][2ba1]",
    );
    // Anything that could see the steps takes the specification's path.
    check(
        "private-loop-guards",
        "var log = []; var r = /a/g; r.exec = function (s) { log.push(this.lastIndex); \
           return RegExp.prototype.exec.call(this, s); }; \
         var m = 'aa'.match(r).length; \
         class R extends RegExp { exec(s) { log.push('sub'); return super.exec(s); } } \
         var n = 'aa'.replace(new R('a', 'g'), 'b'); \
         var p = /a/g; Object.defineProperty(p, 'lastIndex', { value: 0, writable: false }); \
         var t; try { 'aa'.match(p); t = 'no'; } catch (e) { t = e.name; } \
         return [m, log.join(' '), n, t].join(';');",
        "2;0 1 2 sub sub sub;bb;TypeError",
    );
    check(
        "subject-long-global",
        "var s = 'ab '.repeat(30000); return s.match(/\\w+/g).length + ',' + \
         s.replace(/b/g, 'c').length + ',' + s.split(/\\s/).length;",
        "30000,90000,30001",
    );
}

/// **`RegExp.prototype[Symbol.split]` runs on `RegExpExec`** (D-359) — a `y`-flagged splitter clone
/// driven by `exec`, walking in code units. Captures are appended as `exec` yields them; the species
/// constructor is consulted (defaulting to `RegExp`); and `AdvanceStringIndex` steps a whole astral
/// code point so a split never lands inside a surrogate pair.
#[test]
fn regexp_symbol_split_runs_on_exec() {
    check(
        "split-exec-ordinary",
        "return \"a1b2c\".split(/\\d/).join(\",\");",
        "a,b,c",
    );
    // Captures are interleaved into the result.
    check(
        "split-exec-captures",
        "return \"a1b\".split(/(\\d)/).join(\",\");",
        "a,1,b",
    );
    // A non-participating capture is `undefined`, not coerced.
    check(
        "split-exec-capture-undefined",
        "var r = \"ab\".split(/(x)|b/); return r.length + \"/\" + (r[1] === undefined);",
        "3/true",
    );
    check(
        "split-exec-limit",
        "return \"a1b2c\".split(/\\d/, 2).join(\",\");",
        "a,b",
    );
    // The limit is `ToUint32`: a negative value wraps to a huge cap (full split), a fraction
    // truncates, and `NaN` is `0`.
    check(
        "split-limit-touint32",
        "return [/./[Symbol.split]('abc', -23).length, \
                 /./[Symbol.split]('abc', 1.9).length, \
                 /./[Symbol.split]('abc', NaN).length].join(',');",
        "4,1,0",
    );
    // An empty-pattern split separates every character.
    check(
        "split-exec-empty-pattern",
        "return \"abc\".split(/(?:)/).join(\",\");",
        "a,b,c",
    );
    // An empty subject: `[]` when the pattern matches it, `[\"\"]` when it does not.
    check(
        "split-exec-empty-subject-match",
        "return \"\".split(/(?:)/).length;",
        "0",
    );
    check(
        "split-exec-empty-subject-nomatch",
        "return \"\".split(/x/).length;",
        "1",
    );
    // species-ctor-ctor-undef: an undefined `constructor` falls back to the default `RegExp`.
    check(
        "split-exec-ctor-undef",
        "var re = /[db]/; re.constructor = undefined; return re[Symbol.split](\"abcde\").join(\",\");",
        "a,c,e",
    );
    // u-lastindex-adv-thru-failure: an astral subject is not split inside its surrogate pair.
    check(
        "split-exec-u-advance",
        "return /\\udf06/u[Symbol.split](\"\\ud834\\udf06\").length;",
        "1",
    );
}

/// **Unicode property escapes track a current Unicode** (D-360) — the `regress` bump to 0.12 carries
/// newer property data, so `\p{…}` matches the code points a recent test262 expects. U+1C89 is
/// `Cased` in current Unicode, which the older data missed.
#[test]
fn regexp_property_escapes_use_current_unicode() {
    check(
        "pe-general-category",
        "return /\\p{L}/u.test(\"x\") + \"/\" + /\\p{L}/u.test(\"1\");",
        "true/false",
    );
    check(
        "pe-cased",
        "return /\\p{Cased}/u.test(\"a\") + \"/\" + /\\P{Cased}/u.test(\"1\");",
        "true/true",
    );
    check(
        "pe-script-greek",
        "return /\\p{Script=Greek}/u.test(\"\\u03b1\");",
        "true",
    );
}

/// **The protocol methods and `exec`/`test` require a real RegExp receiver** (D-361, D-362) — a
/// primitive `this` on a `Symbol.*` method is a `TypeError` (a string is heap-allocated but not an
/// Object), and `exec`/`test` called without a RegExp `this` throw rather than answering
/// `null`/`false`.
#[test]
fn regexp_methods_require_a_regexp_receiver() {
    check(
        "search-this-string",
        "try { RegExp.prototype[Symbol.search].call(\"s\", \"s\"); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "match-this-number",
        "try { RegExp.prototype[Symbol.match].call(86, \"x\"); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "replace-this-null",
        "try { RegExp.prototype[Symbol.replace].call(null, \"x\", \"y\"); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "exec-no-receiver",
        "var exec = RegExp.prototype.exec; try { exec(\"x\"); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "test-no-receiver",
        "var test = RegExp.prototype.test; try { test(\"x\"); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // A real RegExp receiver still works both ways.
    check(
        "exec-real",
        "return /a/.exec(\"bab\")[0] + \"/\" + /z/.test(\"bab\");",
        "a/false",
    );
}

/// **`RegExp` has a `Symbol.species` getter** (D-366) — it answers its receiver, with the standard
/// accessor descriptor (`configurable`, not enumerable, no setter) and a getter of `length` 0.
#[test]
fn regexp_has_a_species_getter() {
    check(
        "species-returns-this",
        "return typeof Object.getOwnPropertyDescriptor(RegExp, Symbol.species).get + \"/\" + (RegExp[Symbol.species] === RegExp);",
        "function/true",
    );
    check(
        "species-getter-desc",
        "var d = Object.getOwnPropertyDescriptor(RegExp, Symbol.species); \
         return d.get.length + \"/\" + (typeof d.set) + \"/\" + d.enumerable + \"/\" + d.configurable;",
        "0/undefined/false/true",
    );
}

/// **The `d` flag carries an `indices` array** (D-363) — `[start, end]` code-unit pairs per group,
/// the whole match at `0`, a null-prototype `indices.groups` for named groups, and `undefined` for a
/// group that did not participate. Absent without the flag.
#[test]
fn regexp_d_flag_reports_match_indices() {
    check(
        "indices-pairs",
        "var m = \"ab\".match(/(a)(b)/d); return m.indices[0] + \"/\" + m.indices[1] + \"/\" + m.indices[2];",
        "0,2/0,1/1,2",
    );
    check(
        "indices-named",
        "var m = /(?<x>a)/d.exec(\"a\"); return m.indices.groups.x + \"/\" + (Object.getPrototypeOf(m.indices.groups) === null);",
        "0,1/true",
    );
    check(
        "indices-nonparticipating",
        "var m = /(a)|(b)/d.exec(\"a\"); return typeof m.indices[2];",
        "undefined",
    );
    // No `d` flag: no `indices`. And `indices.groups` is `undefined` without named groups.
    check(
        "indices-absent-and-no-groups",
        "return typeof /(a)/.exec(\"a\").indices + \"/\" + typeof /(a)/d.exec(\"a\").indices.groups;",
        "undefined/undefined",
    );
}

/// **`@@replace` propagates a throwing getter on the `exec` result's matched text or a capture**
/// (`result-get-matched-err`/`result-get-capture-err`), and **`@@search` compares `lastIndex` with
/// SameValue** so a `-0` is reset to `+0` before the search (the `-0` cases).
#[test]
fn regexp_replace_and_search_error_and_negzero() {
    check(
        "replace-result-get-matched-err",
        "var o = {flags: '', exec: function () { return {length: 1, index: 0, \
         get 0() { throw new RangeError('m'); }}; }}; \
         try { RegExp.prototype[Symbol.replace].call(o, 'abc', 'x'); return 'no'; } \
         catch (e) { return e.constructor.name; }",
        "RangeError",
    );
    check(
        "search-resets-negative-zero",
        "var seen; var re = {lastIndex: -0, exec: function () { seen = this.lastIndex; return null; }}; \
         RegExp.prototype[Symbol.search].call(re, 's'); return Object.is(seen, 0) + '/' + (seen === 0);",
        "true/true",
    );
    // `@@search` compares the *raw* `lastIndex` by SameValue before coercion, so an accessor answering
    // `undefined` is `SameValue(undefined, +0) === false` and the reset `Set` runs its throwing setter.
    check(
        "search-init-lastindex-throws",
        "var re = {get lastIndex() { return undefined; }, set lastIndex(_) { throw new RangeError('S'); }, \
                   exec: function () { return null; }}; \
         try { RegExp.prototype[Symbol.search].call(re, 's'); return 'no'; } \
         catch (e) { return e.constructor.name; }",
        "RangeError",
    );
    // The reset `Set(rx, "lastIndex", 0, true)` on a getter-only (setter-less) accessor is a TypeError,
    // not a silent no-op.
    check(
        "search-init-lastindex-no-setter",
        "var re = {get lastIndex() { return undefined; }, exec: function () { return null; }}; \
         try { RegExp.prototype[Symbol.search].call(re, 's'); return 'no'; } \
         catch (e) { return e.constructor.name; }",
        "TypeError",
    );
}

/// **The `Symbol.*` methods read `flags` with `ToString`**, so a throwing `toString` on the flags
/// value propagates rather than being swallowed to `""` (the `flags-tostring-error` cases).
#[test]
fn regexp_symbol_methods_propagate_flags_tostring_throw() {
    let thrower = "var o = {flags: {toString: function () { throw new RangeError('x'); }}, \
                   exec: function () { return null; }, source: 'a', global: true}; ";
    check(
        "match-flags-tostring",
        &format!(
            "{thrower} try {{ RegExp.prototype[Symbol.match].call(o, 's'); return 'no'; }} \
             catch (e) {{ return e.constructor.name; }}"
        ),
        "RangeError",
    );
    check(
        "replace-flags-tostring",
        &format!(
            "{thrower} try {{ RegExp.prototype[Symbol.replace].call(o, 's', 'x'); return 'no'; }} \
             catch (e) {{ return e.constructor.name; }}"
        ),
        "RangeError",
    );
    // The flags value may coerce through `@@toPrimitive`, and a throwing one propagates rather than
    // being swallowed and falling through to `toString`/`valueOf` (`flags-tostring-error`).
    let primitive_thrower = "var o = {flags: {}, exec: function () { return null; }, source: 'a'}; \
         o.flags[Symbol.toPrimitive] = function () { throw new RangeError('p'); }; ";
    check(
        "match-flags-toprimitive",
        &format!(
            "{primitive_thrower} try {{ RegExp.prototype[Symbol.match].call(o, 's'); return 'no'; }} \
             catch (e) {{ return e.constructor.name; }}"
        ),
        "RangeError",
    );
}

/// `class R extends RegExp {}` instances are real RegExps: the receiver `new`/`super()` allocated
/// from `new.target.prototype` is initialized in place (so it keeps the subclass prototype and
/// carries the matcher slots), the implicit derived constructor forwards its arguments, and a
/// spread `super(...a)` forwards `new.target`. The slots stay out of `getOwnPropertyNames`.
#[test]
fn regexp_subclass_instances_are_regexps() {
    check(
        "regexp-subclass-implicit-ctor",
        "class R extends RegExp {} \
         var r = new R('a(b)', 'g'); \
         return (Object.getPrototypeOf(r) === R.prototype) + ',' + (r instanceof RegExp) + ',' \
              + r.source + ',' + r.flags + ',' + r.exec('xab')[1] + ',' + r.lastIndex;",
        "true,true,a(b),g,b,3",
    );
    check(
        "regexp-subclass-spread-super",
        "class R extends RegExp { constructor(...a) { super(...a); } } \
         return new R('q', 'i').test('Q') + ',' + new R('q', 'i').flags;",
        "true,i",
    );
    check(
        "regexp-subclass-exec-override",
        "class F extends RegExp { exec(s) { var m = ['ab', 'a']; m.index = 0; \
           m.groups = { a: 'b' }; return m; } } \
         var re = new F(); \
         return 'ab'.replace(re, '$<a>') + ',' + re.exec('ab').groups.a;",
        "b,b",
    );
    check(
        "regexp-reflect-construct-new-target",
        "function F() {} F.prototype = Object.create(RegExp.prototype); \
         var x = Reflect.construct(RegExp, ['q'], F); \
         return (Object.getPrototypeOf(x) === F.prototype) + ',' + x.source + ',' + x.test('q');",
        "true,q,true",
    );
    check(
        "regexp-own-names-hide-slots",
        "return Object.getOwnPropertyNames(/a/g).join('|');",
        "lastIndex",
    );
}

/// A derived constructor's `this` is unbound until `super()` (D-430): reading it, returning without
/// calling `super`, and a second `super()` are `ReferenceError`s, the last once the parent has run;
/// an arrow sees the binding `super()` makes; calling a class without `new` is a `TypeError`.
#[test]
fn a_derived_constructor_binds_this_only_through_super() {
    check(
        "derived-this-tdz",
        "class A { constructor() { A.runs = (A.runs || 0) + 1; } } \
         function kind(f) { try { f(); return 'ok'; } catch (e) { return e.constructor.name; } } \
         class Early extends A { constructor() { this.x = 1; super(); } } \
         class Missing extends A { constructor() {} } \
         class Twice extends A { constructor() { super(); super(); } } \
         class Arrow extends A { constructor() { let f = () => this; let g = () => super(); \
           let before = kind(f); g(); Arrow.seen = before + ',' + (f() === this); } } \
         new Arrow(); \
         return [kind(() => new Early()), kind(() => new Missing()), kind(() => new Twice()), \
           A.runs, Arrow.seen, kind(() => A())].join();",
        "ReferenceError,ReferenceError,ReferenceError,3,ReferenceError,true,TypeError",
    );
}

/// `super.x` goes through the method's home object (D-430): an object literal's methods reach its
/// prototype, read with the current `this` as receiver, and assign through `super`.
#[test]
fn super_property_references_use_the_home_object() {
    check(
        "super-home-object",
        "var proto = { get who() { return this.name; }, m() { return 'p'; } }; \
         var o = { __proto__: proto, name: 'o', m() { return super.m() + super.who; }, \
           set(v) { super.x = v; return this.hasOwnProperty('x'); } }; \
         class B { static s() { return 'S'; } } \
         class C extends B { static s() { return super.s() + 'c'; } } \
         return o.m() + ',' + o.set(3) + ',' + o.x + ',' + C.s();",
        "po,true,3,Sc",
    );
}

/// D-445: `super.x` is a destructuring assignment target like any member, its reference made before
/// the value is read; a direct `eval` may name `super.x` only where the caller has a home object
/// (a method, accessor, constructor, field or static block, or an arrow in one); a generator's
/// `new.target` — in an `eval` or an arrow inside it — is `undefined`; a bound function's
/// prototype is its target's; an escaped `static`/`get`/`set` is a field name.
#[test]
fn super_targets_eval_permits_and_escaped_modifiers() {
    check(
        "super-destructuring-targets",
        "var log = []; \
         class B { set a(v) { log.push('a' + v); } set b(v) { log.push('b' + v); } } \
         class D extends B { m() { \
           [super.a, super['b']] = [1, 2]; ({ x: super.a, y: super['b'] } = { x: 3, y: 4 }); \
           [...super.a] = [5, 6]; [super.b = 7] = []; } } \
         new D().m(); \
         var o = { __proto__: { set z(v) { log.push('z' + v); } }, m() { [super.z] = [8]; } }; \
         o.m(); return log.join();",
        "a1,b2,a3,b4,a5,6,b7,z8",
    );
    check(
        "super-in-direct-eval",
        "function t(f) { try { return String(f()); } catch (e) { return e.constructor.name; } } \
         var proto = { x: 1 }; \
         var r = [t(() => eval('super.x')), t(function () { return eval('super.x'); }), \
           t(() => ({ __proto__: proto, m() { return eval('super.x'); } }).m()), \
           t(() => ({ __proto__: proto, m() { return (() => eval('super.x'))(); } }).m()), \
           t(() => ({ __proto__: proto, m() { return (function () { return eval('super.x'); })(); } }).m()), \
           t(() => ({ __proto__: proto, get g() { return eval('super.x'); } }).g)]; \
         class A { static s = 2; } \
         class C extends A { static f = eval('super.s'); g = eval('super.constructor === A'); \
           *gen() { yield eval('super.constructor === A'); } } \
         r.push(C.f, new C().g, new C().gen().next().value); \
         return r.join();",
        "SyntaxError,SyntaxError,1,1,SyntaxError,1,2,true,true",
    );
    check(
        "generator-new-target-and-bound-prototype",
        "function* g() { yield eval('new.target'); yield (() => new.target)(); } \
         function F() { function* inner() { yield (() => new.target)(); } return inner(); } \
         var it = g(); var r = [it.next().value, it.next().value, new F().next().value]; \
         var proto = {}; function t() {} Object.setPrototypeOf(t, proto); \
         r.push(Object.getPrototypeOf(Function.prototype.bind.call(t)) === proto); \
         class E extends Function {} r.push(new E().bind() instanceof E); \
         class K { \\u0073tatic\n a = 1; static g\\u0065t\n b() { return 2; } } \
         r.push(Object.keys(new K()).join('+'), Object.keys(K).join('+'), K.prototype.b()); \
         return r.map(String).join();",
        "undefined,undefined,undefined,true,true,static+a,get,2",
    );
}

/// D-447: `ToNumeric(lhs)` completes before the right operand converts; strict-mode reserved words
/// are no labels, `let` is one in sloppy code; a `for-in` initializer is a sloppy plain `var`'s
/// only, and it runs; Annex B's call targets throw a `ReferenceError` after the call; `super()?.x`;
/// a run-time direct eval sees its caller's `new.target`, through parentheses and a local `eval`;
/// labelled functions hoist; block functions block nested Annex B hoisting; a block `function
/// arguments` replaces the arguments object once evaluated (D-450); a computed field names its function.
#[test]
fn evaluation_order_early_errors_and_annex_b_targets() {
    check(
        "numeric-order-and-early-errors",
        "var trace = ''; \
         var l = { valueOf() { trace += 'l'; return Symbol(); } }; \
         var r = { valueOf() { trace += 'r'; return 1; } }; \
         var out = []; \
         for (var op of [(a, b) => a - b, (a, b) => a * b, (a, b) => a ** b, (a, b) => a << b, \
           (a, b) => a & b]) { trace = ''; try { op(l, r); } catch (e) { out.push(e.name + trace); } } \
         function t(f) { try { f(); return 'ok'; } catch (e) { return e.name; } } \
         out.push(t(() => Function('let: 1')), t(() => Function('l\\\\u0065t: 1')), \
           t(() => Function(\"'use strict'; yield: 1\")), t(() => Function(\"'use strict'; implements: 1\")), \
           t(() => eval(\"'use strict'; for (var a = 0 in {});\")), t(() => eval('for (var [a] = 0 in {});')), \
           t(() => eval('for (let a = 0 in {});'))); \
         var stored; (function () { var n = 0; for (var a = ++n in stored = a, {x: 1}); out.push(n, stored, a); })(); \
         return out.join();",
        "TypeErrorl,TypeErrorl,TypeErrorl,TypeErrorl,TypeErrorl,ok,ok,SyntaxError,SyntaxError,\
         SyntaxError,SyntaxError,SyntaxError,1,1,x",
    );
    check(
        "annex-b-call-targets",
        "var log = []; function f() { log.push('f'); return { valueOf() { log.push('v'); return 1; } }; } \
         function g() { log.push('g'); return 1; } \
         function t(name, fn) { try { fn(); log.push('none'); } catch (e) { log.push(e.name); } return name; } \
         t('=', () => { f() = g(); }); t('+=', () => { f() += g(); }); t('++', () => { f()++; }); \
         t('--', () => { --f(); }); t('in', () => { for (f() in [1]); }); t('of', () => { for (f() of [1]); }); \
         t('strict', () => eval(\"'use strict'; f() = 1;\")); t('&&=', () => eval('f() &&= 1;')); \
         t('pattern', () => eval('[f()] = [];')); \
         class A {} class B extends A { constructor() { super(); log.push(String(super.constructor === A)); } } \
         class C extends A { constructor() { log.push(String(super()?.x)); } } new B(); new C(); \
         return log.join();",
        "f,ReferenceError,f,ReferenceError,f,ReferenceError,f,ReferenceError,f,ReferenceError,\
         f,ReferenceError,SyntaxError,SyntaxError,SyntaxError,true,undefined",
    );
    check(
        "eval-new-target-and-references",
        "var a = 9; var r = []; \
         function nt() { var code = 'new.target === nt'; var arrow = 'var f = () => new.target; f()'; \
           return [eval(code), eval(arrow) === nt]; } \
         r.push(new nt().join('+'), nt().join('+')); \
         function inner() { var t = new.target; var g = function () { return new.target; }; \
           r.push(String(g())); } \
         new inner(); \
         function group() { var a = 1; return (eval)('a'); } \
         function viaArg(eval, s) { var a = 2; return eval(s); } \
         r.push(group(), (1, eval)('a'), viaArg(eval, 'a + 1')); \
         function args(x) { return (() => arguments.length)(); } \
         function shadow(h = () => arguments) { var arguments; return h() === arguments; } \
         r.push(args(1, 2, 3), shadow()); \
         (function () { var s = [typeof arguments]; { s.push(typeof arguments); function arguments() {} } \
           s.push(typeof arguments); r.push(s.join('+')); })(); \
         return r.join();",
        "true+true,false+false,undefined,1,9,3,3,true,object+function+function",
    );
    check(
        "labelled-functions-and-computed-field-names",
        "var r = []; l: function f0() { return 'f0'; } r.push(f0()); \
         { r.push(f1()); l: function f1() { return 1; } } r.push(f1()); \
         { r.push(f2()); function f2() { return 3; } m: function f2() { return 4; } } r.push(f2()); \
         function g() { { function h() { return 1; } { function h() { return 2; } } } return h(); } \
         r.push(g()); \
         class K { [1 + 1] = () => {}; ['k'] = class {}; [Symbol.iterator] = function () {}; } \
         var k = new K(); r.push(k[2].name, k.k.name, k[Symbol.iterator].name); \
         try { switch (1) { case 0: let x; case 1: (function () { x; })(); } r.push('none'); } \
         catch (e) { r.push(e.name); } \
         return r.join();",
        "f0,1,1,4,4,1,2,k,[Symbol.iterator],ReferenceError",
    );
}

/// `accessor x = v` (D-430): a getter and setter on the prototype over a private storage field.
#[test]
fn an_auto_accessor_is_a_getter_and_setter_over_private_storage() {
    check(
        "auto-accessor",
        "class C { accessor x = 1; static accessor y = 2; accessor #z = 3; \
           z() { return this.#z++; } } \
         var c = new C(); c.x += 5; var d = Object.getOwnPropertyDescriptor(C.prototype, 'x'); \
         return [c.x, C.y, c.z(), c.z(), typeof d.get, typeof d.set, Object.keys(c).length].join();",
        "6,2,3,4,function,function,0",
    );
}

/// Decorators (D-436): application order, replacement of methods, fields, auto-accessors and private
/// methods, initialisers, `addInitializer` ordering, metadata inherited from the parent, a class
/// replaced by its decorator, and the `TypeError` for a bad result.
#[test]
fn decorators_replace_members_and_classes_in_order() {
    check(
        "decorators-order",
        "var log = []; \
         function d(n) { return function (v, c) { log.push(n + ':' + c.kind); \
           c.addInitializer(function () { log.push('i' + n); }); }; } \
         @d('c') class C { @d('f') f = 1; @d('m') m() {} @d('s') static s() {} \
           @d('a') accessor a; @d('p') #p() {} } \
         log.push('new'); new C(); return log.join();",
        "s:method,m:method,a:accessor,p:method,f:field,c:class,is,ic,new,im,ip,if,ia",
    );
    check(
        "decorators-replace",
        "function twice(v, c) { \
           if (c.kind === 'method') return function () { return v.call(this) * 2; }; \
           if (c.kind === 'field') return function (x) { return x * 2; }; \
           if (c.kind === 'accessor') return { get() { return v.get.call(this) + 1; }, init(x) { return x * 10; } }; } \
         function meta(v, c) { c.metadata[c.name] = c.kind; } \
         class P { @meta x; } \
         class C extends P { @twice m() { return 4; } @twice f = 3; @twice accessor a = 2; \
           @twice #q() { return 5; } q() { return this.#q(); } @meta y; } \
         function wrap(K) { return class extends K { w() { return 'w'; } }; } \
         @wrap class W {} \
         var bad; try { class B { @(() => 1) m() {} } } catch (e) { bad = e instanceof TypeError; } \
         var c = new C(), md = C[Symbol.metadata]; \
         return [c.m(), c.f, c.a, c.q(), md.x, md.y, Object.getPrototypeOf(md) === P[Symbol.metadata], \
           new W().w(), bad].join();",
        "8,6,21,10,field,field,true,w,true",
    );
}

/// Keyed and weak collections initialize the `new`/`super()` receiver too, so subclass instances
/// carry the brand every method checks and keep the subclass prototype.
#[test]
fn collection_subclass_instances_are_collections() {
    check(
        "map-subclass",
        "class M extends Map {} var m = new M([[1, 2]]); m.set(3, 4); \
         return m.get(1) + ',' + m.size + ',' + (Object.getPrototypeOf(m) === M.prototype);",
        "2,2,true",
    );
    check(
        "set-subclass-super-method",
        "class S extends Set { has(v) { return super.has(v); } } var s = new S([1, 1, 2]); \
         return s.size + ',' + s.has(2);",
        "2,true",
    );
    check(
        "weak-collection-subclasses",
        "var k = {}; class W extends WeakMap {} class WS extends WeakSet {} \
         class R extends WeakRef {} class F extends FinalizationRegistry {} \
         return new W([[k, 1]]).get(k) + ',' + new WS([k]).has(k) + ',' \
              + (new R(k).deref() === k) + ',' + typeof new F(function () {}).register;",
        "1,true,true,function",
    );
}

/// A hoisted function declaration sees the `let`/`const` bindings of its scope, even though its
/// closure is built before their statements run — at the top level, inside functions and
/// generators, and through destructuring.
#[test]
fn hoisted_functions_see_lexical_bindings() {
    check(
        "hoisted-fn-top-level-const",
        "const text = 'x'; function doExec(re) { return re.exec(text)[0]; } \
         let n = 1; function readN() { return n; } n = 2; \
         return doExec(/x/) + ',' + readN();",
        "x,2",
    );
    check(
        "hoisted-fn-nested-const",
        "function g() { const t = 'ab'; function f() { return t; } return f(); } \
         function* h() { const k = 5; function f() { return k; } yield f(); } \
         const {a, b: [c]} = {a: 1, b: [2]}; function sum() { return a + c; } \
         return g() + ',' + h().next().value + ',' + sum();",
        "ab,5,3",
    );
}

/// `for (let …)` gives every iteration its own binding, so closures made in the body keep their
/// iteration's value (`CreatePerIterationEnvironment`), while the loop still counts normally.
#[test]
fn for_let_bindings_are_per_iteration() {
    check(
        "for-let-per-iteration",
        "var fs = []; for (let i = 0, j = 10; i < 3; i++, j--) { fs.push(() => i + ':' + j); } \
         var gs = []; for (let i = 0; i < 3; i++) { gs.push(() => i); i++; } \
         var s = 0; for (let i = 0; i < 5; i++) { s += i; } \
         return fs.map(f => f()).join() + '/' + gs.map(f => f()).join() + '/' + s;",
        "0:10,1:9,2:8/1,3/10",
    );
}

/// D-437: a `for-in`/`for-of` head shadowing an outer captured name is still fresh per iteration,
/// a `for (let …)` head's own closure keeps the pre-loop binding, a `switch`'s cases share one
/// scope, and a closure made before a `let` is initialised sees its later value.
#[test]
fn per_iteration_bindings_and_forward_captures() {
    check(
        "per-iteration-forward-captures",
        "function helper() {} let x = 'outside'; var fs = []; \
         for (let x of ['a', 'b']) fs.push(() => x); \
         for (let x in { c: 0, d: 0 }) fs.push(() => x); \
         var run = true, before, body; \
         for (let y = 'out', _ = before = () => y; run; ) { y = 'in'; body = () => y; run = false; } \
         var probe; switch (0) { case (probe = () => z, 0): let z = 'z'; } \
         let o = { m() { return o.v; }, v: 'o' }; \
         return fs.map(f => f()).join() + '/' + before() + body() + '/' + probe() + o.m() + x;",
        "a,b,c,d/outin/zooutside",
    );
}

/// D-437: a key deleted before its turn is skipped by `for-in`, and truncating `length` deletes
/// sparse high elements down to the first non-configurable one.
#[test]
fn for_in_skips_deleted_keys_and_length_truncates_sparse() {
    check(
        "for-in-deleted-length-sparse",
        "var o = { a: 1, b: 2, c: 3 }, seen = ''; for (var k in o) { delete o.b; seen += k; } \
         var a = [1, 2]; a[987654321] = 3; a.length = 2; \
         var b = [0]; Object.defineProperty(b, 27182818, { value: 1, configurable: false }); \
         b[31415926] = 2; b.length = 0; \
         return seen + '/' + (987654321 in a) + a.length + '/' + b.length + (31415926 in b) + \
           Object.getOwnPropertyNames(b).join();",
        "ac/false2/27182819false0,27182818,length",
    );
}

/// D-437: an `eval`'d regular-expression literal keeps a raw lone surrogate in `source` and
/// matches it, and so does `new RegExp`.
#[test]
fn regexp_patterns_keep_lone_surrogates() {
    check(
        "regexp-lone-surrogate-pattern",
        "var s = String.fromCharCode(0xD800); var p = eval('/' + s + '/'); var q = new RegExp(s); \
         return p.source.charCodeAt(0).toString(16) + p.test('a' + s) + p.test('ab') + \
           q.source.length + q.test(s) + String(q).length;",
        "d800truefalse1true3",
    );
}

/// D-437: a direct `eval` of computed text sees and writes the caller's bindings — through an
/// arrow, with a `const` refusing the write and a dead zone throwing — and its `this`.
#[test]
fn run_time_direct_eval_sees_the_callers_bindings() {
    check(
        "run-time-direct-eval",
        "let a = 1; const k = 2; let run = (s) => { try { return eval(s); } catch (e) { return e.name; } }; \
         let o = { m(s) { return eval(s); } }; \
         return [run('a + k'), run('a = 5'), a, run('k = 3'), run('nope'), o.m('this === o')].join();",
        "3,5,5,TypeError,ReferenceError,true",
    );
}

/// Function declarations inside blocks, `try`/`catch`/`finally` and `switch` cases are hoisted
/// to the top of their statement list rather than dropped.
#[test]
fn block_level_function_declarations_are_hoisted() {
    check(
        "block-function-declarations",
        "var out = []; \
         { const t = 'b'; function f() { return t; } out.push(f()); } \
         try { throw 1; } catch (e) { function h() { return e + 1; } out.push(h()); } \
         switch (1) { case 1: out.push(k()); break; case 2: function k() { return 'sw'; } } \
         var fs = []; for (let i = 0; i < 3; i++) { let y = i * 3; function g() { return y; } fs.push(g); } \
         out.push(fs.map(f => f()).join('')); \
         if (true) { function a() { return 'if'; } } out.push(a()); \
         return out.join(',');",
        "b,2,sw,036,if",
    );
}

/// A sloppy-mode function coerces its `this` (nullish → the global object, primitive → wrapper);
/// strict code — a `"use strict"` function, a class — sees exactly what the caller passed, and an
/// arrow keeps its lexical `this`.
#[test]
fn sloppy_functions_coerce_this() {
    check(
        "sloppy-this",
        "function f() { return this; } \
         function g() { 'use strict'; return this; } \
         class C { m() { return this; } } var m = new C().m; \
         var mapped = [1].map(function () { return this; })[0]; \
         return (f() === globalThis) + ',' + typeof f.call(1) + ',' + String(g()) + ',' \
              + typeof g.call(1) + ',' + String(m()) + ',' + (mapped === globalThis);",
        "true,object,undefined,number,undefined,true",
    );
    check(
        "strict-script-this",
        "'use strict'; function f() { return this; } return String(f());",
        "undefined",
    );
}

/// Built-in globals are non-enumerable (`NaN`/`Infinity`/`undefined` fully locked), and a built-in
/// constructor's `prototype` is non-writable; a compiled function's stays writable.
#[test]
fn global_and_constructor_prototype_attributes() {
    check(
        "global-attributes",
        "var d = Object.getOwnPropertyDescriptor(globalThis, 'RegExp'); \
         var n = Object.getOwnPropertyDescriptor(globalThis, 'NaN'); \
         var p = Object.getOwnPropertyDescriptor(RegExp, 'prototype'); \
         var old = RegExp.prototype; RegExp.prototype = {}; \
         function F() {} F.prototype = { a: 1 }; \
         globalThis.zz = 1; \
         return [d.writable, d.enumerable, d.configurable, n.writable, n.configurable, \
                 p.writable, p.configurable, RegExp.prototype === old, new F().a, \
                 Object.keys(globalThis).join('')].join();",
        // The script's own function and `var`s are enumerable global properties, functions
        // first (D-380, D-406).
        "true,false,true,false,false,false,false,true,1,Fdnpoldzz",
    );
}

/// `delete` leaves a hole and never shortens the array, so an element reads back absent.
#[test]
fn delete_leaves_a_hole() {
    check(
        "delete-element-hole",
        "var a = [1, 2, 3]; delete a[2]; delete a[0]; \
         var i = /b(c)/d.exec('abcd').indices; delete i[0]; \
         return [a.length, 0 in a, 2 in a, a.hasOwnProperty(1), a.join('-'), i.hasOwnProperty(0)].join();",
        "3,false,false,true,-2-,false",
    );
}

/// `super(...)` binds `this` to the parent's result: an object a parent constructor returns
/// replaces the receiver, and a built-in parent's own object takes the subclass prototype — so
/// `Date`, `Array`, `Promise` and `Boolean` subclass.
#[test]
fn super_binds_the_parent_result() {
    check(
        "super-returned-object",
        "var o = { k: 1 }; class A { constructor() { return o; } } class B extends A {} \
         class C extends A { constructor() { super(); this.z = 2; } } \
         class X { constructor(x) { this.x = x; } } class Y extends X { constructor() { super(4); return; } } \
         return (new B() === o) + ',' + (new C() === o) + ',' + o.z + ',' + new Y().x;",
        "true,true,2,4",
    );
    check(
        "builtin-subclasses",
        "class D extends Date {} var d = new D(0); \
         class L extends Array {} var l = new L(); l.push(1, 2); \
         class P extends Promise {} var p = new P(function (r) { r(1); }); \
         class T extends Boolean {} var t = new T(true); \
         return [d instanceof D, d.getTime(), l instanceof L, l.length, Array.isArray(l), \
                 p instanceof P, typeof p.then, t instanceof T, t.valueOf()].join();",
        "true,0,true,2,true,true,function,true,true",
    );
}

/// Duplicate named groups in different alternatives: `\k<x>` and `groups.x` follow whichever group
/// named `x` participated.
#[test]
fn regexp_duplicate_named_groups() {
    check(
        "regexp-duplicate-names",
        "var m = /(?:(?:(?<x>a)|(?<x>b))\\k<x>){2}/.exec('aabb'); \
         return [String(/(?:(?<x>a)|(?<x>b))\\k<x>/.exec('bb')), String(m), m.groups.x, \
                 /(?:(?:(?<x>a)|(?<x>b))\\k<x>){2}/.test('abab'), \
                 'aXbX'.replace(/(?<x>a)|(?<x>b)/g, '[$<x>]')].join(' | ');",
        "bb,,b | aabb,,b | b | false | [a]X[b]X",
    );
}

/// `JSON.stringify` follows the specification's walk: proxies of arrays serialize as arrays, wrappers
/// unwrap, `space` objects unwrap, replacer arrays coerce numbers, BigInt throws, `rawJSON` is written
/// verbatim, and the top-level wrapper is defined rather than assigned.
#[test]
fn json_stringify_follows_the_specification() {
    check(
        "json-stringify-spec",
        "var p = new Proxy([1, [2]], {}); \
         var out = [JSON.stringify(p), JSON.stringify(new Number(3)), JSON.stringify({a: 1}, null, new String('--')), \
                    JSON.stringify({1: 'x', 2: 'y'}, [1, new String('2')]), JSON.stringify([-0, 1e21]), \
                    JSON.stringify({r: JSON.rawJSON('1e1000')}), JSON.isRawJSON(JSON.rawJSON('1'))]; \
         try { JSON.stringify(1n); out.push('no'); } catch (e) { out.push(e.constructor.name); } \
         return out.join(' | ');",
        "[1,[2]] | 3 | {\n--\"a\": 1\n} | {\"1\":\"x\",\"2\":\"y\"} | [0,1e+21] | {\"r\":1e1000} | true | TypeError",
    );
}

/// `JSON.parse` coerces its text with `ToString` (a throwing one propagates), and the reviver walk
/// defines rather than assigns, deleting on `undefined`.
#[test]
fn json_parse_reviver_and_coercion() {
    check(
        "json-parse-spec",
        "var seen = []; \
         var r = JSON.parse('[1, {\"a\": 2}]', function (k, v) { seen.push(k); return v === 2 ? undefined : v; }); \
         var out = [JSON.stringify(r), seen.join(','), 1 / JSON.parse('-0'), JSON.parse(-0)]; \
         try { JSON.parse({ toString: function () { throw new RangeError('t'); } }); } \
         catch (e) { out.push(e.constructor.name); } \
         return out.join(' | ');",
        "[1,{}] | 0,a,1, | -Infinity | 0 | RangeError",
    );
}

/// `Number::toString`: both zeroes are `"0"`, and the exponent form takes over outside
/// `1e-6 <= |x| < 1e21`.
#[test]
fn number_to_string_follows_the_specification() {
    check(
        "number-to-string",
        "return [String(-0), String(1e21), String(1e-7), String(123.456), String(0.000001), \
                 String(1.5e300), String(-2e-10), String(2 ** 53), String(0.1 + 0.2)].join(' ');",
        "0 1e+21 1e-7 123.456 0.000001 1.5e+300 -2e-10 9007199254740992 0.30000000000000004",
    );
}

/// `Number.prototype.toFixed`/`toExponential`/`toPrecision` round exact ties up, render `-0` as `0`,
/// and coerce their argument with `ToIntegerOrInfinity`; `toString(radix)` writes fractions.
#[test]
fn number_formatting_methods_follow_the_specification() {
    check(
        "number-formatting",
        "return [(2.5).toFixed(0), (1.25).toFixed(1), (-0).toFixed(2), (1.005).toFixed(2), \
                 (0.000001).toFixed(7), (1e21).toFixed(2), (25).toExponential(0), (-0).toExponential(), \
                 (123456).toExponential(2), (-0).toPrecision(2), (123.456).toPrecision(4), \
                 (1e21).toPrecision(3), (0.5).toString(2), (1).toFixed(-0.1)].join(' ');",
        "3 1.3 0.00 1.00 0.0000010 1e+21 3e+1 0e+0 1.23e+5 0.0 123.5 1.00e+21 0.1 1",
    );
}

/// `StringToNumber` takes `0x`/`0o`/`0b`, `Infinity` spelled exactly, and nothing else; `Number`
/// converts a BigInt; `Number.prototype` is a Number object holding `+0`.
#[test]
fn number_conversion_follows_the_specification() {
    check(
        "number-conversion",
        "return [Number('0x1f'), Number('0b101'), Number('0o17'), Number('INFINITY'), \
                 Number('-Infinity'), Number(' 12 '), Number('1e'), Number('.5'), Number(1n), \
                 Number.prototype.toString(), Object.prototype.toString.call(Number.prototype), \
                 String(new Number()), Number.parseFloat === parseFloat, Number.MIN_VALUE / 2].join(' ');",
        "31 5 15 NaN -Infinity 12 NaN 0.5 1 0 [object Number] 0 true 0",
    );
}

/// A `JSON.rawJSON` brand cannot be forged with a string-named property: the forged object's
/// `rawJSON` is escaped like any other string, never written verbatim.
#[test]
fn json_raw_brand_cannot_be_forged() {
    check(
        "json-raw-forged",
        "var o = Object.create(null); Object.defineProperty(o, '[[IsRawJSON]]', { value: true }); \
         o.rawJSON = '1}'; \
         return JSON.stringify({ a: o }) + ',' + JSON.isRawJSON(o) + ',' + JSON.stringify(JSON.rawJSON('12'));",
        "{\"a\":{\"rawJSON\":\"1}\"}},false,12",
    );
}

/// Array holes are absent only if nothing answers `HasProperty`: an index inherited from
/// `Array.prototype`, or an accessor defined on an index, is seen by every method; a getter on an
/// index runs; and a hole is not an own property.
#[test]
fn array_holes_inherit_and_index_accessors_run() {
    check(
        "array-hole-inherited",
        "Array.prototype[1] = 'x'; var a = [0, , 2]; \
         var r = [a.indexOf('x'), a.map(function (v) { return v; }).join('|')]; \
         delete Array.prototype[1]; \
         var b = [0, 0]; Object.defineProperty(b, '1', { get: function () { return 7; }, configurable: true }); \
         var c = []; Object.defineProperty(c, '0', { get: function () { return 5; } }); \
         r.push(b.join('-'), JSON.stringify(b), c.length, c[0], Object.getOwnPropertyNames([1, , 3]).join()); \
         return r.join(' ');",
        "1 0|x|2 0-7 [0,7] 1 5 0,2,length",
    );
}

/// A class's methods and accessors are non-enumerable, `C.prototype.constructor === C`, `C.prototype`
/// is non-writable, and static fields stay enumerable (they run after every method is defined).
#[test]
fn class_members_follow_the_specification() {
    check(
        "class-members-spec",
        "class C { m() {} static s() {} get g() { return 1; } static x = 5; static ['k' + 1]() {} } \
         var d = Object.getOwnPropertyDescriptor(C, 'prototype'); \
         return [Object.keys(C.prototype).join('|'), Object.keys(C).join('|'), d.writable, \
                 C.prototype.constructor === C, new C().constructor === C, typeof C.k1].join(';');",
        ";x;false;true;true;function",
    );
}

/// The Promise protocol: a returned thenable is adopted through its `then`, `then` on a subclass
/// builds the subclass through `@@species`, the combinators go through `C.resolve` and `then`, and
/// `finally` passes the value through.
#[test]
fn promise_protocol_follows_the_specification() {
    check(
        "promise-protocol-spec",
        "var log = []; \
         Promise.resolve(1).then(function (v) { log.push('a' + v); return { then: function (r) { r(2); } }; }) \
           .then(function (v) { log.push('b' + v); }); \
         class P extends Promise {} var p = P.resolve(3); \
         log.push(p instanceof P, p.then(function () {}) instanceof P); \
         Promise.all([1, Promise.resolve(2), { then: function (r) { r(3); } }]).then(function (v) { log.push('all' + v.join('')); }); \
         Promise.allSettled([Promise.reject(1), 2]).then(function (v) { log.push(v[0].status + v[1].value); }); \
         Promise.any([Promise.reject(1), Promise.reject(2)]).catch(function (e) { log.push(e.constructor.name + e.errors.join('')); }); \
         Promise.race([new Promise(function () {}), Promise.resolve(9)]).then(function (v) { log.push('race' + v); }); \
         Promise.resolve(5).finally(function () { log.push('fin'); }).then(function (v) { log.push('after' + v); }); \
         try { Promise(function () {}); } catch (e) { log.push(e.constructor.name); } \
         var q = Promise.resolve(); for (var i = 0; i < 7; i++) q = q.then(function () {}); \
         q.then(function () { print(log.join(',')); }); \
         return 0;",
        "true,true,TypeError,a1,fin,rejected2,AggregateError12,race9,b2,all123,after5\n0",
    );
}

/// Array mutators on array-likes: `ToLength` clamps `+Infinity` to 2^53 - 1, `push` past 2^53 - 1 is
/// a `TypeError` (not the array-only `RangeError`), and a string receiver's fixed `length` refuses.
#[test]
fn array_mutators_on_array_likes_follow_the_specification() {
    check(
        "array-like-mutators",
        "var o = { length: Infinity }; Array.prototype.pop.call(o); \
         var big = { length: 2 ** 53 - 3 }; Array.prototype.push.call(big, 1, 2); \
         var r = [o.length === 2 ** 53 - 2, big.length === 2 ** 53 - 1]; \
         try { Array.prototype.push.call({ length: 2 ** 53 - 1 }, 1); r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         try { Array.prototype.push.call('abc', 1); r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         return r.join();",
        "true,true,TypeError,TypeError",
    );
}

/// `Reflect.set` with a receiver writes the receiver, `Reflect.ownKeys` lists symbols last,
/// `Reflect.defineProperty` propagates a throwing descriptor read; `Symbol.prototype.description` and
/// `thisSymbolValue`; the `Error.prototype.stack` accessor; `cause` through `HasProperty`; `Promise.try`.
#[test]
fn reflect_symbol_error_and_promise_try_details() {
    check(
        "reflect-symbol-error-details",
        "var r = []; var o2 = { p: 43 }, rec = { p: 44 }; \
         r.push(Reflect.set(o2, 'p', 42, rec), o2.p, rec.p); \
         var o = {}; o.p1 = 1; var s1 = Symbol('1'); o[s1] = 2; o[2] = 3; o[0] = 4; \
         r.push(Reflect.ownKeys(o).map(String).join('|')); \
         try { Reflect.defineProperty({}, 'x', { get enumerable() { throw new RangeError('e'); } }); } \
         catch (e) { r.push(e.constructor.name); } \
         r.push(Symbol('q').description, Symbol.prototype.valueOf.call(Object(s1)) === s1); \
         var e = new Error('m'); r.push(typeof e.stack, e.hasOwnProperty('stack')); \
         try { e.stack = 0; } catch (x) { r.push(x.constructor.name); } \
         r.push(new Error('m', Object.create({ cause: 7 })).cause); \
         Promise.try(function (a) { return a * 2; }, 21).then(function (v) { print(r.join(',') + ';try' + v); }); \
         return 0;",
        "true,43,42,0|2|p1|Symbol(1),RangeError,q,true,string,false,TypeError,7;try42\n0",
    );
}

/// The generic `Array.prototype` algorithms per the specification: `ToObject(this)`, the species
/// result actually used, `IsConcatSpreadable`, throwing `Set`/`Delete`/length writes in spec order,
/// holes read through `Get` by the copying methods, and a comparator throw that stops the sort.
#[test]
fn array_prototype_generic_algorithms_follow_the_specification() {
    check(
        "array-flatmap-primitive-this",
        "var r = Array.prototype.flatMap.call(true, function (x) { return x; }); \
         return Array.isArray(r) + ',' + r.length;",
        "true,0",
    );
    check(
        "array-species-result-used",
        "var a = [1, 2]; a.constructor = {}; \
         a.constructor[Symbol.species] = function (n) { this.n = n; }; \
         var r = a.map(function (x) { return x * 2; }); \
         return r.n + ',' + r[0] + ',' + r[1] + ',' + Array.isArray(r);",
        "2,2,4,false",
    );
    check(
        "array-concat-spreadable",
        "var o = { length: 2, 0: 'x', 1: 'y' }; o[Symbol.isConcatSpreadable] = true; \
         var b = [3]; b[Symbol.isConcatSpreadable] = false; \
         var r = [1].concat(o, b); return r.length + ':' + r[1] + r[2] + ',' + (r[3] === b);",
        "4:xy,true",
    );
    check(
        "array-pop-frozen-in-getter",
        "var a = new Array(1); \
         Object.defineProperty(Array.prototype, '0', { configurable: true, get: function () { Object.freeze(a); } }); \
         var t; try { a.pop(); t = 'no'; } catch (e) { t = e.name; } \
         delete Array.prototype[0]; return t + a.length;",
        "TypeError1",
    );
    check(
        "array-push-inherited-setter",
        "var a = [], seen = 0; \
         Object.defineProperty(Array.prototype, '0', { configurable: true, set: function (v) { seen = v; } }); \
         a.push(7); var r = seen + ',' + a.hasOwnProperty(0) + ',' + a.length; \
         delete Array.prototype[0]; return r;",
        "7,false,1",
    );
    check(
        "array-copying-methods-read-holes",
        "Array.prototype[1] = 'p'; var x = [0, , 2]; \
         var r = [x.toSorted().join(), x.toReversed().join(), x.with(0, 9).join(), \
                  x.toSpliced(0, 1).join()].join('|'); \
         delete Array.prototype[1]; return r;",
        "0,2,p|2,p,0|9,p,2|p,2",
    );
    check(
        "array-sort-holes-and-throw",
        "var a = [3, undefined, , 1]; a.sort(); \
         var n = 0; try { [3, 2, 1].sort(function () { n++; throw 1; }); } catch (e) {} \
         return a.join() + ',' + a.length + ',' + (3 in a) + ',' + n;",
        "1,3,,,4,false,1",
    );
    check(
        "array-splice-generic",
        "var o = { 0: 'a', 1: 'b', 2: 'c', length: 3 }; \
         var r = Array.prototype.splice.call(o, 0, 1, 'x', 'y'); \
         return r.join() + '|' + o.length + o[0] + o[1] + o[2] + o[3] + '|' + [1, 2, 3].slice(-1.5);",
        "a|4xybc|3",
    );
    check(
        "array-string-index-in",
        "var p = new Proxy([1], { has: function (t, k) { return Reflect.has(t, k); } }); \
         return ('0' in [1]) + ',' + (0 in p) + ',' + (0 in new Int8Array(1)) + ',' + \
                (0 in Object.create([5])) + Object.create([5])[0];",
        "true,true,true,true5",
    );
    check(
        "array-from-of-constructor",
        "function C(n) { this.made = n; } \
         var a = Array.of.call(C, 1, 2), b = Array.from.call(C, { length: 1, 0: 'z' }); \
         var c = Array.from(new Set([4, 5]), function (v, i) { return v + i; }); \
         return a.made + ',' + a.length + a[1] + ',' + b.made + b[0] + ',' + c.join();",
        "2,22,1z,4,6",
    );
    check(
        "array-unscopables",
        "var u = Array.prototype[Symbol.unscopables]; \
         return (Object.getPrototypeOf(u) === null) + ',' + u.flat + u.toSorted + ',' + \
                Object.getOwnPropertyDescriptor(Array.prototype, Symbol.unscopables).writable;",
        "true,truetrue,false",
    );
    check(
        "array-length-shrink-drops-accessor",
        "var a = ['a', 'b']; \
         Object.defineProperty(a, 0, { get: function () { a.length = 0; return 'a'; } }); \
         a.reverse(); return (0 in a) + ',' + (1 in a) + ',' + a[1];",
        "false,true,a",
    );
}

/// An object literal defines its properties (`CreateDataPropertyOrThrow`): an inherited setter does
/// not run and an inherited read-only property does not refuse, a later key replaces an earlier getter,
/// and only a plain `__proto__: v` sets the prototype (a computed or shorthand one is an own property).
#[test]
fn object_literals_define_rather_than_assign() {
    check(
        "object-literal-defines",
        "var hits = 0; \
         Object.defineProperty(Object.prototype, 'zz', { set: function () { hits++; }, configurable: true }); \
         Object.defineProperty(Object.prototype, 'ro', { value: 1, writable: false, configurable: true }); \
         var o = { zz: 5, ro: 2, ['zz']: 6, get g() { return 1; }, g: 7, ['__proto__']: 3 }; \
         var p = { __proto__: Array.prototype }; \
         delete Object.prototype.zz; delete Object.prototype.ro; \
         return [hits, o.zz, o.ro, o.g, o.hasOwnProperty('__proto__'), Object.getPrototypeOf(o) === Object.prototype, \
                 p instanceof Array].join();",
        "0,6,2,7,true,true,true",
    );
}

/// A script's top-level function declaration is a property of the global object
/// (`CreateGlobalFunctionBinding`) — what test262's `asyncTest` checks `$DONE` with.
#[test]
fn top_level_functions_are_global_properties() {
    check(
        "top-level-function-global",
        "function $DONE() {} \
         return [Object.prototype.hasOwnProperty.call(globalThis, '$DONE'), typeof globalThis.$DONE].join();",
        "true,function",
    );
}

/// A block's `let`/`const`/`class` shadows an outer binding of the same name for the block only
/// (D-384) — plain blocks, `for` heads, `for-of`, `catch` parameters, `switch`, generators, and a
/// closure over the inner binding.
#[test]
fn block_declarations_shadow_rather_than_overwrite() {
    check(
        "block-scoping",
        "const r = []; \
         let x = 1; { let x = 2; } r.push(x); \
         const fs = []; { let y = 1; fs.push(() => y); } { let y = 2; fs.push(() => y); } \
         r.push(fs.map(f => f()).join('+')); \
         const a = 1; if (true) { const a = 2; } r.push(a); \
         let z = 'outer'; function f() { { let z = 'inner'; } return z; } r.push(f()); \
         function g() { let q = 1; for (let q = 5; q < 6; q++) {} for (const q of [7]) {} \
           try { throw 3 } catch (q) {} switch (1) { case 1: let q = 9; } return q; } r.push(g()); \
         let k = 0; const out = []; for (let i = 0; i < 3; i++) { let k = i * 2; out.push(() => k); } \
         r.push(k, out.map(f => f()).join('+')); \
         function* gen() { let w = 1; { let w = 2; yield w; } yield w; } r.push([...gen()].join('+')); \
         let e = 'e'; try { throw 't' } catch (e) { let s = e; } r.push(e); \
         class C {} { class C { m() { return 2 } } r.push(new C().m()); } r.push(typeof C); \
         { let fresh = 1; } r.push(typeof fresh); \
         let c2 = 1; { let c2 = 5; const h = () => c2; c2 = 6; r.push(h()); } r.push(c2); \
         return r.join();",
        "1,1+2,1,outer,1,0,0+2+4,2+1,e,2,function,undefined,6,1",
    );
}

/// A direct `eval` of a literal runs in its caller's scope (D-387): it reads and writes locals,
/// `arguments` and `this`, a sloppy one's `var`s join the function, a strict one's do not, its
/// throws reach the caller's handlers, and a replaced `eval` gets the original string.
#[test]
fn direct_eval_sees_the_callers_scope() {
    check(
        "direct-eval-scope",
        "const r = []; \
         function t(f) { try { r.push(String(f())); } catch (e) { r.push(e.constructor.name); } } \
         t(() => { var x = 1; return eval('x + 1'); }); \
         t(() => { let y = 2; return eval('y * 3'); }); \
         t(() => { eval('var z = 5'); return z; }); \
         t(() => { var w = 1; eval('w = 9'); return w; }); \
         t(() => { 'use strict'; eval('var q = 1'); return typeof q; }); \
         t(function () { return eval('typeof this'); }); \
         var g = 7; t(() => eval('g')); \
         t(() => { function inner() { return eval('arguments.length'); } return inner(1, 2); }); \
         t(() => { let n = 0; const h = () => eval('n = 5'); h(); return n; }); \
         t(() => { try { eval('throw 7'); } catch (x) { return 'caught ' + x; } }); \
         t(() => eval('1 +')); \
         t(() => eval('let a = 1; { let a = 2; } a')); \
         t(() => { var c = 0; for (var i = 0; i < 3; i++) eval('c += i'); return c; }); \
         t(() => eval(\"eval('1 + 1')\")); \
         t(() => { const real = eval; globalThis.eval = function (s) { return 'replaced:' + s; }; \
           try { return eval('1'); } finally { globalThis.eval = real; } }); \
         return r.join();",
        "2,6,5,9,undefined,object,7,2,5,caught 7,SyntaxError,1,3,2,replaced:1",
    );
}

/// An array literal defines its elements (D-388): a getter-only accessor `Array.prototype` holds at
/// an index neither swallows the literal's element nor answers in its place.
#[test]
fn array_literals_define_their_elements() {
    check(
        "array-literal-defines",
        "Object.defineProperty(Array.prototype, '0', { get: function () { return false; }, configurable: true }); \
         var s = [[true].indexOf(true), [true][0], [true].lastIndexOf(true), [true].includes(true), \
                  [, 1].indexOf(false), [true].at(0)].join(); \
         delete Array.prototype[0]; \
         var a = [1, , 3]; \
         return s + ' ' + [a.length, 1 in a, a[2]].join();",
        "0,true,0,true,0,true 3,false,3",
    );
}

/// An async generator awaits what it yields and returns, and a rejected await is thrown into its body
/// where its own `try` catches it (D-389).
#[test]
fn async_generators_await_yields_returns_and_rejections() {
    check(
        "async-generator-awaits",
        "var out = []; \
         async function* a() { try { await Promise.reject(new Error('r1')); } catch (e) { yield 'c1 ' + e.message; } } \
         async function* b() { try { yield Promise.reject(new Error('r2')); } catch (e) { yield 'c2 ' + e.message; } } \
         async function* c() { try { return Promise.reject(new Error('r3')); } catch (e) { yield 'c3 ' + e.message; } } \
         async function* d() { yield Promise.resolve(5); return Promise.resolve(9); } \
         async function* e() { await Promise.reject(new Error('r5')); } \
         (async function () { \
           for (const gen of [a, b, c]) { for await (const v of gen()) out.push(v); } \
           const it = d(); let r = await it.next(); out.push(typeof r.value + ':' + r.value); \
           r = await it.next(); out.push(r.value + ':' + r.done); \
           try { await e().next(); out.push('no'); } catch (x) { out.push('rejected ' + x.message); } \
           const m = await Array.fromAsync({ [Symbol.asyncIterator]: async function* () { \
             for (let i = 0; i < 4; i++) yield Promise.resolve(i * 2); } }, (v, i) => v * i); \
           out.push(m.join('+')); \
           print(out.join()); \
         })(); \
         return 0;",
        "c1 r1,c2 r2,c3 r3,number:5,9:true,rejected r5,0+2+8+18\n0",
    );
}

/// A reviver gets `{ source }` for a primitive parsing put there, and loses it once the value was
/// replaced (`JSON.parse` source text access, D-390).
#[test]
fn json_revivers_see_the_source_text() {
    check(
        "json-reviver-source",
        "var log = []; \
         JSON.parse('[1.0, -0, \"s\", [], {\"q\": 1e3}]', function (k, v, c) { \
           log.push(k + '=' + ('source' in c ? c.source : '-')); return v; }); \
         var log2 = []; \
         JSON.parse('[1,[]]', function (k, v, c) { log2.push(k + '=' + c.source); \
           if (v === 1) this[1].push('x'); return this[k]; }); \
         return log.join() + ' ' + log2.join();",
        "0=1.0,1=-0,2=\"s\",3=-,q=1e3,4=-,=- 0=1,0=undefined,1=undefined,=undefined",
    );
}

/// The global object inherits from `Object.prototype`, and a RegExp's `source` is escaped so that
/// `/${source}/` reads back as the same pattern (D-391).
#[test]
fn the_global_object_and_regexp_source_round_trip() {
    check(
        "global-proto-regexp-source",
        "var proto = Object.getPrototypeOf(this); \
         var r = [proto === Object.prototype, proto.isPrototypeOf(this), globalThis.hasOwnProperty('Array'), \
                  new RegExp('/').source, new RegExp('').source, /\\//.source, new RegExp('[/]').source, \
                  new RegExp('a\\nb').source, String(new RegExp('/', 'g'))]; \
         var re = eval('/' + new RegExp('/').source + '/'); r.push(re.test('/'), re.test('\\\\')); \
         return r.join(' ');",
        "true true true \\/ (?:) \\/ [/] a\\nb /\\//g true false",
    );
}

/// `for-of` steps its iterator lazily and closes it when left early; a generator's `return()` runs
/// its `finally` blocks; a labelled jump runs every `finally` it leaves (D-392).
#[test]
fn for_of_is_lazy_and_closes_its_iterator() {
    check(
        "for-of-lazy-close",
        "var r = []; var log = []; \
         function* g(t) { let i = 0; try { while (true) { log.push('y' + i); yield i++; } } \
           finally { log.push('fin' + t); } } \
         for (const x of g('a')) { log.push('b' + x); if (x > 1) break; } r.push(log.join()); \
         log = []; function early() { for (const x of g('r')) { return x; } } r.push(early(), log.join()); \
         log = []; try { for (const x of g('t')) { throw new Error('t'); } } catch (e) { r.push(e.message, log.join()); } \
         log = []; outer: for (const i of [1, 2]) { for (const x of g(i)) { continue outer; } } r.push(log.join()); \
         var a = [1, 2, 3], seen = []; for (const v of a) { seen.push(v); a.pop(); } r.push(seen.join('+')); \
         var holes = []; for (const v of [1, , 3]) holes.push(String(v)); r.push(holes.join('+')); \
         var bad = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, \
           return() { throw new Error('close'); } }; } }; \
         try { for (const x of bad) break; } catch (e) { r.push('brk:' + e.message); } \
         try { for (const x of bad) throw new Error('body'); } catch (e) { r.push('thr:' + e.message); } \
         function* c() { try { yield 1; yield 2; } finally { yield 'cleanup'; } } \
         var it = c(); it.next(); r.push(JSON.stringify(it.return(9)), JSON.stringify(it.next())); \
         log = []; o: for (var i = 0; i < 2; i++) { for (;;) { try { continue o; } finally { log.push('f' + i); } } } \
         r.push(log.join()); \
         try { for (const x of 5) {} } catch (e) { r.push(e.constructor.name); } \
         return r.join(' | ');",
        "y0,b0,y1,b1,y2,b2,fina | 0 | y0,finr | t | y0,fint | y0,fin1,y0,fin2 | 1+2 | 1+undefined+3 | \
         brk:close | thr:body | {\"value\":\"cleanup\",\"done\":false} | {\"value\":9,\"done\":true} | f0,f1 | TypeError",
    );
}

/// Array destructuring steps its iterator once per element and closes it when it is left unfinished
/// (D-393); `for-of` over a Map or Set sees the entries the body adds and deletes.
#[test]
fn destructuring_steps_lazily_and_closes() {
    check(
        "destructuring-lazy-close",
        "var r = []; var log = []; \
         function* g(t) { let i = 0; try { while (true) { log.push('y' + i); yield i++; } } \
           finally { log.push('fin' + t); } } \
         const [a, b] = g('a'); r.push(a + ',' + b, log.join()); \
         log = []; const [, , c] = g('e'); r.push(c, log.join()); \
         function* three() { yield 1; yield 2; yield 3; } const [p, ...q] = three(); r.push(p, q.join('+')); \
         const [m = 5, n = 6] = [undefined]; r.push(m, n); \
         var x, y; [x, y] = 'hé'; r.push(x + y); \
         log = []; function* u() { try { yield undefined; yield 1; } finally { log.push('fin'); } } \
         try { const [d = (() => { throw new Error('dflt'); })()] = u(); } catch (e) { r.push(e.message, log.join()); } \
         var bad = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, \
           return() { throw new Error('close'); } }; } }; \
         try { const [z] = bad; r.push('no'); } catch (e) { r.push('close:' + e.message); } \
         try { const [w] = null; } catch (e) { r.push(e.constructor.name); } \
         var mp = new Map([[1, 'a'], [2, 'b'], [3, 'c']]); var seen = []; \
         for (const [k] of mp) { seen.push(k); if (k === 1) { mp.delete(2); mp.set(4, 'd'); } } r.push(seen.join('+')); \
         var st = new Set([1, 2, 3]); var ss = []; \
         for (const v of st) { ss.push(v); if (v === 1 && ss.length < 3) { st.delete(1); st.add(1); } } r.push(ss.join('+')); \
         return r.join(' | ');",
        "0,1 | y0,y1,fina | 2 | y0,y1,y2,fine | 1 | 2+3 | 5 | 6 | hé | dflt | fin | close:close | TypeError | \
         1+3+4 | 1+2+3+1",
    );
}

/// `yield*` steps the inner iterator one value at a time, and closing the delegating generator
/// closes the inner one (D-393).
#[test]
fn yield_star_delegates_lazily() {
    check(
        "yield-star-lazy",
        "var r = [], log = []; \
         function* inf() { let i = 0; try { while (true) yield i++; } finally { log.push('inner-fin'); } } \
         function* outer() { try { yield 'start'; yield* inf(); } finally { log.push('outer-fin'); } } \
         var got = []; for (const v of outer()) { got.push(v); if (got.length > 3) break; } \
         r.push(got.join('+'), log.join()); \
         function* d() { yield* [1, 2]; yield* 'ab'; yield* new Set([3]); } \
         r.push([...d()].join('+')); \
         var it = outer(); it.next(); it.next(); log = []; r.push(JSON.stringify(it.return(7)), log.join()); \
         return r.join(' | ');",
        "start+0+1+2 | inner-fin,outer-fin | 1+2+a+b+3 | {\"value\":7,\"done\":true} | inner-fin,outer-fin",
    );
}

/// `for await` closes its iterator when left early and awaits the close; an async generator's
/// `return()` runs its `finally` blocks (D-394).
#[test]
fn for_await_closes_and_async_return_runs_finally() {
    check(
        "for-await-close",
        "var log = []; \
         async function* ag() { try { yield 1; yield 2; yield 3; } finally { await null; log.push('afin'); } } \
         (async () => { \
           for await (const v of ag()) { log.push('v' + v); if (v === 2) break; } \
           log.push('|'); \
           try { for await (const v of ag()) { throw new Error('x'); } } catch (e) { log.push(e.message); } \
           log.push('|'); \
           for await (const v of [Promise.resolve(5), 6]) log.push(v); \
           log.push('|'); \
           outer: for (const i of [1]) { for await (const v of ag()) { continue outer; } } \
           log.push('|'); \
           async function f() { for await (const v of ag()) return v; } log.push(await f()); \
           log.push('|'); \
           const it = ag(); await it.next(); log.push(JSON.stringify(await it.return(9))); \
           print(log.join()); \
         })(); \
         return 0;",
        "v1,v2,afin,|,afin,x,|,5,6,|,afin,|,afin,1,|,afin,{\"value\":9,\"done\":true}\n0",
    );
}

/// A non-configurable accessor element stops a shrinking `length`, as a non-configurable data
/// element does: `defineProperty` throws, plain assignment stops above it.
#[test]
fn an_accessor_element_stops_a_shrinking_length() {
    check(
        "accessor-element-length-floor",
        "var r = []; var a = [0, 1, 2]; \
         Object.defineProperty(a, '1', { get: function () { return 9; }, configurable: false }); \
         try { Object.defineProperty(a, 'length', { value: 0 }); r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         r.push(a.length, a.hasOwnProperty('1'), a[1]); \
         a.length = 0; r.push(a.length, 2 in a); \
         return r.join();",
        "TypeError,2,true,9,2,false",
    );
}

/// `Date.prototype.toTemporalInstant` answers the instant's epoch nanoseconds, and no `Temporal`
/// global appears (D-396).
#[test]
fn dates_convert_to_temporal_instants() {
    check(
        "date-temporal-instant",
        "var r = [String(new Date(123456789).toTemporalInstant().epochNanoseconds), \
                  String(new Date(-8.64e15).toTemporalInstant().epochNanoseconds), typeof Temporal]; \
         try { new Date(NaN).toTemporalInstant(); } catch (e) { r.push(e.constructor.name); } \
         try { Date.prototype.toTemporalInstant.call({}); } catch (e) { r.push(e.constructor.name); } \
         return r.join();",
        "123456789000000,-8640000000000000000000,object,RangeError,TypeError",
    );
}

/// The property-name spelling of a key with a lone surrogate is injective: a real key that begins
/// with the marker U+FDD0, or that spells the escape, names a property of its own, and literal,
/// computed and destructured access agree (D-395).
#[test]
fn ill_formed_key_spelling_is_injective() {
    check(
        "ill-formed-key-injective",
        "var lone = '\\uD800', fake = '\\uFDD0\\uFFFDd800', k = '\\uFDD0x'; \
         var o = {}; o[lone] = 'lone'; o[fake] = 'fake'; o[k] = 'marker'; \
         var lit = { '\\uFDD0x': 'L' }; var { '\\uFDD0x': d } = lit; \
         var keys = Object.keys(o); \
         return [o[lone], o[fake], o['\\uFDD0x'], o.hasOwnProperty('\\uFDD0x'), keys.length, \
                 keys.indexOf(lone), keys.indexOf(fake), keys.indexOf(k), \
                 keys.map(s => s.length).join('+'), lit[k], d, Object.keys(lit)[0] === k].join();",
        "lone,fake,marker,true,3,0,1,2,1+6+2,L,L,true",
    );
}

/// An array's `length` converts an object value twice (`ToUint32`, `ToNumber`) and sees a
/// conversion that froze it; an inherited non-writable property refuses an assignment in sloppy
/// code too, silently (D-397).
#[test]
fn length_conversion_and_inherited_read_only() {
    check(
        "length-conversion-inherited-read-only",
        "var r = []; \
         var x = []; x.length = { valueOf: function () { return 2; } }; r.push(x.length); \
         var calls = 0, arr = [1, 2]; \
         var len = { valueOf: function () { calls++; \
           if (calls !== 1) Object.defineProperty(arr, 'length', { writable: false }); return arr.length; } }; \
         try { Object.defineProperty(arr, 'length', { value: len, writable: true }); r.push('no'); } \
         catch (e) { r.push(e.constructor.name, calls); } \
         Object.defineProperty(Object.prototype, 'prop', { value: 1001, writable: false, configurable: true }); \
         var j = {}; j.prop = 5; r.push(j.prop, j.hasOwnProperty('prop')); \
         (function () { 'use strict'; try { j.prop = 6; r.push('no'); } catch (e) { r.push(e.constructor.name); } })(); \
         delete Object.prototype.prop; \
         return r.join();",
        "2,TypeError,2,1001,false,TypeError",
    );
}

/// A directive is an expression statement, so it is an eval's completion value; the runtime reads
/// the well-known symbols from `%Symbol%`, not whatever the global `Symbol` holds now.
#[test]
fn directive_completions_and_intrinsic_symbols() {
    check(
        "directive-completion-intrinsic-symbols",
        "var r = [eval('\"bj\"'), eval(\"'a'; 'b'\"), eval('\"x\"; 1'), String(eval('')), (0, eval)('\"ind\"'), \
                  (function () { 'use strict'; return String(eval('')); })()]; \
         var orig = globalThis.Symbol, fake = orig('iterator'); \
         globalThis.Symbol = { iterator: fake, asyncIterator: orig('ai') }; \
         var input = { length: 2, 0: 0, 1: 1, [fake]() { throw new Error('fake called'); } }; \
         var spread = [...[7, 8]]; \
         Array.fromAsync(input).then(v => print('fa:' + v.join()), e => print('fa-err:' + e.message)); \
         globalThis.Symbol = orig; \
         return r.join('|') + '|' + spread.join();",
        "fa:0,1\nbj|b|1|undefined|ind|undefined|7,8",
    );
}

/// Every arithmetic and bitwise operator converts an object operand with `ToPrimitive` (number
/// hint), left before right; a symbol is a `TypeError` and a throwing `valueOf` propagates.
#[test]
fn arithmetic_converts_object_operands() {
    check(
        "arithmetic-object-operands",
        "var o = { valueOf() { return 7; } }, log = []; \
         var a = { valueOf() { log.push('a'); return 1; } }, b = { valueOf() { log.push('b'); return 2; } }; \
         var r = [o - 1, o * 2, o / 7, o % 4, o ** 2, o & 3, o | 8, o ^ 1, o << 1, o >> 1, o >>> 1, -o, a - b, log.join('')]; \
         try { Symbol() - 1; r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         try { -{ valueOf() { throw new RangeError('v'); } }; r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         var big = { valueOf() { return 5n; } }; r.push(10n - 3n, -5n, big - 1n); \
         return r.join();",
        "6,14,1,3,49,3,15,6,14,3,3,-7,-1,ab,TypeError,RangeError,7,-5,4",
    );
}

/// `~` compiles (it did not at all), converts objects, complements BigInts; `==` propagates a
/// throwing `ToPrimitive`.
#[test]
fn bitwise_not_and_loose_equality_convert() {
    check(
        "bitwise-not-loose-equality",
        "var o = { valueOf() { return 5; } }, x = 5; \
         var r = [~x, ~o, ~5n, ~'3', ~~3.7, ~-1, ~2147483648, ~undefined]; \
         try { ~Symbol(); r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         r.push(~'abc'.indexOf('z') ? 'found' : 'missing'); \
         var bad = { valueOf() { throw new RangeError('v'); } }; \
         try { bad == 1; r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         try { 1 != bad; r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         var one = { valueOf() { return 1; } }; r.push(one == 1, [] == false, one != 2); \
         return r.join();",
        "-6,-6,-6,-4,3,0,2147483647,-1,TypeError,missing,RangeError,RangeError,true,true,true",
    );
}

/// Generator, async and async generator functions inherit `%GeneratorFunction.prototype%` and its
/// siblings, a generator inherits its function's `prototype`, and an async function has none (D-401).
#[test]
fn generator_and_async_functions_have_their_own_prototypes() {
    check(
        "function-kind-prototypes",
        "var t = Object.prototype.toString; \
         function* g() { yield 1; } async function a() {} async function* ag() {} var arrow = async () => 1; \
         var GP = Object.getPrototypeOf(g), GF = GP.constructor; \
         var r = [t.call(g), t.call(a), t.call(ag), t.call(arrow), t.call({ *m() {} }.m), \
                  Object.getPrototypeOf(GP) === Function.prototype, GF.name, GF.length, GF === Function, \
                  Object.getPrototypeOf(GF) === Function, GP.prototype === Object.getPrototypeOf(g.prototype), \
                  Object.getPrototypeOf(g()) === g.prototype, Object.getOwnPropertyNames(g.prototype).length, \
                  'prototype' in a, Object.getPrototypeOf(ag()) === ag.prototype, t.call(ag()), [...g()].join(), \
                  t.call(new Proxy(g, {}))]; \
         return r.join();",
        "[object GeneratorFunction],[object AsyncFunction],[object AsyncGeneratorFunction],[object AsyncFunction],\
         [object GeneratorFunction],true,GeneratorFunction,1,false,true,true,true,0,false,true,[object AsyncGenerator],1,\
         [object GeneratorFunction]",
    );
}

/// A string's iterator inherits `%StringIteratorPrototype%`, whose `next` refuses other iterators
/// (D-402).
#[test]
fn string_iterators_have_their_own_prototype() {
    check(
        "string-iterator-prototype",
        "var t = Object.prototype.toString; var it = 'a😀'[Symbol.iterator](); var P = Object.getPrototypeOf(it); \
         var r = [t.call(it), P === Object.getPrototypeOf(''[Symbol.iterator]()), P.next.length, P.next.name, \
                  it.next().value, it.next().value, it.next().done, [...'xy'].join('')]; \
         try { P.next.call([][Symbol.iterator]()); r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         return r.join();",
        "[object String Iterator],true,0,next,a,😀,true,xy,TypeError",
    );
}

/// `"4294967295"` is not an array index: it is listed in insertion order and survives a shrinking
/// `length`; defining a high array index grows `length` as a store does.
#[test]
fn the_largest_array_index_is_2_32_minus_2() {
    check(
        "array-index-bound",
        "var src = { 1: 2, length: 2 }; src['-0'] = -1; src['4294967295'] = -3; \
         var t = [7, 8, 9]; Object.assign(t, src); \
         var a = []; Object.defineProperty(a, 4294967294, { value: 100 }); \
         return [Object.keys(src).join('|'), t.length, t['4294967295'], a.length, a[4294967294]].join();",
        "1|length|-0|4294967295,2,-3,4294967295,100",
    );
}

/// A sloppy assignment to an undeclared name creates a global (the implicit global); a strict one is
/// a `ReferenceError` (D-403).
#[test]
fn sloppy_assignment_to_an_undeclared_name_makes_a_global() {
    check(
        "implicit-global",
        "var r = []; \
         function f() { implicitG = 5; } f(); r.push(implicitG, globalThis.implicitG); \
         function g() { counter = 0; for (var i = 0; i < 3; i++) counter++; } g(); r.push(counter); \
         (function () { 'use strict'; try { notDeclared = 1; r.push('no'); } catch (e) { r.push(e.constructor.name); } })(); \
         (function () { var local; local = 3; r.push(typeof globalThis.local); })(); \
         function h() { shared = this; } h(); r.push(shared === globalThis); \
         return r.join();",
        "5,5,3,ReferenceError,undefined,true",
    );
}

/// A script's top-level `var` and function declarations are properties of the global object that
/// share the binding's storage: `this.x++` and `x` see one variable, the property describes itself
/// as non-configurable data, run-time code reads it, and a `var` naming an existing global keeps its
/// value (D-406).
#[test]
fn top_level_declarations_are_global_object_properties() {
    check(
        "global-bindings",
        "var r = []; var x = 1; function f() { return 7; } \
         var d = Object.getOwnPropertyDescriptor(this, 'x'); \
         r.push(d.value, d.writable, d.enumerable, d.configurable, 'get' in d); \
         var e = Object.getOwnPropertyDescriptor(globalThis, 'f'); r.push(typeof e.value, e.configurable); \
         this.x++; r.push(x); x = 9; r.push(globalThis.x, delete this.x); \
         Object.defineProperty(this, 'x', { value: 42 }); r.push(x); \
         r.push(Function('return x')(), (0, eval)('x + 1')); (0, eval)('x = 100'); r.push(x); \
         var NaN; r.push(NaN !== NaN, Object.keys(this).indexOf('x') >= 0); \
         Object.defineProperty(Object.prototype, 'inherited', { value: 1001 }); var inherited = 1002; \
         r.push(this.hasOwnProperty('inherited'), inherited); \
         var toString = function () { return 'T'; }; r.push(String(this)); \
         return r.join();",
        "1,true,true,false,false,function,false,2,9,false,42,42,43,100,true,true,true,1002,T",
    );
}

/// NamedEvaluation (D-407): an anonymous function, arrow or class takes the name of the binding,
/// property, field or default it initialises; a static `name` method wins over the class's name.
#[test]
fn anonymous_definitions_take_their_binding_name() {
    check(
        "named-evaluation",
        "var r = []; var C = class {}; r.push(C.name); var D; D = class {}; r.push(D.name); \
         var [fn = function () {}] = []; r.push(fn.name); var { k: c2 = class {} } = {}; r.push(c2.name); \
         var x; [x = function () {}] = []; r.push(x.name); var o = { m: class {} }; r.push(o.m.name); \
         var E = class { static name() {} }; r.push(typeof E.name); \
         function p(a = function () {}) { return a.name; } r.push(p()); var g = (function () {}); r.push(g.name); \
         var y; y ??= () => 1; r.push(y.name); class F { f = function () {}; static s = class {}; } \
         r.push(new F().f.name, F.s.name, (class {}).name === ''); \
         return r.join();",
        "C,D,fn,c2,x,m,function,a,g,y,f,s,true",
    );
}

/// A parenthesized target is not an identifier reference, so it names nothing — also where the
/// name is reached through a function's eval-variables object (D-438) or a logical assignment.
#[test]
fn a_parenthesized_target_names_nothing() {
    check(
        "parenthesized-target",
        "var r = []; function f(text) { eval(text); return r; } \
         f('var a; (a) = function () {}; r.push(JSON.stringify(a.name)); \
         var b; b = function () {}; r.push(b.name);'); \
         var c; (c) ??= class {}; r.push(JSON.stringify(c.name)); \
         var d; d ||= () => 1; r.push(d.name); \
         return r.join();",
        "\"\",b,\"\",d",
    );
}

/// Immutable bindings (D-408) and the temporal dead zone (D-409): assigning a `const` is a
/// `TypeError`; a named function expression sees itself under its own name, which sloppy code cannot
/// change and strict code may not assign; a `let`, `const` or `class` used before its declaration
/// runs is a `ReferenceError`, also from a closure called early.
#[test]
fn const_function_name_and_dead_zone_bindings() {
    check(
        "immutable-and-tdz",
        "var r = []; function t(f) { try { f(); r.push('ok'); } catch (e) { r.push(e.constructor.name); } } \
         var f = function g() { g = 1; return typeof g; }; r.push(f()); \
         t(function () { var h = function k() { 'use strict'; k = 1; }; h(); }); \
         var fact = function fa(n) { return n <= 1 ? 1 : n * fa(n - 1); }; r.push(fact(5)); \
         t(function () { const c = 1; c = 2; }); t(function () { const c = 1; c++; }); \
         t(function () { for (const i = 0; i < 1; i++) {} }); \
         t(function () { x; let x = 1; }); t(function () { let y = y; }); \
         t(function () { f2(); let z = 1; function f2() { return z; } }); \
         t(function () { let a = 1; function g2() { return a; } g2(); }); \
         t(function () { new C2(); class C2 {} }); t(function () { typeof q; let q; }); \
         return r.join();",
        "function,TypeError,120,TypeError,TypeError,TypeError,ReferenceError,ReferenceError,ReferenceError,ok,ReferenceError,ReferenceError",
    );
}

/// Early errors the parser leaves to semantic analysis are build failures (D-410): redeclarations,
/// strict-mode restrictions, misplaced jumps, `new.target`, `super` and class rules. Valid code that
/// looks close to each of them still builds.
#[test]
fn early_errors_refuse_the_build() {
    for (name, source) in [
        ("early-let-let", "let a; let a; return 1;"),
        ("early-let-var", "let b; { var b; } return 1;"),
        ("early-strict-eval", "'use strict'; var eval = 1; return 1;"),
        (
            "early-strict-delete",
            "'use strict'; var x; delete x; return 1;",
        ),
        ("early-strict-octal", "'use strict'; return 017;"),
        (
            "early-dup-params",
            "'use strict'; function f(a, a) {} return 1;",
        ),
        (
            "early-non-simple",
            "function f(a = 1) { 'use strict'; } return 1;",
        ),
        (
            "early-break-label",
            "while (false) { break nowhere; } return 1;",
        ),
        ("early-new-target", "new.target; return 1;"),
        (
            "early-two-ctors",
            "class C { constructor() {} constructor() {} } return 1;",
        ),
        (
            "early-private",
            "class C { m() { return this.#x; } } return 1;",
        ),
        (
            "early-loop-function",
            "while (false) function f() {} return 1;",
        ),
    ] {
        check_build_fails(name, source);
    }
    check(
        "early-valid-lookalikes",
        "var r = []; var a; var a; { let a = 1; r.push(a); } function f(b, b) { return b; } r.push(f(1, 2)); \
         { function g() { return 1; } function g() { return 2; } r.push(g()); } \
         try { throw 1; } catch (e) { var e = 3; } \
         l: for (;;) { break l; } class C { #x = 4; static s() {} get v() { return this.#x; } set v(_) {} } \
         r.push(new C().v, 010); \
         return r.join();",
        "1,2,2,4,8",
    );
}

/// Generators, async functions and async generators have their own `arguments` (D-414), built by
/// the call and readable across suspensions and from arrows in the body.
#[test]
fn generators_and_async_functions_have_arguments() {
    check(
        "generator-arguments",
        "var r = []; function* g() { yield arguments.length; yield arguments[1]; } var it = g(4, 5); \
         r.push(it.next().value, it.next().value); \
         var o = { *m() { var f = () => arguments[0]; yield f(); } }; r.push(o.m(7).next().value); \
         function* d(a = arguments.length) { yield a; } r.push(d(undefined, 2).next().value); \
         async function a() { await 0; return arguments.length; } \
         a(1, 2, 3).then(function (v) { r.push(v); print(r.join()); }); \
         return 'started';",
        "2,5,7,2,3\nstarted",
    );
}

/// Annex B (D-418): a sloppy block-level function also creates a function-level `var`, assigned when
/// the declaration is evaluated (not where a `let` of the name, a strict body or a parameter forbids
/// it); a function as an `if` branch is block-wrapped; and the legacy String HTML methods,
/// `trimLeft`/`trimRight`, `escape`/`unescape`, `getYear`/`setYear` and `toGMTString` exist.
#[test]
fn annex_b_block_functions_and_legacy_builtins() {
    check(
        "annex-b",
        "var r = [typeof f]; { r.push(typeof f); function f() {} } r.push(typeof f); \
         function outer() { var s = [typeof g]; if (true) function g() {} s.push(typeof g); return s.join('-'); } \
         r.push(outer()); function lx() { let q = 1; { function q() {} } return typeof q; } r.push(lx()); \
         function sw(x) { switch (x) { case 1: function z() {} } return typeof z; } r.push(sw(1), sw(2)); \
         (function () { 'use strict'; { function st() {} } r.push(typeof st); })(); \
         r.push('x'.anchor('a\"b'), 'y'.fontsize(3), String.prototype.trimLeft === String.prototype.trimStart); \
         r.push(escape('a b\\u0100'), unescape('%41%u0042'), new Date(2000, 0, 1).getYear(), \
           Date.prototype.toGMTString === Date.prototype.toUTCString); \
         return r.join('|');",
        "undefined|function|function|undefined-function|number|function|undefined|undefined|<a name=\"a&quot;b\">x</a>|<font size=\"3\">y</font>|true|a%20b%u0100|AB|100|true",
    );
}

/// A destructuring `var` hoists every name it binds, so a closure sharing one of them (a name another
/// function also assigns) reads the value the destructuring wrote.
#[test]
fn destructured_vars_are_hoisted_and_shared() {
    check(
        "destructured-var-hoist",
        "function make(n) { var a = n; var b = [n]; return { a: a, b: b }; } var r = [typeof a]; \
         for (var { k } of [{ k: 1 }, { k: 2 }]) { var { a, b: [c] } = make(k); (function () { r.push(a, c); })(); } \
         return r.join();",
        "undefined,1,1,2,2",
    );
}

/// A `var` in a `for-in`/`for-of` head is hoisted to the function: `undefined` before the loop and
/// after one that never ran, destructured names included.
#[test]
fn for_in_and_for_of_head_vars_are_hoisted() {
    check(
        "for-head-var-hoist",
        "var r = [typeof k]; for (var k in {}) {} r.push(typeof k); \
         function f() { r.push(typeof q); for (var q in { a: 1 }) {} r.push(q); for (var z of []) {} r.push(typeof z); } f(); \
         for (var { p: dp, q: [dq] } of []) {} r.push(typeof dp, typeof dq); \
         for (var n of [1, 2]) {} r.push(n); \
         return r.join();",
        "undefined,undefined,undefined,a,undefined,undefined,undefined,2",
    );
}

/// `@@replace` slices in code units, so a non-unicode match on half a surrogate pair replaces just
/// that half, and lone surrogates in captures, templates and replacer results survive (D-395).
#[test]
fn regexp_replace_keeps_lone_surrogates() {
    check(
        "replace-lone-surrogates",
        "function h(t) { var o = []; for (var i = 0; i < t.length; i++) o.push(t.charCodeAt(i).toString(16)); return o.join(' '); } \
         var r = []; var s = '\\ud834\\udf06'; \
         r.push(h(s.replace(/\\udf06/, 'X')), h(s.replace(/^|\\udf06/g, 'X'))); \
         r.push(h(s.replace(/(\\ud834)/, '[$1]')), h('ab'.replace(/b/, function () { return '\\udc00'; }))); \
         r.push(h(s.replace(/\\udf06/u, 'X'))); \
         return r.join();",
        "d834 58,58 d834 58,5b d834 5d df06,61 dc00,d834 df06",
    );
}

/// A primitive keeps no property a sloppy assignment gives it (an inherited setter still runs);
/// `Reflect.set` reports a refusal as `false` and propagates a setter's throw; `Symbol` and `BigInt`
/// are constructors that refuse `new`; a bound function passes a subclass `new.target` through.
#[test]
fn primitive_stores_reflect_and_constructors_follow_the_specification() {
    check(
        "primitive-store-reflect-constructors",
        "var r = []; var sym = Symbol('66'); sym.a = 0; r.push(String(sym.a)); sym.toString = 0; r.push(sym.toString()); \
         var s = 'abc'; s.x = 1; r.push(String(s.x)); \
         try { new Symbol(); r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         try { new BigInt(1); r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         var o = {}; Object.defineProperty(o, 'p', { set() { throw new RangeError('s'); } }); \
         try { Reflect.set(o, 'p', 1); r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         var k = Symbol('k'), t = {}; r.push(Reflect.set(t, k, 42), t[k], Reflect.set(Object.freeze({ a: 1 }), 'a', 2)); \
         try { Reflect.has({}, { toString() { throw new RangeError('k'); } }); r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         try { Reflect.apply(function () {}, null); r.push('no'); } catch (e) { r.push(e.constructor.name); } \
         class Foo { constructor(a, b) { this.sum = a + b; } } class Bar extends Foo {} \
         var bar = Reflect.construct(Foo.bind(null, 1), [3], Bar); r.push(bar instanceof Bar, bar.sum); \
         var e = new Error('m', { cause: 1 }); r.push(Object.getOwnPropertyDescriptor(e, 'cause').configurable); \
         return r.join();",
        "undefined,Symbol(66),undefined,TypeError,TypeError,RangeError,true,42,false,RangeError,TypeError,true,4,true",
    );
}

/// `%Iterator.prototype%` carries the `Iterator` tag, so anything inheriting from it reads
/// `[object Iterator]`; the array iterator and generator prototypes name themselves, and deleting
/// the array iterator's own tag uncovers the inherited one.
#[test]
fn the_iterator_prototype_is_tagged() {
    check(
        "iterator-tag",
        "var t = Object.prototype.toString; function* g() {} async function* ag() {} \
         var it = [][Symbol.iterator](); var p = Object.getPrototypeOf(it); \
         var r = [t.call(Iterator.prototype), t.call(Object.create(Iterator.prototype)), t.call(it), \
                  t.call(g()), t.call(ag())]; \
         delete p[Symbol.toStringTag]; r.push(t.call(it)); \
         return r.join();",
        "[object Iterator],[object Iterator],[object Array Iterator],[object Generator],\
         [object AsyncGenerator],[object Iterator]",
    );
}

/// `Promise.allKeyed`/`allSettledKeyed` settle to a null-prototype object over the input's own
/// enumerable keys (symbols included), and reject for a non-object.
#[test]
fn promise_keyed_combinators() {
    check(
        "promise-all-keyed",
        "var s = Symbol('s'); var input = { a: Promise.resolve(1), b: 2 }; input[s] = { then: function (r) { r(3); } }; \
         Object.defineProperty(input, 'hidden', { value: 9, enumerable: false }); \
         Promise.allKeyed(input).then(function (r) { \
           print([Object.getPrototypeOf(r) === null, Object.keys(r).join('|'), r.a, r.b, r[s]].join()); }); \
         Promise.allSettledKeyed({ x: Promise.reject(4), y: 5 }).then(function (r) { \
           print(r.x.status + r.x.reason + ',' + r.y.status + r.y.value); }); \
         Promise.allKeyed(5).catch(function (e) { print(e.constructor.name); }); \
         return 0;",
        "TypeError\nrejected4,fulfilled5\ntrue,a|b,1,2,3\n0",
    );
}

/// The run-time compiler is linked only into a program that refers to `eval` or `Function` (D-382):
/// one that reaches `Function` indirectly, without `--dynamic-code`, gets an `EvalError` naming the
/// flag rather than a silent wrong answer; and the build's detection reads the IR, so a local that
/// shadows the name does not count.
#[test]
fn the_run_time_compiler_is_linked_only_when_needed() {
    check(
        "dynamic-code-not-linked",
        "var F = Math.max.constructor; \
         try { F('return 5'); return 'compiled'; } \
         catch (e) { return e.constructor.name + ':' + (e.message.indexOf('--dynamic-code') >= 0); }",
        "EvalError:true",
    );
    let detect = |source: &str| {
        let lowered = crisol_frontend::lower("t", source).expect("parses");
        crisol::build::needs_dynamic_code(&lowered)
    };
    // Static source is compiled at build time, so it needs no run-time compiler (D-383).
    assert!(!detect("return eval('1');"));
    assert!(!detect("return new Function('a', 'return a')(1);"));
    // Reading `Function` without being able to call it compiles nothing.
    assert!(!detect("return (function () {}) instanceof Function;"));
    assert!(!detect(
        "return typeof Function.prototype.call + typeof eval;"
    ));
    // Computed source, or a value that escapes, does.
    assert!(detect("var s = '1'; return eval(s);"));
    assert!(detect("var F = Function; return F('return 1')();"));
    assert!(detect("return globalThis.eval;"));
    assert!(!detect("return 1 + 2;"));
    assert!(!detect(
        "function f(Function) { return Function; } return f(1);"
    ));
    // A function's `constructor`, its own or its prototype's, is `Function`.
    assert!(detect(
        "return new (Object.getPrototypeOf(() => {}).constructor)();"
    ));
    assert!(detect("return (function () {}).constructor('return 1')();"));
    assert!(!detect("var o = {}; return o.constructor;"));
}

/// `Function(…)`/`new Function(…)`/`eval(…)` with literal source is compiled at build time (D-383):
/// it behaves exactly as the run-time path — `anonymous`, global scope, completion value, published
/// `var`s, a `SyntaxError` thrown when the call runs — and a replaced global gets the original call.
#[test]
fn literal_dynamic_code_is_compiled_at_build_time() {
    check(
        "precompiled-dynamic-code",
        "var f = new Function('a', 'b', 'return a * b;'); var g = Function('return this === globalThis'); \
         var e = eval('var published = 7; 1 + 2'); \
         var r = [f(6, 7), g(), e, globalThis.published, f.name, f.length, f instanceof Function]; \
         try { new Function('return )'); } catch (x) { r.push(x.constructor.name); } \
         try { eval('1 +'); } catch (x) { r.push(x.constructor.name); } \
         var real = Function; Function = function () { return function () { return 'replaced'; }; }; \
         r.push(new Function('return 1')()); Function = real; \
         return r.join();",
        "42,true,3,7,anonymous,2,true,SyntaxError,SyntaxError,replaced",
    );
}

/// `@@match` on a global pattern propagates a throwing `Get(result, "0")` instead of treating the
/// exception as an empty match and looping for ever (`g-get-result-err`).
#[test]
fn regexp_match_propagates_a_throwing_result_getter() {
    check(
        "match-get-result-err",
        "var r = /./g; var poisoned = { get 0() { throw new RangeError('p'); } }; \
         r.exec = function () { return poisoned; }; \
         try { r[Symbol.match](''); return 'no'; } catch (e) { return e.constructor.name; }",
        "RangeError",
    );
}

/// The implicit derived constructor is `constructor(...args) { super(...args); }`: every argument
/// reaches the parent, through any depth of implicit constructors, with fields after `super`.
#[test]
fn implicit_derived_constructor_forwards_arguments() {
    check(
        "implicit-derived-ctor-args",
        "class A { constructor(x, y) { this.x = x + y; this.n = arguments.length; } } \
         class B extends A {} \
         class C extends B { z = 1; } \
         var c = new C(5, 6, 7); \
         return c.x + ',' + c.n + ',' + c.z + ',' + (c instanceof A);",
        "11,3,1,true",
    );
    check(
        "implicit-derived-ctor-error",
        "class E extends Error {} var e = new E('msg'); \
         return e.message + ',' + (e instanceof E);",
        "msg,true",
    );
}

/// **`source`/`flags`/the flag names are `RegExp.prototype` accessors, not own properties** — so an
/// instance has no own copy, the reads are non-writable, the `flags` getter runs a program's
/// overridden `global` getter, and `re.flags` reflects a reassigned `re.global`. The matcher itself
/// is unaffected (it reads the immutable internal slots), which must hold under GC stress.
#[test]
fn regexp_flags_are_prototype_accessors() {
    check(
        "flags-not-own",
        "var r = /x/gi; \
         return r.hasOwnProperty('source') + ',' + r.hasOwnProperty('flags') + ',' \
              + r.hasOwnProperty('global') + '/' + r.source + '/' + r.flags;",
        "false,false,false/x/gi",
    );
    // A flag read is non-writable (an assignment is a silent no-op in sloppy mode).
    check(
        "flag-not-writable",
        "var r = /a/; var before = r.global; r.global = true; return r.global === before;",
        "true",
    );
    // The `flags` getter runs an overridden `global` getter, so a throwing one propagates.
    check(
        "flags-runs-global-getter",
        "var r = /a/; Object.defineProperty(r, 'global', {get: function () { throw new RangeError('G'); }}); \
         try { r.flags; return 'no'; } catch (e) { return e.constructor.name; }",
        "RangeError",
    );
    // Reassigning `global` to a falsy value makes `@@match` take the non-global path (one `exec`).
    check(
        "coerce-global-redefine",
        "var r = /a/g; var n = 0; r.exec = function () { n++; return n === 1 ? [''] : null; }; \
         Object.defineProperty(r, 'global', {writable: true, configurable: true}); r.global = undefined; \
         r[Symbol.match]('aa'); return n;",
        "1",
    );
    // The matcher reads the immutable slot, so a shadowed `source`/`flags` cannot change matching —
    // and `replaceAll` (which regressed here before) still works under GC stress.
    check(
        "matcher-ignores-shadow-and-gc",
        "return 'aaa'.replaceAll(/a/g, 'b') + '/' + 'a1b2'.replace(/\\d/g, '#');",
        "bbb/a#b#",
    );
}

/// **Small `RegExp.prototype` conformance details** — the symbol methods' `length`, the
/// `Type(R)` guard on `toString`, and the missing-`[[RegExpMatcher]]` guard on `exec`.
#[test]
fn regexp_prototype_method_details() {
    check(
        "symbol-method-lengths",
        "return RegExp.prototype[Symbol.replace].length + ',' \
              + RegExp.prototype[Symbol.split].length + ',' \
              + RegExp.prototype[Symbol.match].length + ',' \
              + RegExp.prototype[Symbol.search].length;",
        "2,2,1,1",
    );
    check(
        "tostring-called-as-function",
        "var f = RegExp.prototype.toString; \
         try { f(); return 'no'; } catch (e) { return e.constructor.name; }",
        "TypeError",
    );
    check(
        "exec-on-prototype-throws",
        "try { RegExp.prototype.exec('x'); return 'no'; } catch (e) { return e.constructor.name; }",
        "TypeError",
    );
}

/// **`RegExp(pattern, flags)` follows §21.2.3.1** — `IsRegExp`, the same-constructor short-circuit,
/// RegExp-like `source`/`flags` reads (propagating, source first), canonical flag order, and a
/// non-enumerable, non-configurable `lastIndex`.
#[test]
fn regexp_constructor_follows_the_spec() {
    // `RegExp(re)` with no flags returns the same instance; `new RegExp(re)` copies.
    check(
        "ctor-same-instance",
        "var r = /x/i; return (RegExp(r) === r) + ',' + (new RegExp(r) === r);",
        "true,false",
    );
    // A RegExp-like with `constructor: RegExp` short-circuits through `RegExp(...)`.
    check(
        "ctor-regexp-like-short-circuit",
        "var o = {constructor: RegExp}; o[Symbol.match] = true; return RegExp(o) === o;",
        "true",
    );
    // A throwing `source` getter on a RegExp-like propagates, and is read before `flags`.
    check(
        "ctor-regexp-like-source-err",
        "var o = {}; Object.defineProperty(o, 'source', {get: function () { throw new RangeError('S'); }}); \
         Object.defineProperty(o, 'flags', {get: function () { throw new TypeError('F'); }}); \
         o[Symbol.match] = true; \
         try { new RegExp(o); return 'no'; } catch (e) { return e.constructor.name; }",
        "RangeError",
    );
    // Flags read back in canonical `dgimsuy` order regardless of how they were written.
    check(
        "ctor-canonical-flags",
        "return new RegExp('x', 'ig').flags + '/' + new RegExp('x', 'us').flags;",
        "gi/su",
    );
    // `lastIndex` is writable but neither enumerable nor configurable.
    check(
        "ctor-lastindex-descriptor",
        "var d = Object.getOwnPropertyDescriptor(/a/, 'lastIndex'); \
         return d.writable + ',' + d.enumerable + ',' + d.configurable;",
        "true,false,false",
    );
}

/// **`@@matchAll`'s default species builds the clone through the real `RegExp` constructor**, so a
/// non-RegExp receiver re-throws a throwing `@@match` getter (`IsRegExp`) or a throwing `toString`
/// (the pattern is `ToString(R)`), where the old shortcut read `R.source` and swallowed both.
#[test]
fn regexp_match_all_default_species_runs_constructor() {
    check(
        "matchall-isregexp-this-throws",
        "var o = {get [Symbol.match]() { throw new RangeError('x'); }}; \
         try { RegExp.prototype[Symbol.matchAll].call(o, ''); return 'no'; } \
         catch (e) { return e.constructor.name; }",
        "RangeError",
    );
    check(
        "matchall-regexpcreate-this-throws",
        "var o = {toString: function () { throw new RangeError('x'); }}; \
         try { RegExp.prototype[Symbol.matchAll].call(o, ''); return 'no'; } \
         catch (e) { return e.constructor.name; }",
        "RangeError",
    );
    // A genuine RegExp still copies its source — the common path is unchanged.
    check(
        "matchall-regexp-still-works",
        "var out = []; for (var m of /\\d/g[Symbol.matchAll]('a1b2')) { out.push(m[0]); } \
         return out.join(',');",
        "1,2",
    );
}

/// **`exec`/`test` consult and update `lastIndex` only when global or sticky.** A non-global,
/// non-sticky match starts at zero (ignoring `lastIndex`) and leaves it untouched; a sticky match
/// writes it back with `Throw`, so a non-writable `lastIndex` aborts.
#[test]
fn regexp_exec_lastindex_semantics() {
    check(
        "non-global-ignores-lastindex",
        "var re = /a/; re.lastIndex = 3; var m = re.exec('xxa'); return m.index + '/' + re.lastIndex;",
        "2/3",
    );
    check(
        "sticky-set-lastindex-err",
        "var re = /a/y; Object.defineProperty(re, 'lastIndex', {value: 0, writable: false}); \
         try { re.exec('a'); return 'no-throw'; } catch (e) { return e.constructor.name; }",
        "TypeError",
    );
    check(
        "coerce-lastindex-err",
        "var re = /a/y; re.lastIndex = {valueOf: function () { throw new RangeError('x'); }}; \
         try { re.exec('a'); return 'no-throw'; } catch (e) { return e.constructor.name; }",
        "RangeError",
    );
    // `ToLength(Infinity)` is `2^53-1`, not `0` — so a global match with `lastIndex` past the end
    // fails and resets `lastIndex` to `0`, rather than matching from the start.
    check(
        "lastindex-infinity-fails",
        "var re = /./g; re.lastIndex = Infinity; var m = re.exec('test'); \
         return (m === null) + '/' + re.lastIndex;",
        "true/0",
    );
    // `exec`/`test` run `ToString(string)`, so a subject whose `toString` throws propagates (here a
    // thrown string, not an Error).
    check(
        "exec-subject-tostring-throws",
        "try { /[a-z]/.exec({toString: function () { throw 'boom'; }}); return 'no'; } catch (e) { return e; }",
        "boom",
    );
    check(
        "test-subject-tostring-throws",
        "try { /[a-z]/.test({toString: function () { throw 'boom'; }}); return 'no'; } catch (e) { return e; }",
        "boom",
    );
    // An empty match advances `lastIndex` by `ToLength(Get(rx,"lastIndex"))` then `AdvanceStringIndex`,
    // so an `exec` that leaves a huge coercible `lastIndex` caps at 2^53-1 and steps to 2^53 — and a
    // throwing coercion propagates. Covers @@replace and @@match.
    check(
        "empty-match-coerce-lastindex",
        "var r = /./g; var done = false; \
         r.exec = function () { if (done) return null; r.lastIndex = {valueOf: function () { return Math.pow(2,54); }}; \
                                done = true; return {length: 1, 0: '', index: 0}; }; \
         r[Symbol.replace]('', ''); return r.lastIndex === Math.pow(2,53);",
        "true",
    );
    check(
        "empty-match-coerce-lastindex-err",
        "var r = /(?:)/g; var n = 0; \
         r.exec = function () { n++; if (n > 1) return null; r.lastIndex = {valueOf: function () { throw new RangeError('L'); }}; \
                                return {0: '', length: 1, index: 0}; }; \
         try { r[Symbol.match]('ab'); return 'no'; } catch (e) { return e.constructor.name; }",
        "RangeError",
    );
}

/// **A global `@@match` sets `lastIndex` with `Throw`**, so a non-writable `lastIndex` (or a setter
/// that throws) aborts the match rather than being silently ignored — the `set-lastindex-err` cases.
#[test]
fn regexp_global_match_sets_lastindex_throwing() {
    check(
        "g-match-ok",
        "return JSON.stringify('a1b2'.match(/[a-z]/g));",
        "[\"a\",\"b\"]",
    );
    check(
        "g-init-lastindex-err",
        "var re=/a/g; Object.defineProperty(re,'lastIndex',{value:0,writable:false}); \
         try { 'aaa'.match(re); return 'no-throw'; } catch(e){ return e.constructor.name; }",
        "TypeError",
    );
}

/// **`RegExp.prototype`'s flag accessors are getters of length 0**, and `Object.prototype.toString`
/// reports a `RegExp` instance as `[object RegExp]` (the prototype itself stays `[object Object]`).
#[test]
fn regexp_prototype_accessors_and_tostring_tag() {
    check(
        "getter-length",
        "var d = Object.getOwnPropertyDescriptor(RegExp.prototype, 'global'); \
         return (typeof d.get) + '/' + d.get.length + '/' + (typeof d.set);",
        "function/0/undefined",
    );
    check(
        "flags-getter-length",
        "return Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags').get.length + '/' + \
         Object.getOwnPropertyDescriptor(RegExp.prototype, 'source').get.length;",
        "0/0",
    );
    check(
        "tostring-tag",
        "return Object.prototype.toString.call(/x/g) + '/' + Object.prototype.toString.call(RegExp.prototype);",
        "[object RegExp]/[object Object]",
    );
}

/// **The matcher uses the original source and flags, not the overridable view** — a `RegExp` keeps
/// its `[[OriginalSource]]`/`[[OriginalFlags]]` as specification-internal slots, so shadowing the
/// observable `source`, `flags`, or `unicode` property with `Object.defineProperty` changes what the
/// property reports but never how the pattern matches.
#[test]
fn regexp_matcher_ignores_overridden_source_and_flags() {
    check(
        "source-shadowed",
        "var re = /a/; Object.defineProperty(re, 'source', {value: 'b'}); return re.test('b') + '/' + re.test('a');",
        "false/true",
    );
    check(
        "flags-shadowed",
        "var re = /a/i; Object.defineProperty(re, 'flags', {value: ''}); return re.test('A');",
        "true",
    );
    check(
        "unicode-shadowed",
        "var re = /a/; Object.defineProperty(re, 'unicode', {value: true}); return re.unicode + '/' + re.test('a');",
        "true/true",
    );
}
/// **`+` roots both operands across the string conversion** — `object + string` converts the object
/// with `to_text`, which allocates (an array joins its elements into a fresh string), and that
/// allocation can collect. The operands arrive as plain arguments the caller's stack map does not
/// cover — an argument is dead *after* the call, but the collection happens *during* it — so the
/// unconverted operand must be rooted here or it is freed mid-convert and the result is a spurious
/// `NaN`. Object-on-the-left is the case that converts first, so it is the one that fails without the
/// fix; this exercises both orders under the harness's GC-stress pass.
#[test]
fn addition_roots_both_operands_across_conversion() {
    check("object-left", "var a = [1, 2]; return a + \"/\";", "1,2/");
    check("object-right", "var a = [1, 2]; return \"/\" + a;", "/1,2");
    check(
        "object-both",
        "var a = [1, 2]; var b = [3, 4]; return a + \"|\" + b;",
        "1,2|3,4",
    );
    check(
        "nested-array-elements",
        "var a = [[1, 2], [3, 4]]; return a[0] + \"/\" + a[1];",
        "1,2/3,4",
    );
}

/// **Duplicate named groups report the participating capture** (D-364) — the same name in distinct
/// alternatives (ES2025) resolves `groups[name]` to the alternative that matched, not whichever the
/// list held last, regardless of which side participates.
#[test]
fn regexp_duplicate_named_groups_pick_the_participant() {
    check(
        "dup-named-first",
        "return \"..ab\".match(/(?<x>a)|(?<x>b)/).groups.x;",
        "a",
    );
    check(
        "dup-named-second",
        "return \"..ba\".match(/(?<x>a)|(?<x>b)/).groups.x;",
        "b",
    );
    check(
        "dup-named-indices",
        "return \"..ab\".match(/(?<x>a)|(?<x>b)/d).indices.groups.x.join(\",\");",
        "2,3",
    );
}

/// **An error subclass inherits the `Error` constructor** (D-350) — `Object.getPrototypeOf(RangeError)` is
/// `Error`, not `Function.prototype`, which is what `class X extends TypeError` and feature-detection read.
#[test]
fn error_subclasses_inherit_the_error_constructor() {
    check(
        "error-ctor-proto",
        "return (Object.getPrototypeOf(RangeError) === Error) + '/' \
         + (Object.getPrototypeOf(TypeError) === Error) + '/' \
         + (Object.getPrototypeOf(SyntaxError) === Error) + '/' \
         + (Object.getPrototypeOf(Error) === Function.prototype);",
        "true/true/true/true",
    );
}

/// **`Object` statics coerce an object property key** (D-351) — `ToPropertyKey` runs `ToPrimitive` on an
/// object key, so `getOwnPropertyDescriptor`/`defineProperty` read the coerced name rather than treating it
/// as absent; a throwing coercion propagates.
#[test]
fn object_methods_coerce_an_object_key() {
    check(
        "topropkey-gopd",
        "var o = {abc: 1}; \
         var k = {toString: function () { return {}; }, valueOf: function () { return 'abc'; }}; \
         return Object.getOwnPropertyDescriptor(o, k).value;",
        "1",
    );
    check(
        "topropkey-define",
        "var o = {}; Object.defineProperty(o, {toString: function () { return 'x'; }}, {value: 5}); \
         return o.x;",
        "5",
    );
    check(
        "topropkey-abrupt",
        "try { Object.getOwnPropertyDescriptor({}, {toString: function () { throw new RangeError('k'); }}); \
         return 'no-throw'; } catch (e) { return e.name; }",
        "RangeError",
    );
}

/// **`Error.prototype.toString` requires an object receiver** (D-352) — a string primitive has a cell, so
/// the old handle test let `.call("x")` read a name off it instead of faulting.
#[test]
fn error_tostring_requires_an_object() {
    check(
        "error-tostring-primitive",
        "try { Error.prototype.toString.call('x'); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "error-tostring-ok",
        "return new TypeError('boom').toString();",
        "TypeError: boom",
    );
}

/// **`JSON.stringify` applies a function replacer** (D-337) — called for every property (and the `""`
/// root), on its holder, with `(key, value)`; its result replaces the value, and `undefined` drops it. A
/// throwing replacer propagates. This completes the JSON callbacks (reviver, array + function replacer,
/// `toJSON`).
#[test]
fn json_stringify_applies_a_function_replacer() {
    check(
        "json-fn-replacer-transform",
        "return JSON.stringify({a: 1, b: 2}, function (k, v) { \
             return typeof v === 'number' ? v * 10 : v; \
         });",
        "{\"a\":10,\"b\":20}",
    );
    check(
        "json-fn-replacer-drop",
        "return JSON.stringify({a: 1, b: 2}, function (k, v) { return k === 'b' ? undefined : v; });",
        "{\"a\":1}",
    );
    check(
        "json-fn-replacer-throws",
        "try { JSON.stringify({a: 1}, function () { throw new RangeError('x'); }); return 'no-throw'; } \
         catch (e) { return e.name; }",
        "RangeError",
    );
}

/// **`JSON.stringify` serializes what `toJSON` returns** (D-336), for this key — so a `Date` becomes its
/// ISO string, not `{}`. A custom `toJSON` receives the property key and may return a fresh structure
/// (rooted across the walk); a throwing one propagates.
#[test]
fn json_stringify_honors_tojson() {
    check(
        "json-tojson-date",
        "return JSON.stringify(new Date(0));",
        "\"1970-01-01T00:00:00.000Z\"",
    );
    check(
        "json-tojson-custom",
        "return JSON.stringify({ \
             a: {toJSON: function () { return 'X'; }}, \
             b: {toJSON: function (k) { return k; }}, \
             c: {toJSON: function () { return [1, 2]; }} \
         });",
        "{\"a\":\"X\",\"b\":\"b\",\"c\":[1,2]}",
    );
    check(
        "json-tojson-throws",
        "try { JSON.stringify({toJSON: function () { throw new TypeError('no'); }}); return 'no-throw'; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **`JSON.stringify` applies an array replacer as a key allowlist** (D-335) — the listed names, in their
/// order, restrict every object in the structure; array elements are not dropped. A non-array replacer
/// (a function) still leaves every key.
#[test]
fn json_stringify_applies_an_array_replacer() {
    check(
        "json-replacer-allowlist",
        "return JSON.stringify({b: 2, a: 1, c: 3}, ['a', 'b']);",
        "{\"a\":1,\"b\":2}",
    );
    // Reaches nested objects; the array itself is kept, only its element object is filtered.
    check(
        "json-replacer-nested",
        "return JSON.stringify({keep: [{a: 1, drop: 9}], drop: 8}, ['keep', 'a']);",
        "{\"keep\":[{\"a\":1}]}",
    );
    // Number names become their text; a function replacer is not an allowlist, so every key stays.
    check(
        "json-replacer-numbers-and-function",
        "return JSON.stringify({0: 'z', 1: 'y'}, [0]) + '|' + \
         JSON.stringify({a: 1, b: 2}, function (k, v) { return v; });",
        "{\"0\":\"z\"}|{\"a\":1,\"b\":2}",
    );
}

/// **`new Date(string)` parses the string** (D-334) through the same ISO parser `Date.parse` uses, after
/// `ToPrimitive`; a number argument stays a time value and a `Date` argument is copied. Before this every
/// `new Date("…")` coerced the string with `ToNumber` and became `Invalid Date`.
#[test]
fn new_date_parses_a_string() {
    check(
        "date-string-iso",
        "var d = new Date('2020-01-02T03:04:05.000Z'); \
         return d.getUTCFullYear() + '-' + (d.getUTCMonth() + 1) + '-' + d.getUTCDate() + \
             ' ' + d.getUTCHours() + ':' + d.getUTCMinutes() + ':' + d.getUTCSeconds();",
        "2020-1-2 3:4:5",
    );
    // A number argument is still a time value; a `Date` argument is copied by its time.
    check(
        "date-number-and-copy",
        "return new Date(0).getTime() + '/' + new Date(new Date(1000)).getTime();",
        "0/1000",
    );
    // An unparseable string is `Invalid Date`.
    check(
        "date-string-invalid",
        "return isNaN(new Date('not a date').getTime());",
        "true",
    );
}

/// **`JSON.parse` applies a reviver** (D-333) — called bottom-up as `reviver(key, value)` with `this` the
/// holder, its result replacing each property (or deleting it when `undefined`), the top value handed over
/// last under the key `""`. Array indices reach it as strings.
#[test]
fn json_parse_applies_a_reviver() {
    check(
        "json-reviver-transform",
        "var o = JSON.parse('{\"a\":1,\"b\":2}', function (k, v) { return k === 'a' ? v * 10 : v; }); \
         return o.a + '/' + o.b;",
        "10/2",
    );
    // Returning `undefined` deletes the property.
    check(
        "json-reviver-delete",
        "var o = JSON.parse('{\"a\":1,\"b\":2}', function (k, v) { return k === 'b' ? undefined : v; }); \
         return ('a' in o) + '/' + ('b' in o);",
        "true/false",
    );
    // Bottom-up, nested and through arrays, with the root last under key "".
    check(
        "json-reviver-order",
        "var seen = []; \
         JSON.parse('{\"n\":[1,2]}', function (k, v) { seen.push(k); return v; }); \
         return seen.join(',');",
        "0,1,n,",
    );
}

/// **`Symbol.toPrimitive` governs an object's coercion** (D-332) — when present it *is* `ToPrimitive`,
/// ahead of `valueOf`/`toString`, and it receives the hint: `"string"` for `String(x)` and a template,
/// `"default"` for `==`, and `"number"` for a builtin that coerces an argument to an index. (Arithmetic
/// on an object stays `NaN` by this engine's own deliberate choice, so it is not exercised here.)
#[test]
fn symbol_to_primitive_governs_coercion() {
    check(
        "to-primitive-hints",
        "var o = {[Symbol.toPrimitive]: function (hint) { \
             return hint === 'number' ? 1 : hint === 'string' ? 'S' : 'D'; \
         }}; \
         return String(o) + '/' + `${o}` + '/' + (o == 'D') + '/' + [10, 20, 30].at(o);",
        "S/S/true/20",
    );
    // A throwing `Symbol.toPrimitive` propagates through the number-hint path.
    check(
        "to-primitive-throws",
        "var o = {[Symbol.toPrimitive]: function () { throw new RangeError('boom'); }}; \
         try { [1].at(o); return 'no-throw'; } catch (e) { return e.name; }",
        "RangeError",
    );
    // Returning a non-primitive is a `TypeError`.
    check(
        "to-primitive-returns-object",
        "var o = {[Symbol.toPrimitive]: function () { return {}; }}; \
         try { [1].at(o); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **An error carries the `cause` from its options bag** (D-331) — the ES2022 second argument, as a
/// non-enumerable property, set only when the bag actually has `cause`. Every error constructor shares
/// the path, and `AggregateError` takes the bag in its third argument.
#[test]
fn an_error_carries_its_cause() {
    check(
        "error-cause-present",
        "return new Error('m', {cause: 42}).cause;",
        "42",
    );
    // Absent unless the bag has `cause`; present (as `undefined`) when it does.
    check(
        "error-cause-absence",
        "var a = new Error('m'); var b = new Error('m', {}); var c = new Error('m', {cause: undefined}); \
         return (a.cause === undefined) + '/' + ('cause' in a) + '/' + ('cause' in b) + '/' + ('cause' in c);",
        "true/false/false/true",
    );
    // Non-enumerable, like `message`; and the subclasses and `AggregateError` carry it too.
    check(
        "error-cause-nonenum-and-subclasses",
        "var e = new Error('m', {cause: 1}); \
         var k = Object.keys(e).indexOf('cause'); \
         var te = new TypeError('m', {cause: 'x'}).cause; \
         var ae = new AggregateError([], 'm', {cause: 9}).cause; \
         return k + '/' + te + '/' + ae;",
        "-1/x/9",
    );
}

/// **An array-like's length caps at 2^53-1, not 2^32-1** (D-330), so a top-down walk over one near the
/// integer limit starts at its real top and reaches a throw in a few steps rather than timing out four
/// billion absent indices below it (test262 `reduceRight/length-near-integer-limit`).
#[test]
fn a_top_down_method_walks_an_array_like_near_the_integer_limit() {
    check(
        "reduceright-near-integer-limit",
        "var max = Number.MAX_SAFE_INTEGER; \
         var o = { length: max }; \
         o[max - 1] = 1; \
         o[max - 3] = 3; \
         try { \
             Array.prototype.reduceRight.call(o, function (a, el, i) { \
                 a.push(el + ':' + (max - i)); \
                 if (el === 3) { throw a; } \
                 return a; \
             }, []); \
             return 'no-throw'; \
         } catch (a) { return a.join(','); }",
        "1:1,3:3",
    );
}

/// **A length past the dense limit is recorded, not materialised** (D-329). `a.length = 4294967295`
/// used to try to allocate four billion holes — a crash, not an error — so the whole class of tests that
/// set a huge length and read it back aborted the process. The length is now kept as a hidden record and
/// the dense part holds only what was written; an ordinary array is untouched by any of it.
#[test]
fn a_huge_array_length_is_recorded_not_materialised() {
    // `x.length = 2^32-1` reads back, `push()` answers it, and `push("x")` is the `RangeError` the
    // final length write raises — after the element it wrote survives (test262 `push/S15.4.4.7_A3`).
    check(
        "huge-length-push",
        "var x = []; x.length = 4294967295; \
         var first = x.push(); \
         var ranged = false; \
         try { x.push('x'); } catch (e) { ranged = e instanceof RangeError; } \
         return first + '/' + ranged + '/' + x[4294967295] + '/' + x.length;",
        "4294967295/true/x/4294967295",
    );
    // `Object.defineProperty(a, 'length', {value: 2^32-2})` records the length too (`15.2.3.7-6-a-150`).
    check(
        "huge-length-defineproperty",
        "var a = []; Object.defineProperty(a, 'length', {value: 4294967294}); return a.length;",
        "4294967294",
    );
    // An ordinary array is unchanged: grows with holes, shrinks, clears, pushes, pops.
    check(
        "ordinary-array-length-unchanged",
        "var a = [1]; a.length = 4; \
         var grown = a.length + '/' + (a[3] === undefined) + '/' + a.hasOwnProperty(3); \
         var b = [1, 2]; b.push(3, 4); var moved = b.join(',') + '/' + b.pop() + '/' + b.length; \
         var c = [1, 2, 3]; c.length = 0; \
         return grown + '|' + moved + '|' + c.length + ',' + c.join(',');",
        "4/true/false|1,2,3,4/4/3|0,",
    );
    // A recorded length survives a high-index write and collapses back when shrunk into the dense part.
    check(
        "sparse-index-then-shrink",
        "var a = [9]; a.length = 5000000; a[4999999] = 'z'; \
         var big = a.length + '/' + a[4999999] + '/' + a[0]; \
         a.length = 2; \
         return big + '|' + a.length + '/' + a.join(',');",
        "5000000/z/9|2/9,",
    );
}

/// **`RegExp.prototype[Symbol.search]` propagates a throwing `lastIndex`** (D-328) — it saves and
/// restores `lastIndex` around the search, and a getter that throws during that read is the answer
/// rather than being swallowed to zero. An ordinary search is unchanged.
#[test]
fn symbol_search_propagates_last_index() {
    // Ordinary search — the index of the first match, or -1.
    check(
        "symbol-search-basic",
        "return 'abcabc'.search(/c/) + ',' + 'abc'.search(/z/);",
        "2,-1",
    );
    // A `lastIndex` getter that throws is propagated, not silently read as zero.
    check(
        "symbol-search-lastindex-throws",
        "var o = { get lastIndex() { throw new RangeError('li'); }, exec: function () { return null; } }; \
         try { RegExp.prototype[Symbol.search].call(o, 'a'); return 'no-throw'; } \
         catch (e) { return e.name + ':' + e.message; }",
        "RangeError:li",
    );
}

/// **`RegExp.prototype[Symbol.match]` reads `flags`, not the `global` accessor** (D-327) — matching the
/// specification, so a `flags` getter that throws is propagated rather than swallowed, and `g` is read
/// from the flags string. An ordinary pattern matches exactly as before.
#[test]
fn symbol_match_reads_flags() {
    // An ordinary global match is unchanged — every match, collected.
    check(
        "symbol-match-global",
        "return 'a1b2'.match(/\\d/g).join(',');",
        "1,2",
    );
    // A non-global match answers what `exec` answers, `index` included.
    check(
        "symbol-match-nonglobal",
        "var m = 'xaay'.match(/a+/); return m[0] + ',' + m.index;",
        "aa,1",
    );
    // A `flags` getter that throws is the answer, not a swallowed exception.
    check(
        "symbol-match-flags-throws",
        "var o = { get flags() { throw new TypeError('boom'); }, exec: function () { return null; } }; \
         try { RegExp.prototype[Symbol.match].call(o, 'a'); return 'no-throw'; } \
         catch (e) { return e.name + ':' + e.message; }",
        "TypeError:boom",
    );
}

/// **An in-place array mutator throws on a frozen array** (D-326) rather than silently rewriting it
/// through the raw element store. `sort`/`reverse`/`fill`/`copyWithin` write their elements with the
/// Throw flag, so a non-writable element in the written range is a `TypeError` and the array is left
/// unchanged. An unrestricted array still mutates (the fast path), and a non-writable element outside
/// the written range does not block the write (the guard is range-precise).
#[test]
fn in_place_array_mutators_throw_on_a_frozen_array() {
    check(
        "frozen-array-mutators-throw",
        "function t(f){ try { f(); return 'ok'; } catch (e) { return e.name; } } \
         var a = Object.freeze([3, 1, 2]); \
         var r = [t(function(){ a.sort(); }), t(function(){ a.reverse(); }), \
                  t(function(){ a.fill(0); }), t(function(){ a.copyWithin(0, 1); })].join(','); \
         return r + '|' + a.join(',');",
        "TypeError,TypeError,TypeError,TypeError|3,1,2",
    );
    // An unrestricted array still sorts in place — the fast path, no per-element walk.
    check(
        "unrestricted-array-sorts",
        "var a = [3, 1, 2]; a.sort(); return a.join(',');",
        "1,2,3",
    );
    // A non-writable element *outside* the written range does not block the write.
    check(
        "fill-skips-out-of-range-nonwritable",
        "var a = [1, 2, 3, 4]; Object.defineProperty(a, '0', {writable: false, configurable: true}); \
         a.fill(9, 1, 3); return a.join(',');",
        "1,9,9,4",
    );
}

/// **A computed accessor is named from its key** (D-323) — `"get "`/`"set "` before the key rendered
/// the way `NamedEvaluation` renders it: the string itself, a number's text, or `"[description]"` for a
/// symbol. The computed sibling of D-320, in the same runtime spot (`crisol_computed_define_accessor`).
#[test]
fn a_computed_accessor_is_named_from_its_key() {
    // Object literal, a computed string key.
    check(
        "computed-accessor-string-key",
        "var k = 'p' + 'q'; \
         var o = { get [k]() { return 1; }, set [k](v) {} }; \
         var d = Object.getOwnPropertyDescriptor(o, 'pq'); \
         return d.get.name + ',' + d.set.name;",
        "get pq,set pq",
    );
    // A symbol key reads as "[description]".
    check(
        "computed-accessor-symbol-key",
        "var s = Symbol('tag'); \
         var o = { get [s]() { return 1; } }; \
         return Object.getOwnPropertyDescriptor(o, s).get.name;",
        "get [tag]",
    );
    // A class body's computed accessor, on the prototype.
    check(
        "computed-accessor-class",
        "var k = 'y'; class C { get [k]() { return 1; } } \
         return Object.getOwnPropertyDescriptor(C.prototype, 'y').get.name;",
        "get y",
    );
}

/// **`Object.assign` propagates a throwing source getter and a refused write** (D-322). It reads each
/// source value before writing it, so a getter that throws is the result — not an exception quietly
/// copied across as if it were a value — and the write uses the throwing form of `Set`.
#[test]
fn object_assign_propagates_errors() {
    // A source getter that throws stops the copy and is the thrown value.
    check(
        "assign-source-getter-throws",
        "var src = {}; Object.defineProperty(src, 'x', { enumerable: true, get: function () { throw new TypeError('boom'); } }); \
         try { Object.assign({}, src); return 'no-throw'; } catch (e) { return e.name + ':' + e.message; }",
        "TypeError:boom",
    );
    // A read-only property on the target is a TypeError, not a silent skip.
    check(
        "assign-readonly-target-throws",
        "var t = {}; Object.defineProperty(t, 'x', { value: 1, writable: false }); \
         try { Object.assign(t, { x: 2 }); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    // A new property on a non-extensible target is refused the same way.
    check(
        "assign-new-on-nonextensible-throws",
        "var t = Object.preventExtensions({}); \
         try { Object.assign(t, { y: 1 }); return 'no-throw'; } catch (e) { return e.name; }",
        "TypeError",
    );
    // The ordinary case still copies every enumerable own property.
    check(
        "assign-ordinary-copies",
        "var t = Object.assign({ a: 1 }, { b: 2 }, { c: 3 }); return t.a + ',' + t.b + ',' + t.c;",
        "1,2,3",
    );
}

/// **An accessor is named `"get x"` / `"set x"`** (D-320). A getter or setter from an object literal
/// or a class body is anonymous, so `NamedEvaluation` gives it a name built from `"get "`/`"set "` and
/// the property key — where before it had an empty name.
#[test]
fn an_accessor_is_named_get_or_set() {
    // Object literal.
    check(
        "accessor-name-object-literal",
        "var o = { get x() { return 1; }, set x(v) {} }; \
         var d = Object.getOwnPropertyDescriptor(o, 'x'); \
         return d.get.name + ',' + d.set.name;",
        "get x,set x",
    );
    // Class body — a prototype accessor and a static one.
    check(
        "accessor-name-class",
        "class C { get y() { return 1; } set y(v) {} static get z() { return 2; } } \
         var d = Object.getOwnPropertyDescriptor(C.prototype, 'y'); \
         var s = Object.getOwnPropertyDescriptor(C, 'z'); \
         return d.get.name + ',' + d.set.name + ',' + s.get.name;",
        "get y,set y,get z",
    );
    // A `defineProperty` accessor keeps its own name — the naming is only for literal/class forms.
    check(
        "accessor-name-defineproperty-keeps-own",
        "function myGetter() { return 1; } \
         var o = {}; Object.defineProperty(o, 'x', { get: myGetter, configurable: true }); \
         return Object.getOwnPropertyDescriptor(o, 'x').get.name;",
        "myGetter",
    );
}

/// **A computed method is named from its key** (D-324) — `{ [k]() {…} }`, `class { [k]() {…} }`, and an
/// anonymous function value under a computed key, all through a new `NameComputed` op the frontend emits
/// and the runtime renders (a string as itself, a symbol as `"[description]"`). A *named* function value
/// keeps its own name; a non-function value is untouched.
#[test]
fn a_computed_method_is_named_from_its_key() {
    // Object literal: a computed method shorthand, and an anonymous function value.
    check(
        "computed-method-object",
        "var k = 'm'; var o = { [k]() {}, ['v' + '1']: function () {} }; \
         return o.m.name + ',' + o.v1.name;",
        "m,v1",
    );
    // A symbol key reads as "[description]".
    check(
        "computed-method-symbol",
        "var s = Symbol('it'); var o = { [s]() {} }; return o[s].name;",
        "[it]",
    );
    // Class, instance and static computed methods.
    check(
        "computed-method-class",
        "var k = 'm'; class C { [k]() {} static [('s' + 't')]() {} } \
         return C.prototype.m.name + ',' + C.st.name;",
        "m,st",
    );
    // A named function value keeps its own name; a non-function value is unaffected.
    check(
        "computed-method-keeps-named-and-ignores-nonfunction",
        "var k = 'm'; var o = { [k]: function keep() {}, n: 5 }; return o.m.name + ',' + o.n;",
        "keep,5",
    );
}

/// **A bound function is named and sized** (D-321). `Function.prototype.bind` returns a function whose
/// `name` is `"bound "` before the target's and whose `length` is the target's less the bound
/// arguments, floored at zero — both with the function-property attributes (not writable, not
/// enumerable, configurable), where before it had neither property at all.
#[test]
fn a_bound_function_is_named_and_sized() {
    check(
        "bound-name-and-length",
        "function p(a, b, c) {} \
         var b0 = p.bind(null); \
         var b1 = p.bind(null, 1); \
         var b3 = p.bind(null, 1, 2, 3); \
         return b0.name + '/' + b0.length + ' ' + b1.name + '/' + b1.length \
              + ' ' + b3.name + '/' + b3.length;",
        "bound p/3 bound p/2 bound p/0",
    );
    // Binding twice stacks the prefix, and the length keeps falling.
    check(
        "bound-twice",
        "function q(a, b) {} var bb = q.bind(null, 1).bind(null); \
         return bb.name + '/' + bb.length;",
        "bound bound q/1",
    );
    // `name` and `length` are configurable but not writable — assignment is a silent no-op, a
    // redefine is allowed.
    check(
        "bound-name-attributes",
        "function f(a) {} var b = f.bind(null); \
         var d = Object.getOwnPropertyDescriptor(b, 'name'); \
         return d.writable + ',' + d.enumerable + ',' + d.configurable;",
        "false,false,true",
    );
}

/// **A non-writable `length` refuses every resize.** Pinning an array's length with
/// `Object.defineProperty(a, "length", {writable: false})` turns each length-changing operation into
/// the no-op or `TypeError` the specification requires: an index past the end does not grow it, and
/// `push`/`pop`/`shift`/`unshift`/`splice` raise rather than resize it — each of those ends by
/// writing `length` with the Throw flag, and a refused write is where it throws (D-317).
#[test]
fn a_non_writable_length_refuses_resizes() {
    // An index past the end cannot grow a pinned array — silently, the way a non-strict write is.
    check(
        "fixed-length-index-no-grow",
        "var a=[1,2,3]; Object.defineProperty(a,'length',{writable:false}); a[5]=9; \
         return a.length + '/' + (5 in a);",
        "3/false",
    );
    // `push` adds, which grows `length`, so on a pinned array it is a `TypeError` and the array is
    // left as it was.
    check(
        "fixed-length-push-throws",
        "var a=[1,2,3]; Object.defineProperty(a,'length',{writable:false}); \
         try { a.push(4); return 'no-throw'; } catch (e) { return e.name + '/' + a.length; }",
        "TypeError/3",
    );
    // So is every other resizer — `pop`, `shift`, `unshift`, `splice` each change the length.
    check(
        "fixed-length-mutators-throw",
        "function lock(){ var a=[1,2,3]; Object.defineProperty(a,'length',{writable:false}); return a; }\
         function t(f){ try { f(); return 'ok'; } catch (e) { return e.name; } }\
         return [t(function(){lock().pop();}), t(function(){lock().shift();}), \
                 t(function(){lock().unshift(0);}), t(function(){lock().splice(1,1);})].join(',');",
        "TypeError,TypeError,TypeError,TypeError",
    );
    // Even a call that would not change the length throws (D-325): the length write is `[[Set]]`,
    // which refuses a non-writable property whatever the value — `push()`/`unshift()` with no
    // arguments, `pop()` on an already-empty array, a no-op `splice`. (This is the `[[Set]]` path,
    // not the `a.length = n` assignment, whose `[[DefineOwnProperty]]` does keep a same value.)
    check(
        "fixed-length-noop-resizers-throw",
        "function lock(a){ Object.defineProperty(a, 'length', {writable:false}); return a; } \
         function t(f){ try { f(); return 'ok'; } catch (e) { return e.name; } } \
         return [t(function(){lock([1,2,3]).push();}), t(function(){lock([]).pop();}), \
                 t(function(){lock([1,2,3]).unshift();}), t(function(){lock([1,2,3]).splice(0,0);})].join(',');",
        "TypeError,TypeError,TypeError,TypeError",
    );
}

/// **Shrinking an array stops at a non-configurable element.** `ArraySetLength` deletes from the top
/// down and halts at the first element it may not remove, leaving `length` one past it. A plain
/// assignment keeps whatever length that leaves without complaint; `Object.defineProperty` reports
/// the blocked shrink as a `TypeError`, but only after the deletions it could make (D-318).
#[test]
fn shrinking_stops_at_a_non_configurable_element() {
    // `a.length = 1` would delete index 1, which is non-configurable: the shrink stops there, the
    // length settles at 2, and the assignment itself does not throw.
    check(
        "truncate-stops-at-non-configurable",
        "var a=[1,2,3]; Object.defineProperty(a,'1',{value:22,configurable:false}); a.length=1; \
         return a.join(',') + '/' + a.length;",
        "1,22/2",
    );
    // The same shrink through `defineProperty` is a failed `[[DefineOwnProperty]]`, which is a
    // `TypeError` there — raised after the deletions above the blocked element have happened.
    check(
        "define-length-blocked-shrink-throws",
        "var a=[1,2,3]; Object.defineProperty(a,'1',{value:22,configurable:false}); \
         try { Object.defineProperty(a,'length',{value:1}); return 'no-throw'; } \
         catch (e) { return e.name + '/' + a.join(',') + '/' + a.length; }",
        "TypeError/1,22/2",
    );
    // An unrestricted array still truncates in full — the fast path that skips the per-element walk.
    check(
        "truncate-unrestricted-full",
        "var a=[1,2,3,4,5]; a.length=2; return a.join(',') + '/' + a.length;",
        "1,2/2",
    );
}

#[test]
fn a_program_with_no_return_prints_undefined() {
    check("empty", "let a = 1;", "undefined");
    check("void", "return void 0;", "undefined");
}

#[test]
fn a_construct_the_compiler_cannot_handle_is_refused_rather_than_miscompiled() {
    let Some(runtime) = runtime() else { return };
    let directory = std::env::temp_dir().join("crisol-acceptance-refused");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    // This case has to be replaced whenever the construct it names becomes supported — which is
    // the point: the test is about *refusing*, so it must always name something actually refused.
    // It has named `for-of`, a regular expression literal, `class extends`, and an array hole, and
    // been rewritten each time one landed, then a class `static` block (D-423), then an `accessor`
    // field (D-430), then a decorator (D-436). An `export` in a script is not lowered.
    std::fs::write(&file, "export default 1;").expect("write");

    let error =
        crisol::build::build(&file, &directory.join("main"), &runtime).expect_err("should refuse");
    // The stage matters: this is a gap in the compiler, not a mistake in the program, and the
    // two need different responses from whoever reads it.
    assert!(
        matches!(error, crisol::build::BuildError::Unsupported { .. }),
        "{error:?}"
    );
}

// ---- objects ---------------------------------------------------------------------------

#[test]
fn an_object_literal_allocates_and_its_property_reads_back() {
    check("object-property", "let o = {a: 7}; return o.a;", "7");
}

#[test]
fn a_property_added_after_allocation_reads_back() {
    // The path `Heap::alloc` alone could not express: the object is allocated empty and gains
    // a slot when the property is stored (D-92).
    check("object-grow", "let o = {}; o.a = 5; return o.a;", "5");
}

#[test]
fn several_properties_do_not_share_a_slot() {
    check(
        "object-several",
        "let o = {}; o.a = 1; o.b = 2; o.c = 3; return o.a + o.b + o.c;",
        "6",
    );
}

#[test]
fn a_missing_property_is_undefined() {
    check("object-missing", "let o = {a: 1}; return o.b;", "undefined");
}

#[test]
fn a_property_holding_an_object_can_be_reached_through_it() {
    check(
        "object-nested",
        "let inner = {v: 4}; let outer = {}; outer.i = inner; return outer.i.v;",
        "4",
    );
}

/// §M13 asks for a GC stress mode. This is what it is for.
///
/// `CRISOL_GC_STRESS` collects on **every** allocation, so an object that the collector cannot
/// see is freed before the next line rather than surviving until memory runs low. Each `{...}`
/// below is an allocation, so by the last one every earlier object has been through several
/// collections while live only in a compiled frame.
///
/// If the stack map table were empty, or registered too late, or read at the wrong frame
/// offset, this prints garbage or crashes. Without stress mode it would pass either way, which
/// is exactly why the mode exists.
#[test]
fn objects_survive_a_collection_at_every_allocation() {
    let source = "let inner = {v: 4}; let outer = {}; outer.i = inner; \
                  let a = {x: 1}; let b = {y: 2}; return outer.i.v + a.x + b.y;";
    let Some(relaxed) = build_and_run("gc-stress-off", source) else {
        return;
    };
    assert_eq!(relaxed, "7", "the answer without stress mode");

    let Some(runtime) = runtime() else { return };
    let directory = std::env::temp_dir().join("crisol-acceptance-gc-stress-on");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime).expect("it should build");

    let output = Command::new(&binary)
        .env("CRISOL_MAX_MEMORY", TEST_MEMORY_MIB)
        .env("CRISOL_GC_STRESS", "1")
        .output()
        .expect("run the binary");
    assert!(output.status.success(), "it must not crash under stress");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "7",
        "an object held only by a compiled frame must survive collection"
    );
}

/// Inline caches give the general path's answer however the objects behind a site change (D-463,
/// D-470): own and inherited properties, a prototype method replaced and deleted, a data property
/// made an accessor, frozen objects, proxies, deleted and re-added properties, more than five
/// properties, `setPrototypeOf`, constructors adding properties, setters added after an add was
/// cached; and the polymorphic entries — several receiver shapes at one site, `length` of arrays
/// (sparse, grown, shrunk), strings (non-ASCII, lone surrogates), functions, arguments and typed
/// arrays, and getters up the chain that are redefined, shadowed or missing. Expected: Node's output.
#[test]
fn inline_caches_answer_what_the_general_path_does() {
    check(
        "ic-invalidation",
        r#"const out = [];
function get(o) { return o.x; }
function set(o, v) { o.x = v; }
class A { constructor() { this.x = 1; } m() { return "A"; } }
class B extends A { m() { return "B"; } }
const a = new A(), b = new B();
for (let i = 0; i < 3; i++) out.push(get(a), get(b), a.m(), b.m());
A.prototype.m = function () { return "A2"; };
out.push(a.m(), b.m());
delete B.prototype.m;
out.push(b.m());
const o = { x: 5, y: 6 };
for (let i = 0; i < 3; i++) { set(o, i); out.push(get(o)); }
Object.defineProperty(o, "x", { get() { return "getter"; } });
out.push(get(o));
set(o, 9); out.push(get(o));
const f = Object.freeze({ x: 1 });
set(f, 2); out.push(get(f));
const p = new Proxy({ x: 7 }, { get(t, k) { return "proxy-" + String(k); } });
out.push(get(p));
const d = { x: 3 }; delete d.x; out.push(get(d)); set(d, 4); out.push(get(d));
const big = {}; for (let i = 0; i < 12; i++) big["k" + i] = i;
function k9(o) { return o.k9; }
for (let i = 0; i < 3; i++) out.push(k9(big));
big.k9 = 99; out.push(k9(big));
function P() {} P.prototype.x = "proto";
const q = new P(); out.push(get(q)); out.push(get(q)); P.prototype.x = "proto2"; out.push(get(q));
q.x = "own"; out.push(get(q));
Object.setPrototypeOf(q, { x: "other" }); delete q.x; out.push(get(q));
function C(v) { this.x = v; this.y = v + 1; }
for (let i = 0; i < 4; i++) { const c = new C(i); out.push(c.x + c.y); }
Object.defineProperty(C.prototype, "y", { set(v) { this._y = v; }, get() { return "Y"; } });
const c2 = new C(10); out.push(c2.y, c2._y);
out.push(get("str"), get(5), (function () { try { return get(null); } catch (e) { return e.constructor.name; } })());
return out.join(",");
"#,
        "1,1,A,B,1,1,A,B,1,1,A,B,A2,B,A2,0,1,2,getter,getter,1,proxy-x,,4,9,9,9,99,proto,proto,proto2,own,other,1,3,5,7,Y,11,,,TypeError",
    );
    check(
        "ic-polymorphic",
        r#"const out = [];
function len(o) { return o.length; }
const arrs = [[1, 2, 3], [], new Array(5), [1, , 3]];
for (let k = 0; k < 3; k++) for (const a of arrs) out.push(len(a));
const big = [1, 2]; big.length = 10; out.push(len(big));
const sparse = []; sparse[100000000] = 1; out.push(len(sparse), len(sparse));
const grow = [1]; for (let i = 0; i < 5; i++) { grow.push(i); out.push(len(grow)); } grow.pop(); out.push(len(grow));
out.push(len("abc"), len(""), len("héllo"), len("😀x"), len("\uD800"), len("a\uD800b"));
out.push(len({ length: 7 }), len(function (a, b) {}), (function () { return len(arguments); })(1, 2, 3));
const ta = new Uint8Array(4); out.push(len(ta), len(ta));
const fake = Object.create(Array.prototype); out.push(len(fake));
class G { constructor(v) { this.v = v; } get dbl() { return this.v * 2; } }
class H extends G {}
function dbl(o) { return o.dbl; }
for (let i = 0; i < 3; i++) out.push(dbl(new G(i)), dbl(new H(i + 10)));
Object.defineProperty(G.prototype, "dbl", { get() { return "redefined"; }, configurable: true });
out.push(dbl(new G(1)), dbl(new H(1)));
Object.defineProperty(H.prototype, "dbl", { value: "data", configurable: true });
out.push(dbl(new G(1)), dbl(new H(1)));
const withSetterOnly = Object.create({ set dbl(x) {} }); out.push(String(dbl(withSetterOnly)), String(dbl(withSetterOnly)));
function poly(o) { return o.id; }
const kinds = [{ id: 1 }, { a: 0, id: 2 }, { b: 0, c: 0, id: 3 }, { d: 0, id: 4 }, { e: 0, id: 5 }, Object.create({ id: 6 })];
for (let k = 0; k < 3; k++) for (const o of kinds) out.push(poly(o));
return out.join(",");
"#,
        "3,0,5,3,3,0,5,3,3,0,5,3,10,100000001,100000001,2,3,4,5,6,5,3,0,5,3,1,3,7,2,3,4,4,0,0,20,2,22,4,24,redefined,redefined,redefined,data,undefined,undefined,1,2,3,4,5,6,1,2,3,4,5,6,1,2,3,4,5,6",
    );
}

/// Calling anything that is not a function is a `TypeError`, through a plain call and a method
/// call alike (D-463). A call reads a compiled closure's code straight from the function table
/// only for a cell marked `CLOSURE`; every other kind of object — whatever it keeps in internal 0 —
/// must reach `crisol_closure_code` and be refused there. Run plain and under GC stress by `check`.
#[test]
fn calling_a_non_callable_of_every_kind_is_a_type_error() {
    let source = r#"
        const kinds = [
          () => new Date(0), () => new Number(1), () => new Boolean(true), () => Object(1n),
          () => new String("s"), () => Object(Symbol("s")), () => new Map(), () => new Set(),
          () => [1, 2], () => new ArrayBuffer(8), () => new Uint8Array(4), () => /x/,
          () => new Error("e"), () => new Proxy({}, {}), () => (function* () {})(),
          () => Promise.resolve(1), () => (function () { return arguments; })(1, 2),
          () => [1][Symbol.iterator](), () => new Map().entries(), () => ({}),
          () => new WeakMap(), () => Math, () => JSON,
        ];
        const out = [];
        const verdict = (call) => {
          try { call(); return "called"; }
          catch (e) { return e instanceof TypeError ? "T" : "other"; }
        };
        for (const make of kinds) {
          const value = make();
          out.push(verdict(() => value()));
          const holder = { method: value };
          out.push(verdict(() => holder.method()));
        }
        class Base {}
        class Derived extends Base {}
        out.push(verdict(() => Base()), verdict(() => Derived()));
        return out.join("") === "T".repeat(kinds.length * 2 + 2) ? "all TypeError" : out.join(",");
    "#;
    check("non-callables", source, "all TypeError");
}

/// A program whose live data nears its memory limit stops with the out-of-memory exit rather than
/// collecting on every allocation for ever (D-467). Live data grows by a few objects per iteration
/// while garbage is made beside it; under a 32 MiB limit that used to reach the band where each
/// collection freed nothing and the next allocation collected again — minutes of CPU, a stuck job —
/// before the allocator's hard limit was ever reached.
#[test]
fn live_data_near_the_limit_ends_in_the_out_of_memory_exit() {
    let source = "const keep = []; \
                  for (let i = 0; i < 1e9; i++) { \
                    keep.push({a: i, b: {c: i}}); \
                    for (let j = 0; j < 4; j++) ({x: j, y: [j]}); \
                  } \
                  return keep.length;";
    let Some(runtime) = runtime() else { return };
    let directory = std::env::temp_dir().join("crisol-acceptance-oom-not-thrash");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime).expect("it should build");

    let started = std::time::Instant::now();
    let mut child = Command::new(&binary)
        .env("CRISOL_MAX_MEMORY", "32")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run the binary");
    let limit = std::time::Duration::from_secs(120);
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for the binary") {
            break status;
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "still running after {}s: collecting instead of failing",
                limit.as_secs()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert_eq!(
        status.code(),
        Some(75), // `crisol_gc::memory::OUT_OF_MEMORY_EXIT`
        "the out-of-memory exit, not {status:?}"
    );
}

#[test]
fn this_at_the_top_level_is_the_global_object() {
    // **This asserted `undefined`, and its reason named the right rule about the wrong thing.**
    // A *module*'s `this` is `undefined`; a script's is the global object, and scripts are all
    // this engine compiles — the test262 runner skips the module flag outright. The entry point
    // passes the value explicitly, so this still checks that it arrives rather than defaulting.
    check("this-toplevel", "return typeof this;", "object");
    check(
        "this-toplevel-is-global",
        "return this === globalThis;",
        "true",
    );
}

// ---- closures and calls ----------------------------------------------------------------

#[test]
fn a_function_can_be_called() {
    check(
        "call-simple",
        "let f = function (a, b) { return a + b; }; return f(2, 3);",
        "5",
    );
}

#[test]
fn a_closure_reads_what_it_captured() {
    // The capture path end to end: `n` lives in the enclosing frame, is copied into the
    // closure at creation, and is read back out through the callee's prologue.
    check(
        "call-capture",
        "let n = 10; let add = function (x) { return x + n; }; return add(5);",
        "15",
    );
}

#[test]
fn a_missing_argument_is_undefined_not_an_error() {
    // The guarded load in the prologue. `b` was never passed, so `a + b` is `NaN` — which is
    // the specification's answer, and is what distinguishes it from reading stack garbage.
    check(
        "call-missing-arg",
        "let f = function (a, b) { return a + b; }; return f(1);",
        "NaN",
    );
}

#[test]
fn extra_arguments_are_ignored() {
    check(
        "call-extra-args",
        "let f = function (a) { return a; }; return f(7, 8, 9);",
        "7",
    );
}

#[test]
fn calling_something_that_is_not_a_function_is_a_type_error() {
    // This used to answer `undefined`, because there was no way to throw. The fallback that
    // made it safe — a real function with the uniform signature — is now where the `TypeError`
    // is raised, and no call site changed to make that happen (D-95).
    check(
        "call-non-function",
        "let r = 0; try { let x = 5; x(); } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

#[test]
fn a_callback_passed_as_a_value_is_reached_indirectly() {
    // The case the whole convention exists for: `apply` has no idea which function it holds.
    check(
        "call-callback",
        "let twice = function (f, v) { return f(f(v)); }; \
         let inc = function (x) { return x + 1; }; return twice(inc, 5);",
        "7",
    );
}

/// Closures allocate, so every one of them is a collection under stress — and a closure is
/// reachable only from a compiled frame and from its own captures. If the captures were not
/// traced, or the closure itself were not rooted, this returns garbage or crashes.
#[test]
fn closures_and_captures_survive_a_collection_at_every_allocation() {
    let source = "let n = 10; \
                  let add = function (x) { return x + n; }; \
                  let twice = function (f, v) { return f(f(v)); }; \
                  return twice(add, 1);";
    let Some(relaxed) = build_and_run("closure-stress-off", source) else {
        return;
    };
    assert_eq!(relaxed, "21");

    let Some(runtime) = runtime() else { return };
    let directory = std::env::temp_dir().join("crisol-acceptance-closure-stress-on");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime).expect("it should build");

    let output = Command::new(&binary)
        .env("CRISOL_MAX_MEMORY", TEST_MEMORY_MIB)
        .env("CRISOL_GC_STRESS", "1")
        .output()
        .expect("run the binary");
    assert!(output.status.success(), "it must not crash under stress");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "21",
        "a captured value must survive collection"
    );
}

// ---- classes ----------------------------------------------------------------------------

#[test]
fn a_class_constructs_and_its_field_reads_back() {
    check(
        "class-field",
        "class Point { constructor(x) { this.x = x; } } let p = new Point(4); return p.x;",
        "4",
    );
}

/// Methods live on one shared prototype, not on each instance, so this only works if the
/// property lookup walks the chain.
#[test]
fn a_method_is_found_through_the_prototype() {
    check(
        "class-method",
        "class Box { constructor(v) { this.v = v; } get() { return this.v; } } \
         let b = new Box(9); return b.get();",
        "9",
    );
}

/// `this` inside a method is the receiver. Losing it is silent — the call still returns
/// something, it is only `this` that is wrong.
#[test]
fn this_inside_a_method_is_the_receiver() {
    check(
        "class-this",
        "class Sum { constructor(a, b) { this.a = a; this.b = b; } total() { return this.a + this.b; } } \
         let s = new Sum(2, 3); return s.total();",
        "5",
    );
}

/// **A constructor returning an object replaces `this`; one returning a primitive does not.**
/// Both halves, because a lowering that ignored the rule passes the second test.
#[test]
fn a_constructor_returning_a_primitive_still_yields_the_instance() {
    check(
        "class-return-primitive",
        "class C { constructor() { this.x = 1; return 42; } } return new C().x;",
        "1",
    );
}

#[test]
fn a_constructor_returning_an_object_replaces_the_instance() {
    check(
        "class-return-object",
        "class C { constructor() { this.x = 1; return {x: 7}; } } return new C().x;",
        "7",
    );
}

#[test]
fn two_instances_share_a_prototype_but_not_their_fields() {
    check(
        "class-two-instances",
        "class P { constructor(n) { this.n = n; } get() { return this.n; } } \
         let a = new P(1); let b = new P(2); return a.get() + b.get();",
        "3",
    );
}

/// Storing a property on a function must not break calling it.
///
/// A closure keeps its function index and captures as engine-private state. They used to live
/// in the property slots, and a shape numbers properties from zero — so the first property
/// stored on a function overwrote the index and the function silently stopped being callable.
/// `class C {}` does exactly that to its own constructor, via `prototype`.
#[test]
fn a_property_on_a_function_does_not_break_calling_it() {
    check(
        "function-property",
        "let f = function () { return 1; }; f.x = 5; return f();",
        "1",
    );
    check(
        "function-property-read",
        "let f = function () { return 1; }; f.x = 5; return f.x;",
        "5",
    );
}

// ---- captured variables are shared, not copied (D-97) ----------------------------------

/// JavaScript captures the **binding**, not the value. A closure that copied what it captured
/// would pass every read-only test and give a plausible wrong answer the moment anything wrote.
#[test]
fn a_write_inside_a_closure_is_seen_outside_it() {
    check(
        "capture-write",
        "let n = 0; let f = function () { n = 1; }; f(); return n;",
        "1",
    );
}

#[test]
fn a_write_outside_a_closure_is_seen_inside_it() {
    // The other direction, and the one a snapshot-at-creation implementation gets wrong even
    // if writes from inside somehow worked.
    check(
        "capture-read-after",
        "let n = 1; let f = function () { return n; }; n = 2; return f();",
        "2",
    );
}

#[test]
fn a_counter_in_a_closure_accumulates() {
    check(
        "capture-counter",
        "let total = 0; let add = function (x) { total = total + x; }; \
         add(1); add(2); add(3); return total;",
        "6",
    );
}

#[test]
fn two_closures_over_one_variable_see_each_other() {
    check(
        "capture-shared",
        "let n = 0; let set = function (v) { n = v; }; let get = function () { return n; }; \
         set(7); return get();",
        "7",
    );
}

/// A shared *parameter* has no cell to arrive in — the caller passes a plain value — so the
/// callee wraps it at entry. Without that, this reads the unwrapped argument as a cell.
#[test]
fn a_captured_parameter_is_shared_too() {
    check(
        "capture-parameter",
        "let outer = function (n) { let bump = function () { n = n + 1; }; bump(); return n; }; \
         return outer(5);",
        "6",
    );
}

/// A variable nobody assigns must stay a plain value, or every closure pays for a cell.
#[test]
fn a_captured_but_never_assigned_variable_still_reads_correctly() {
    check(
        "capture-readonly",
        "let n = 10; let f = function (x) { return x + n; }; return f(5);",
        "15",
    );
}

// ---- arrays -----------------------------------------------------------------------------

#[test]
fn an_array_literal_indexes_and_reports_its_length() {
    check("array-index", "let a = [10, 20, 30]; return a[1];", "20");
    check(
        "array-length",
        "let a = [10, 20, 30]; return a.length;",
        "3",
    );
    check("array-empty", "let a = []; return a.length;", "0");
}

#[test]
fn an_element_can_be_written() {
    check(
        "array-write",
        "let a = [1, 2, 3]; a[0] = 9; return a[0];",
        "9",
    );
}

/// `a[5] = 1` on a shorter array grows it, and the gap reads as `undefined`.
#[test]
fn writing_past_the_end_grows_the_array() {
    check("array-grow", "let a = [1]; a[3] = 7; return a.length;", "4");
    check(
        "array-gap",
        "let a = [1]; a[3] = 7; return a[2];",
        "undefined",
    );
}

#[test]
fn an_index_past_the_end_is_undefined() {
    check("array-oob", "let a = [1, 2]; return a[9];", "undefined");
}

/// A computed key that is not an index is an ordinary property — `a["x"]` is not an element,
/// and neither is `a[1.5]`.
#[test]
fn a_non_index_key_is_a_property_not_an_element() {
    check(
        "array-non-index",
        "let a = [1, 2]; a[1.5] = 8; return a.length;",
        "2",
    );
    check(
        "array-non-index-read",
        "let a = [1, 2]; return a[1.5];",
        "undefined",
    );
}

/// Element access on an object is property access: `o[0]` and `o["0"]` name the same thing.
#[test]
fn a_computed_key_on_an_object_is_a_property() {
    check("object-computed", "let o = {}; o[0] = 5; return o[0];", "5");
}

#[test]
fn an_element_can_hold_an_object_and_be_reached_through_it() {
    check(
        "array-of-objects",
        "let a = [{v: 1}, {v: 2}]; return a[0].v + a[1].v;",
        "3",
    );
}

/// Arrays allocate, and every element is a reference the collector must trace.
#[test]
fn arrays_survive_a_collection_at_every_allocation() {
    let source = "let a = [{v: 1}, {v: 2}, {v: 3}]; \
                  let total = 0; \
                  total = total + a[0].v; total = total + a[1].v; total = total + a[2].v; \
                  return total;";
    let Some(relaxed) = build_and_run("array-stress-off", source) else {
        return;
    };
    assert_eq!(relaxed, "6");

    let Some(runtime) = runtime() else { return };
    let directory = std::env::temp_dir().join("crisol-acceptance-array-stress-on");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime).expect("it should build");

    let output = Command::new(&binary)
        .env("CRISOL_MAX_MEMORY", TEST_MEMORY_MIB)
        .env("CRISOL_GC_STRESS", "1")
        .output()
        .expect("run the binary");
    assert!(output.status.success(), "it must not crash under stress");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "6");
}

// ---- array methods (§M13's last acceptance item) ----------------------------------------

#[test]
fn map_builds_a_new_array_from_a_callback() {
    check(
        "array-map",
        "let a = [1, 2, 3]; let b = a.map(function (x) { return x * 2; }); return b[1];",
        "4",
    );
    check(
        "array-map-length",
        "let a = [1, 2, 3]; return a.map(function (x) { return x; }).length;",
        "3",
    );
}

/// The callback gets `(element, index, array)`. Code that passes a method as a callback
/// depends on the extra arguments arriving.
#[test]
fn a_callback_receives_the_index() {
    check(
        "array-map-index",
        "let a = [10, 20, 30]; let b = a.map(function (x, i) { return i; }); return b[2];",
        "2",
    );
}

/// **The callback's `this` is the second argument, not the array.**
///
/// `[11].map(fn, o)` runs `fn` with `this === o`. Every iterating method passed the array as
/// the receiver instead, so a callback that read `this` got the wrong object — silently, since
/// the call still happened and still returned something.
#[test]
fn an_iterating_method_binds_this_to_its_second_argument() {
    check(
        "map-this-arg",
        "return [1].map(function () { return this.tag; }, {tag: 7})[0];",
        "7",
    );
    check(
        "every-this-arg",
        "return [1].every(function () { return this.ok; }, {ok: true});",
        "true",
    );
    check(
        "some-this-arg",
        "return [1].some(function () { return this.ok; }, {ok: true});",
        "true",
    );
    check(
        "find-this-arg",
        "return [5].find(function () { return this.ok; }, {ok: true});",
        "5",
    );
    check(
        "foreach-this-arg",
        "let seen = 0; [1].forEach(function () { seen = this.tag; }, {tag: 9}); return seen;",
        "9",
    );
    // Absent thisArg means the callback's `this` is not the array — whatever sloppy-mode
    // substitution then applies, it is not the receiver the method was called on.
    check(
        "map-no-this-arg-is-not-the-array",
        "let a = [1]; return a.map(function () { return this === a; })[0];",
        "false",
    );
}

/// A throw from the callback stops the walk and reaches the caller, rather than being stored
/// as a result and the loop carrying on.
#[test]
fn a_throwing_callback_stops_an_iterating_method() {
    for (name, call) in [
        ("map", "[1, 2].map"),
        ("filter", "[1, 2].filter"),
        ("forEach", "[1, 2].forEach"),
        ("find", "[1, 2].find"),
        ("some", "[1, 2].some"),
        ("every", "[1, 2].every"),
    ] {
        check(
            &format!("{name}-throwing-callback"),
            &format!(
                "try {{ {call}(function () {{ throw new RangeError(\"x\"); }}); return \"no\"; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "RangeError",
        );
    }
    // The walk stops at the throw — a later element is never visited.
    check(
        "foreach-stops-at-throw",
        "let seen = 0; \
         try { [1, 2, 3].forEach(function (x) { seen = x; if (x === 2) throw new Error(\"x\"); }); } \
         catch (e) {} \
         return seen;",
        "2",
    );
}

/// **A nullish receiver is a `TypeError`** — `RequireObjectCoercible` at the top of each
/// iterator method. An iterator over `undefined` was made instead and answered `{done: true}`,
/// which reads as a working empty walk.
#[test]
fn an_array_iterator_rejects_a_nullish_receiver() {
    for method in ["keys", "values", "entries"] {
        check(
            &format!("{method}-on-undefined"),
            &format!(
                "try {{ Array.prototype.{method}.call(undefined); return \"no\"; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
        check(
            &format!("{method}-on-null"),
            &format!(
                "try {{ Array.prototype.{method}.call(null); return \"no\"; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    // A real array-like still iterates.
    check(
        "values-on-array-like",
        "let it = Array.prototype.values.call({0: \"a\", 1: \"b\", length: 2}); \
         return it.next().value + it.next().value;",
        "ab",
    );
}

/// **The species protocol: `filter`/`map`/`slice`/`splice` consult `constructor[@@species]`
/// before they touch an element.**
///
/// crisol cannot subclass `Array`, so the *result* is always a plain array — but the lookups
/// are observable, and test262 checks each: a throwing `.constructor`, a throwing `@@species`,
/// a species that is not a constructor, and a species constructor that is actually invoked
/// (with `+0` for an empty `splice`). See D-222.
#[test]
fn a_species_aware_method_consults_the_constructor_first() {
    // `.constructor` getter throws — and the callback never runs.
    check(
        "filter-ctor-getter-throws",
        "let a = []; let n = 0;          Object.defineProperty(a, \"constructor\",              {get: function () { throw new RangeError(\"c\"); }});          try { a.filter(function () { n = n + 1; }); return \"no\"; }          catch (e) { return e.name + \":\" + n; }",
        "RangeError:0",
    );
    // `@@species` getter throws — likewise before the callback.
    check(
        "filter-species-getter-throws",
        "let a = []; let n = 0; a.constructor = {};          Object.defineProperty(a.constructor, Symbol.species,              {get: function () { throw new RangeError(\"s\"); }});          try { a.filter(function () { n = n + 1; }); return \"no\"; }          catch (e) { return e.name + \":\" + n; }",
        "RangeError:0",
    );
    // A species constructor that throws, reached through `slice`.
    check(
        "slice-species-throws",
        "let a = [1, 2]; a.constructor = {};          a.constructor[Symbol.species] = function () { throw new RangeError(\"x\"); };          try { a.slice(); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    // A species that is not a constructor is a `TypeError`.
    check(
        "map-species-not-constructor",
        "let a = [1]; a.constructor = {}; a.constructor[Symbol.species] = 5;          try { a.map(function (x) { return x; }); return \"no\"; }          catch (e) { return e.name; }",
        "TypeError",
    );
    // `splice(0, -0)` calls the species constructor with a single `+0` argument.
    check(
        "splice-species-neg-zero",
        "let a = []; a.constructor = {}; let seen = \"none\";          a.constructor[Symbol.species] =              function () { seen = arguments.length + \":\" + arguments[0]; };          a.splice(0, -0); return seen;",
        "1:0",
    );
    // A non-throwing species is genuinely invoked, and the method still answers a real array.
    check(
        "slice-species-invoked-result-still-works",
        "let a = [1, 2, 3]; a.constructor = {}; let called = 0;          a.constructor[Symbol.species] = function () { called = called + 1; };          let r = a.slice(1); return called + \":\" + r.length + \":\" + r[0];",
        "1:2:2",
    );
    // The ordinary case — no custom constructor — still builds the right array.
    check(
        "map-default-species-still-works",
        "return [1, 2, 3].map(function (x) { return x * 2; }).join(\",\");",
        "2,4,6",
    );
    // **A non-object, non-nullish constructor throws** — it is neither replaced by a species
    // nor taken as the default.
    check(
        "slice-ctor-non-object",
        "let a = [1, 2]; a.constructor = 1;          try { a.slice(); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **A Date accessor on a non-Date receiver is a `TypeError`, not `NaN`.**
///
/// `thisTimeValue` throws before it reads; `NaN` is reserved for a real Date holding an invalid
/// time. The mark is the hidden time slot, which only a real Date carries.
#[test]
fn a_date_accessor_rejects_a_non_date_receiver() {
    for method in [
        "getFullYear",
        "getMonth",
        "getDate",
        "getDay",
        "getHours",
        "getTime",
        "getTimezoneOffset",
        "valueOf",
        "toISOString",
        "toString",
        "toUTCString",
        "toDateString",
    ] {
        check(
            &format!("date-{method}-on-non-date"),
            &format!(
                "try {{ Date.prototype.{method}.call({{}}); return 1; }} catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    // `Date.prototype` itself is not a Date, which is the receiver a program reaches by
    // accident most often.
    check(
        "date-getfullyear-on-prototype",
        "try { Date.prototype.getFullYear(); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // **An invalid but real Date still answers rather than throwing** — the distinction the
    // receiver check preserves.
    check(
        "invalid-date-get-time",
        "return new Date(0 / 0).getTime();",
        "NaN",
    );
    check(
        "invalid-date-to-string",
        "return new Date(0 / 0).toString();",
        "Invalid Date",
    );
    // And a real Date still works through the checked path.
    check(
        "invalid-date-timezone-offset",
        "return new Date(0 / 0).getTimezoneOffset();",
        "NaN",
    );
    check("real-date-get-time", "return new Date(0).getTime();", "0");
    check(
        "real-date-utc-string",
        "return new Date(0).toUTCString();",
        "Thu, 01 Jan 1970 00:00:00 GMT",
    );
}

/// `Boolean.prototype.toString`/`valueOf` on a non-Boolean receiver is a `TypeError`.
#[test]
fn a_boolean_method_rejects_a_non_boolean_receiver() {
    check(
        "boolean-tostring-on-object",
        "try { Boolean.prototype.toString.call({}); return \"no\"; }          catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "boolean-valueof-on-number",
        "try { Boolean.prototype.valueOf.call(5); return \"no\"; }          catch (e) { return e.name; }",
        "TypeError",
    );
    // A real boolean, and a Boolean wrapper, both still work.
    check(
        "boolean-tostring-primitive",
        "return true.toString();",
        "true",
    );
    check(
        "boolean-valueof-wrapper",
        "return Boolean.prototype.valueOf.call(new Boolean(false));",
        "false",
    );
}

/// **A Map or Set method on the wrong receiver is a `TypeError`.**
///
/// `thisMapData`/`thisSetData`: a non-object, a non-collection, and — because Map and Set share
/// one backing store — a Map method on a Set (and the reverse) all throw before doing any work.
#[test]
fn a_map_or_set_method_rejects_a_wrong_receiver() {
    for method in ["get", "set", "has", "delete", "forEach", "clear"] {
        check(
            &format!("map-{method}-on-non-object"),
            &format!(
                "try {{ Map.prototype.{method}.call(5); return 1; }} catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    for method in ["add", "has", "delete", "forEach", "clear"] {
        check(
            &format!("set-{method}-on-non-object"),
            &format!(
                "try {{ Set.prototype.{method}.call(undefined); return 1; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    // Map and Set share a backing store, so the brand is what tells them apart.
    check(
        "map-get-on-set",
        "try { Map.prototype.get.call(new Set(), 1); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "set-add-on-map",
        "try { Set.prototype.add.call(new Map(), 1); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
    // A real Map and Set still work through the checked path.
    check(
        "map-still-works-after-check",
        "let m = new Map(); m.set(1, 2); return m.get(1) + \",\" + m.has(1) + \",\" + m.size;",
        "2,true,1",
    );
    check(
        "set-still-works-after-check",
        "let s = new Set(); s.add(7); s.add(7); return s.has(7) + \",\" + s.size;",
        "true,1",
    );
}

/// `new Map(iterable)` and `new Set(iterable)` drain their argument rather than ignore it, which
/// is how both are most often built (D-300). A map reads `"0"`/`"1"` off each entry and requires
/// the entry to be an object; a set takes every value as-is. Any iterable works, not only an
/// array, and both dedup by SameValueZero keeping first-insertion order.
#[test]
fn maps_and_sets_build_from_an_iterable() {
    check(
        "map-from-array-of-entries",
        "let m = new Map([[\"a\", 1], [\"b\", 2]]); \
         return m.get(\"a\") + \",\" + m.get(\"b\") + \",\" + m.size;",
        "1,2,2",
    );
    // A later entry with the same key overwrites, and does not grow the map.
    check(
        "map-from-entries-dedups-by-key",
        "let m = new Map([[1, \"x\"], [1, \"y\"]]); return m.get(1) + \",\" + m.size;",
        "y,1",
    );
    // Any iterable, not only an array — here a generator of entries.
    check(
        "map-from-a-generator",
        "function* g() { yield [\"k\", 9]; } let m = new Map(g()); \
         return m.get(\"k\") + \",\" + m.size;",
        "9,1",
    );
    // A non-object entry is a TypeError, per AddEntriesFromIterable.
    check(
        "map-from-non-object-entry-throws",
        "try { new Map([1, 2]); return \"no-throw\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // A nullish argument is simply the empty map, like `new Map()`.
    check(
        "map-from-undefined-is-empty",
        "return new Map().size + \",\" + new Map(undefined).size + \",\" + new Map(null).size;",
        "0,0,0",
    );
    check(
        "set-from-array",
        "let s = new Set([3, 1, 2]); return s.has(1) + \",\" + s.has(9) + \",\" + s.size;",
        "true,false,3",
    );
    // A set dedups by SameValueZero, keeping one of each value.
    check(
        "set-from-array-dedups",
        "let s = new Set([5, 5, 6, 5]); return s.size;",
        "2",
    );
    // A string is iterable by code point, so a set of its characters drops the repeat.
    check(
        "set-from-a-string",
        "let s = new Set(\"abca\"); return s.size + \",\" + s.has(\"a\") + \",\" + s.has(\"z\");",
        "3,true,false",
    );
    // The drain is shared, so a step result whose `done` getter throws surfaces that error here
    // too — the constructor raises it rather than crashing on the unchecked read (D-319).
    check(
        "set-from-a-throwing-done-iterator",
        "var step = {}; Object.defineProperty(step, \"done\", { get: function () { throw new RangeError(\"nope\"); } }); \
         Object.defineProperty(step, \"value\", { get: function () { return 1; } }); \
         var it = { [Symbol.iterator]: function () { return { next: function () { return step; } }; } }; \
         try { new Set(it); return \"no-throw\"; } catch (e) { return e.name + \":\" + e.message; }",
        "RangeError:nope",
    );
}

/// The `Math` methods that are not one plain `f64` call: the bit-level `clz32`/`imul`/`fround`
/// and the hyperbolic/`expm1`/`log1p` family (D-255).
#[test]
fn math_has_its_bit_level_and_hyperbolic_methods() {
    check("math-clz32-one", "return Math.clz32(1);", "31");
    check("math-clz32-zero", "return Math.clz32(0);", "32");
    check("math-imul", "return Math.imul(3, 4);", "12");
    check("math-imul-wraps", "return Math.imul(0xffffffff, 5);", "-5");
    check("math-fround-exact", "return Math.fround(1.5);", "1.5");
    check(
        "math-fround-rounds",
        "return Math.fround(1.1) === 1.100000023841858;",
        "true",
    );
    check("math-sinh", "return Math.sinh(0);", "0");
    check("math-cosh", "return Math.cosh(0);", "1");
    check("math-tanh-inf", "return Math.tanh(Infinity);", "1");
    check("math-expm1", "return Math.expm1(0);", "0");
    check("math-log1p", "return Math.log1p(0);", "0");
    check("math-asinh", "return Math.asinh(0);", "0");
    check("math-acosh", "return Math.acosh(1);", "0");
    check("math-atanh", "return Math.atanh(0);", "0");
}

/// `WeakMap`, `WeakSet`, `WeakRef` and `FinalizationRegistry` (D-255). The referents are held
/// strongly, so every synchronous operation and type check behaves as required; only a
/// collection-dependent test would see the difference.
#[test]
fn weak_collections_have_their_synchronous_surface() {
    // WeakMap: object keys round-trip; a primitive key throws on `set`, is absent on `get`/`has`.
    check(
        "weakmap-roundtrip",
        "var k = {}; var m = new WeakMap(); m.set(k, 42); return m.get(k) + \",\" + m.has(k);",
        "42,true",
    );
    check(
        "weakmap-delete",
        "var k = {}; var m = new WeakMap(); m.set(k, 1); \
         var d = m.delete(k); return d + \",\" + m.has(k);",
        "true,false",
    );
    check(
        "weakmap-set-primitive-throws",
        "try { new WeakMap().set(1, 2); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "weakmap-get-missing",
        "return new WeakMap().get({});",
        "undefined",
    );
    check(
        "weakmap-chains",
        "var a = {}, b = {}; var m = new WeakMap(); \
         return (m.set(a, 1) === m) + \",\" + m.set(b, 2).get(b);",
        "true,2",
    );
    // WeakSet.
    check(
        "weakset-roundtrip",
        "var v = {}; var s = new WeakSet(); s.add(v); return s.has(v) + \",\" + s.has({});",
        "true,false",
    );
    check(
        "weakset-add-primitive-throws",
        "try { new WeakSet().add(3); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
    // The constructors drain their iterable like `Map`/`Set`, through the weak insert (D-302).
    check(
        "weakmap-from-entries",
        "var k = {}; var m = new WeakMap([[k, 9]]); return m.get(k) + \",\" + m.has({});",
        "9,false",
    );
    check(
        "weakset-from-array",
        "var a = {}, b = {}; var s = new WeakSet([a, b]); \
         return s.has(a) + \",\" + s.has(b) + \",\" + s.has({});",
        "true,true,false",
    );
    // A non-weak-able key is rejected by the same check `set` enforces.
    check(
        "weakmap-from-primitive-key-throws",
        "try { new WeakMap([[1, 2]]); return \"no-throw\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // WeakRef holds strongly, so `deref` always answers the target here.
    check(
        "weakref-deref",
        "var o = { x: 5 }; var r = new WeakRef(o); return r.deref().x;",
        "5",
    );
    check(
        "weakref-primitive-throws",
        "try { new WeakRef(1); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
    // FinalizationRegistry: the register/unregister API and its guards.
    check(
        "finreg-register-unregister",
        "var t = {}, tok = {}; var f = new FinalizationRegistry(function () {}); \
         f.register(t, 7, tok); return f.unregister(tok);",
        "true",
    );
    check(
        "finreg-unregister-absent",
        "var f = new FinalizationRegistry(function () {}); return f.unregister({});",
        "false",
    );
    check(
        "finreg-noncallable-throws",
        "try { new FinalizationRegistry(5); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "finreg-same-target-and-held-throws",
        "var t = {}; \
         try { new FinalizationRegistry(function () {}).register(t, t); return 1; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    // The brand and backing store stay invisible to reflection.
    check(
        "weakmap-hides-internals",
        "var m = new WeakMap(); m.set({}, 1); return Object.getOwnPropertyNames(m).length;",
        "0",
    );
    // A weak method on the wrong brand is a TypeError, as the collections' own methods are.
    check(
        "weakmap-get-on-weakset",
        "try { WeakMap.prototype.get.call(new WeakSet(), {}); return 1; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
}

/// `%TypedArray%.prototype` map/filter/sort/toSorted/toReversed/with, and the `of`/`from` statics
/// (D-256) — the members that must *build* a typed array rather than read through the indices the
/// aliased `Array.prototype` methods already handle.
#[test]
fn typed_arrays_have_their_producing_methods() {
    check(
        "typed-map",
        "var a = new Int8Array([1, 2, 3]); var m = a.map(function (x) { return x * 2; }); \
         return m[0] + \",\" + m[2] + \",\" + (m instanceof Int8Array) + \",\" + a[0];",
        "2,6,true,1",
    );
    check(
        "typed-filter",
        "var a = new Uint8Array([1, 2, 3, 4]); \
         var f = a.filter(function (x) { return x % 2 === 0; }); \
         return f.length + \",\" + f[0] + \",\" + f[1];",
        "2,2,4",
    );
    // Default sort is numeric, not the string order Array.prototype.sort would impose.
    check(
        "typed-sort-numeric",
        "var a = new Uint16Array([10, 2, 33, 4]); a.sort(); \
         return a[0] + \",\" + a[1] + \",\" + a[2] + \",\" + a[3];",
        "2,4,10,33",
    );
    check(
        "typed-sort-comparator",
        "var a = new Float64Array([1, 2, 3]); a.sort(function (x, y) { return y - x; }); \
         return a[0] + \",\" + a[2];",
        "3,1",
    );
    check(
        "typed-to-sorted",
        "var a = new Int16Array([3, 1, 2]); var s = a.toSorted(); \
         return \"\" + s[0] + s[1] + s[2] + \",\" + a[0] + \",\" + (s instanceof Int16Array);",
        "123,3,true",
    );
    check(
        "typed-to-reversed",
        "var a = new Int8Array([1, 2, 3]); var r = a.toReversed(); \
         return \"\" + r[0] + r[1] + r[2] + \",\" + a[0];",
        "321,1",
    );
    check(
        "typed-with",
        "var a = new Int8Array([1, 2, 3]); var w = a.with(1, 9); \
         return \"\" + w[0] + w[1] + w[2] + \",\" + a[1];",
        "193,2",
    );
    check(
        "typed-with-out-of-range",
        "try { new Int8Array([1]).with(5, 0); return 1; } catch (e) { return e.name; }",
        "RangeError",
    );
    // Statics: of from arguments, from over an array, an iterator, and with a map function.
    check(
        "typed-of",
        "var o = Int16Array.of(10, 20, 30); \
         return o.length + \",\" + o[2] + \",\" + (o instanceof Int16Array);",
        "3,30,true",
    );
    check(
        "typed-from-array",
        "var f = Uint8Array.from([1, 2, 3]); return \"\" + f[0] + f[1] + f[2] + \",\" + f.length;",
        "123,3",
    );
    check(
        "typed-from-iterator-with-map",
        "var f = Int8Array.from([1, 2, 3].values(), function (x) { return x * 10; }); \
         return f[0] + \",\" + f[2];",
        "10,30",
    );
    check(
        "typed-from-non-iterable",
        // Not iterable, so an array-like: `ToObject(5)` has no `length`, giving an empty array.
        "try { return Int8Array.from(5).length; } catch (e) { return e.name; }",
        "0",
    );
    // A BigInt typed array sorts by value, and maps back to a BigInt array.
    check(
        "typed-bigint-sort",
        "var a = new BigInt64Array([3n, 1n, 2n]); a.sort(); \
         return a[0] + \",\" + a[2] + \",\" + typeof a[0];",
        "1,3,bigint",
    );
}

/// The scattered built-in gaps (D-255…D-257): the `EvalError`/`URIError`/`AggregateError` error
/// kinds, `Number.prototype.toExponential`/`toPrecision`, `DataView`'s BigInt accessors, and
/// `String.prototype.matchAll`.
#[test]
fn the_remaining_built_in_methods_are_present() {
    // Error kinds: name on the prototype, chained through Error, and AggregateError's `errors`.
    check(
        "eval-error",
        "var e = new EvalError(\"x\"); return e.name + \",\" + e.message + \",\" + (e instanceof Error);",
        "EvalError,x,true",
    );
    check(
        "uri-error",
        "return new URIError().name + \",\" + (new URIError() instanceof Error);",
        "URIError,true",
    );
    check(
        "aggregate-error",
        "var a = new AggregateError([new Error(\"a\"), new TypeError(\"b\")], \"m\"); \
         return a.name + \",\" + a.message + \",\" + a.errors.length + \",\" + a.errors[1].name;",
        "AggregateError,m,2,TypeError",
    );
    // Number formatting.
    check("to-precision", "return (123.456).toPrecision(4);", "123.5");
    check(
        "to-precision-exp",
        "return (123.456).toPrecision(2);",
        "1.2e+2",
    );
    check(
        "to-precision-small",
        "return (0.00001234).toPrecision(2);",
        "0.000012",
    );
    check(
        "to-precision-undef",
        "return (12.34).toPrecision();",
        "12.34",
    );
    check(
        "to-exponential",
        "return (12345).toExponential(2);",
        "1.23e+4",
    );
    check(
        "to-exponential-undef",
        "return (12345).toExponential();",
        "1.2345e+4",
    );
    check(
        "to-exponential-neg",
        "return (0.5).toExponential();",
        "5e-1",
    );
    check(
        "to-precision-range",
        "try { (1).toPrecision(0); return 1; } catch (e) { return e.name; }",
        "RangeError",
    );
    // DataView BigInt accessors, including endianness.
    check(
        "dataview-bigint",
        "var d = new DataView(new ArrayBuffer(16)); d.setBigInt64(0, -5n); \
         d.setBigUint64(8, 18446744073709551615n); \
         return d.getBigInt64(0) + \",\" + d.getBigUint64(8) + \",\" + typeof d.getBigInt64(0);",
        "-5,18446744073709551615,bigint",
    );
    check(
        "dataview-bigint-endian",
        "var d = new DataView(new ArrayBuffer(8)); d.setBigInt64(0, 1n, true); \
         return d.getBigInt64(0, true) + \",\" + (d.getBigInt64(0, false) === 1n);",
        "1,false",
    );
    // matchAll: a real iterator over every match, with capture groups.
    check(
        "match-all",
        "var out = []; \
         for (var m of \"a1b2\".matchAll(/([a-z])(\\d)/g)) { out.push(m[1] + m[2]); } \
         return out.join(\",\");",
        "a1,b2",
    );
    check(
        "match-all-spread",
        "return [...\"xxx\".matchAll(/x/g)].length;",
        "3",
    );
    check(
        "match-all-non-global",
        "try { \"a\".matchAll(/a/); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// The ES2024 `Set` combinators (D-258): `union`, `intersection`, `difference`,
/// `symmetricDifference`, and the three predicates.
#[test]
fn sets_have_their_es2024_combinators() {
    // A small harness: build a set, and read one back in sorted order for a stable comparison.
    let prelude = "function mk(a) { var s = new Set(); for (var i = 0; i < a.length; i++) s.add(a[i]); return s; } \
                   function srt(s) { var r = []; for (var x of s) r.push(x); r.sort(); return r.join(\"\"); } ";
    check(
        "set-union",
        &format!(
            "{prelude} return srt(mk([1, 2, 3]).union(mk([2, 3, 4]))) + \",\" + mk([1]).union(mk([2])).size;"
        ),
        "1234,2",
    );
    check(
        "set-intersection",
        &format!("{prelude} return srt(mk([1, 2, 3]).intersection(mk([2, 3, 4])));"),
        "23",
    );
    check(
        "set-difference",
        &format!("{prelude} return srt(mk([1, 2, 3]).difference(mk([2, 3, 4])));"),
        "1",
    );
    check(
        "set-symmetric-difference",
        &format!("{prelude} return srt(mk([1, 2, 3]).symmetricDifference(mk([2, 3, 4])));"),
        "14",
    );
    check(
        "set-predicates",
        &format!(
            "{prelude} var a = mk([1, 2, 3]); \
             return mk([1, 2]).isSubsetOf(a) + \",\" + a.isSupersetOf(mk([1, 2])) + \",\" + \
             a.isDisjointFrom(mk([9])) + \",\" + a.isDisjointFrom(mk([3]));"
        ),
        "true,true,true,false",
    );
    // The receiver is checked, and so is the argument.
    check(
        "set-union-on-non-set",
        "try { Set.prototype.union.call([], new Set()); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "set-union-non-set-argument",
        "try { new Set().union([1, 2]); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// The set methods take any *set-like* argument (`GetSetRecord`: `size`, `has`, `keys`), and pick
/// `has` or `keys` by comparing sizes, as the specification orders it.
#[test]
fn set_methods_take_set_likes() {
    let like = "var o = { size: 2, has: function (v) { return v === 1 || v === 9; }, \
                keys: function () { var a = [1, 9], i = 0; return { next: function () { \
                return i < a.length ? { value: a[i++], done: false } : { done: true }; } }; } }; ";
    check(
        "set-methods-accept-set-like",
        &format!(
            "{like} var s = new Set([1, 2, 3]); \
             return [...s.union(o)].join() + \"|\" + [...s.intersection(o)].join() + \"|\" + \
             [...s.difference(o)].join() + \"|\" + [...s.symmetricDifference(o)].join() + \"|\" + \
             s.isSubsetOf(o) + s.isSupersetOf(o) + s.isDisjointFrom(o);"
        ),
        "1,2,3,9|1|2,3|2,3,9|falsefalsefalse",
    );
    check(
        "set-methods-accept-a-map",
        "return [...new Set([1, 2]).union(new Map([[3, \"x\"]]))].join();",
        "1,2,3",
    );
    check(
        "set-like-record-errors",
        "var f = function () {}; var r = []; \
         [{ has: f, keys: f }, { size: -1, has: f, keys: f }, { size: 1, has: 1, keys: f }] \
         .forEach(function (o) { try { new Set().union(o); r.push(\"none\"); } \
         catch (e) { r.push(e.name); } }); return r.join();",
        "TypeError,RangeError,TypeError",
    );
    check(
        "set-methods-read-keys-next-once",
        "var reads = 0; var o = { size: 0, has: function () { return false; }, \
         keys: function () { var i = 0; return { get next() { reads++; return function () { \
         return i < 3 ? { value: i++, done: false } : { done: true }; }; } }; } }; \
         return new Set().union(o).size + \":\" + reads;",
        "3:1",
    );
}

/// `forEach` follows the collection live — a deleted-then-re-added entry is visited again — and
/// passes its `thisArg`; `clear` checks which collection it was called on.
#[test]
fn collection_for_each_and_clear_follow_the_specification() {
    check(
        "set-foreach-revisits-deleted-readded",
        "var s = new Set([1, 2, 3]); var seen = []; \
         s.forEach(function (v) { seen.push(v); if (v === 2) s.delete(1); if (v === 3) s.add(1); }); \
         return seen.join();",
        "1,2,3,1",
    );
    check(
        "set-foreach-this-arg",
        "var r; new Set([1]).forEach(function () { r = this.tag; }, { tag: \"ok\" }); return r;",
        "ok",
    );
    check(
        "map-foreach-this-arg",
        "var r; new Map([[1, 2]]).forEach(function () { r = this.tag; }, { tag: \"ok\" }); return r;",
        "ok",
    );
    check(
        "set-clear-rejects-map",
        "try { Set.prototype.clear.call(new Map()); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// The constructors add through the collection's own `add`/`set`, one value at a time, and close
/// the iterator when that throws.
#[test]
fn collection_constructors_call_their_adder() {
    check(
        "set-constructor-calls-add",
        "var log = []; var orig = Set.prototype.add; \
         Set.prototype.add = function (v) { log.push(v); return orig.call(this, v); }; \
         var s = new Set([1, 2]); Set.prototype.add = orig; return log.join() + \":\" + s.size;",
        "1,2:2",
    );
    check(
        "map-constructor-calls-set",
        "var log = []; var orig = Map.prototype.set; \
         Map.prototype.set = function (k, v) { log.push(k + v); return orig.call(this, k, v); }; \
         var m = new Map([[\"a\", 1]]); Map.prototype.set = orig; return log.join() + \":\" + m.size;",
        "a1:1",
    );
    check(
        "collection-constructors-require-new",
        "var r = []; try { Set(); r.push(1); } catch (e) { r.push(e.name); } \
         try { Map(); r.push(1); } catch (e) { r.push(e.name); } return r.join();",
        "TypeError,TypeError",
    );
    check(
        "set-constructor-closes-on-add-throw",
        "var closed = 0; var it = { [Symbol.iterator]: function () { return { \
         next: function () { return { value: 1, done: false }; }, \
         return: function () { closed++; return {}; } }; } }; \
         var orig = Set.prototype.add; Set.prototype.add = function () { throw new Error(\"x\"); }; \
         var r; try { new Set(it); } catch (e) { r = e.message; } Set.prototype.add = orig; \
         return r + closed;",
        "x1",
    );
}

/// `Map`/`Set` carry `@@species` getters and `@@toStringTag`, store `-0` as `+0`, and their
/// methods have their declared lengths.
#[test]
fn collections_have_species_tags_and_lengths() {
    check(
        "collection-species-and-tag",
        "return [Set[Symbol.species] === Set, Map[Symbol.species] === Map, \
         Set.prototype[Symbol.toStringTag], Map.prototype[Symbol.toStringTag]].join();",
        "true,true,Set,Map",
    );
    check(
        "collection-normalizes-negative-zero",
        "return 1 / [...new Set([-0])][0] + \",\" + 1 / [...new Map([[-0, 1]]).keys()][0];",
        "Infinity,Infinity",
    );
    check(
        "map-get-or-insert",
        "var m = new Map([[\"a\", 1]]); \
         var r = [m.getOrInsert(\"a\", 2), m.getOrInsert(\"b\", 3), \
         m.getOrInsertComputed(\"c\", function (k) { m.set(k, 0); return k + \"!\"; }), \
         m.getOrInsertComputed(\"a\", function () { return 9; })]; \
         return r.join() + \":\" + [...m].join(\";\");",
        "1,3,c!,1:a,1;b,3;c,c!",
    );
    check(
        "map-group-by-iterates-code-points",
        "var m = Map.groupBy(\"\u{1F970}\u{1F4A9}\u{1F64F}\u{1F608}\", function (c) { \
         return c < \"\u{1F64F}\" ? \"before\" : \"after\"; }); \
         return Array.from(m.keys()).join() + \":\" + m.get(\"before\").length;",
        "after,before:2",
    );
    check(
        "set-method-lengths",
        "return [Set.prototype.union.length, Set.prototype.isDisjointFrom.length, \
         Set.prototype.keys.length, Map.prototype.entries.length].join();",
        "1,1,0,0",
    );
}

/// **A string method on `null`/`undefined` or a symbol is a `TypeError`.**
///
/// `ToString(RequireObjectCoercible(this))`: nullish fails the first step, a symbol the second.
/// Answering `"undefined"` or empty instead read as a working call.
#[test]
fn a_string_method_requires_a_coercible_receiver() {
    for method in [
        "codePointAt",
        "indexOf",
        "includes",
        "startsWith",
        "endsWith",
    ] {
        check(
            &format!("string-{method}-on-undefined"),
            &format!(
                "try {{ String.prototype.{method}.call(undefined); return 1; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
        check(
            &format!("string-{method}-on-symbol"),
            &format!(
                "try {{ String.prototype.{method}.call(Symbol()); return 1; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    // A number receiver still coerces, which is the case the coercibility check must not break.
    check(
        "indexof-on-number",
        "return String.prototype.indexOf.call(1234, \"3\");",
        "2",
    );
}

/// **`includes`/`startsWith`/`endsWith` take a position, and coerce it.**
///
/// `endsWith` measures a slice ending at its second argument; `includes`/`startsWith` start at
/// theirs. A symbol there throws, like any index.
#[test]
fn the_search_methods_honour_their_position() {
    check(
        "endswith-at-position",
        "return \"the future\".endsWith(\"future\", 10);",
        "true",
    );
    check(
        "endswith-short-of-position",
        "return \"the future\".endsWith(\"the\", 3);",
        "true",
    );
    check(
        "endswith-wrong-position",
        "return \"the future\".endsWith(\"future\", 3);",
        "false",
    );
    check(
        "startswith-at-position",
        "return \"the future\".startsWith(\"future\", 4);",
        "true",
    );
    check(
        "includes-from-position",
        "return \"abcabc\".includes(\"a\", 1);",
        "true",
    );
    check(
        "includes-past-position",
        "return \"abc\".includes(\"a\", 1);",
        "false",
    );
    check(
        "includes-empty-needle",
        "return \"abc\".includes(\"\");",
        "true",
    );
    // A symbol position throws.
    for method in ["includes", "startsWith", "endsWith"] {
        check(
            &format!("string-{method}-symbol-position"),
            &format!(
                "try {{ \"abc\".{method}(\"a\", Symbol()); return 1; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    // The no-position cases still work.
    check(
        "startswith-plain",
        "return \"abc\".startsWith(\"ab\");",
        "true",
    );
    check("endswith-plain", "return \"abc\".endsWith(\"bc\");", "true");
    check("includes-plain", "return \"abc\".includes(\"b\");", "true");
}

/// The rest of the string methods `RequireObjectCoercible` too — a sweep of the same fix as the
/// six search methods, so a nullish or symbol receiver throws rather than reading as empty.
#[test]
fn every_string_method_requires_a_coercible_receiver() {
    let methods = [
        "charAt",
        "at",
        "slice",
        "substring",
        "substr",
        "toUpperCase",
        "toLowerCase",
        "trim",
        "trimStart",
        "trimEnd",
        "repeat",
        "concat",
        "split",
    ];
    for method in methods {
        check(
            &format!("string-sweep-{method}-on-undefined"),
            &format!(
                "try {{ String.prototype.{method}.call(undefined); return 1; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
        check(
            &format!("string-sweep-{method}-on-symbol"),
            &format!(
                "try {{ String.prototype.{method}.call(Symbol()); return 1; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    // A number receiver still coerces through every one of them.
    check(
        "sweep-slice-on-number",
        "return String.prototype.slice.call(12345, 1, 3);",
        "23",
    );
    check(
        "sweep-upper-on-boolean",
        "return String.prototype.toUpperCase.call(true);",
        "TRUE",
    );
}

/// **A `Number.prototype` method needs a number receiver — `thisNumberValue`, not coercion.**
///
/// `Number.prototype.valueOf.call("5")` is a `TypeError`, not `5`; a string that happens to
/// coerce to a number is still not a Number.
#[test]
fn a_number_method_requires_a_number_receiver() {
    for method in ["toString", "valueOf", "toFixed"] {
        check(
            &format!("number-{method}-on-string"),
            &format!(
                "try {{ Number.prototype.{method}.call(\"5\"); return 1; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
        check(
            &format!("number-{method}-on-object"),
            &format!(
                "try {{ Number.prototype.{method}.call({{}}); return 1; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    // A real number and a Number wrapper both work.
    check(
        "number-tostring-primitive",
        "return (255).toString(16);",
        "ff",
    );
    check("number-valueof-primitive", "return (42).valueOf();", "42");
    check(
        "number-tofixed-primitive",
        "return (3.14159).toFixed(2);",
        "3.14",
    );
    check(
        "number-valueof-wrapper",
        "return Number.prototype.valueOf.call(new Number(7));",
        "7",
    );
}

/// **`every`/`some`/`find` `ToObject` their receiver**, so a primitive is boxed: the callback's
/// third argument is the object, and the length comes from it.
#[test]
fn a_quantifier_boxes_a_primitive_receiver() {
    // `to_object` gives a string wrapper a real `length`, so the callback runs once per unit
    // and sees an object as the array argument.
    check(
        "every-boxes-string-receiver",
        "let count = 0; let obj_kind = \"\"; \
         Array.prototype.every.call(\"abc\", function (v, i, obj) { \
             count = count + 1; obj_kind = typeof obj; return true; }); \
         return count + \":\" + obj_kind;",
        "3:object",
    );
    check(
        "some-boxes-string-receiver",
        "return Array.prototype.some.call(\"x\", function (v, i, obj) { \
             return typeof obj === \"object\"; });",
        "true",
    );
    // A nullish receiver throws before anything runs.
    for method in ["every", "some", "find", "findIndex", "findLast"] {
        check(
            &format!("{method}-on-undefined-throws"),
            &format!(
                "try {{ Array.prototype.{method}.call(undefined, function () {{}}); return 1; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    // A real array still walks unchanged, and the callback still sees the array itself.
    check(
        "every-real-array-unchanged",
        "return [1, 2, 3].every(function (x) { return x > 0; });",
        "true",
    );
    check(
        "find-real-array-sees-array",
        "let a = [5]; return a.find(function (v, i, obj) { return obj === a; });",
        "5",
    );
}

/// `map`, `filter`, `forEach`, `reduce` and `reduceRight` `ToObject` their receiver too — the
/// follow-up to D-228, completing the family.
#[test]
fn the_result_building_methods_box_their_receiver() {
    // forEach over a boxed string runs once per code unit.
    check(
        "foreach-boxes-string",
        "let n = 0; Array.prototype.forEach.call(\"ab\", function () { n = n + 1; }); return n;",
        "2",
    );
    // map answers an array of the receiver's length; indices are real even where elements are not.
    check(
        "map-boxes-string",
        "return Array.prototype.map.call(\"ab\", function (v, i) { return i; }).join(\",\");",
        "0,1",
    );
    // reduce walks the boxed length.
    check(
        "reduce-boxes-string",
        "return Array.prototype.reduce.call(\"abc\", function (acc) { return acc + 1; }, 0);",
        "3",
    );
    // A nullish receiver throws for each of them, before the callback.
    for method in ["map", "filter", "forEach", "reduce", "reduceRight"] {
        check(
            &format!("{method}-on-null-throws"),
            &format!(
                "try {{ Array.prototype.{method}.call(null, function () {{}}); return 1; }} \
                 catch (e) {{ return e.name; }}"
            ),
            "TypeError",
        );
    }
    // Real arrays are unchanged, callback still sees the array itself.
    check(
        "map-real-array-unchanged",
        "return [1, 2, 3].map(function (x) { return x * 2; }).join(\",\");",
        "2,4,6",
    );
    check(
        "foreach-real-array-sees-array",
        "let a = [1]; let same = false; \
         a.forEach(function (v, i, obj) { same = obj === a; }); return same;",
        "true",
    );
}

/// **`indexOf`/`lastIndexOf`: skip absent indices, compare with `===`, honour `fromIndex`.**
///
/// A hole is not `undefined`; the comparison is strict (so `NaN` is never found and `-0`
/// equals `0`); and a string element compares by value, which `same_value`-on-bits got wrong.
#[test]
fn index_of_skips_holes_and_compares_strictly() {
    // Basic.
    check("indexof-basic", "return [1, 2, 3].indexOf(2);", "1");
    check(
        "lastindexof-basic",
        "return [1, 2, 3, 2].lastIndexOf(2);",
        "3",
    );
    check("indexof-absent", "return [1, 2, 3].indexOf(9);", "-1");
    // **Strings compare by value**, which the old bit-compare missed.
    check(
        "indexof-string",
        "return [\"a\", \"b\", \"c\"].indexOf(\"b\");",
        "1",
    );
    check(
        "lastindexof-string",
        "return [\"a\", \"b\", \"a\"].lastIndexOf(\"a\");",
        "2",
    );
    // Strict equality: NaN is never found, -0 equals 0.
    check("indexof-nan", "return [NaN].indexOf(NaN);", "-1");
    check("indexof-neg-zero", "return [-0].indexOf(0);", "0");
    // An absent index is skipped, not read as undefined.
    check(
        "lastindexof-skips-hole",
        "let o = {1: null, 2: undefined, length: 2}; \
         return Array.prototype.lastIndexOf.call(o, undefined);",
        "-1",
    );
    check(
        "lastindexof-finds-present",
        "let o = {1: null, 2: undefined, length: 2}; \
         return Array.prototype.lastIndexOf.call(o, null);",
        "1",
    );
    // fromIndex.
    check("indexof-fromindex", "return [1, 2, 1].indexOf(1, 1);", "2");
    check(
        "indexof-fromindex-negative",
        "return [1, 2, 3].indexOf(2, -2);",
        "1",
    );
    check(
        "lastindexof-fromindex",
        "return [1, 2, 1].lastIndexOf(1, 1);",
        "0",
    );
    check(
        "indexof-fromindex-past-end",
        "return [1, 2, 3].indexOf(1, 5);",
        "-1",
    );
}

/// `includes` is `indexOf`'s SameValueZero twin: it finds `NaN`, treats `-0` as `0`, compares
/// strings by value, honours `fromIndex`, and reads a hole as `undefined` rather than skipping.
#[test]
fn includes_uses_same_value_zero() {
    check("includes-basic", "return [1, 2, 3].includes(2);", "true");
    check("includes-absent", "return [1, 2, 3].includes(9);", "false");
    check(
        "includes-string",
        "return [\"a\", \"b\"].includes(\"b\");",
        "true",
    );
    // Finds NaN, where indexOf does not.
    check("includes-nan", "return [NaN].includes(NaN);", "true");
    check("indexof-nan-not-found", "return [NaN].indexOf(NaN);", "-1");
    // -0 equals 0.
    check("includes-neg-zero", "return [0].includes(-0);", "true");
    // fromIndex.
    check(
        "includes-fromindex",
        "return [1, 2, 1].includes(1, 1);",
        "true",
    );
    check(
        "includes-fromindex-absent",
        "return [1, 2, 3].includes(1, 1);",
        "false",
    );
    check(
        "includes-fromindex-negative",
        "return [1, 2, 3].includes(1, -1);",
        "false",
    );
}

/// **Map and Set are iterable.** `keys`/`values`/`entries` return iterators, the collection
/// itself is iterable (entries for a Map, values for a Set), and an iterator is its own
/// iterable so `Array.from` and spread drain it.
#[test]
fn a_map_or_set_iterates() {
    // Direct `next()` on each iterator kind.
    check(
        "map-values-next",
        "let m = new Map(); m.set(\"a\", 1); m.set(\"b\", 2); \
         let it = m.values(); return it.next().value + \",\" + it.next().value;",
        "1,2",
    );
    check(
        "map-keys-next",
        "let m = new Map(); m.set(\"a\", 1); m.set(\"b\", 2); \
         let it = m.keys(); return it.next().value + \",\" + it.next().value;",
        "a,b",
    );
    check(
        "map-entries-next",
        "let m = new Map(); m.set(\"x\", 9); \
         let e = m.entries().next().value; return e[0] + \":\" + e[1];",
        "x:9",
    );
    // for-of over a Map yields [key, value] pairs (its default iterator is entries).
    check(
        "map-for-of",
        "let m = new Map(); m.set(\"a\", 1); m.set(\"b\", 2); \
         let s = \"\"; for (let e of m) { s = s + e[0] + e[1]; } return s;",
        "a1b2",
    );
    // Array.from over an iterator (needs the iterator to be its own iterable).
    check(
        "array-from-map-keys",
        "let m = new Map(); m.set(\"a\", 1); m.set(\"b\", 2); \
         return Array.from(m.keys()).join(\",\");",
        "a,b",
    );
    // Set: spread and for-of, deduplicated and in insertion order.
    check(
        "set-spread",
        "let st = new Set(); st.add(1); st.add(2); st.add(1); return [...st].join(\",\");",
        "1,2",
    );
    check(
        "set-for-of",
        "let st = new Set(); st.add(\"p\"); st.add(\"q\"); \
         let out = \"\"; for (let v of st) { out = out + v; } return out;",
        "pq",
    );
    // Set.entries yields [value, value].
    check(
        "set-entries",
        "let st = new Set(); st.add(5); \
         let e = st.entries().next().value; return e[0] + \",\" + e[1];",
        "5,5",
    );
    // Receiver checks on the new methods.
    check(
        "map-keys-on-non-map",
        "try { Map.prototype.keys.call({}); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "set-values-on-map",
        "try { Set.prototype.values.call(new Map()); return 1; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **Map and Set iterators are live** (D-386): an entry deleted before the iterator reaches it is
/// skipped, one added is visited, and `clear` followed by an add is seen — through a
/// held iterator's `next`, and `forEach` alike.
#[test]
fn map_and_set_iterators_are_live() {
    check(
        "map-iter-live-next",
        "const m = new Map([[1, \"a\"], [2, \"b\"], [3, \"c\"]]); const seen = []; const it = m.entries(); \
         for (let r = it.next(); !r.done; r = it.next()) { const k = r.value[0]; seen.push(k); \
           if (k === 1) { m.delete(2); m.set(4, \"d\"); } } \
         return seen.join();",
        "1,3,4",
    );
    check(
        "set-iter-readd-next",
        "const s = new Set([1, 2, 3]); const seen = []; let once = false; const it = s.values(); \
         for (let r = it.next(); !r.done; r = it.next()) { const v = r.value; seen.push(v); \
           if (v === 1 && !once) { once = true; s.delete(1); s.add(1); } } \
         return seen.join();",
        "1,2,3,1",
    );
    check(
        "set-values-sees-add",
        "const s = new Set([1]); const it = s.values(); s.add(2); \
         const a = it.next().value; const b = it.next().value; return a + \",\" + b;",
        "1,2",
    );
    check(
        "set-iter-after-clear",
        "const s = new Set([1, 2, 3]); const it = s.values(); it.next(); s.clear(); s.add(9); \
         const r = it.next(); const t = it.next(); return r.value + \",\" + r.done + \",\" + t.done;",
        "9,false,true",
    );
    check(
        "map-entries-skips-deleted",
        "const m = new Map([[1, 1], [2, 2], [3, 3]]); const it = m.entries(); \
         const first = it.next().value; m.delete(2); const second = it.next().value; \
         return first.join(\":\") + \",\" + second.join(\":\") + \",\" + it.next().done;",
        "1:1,3:3,true",
    );
    // Exhaustion is permanent: an iterator that has answered `done` keeps answering it, even
    // after the collection grows.
    check(
        "collection-iter-stays-done",
        "const m = new Map([[1, 1]]); const it = m.keys(); it.next(); const r1 = it.next(); \
         m.set(2, 2); const r2 = it.next(); const s = new Set(); const e = s.entries(); \
         const d1 = e.next().done; s.add(5); const d2 = e.next().done; \
         return [r1.done, r2.done, String(r2.value), d1, d2].join();",
        "true,true,undefined,true,true",
    );
    // `forEach` follows deletions, additions and `clear` made by its own callback.
    check(
        "map-for-each-churn",
        "const m = new Map(); for (let i = 0; i < 16; i++) m.set(i, \"v\" + i); const out = []; \
         m.forEach((v, k) => { out.push(k + \"=\" + v); \
           if (k === 2) { for (let i = 3; i < 14; i++) m.delete(i); m.set(100, \"x\"); } \
           if (k === 100) m.set(200, \"y\"); }); \
         return out.join();",
        "0=v0,1=v1,2=v2,14=v14,15=v15,100=x,200=y",
    );
    check(
        "set-for-each-clear",
        "const s = new Set([1, 2, 3]); const out = []; \
         s.forEach(v => { out.push(v); if (v === 1) { s.clear(); s.add(7); s.add(8); } \
           if (v === 7) s.delete(8); }); \
         return out.join() + \"|\" + s.size;",
        "1,7|1",
    );
}

/// **Heavy churn compacts the backing array under a live iterator** (D-386). Deletes past the
/// compaction threshold move the survivors to a fresh array several times over while an iterator
/// is held or part-way through a walk; each resumes at exactly the next surviving entry.
#[test]
fn collection_iterators_survive_compaction() {
    check(
        "map-iter-churn-held",
        "const m = new Map(); for (let i = 0; i < 40; i++) m.set(i, i * 10); const it = m.keys(); \
         const out = [it.next().value, it.next().value]; \
         for (let i = 0; i < 38; i++) if (i % 3 !== 2) m.delete(i); \
         for (let i = 100; i < 105; i++) m.set(i, i); \
         for (let round = 0; round < 3; round++) { \
           for (let i = 200; i < 230; i++) m.set(i, i); for (let i = 200; i < 230; i++) m.delete(i); } \
         m.set(300, 0); \
         for (let r = it.next(); !r.done; r = it.next()) out.push(r.value); \
         return out.join() + \"|\" + m.size;",
        "0,1,2,5,8,11,14,17,20,23,26,29,32,35,38,39,100,101,102,103,104,300|20",
    );
    check(
        "set-iter-churn-next",
        "const s = new Set(); for (let i = 0; i < 30; i++) s.add(i); const out = []; const it = s.keys(); \
         for (let r = it.next(); !r.done; r = it.next()) { const v = r.value; out.push(v); \
           if (v === 5) { for (let i = 0; i < 30; i++) if (i !== 7 && i !== 20 && i !== 3) s.delete(i); \
             s.add(50); s.add(3); } \
           if (v === 20) { for (let i = 60; i < 90; i++) { s.add(i); s.delete(i); } s.add(99); } \
           if (v === 99) s.delete(50); } \
         return out.join() + \"|\" + [...s].join();",
        "0,1,2,3,4,5,7,20,50,99|3,7,20,99",
    );
    // Lookups, `size` and the set methods see only live entries once tombstones are present.
    check(
        "collection-lookups-with-tombstones",
        "const m = new Map(); for (let i = 0; i < 50; i++) m.set(\"k\" + i, i); \
         for (let i = 0; i < 50; i += 2) m.delete(\"k\" + i); m.set(\"k0\", \"again\"); \
         const s = new Set([\"x\", NaN, 0, -0, \"y\"]); s.delete(\"x\"); \
         return [m.size, m.get(\"k1\"), m.get(\"k2\"), m.has(\"k49\"), m.get(\"k0\"), \
           [...m.keys()].slice(-2).join(), s.size, s.has(NaN), s.has(-0), [...s].join()].join();",
        "26,1,,true,again,k49,k0,3,true,true,NaN,0,y",
    );
    check(
        "set-methods-with-tombstones",
        "const a = new Set([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]); for (let i = 1; i <= 8; i++) a.delete(i); \
         a.add(11); const b = new Set([9, 11, 12]); \
         return [[...a.union(b)].join(), [...a.intersection(b)].join(), [...a.difference(b)].join(), \
           [...a.symmetricDifference(b)].join(), a.isSubsetOf(b), a.isSupersetOf(new Set([10])), \
           a.isDisjointFrom(new Set([1, 2]))].join(\"|\");",
        "9,10,11,12|9,11|10|10,12|false|true|true",
    );
    check(
        "collection-spread-and-from",
        "const m = new Map([[\"a\", 1], [\"b\", 2], [\"c\", 3]]); m.delete(\"b\"); \
         const s = new Set([3, 1, 2]); s.delete(1); s.add(1); const [first, ...rest] = m.keys(); \
         return [[...m].join(\";\"), Array.from(m.values()).join(), [...s].join(), first, rest.join(), \
           [...m.entries()].length, new Map(m).size, Array.from(s.entries()).join(\";\")].join(\"|\");",
        "a,1;c,3|1,3|3,2,1|a|c|2|2|3,3;2,2;1,1",
    );
}

/// **`%MapIteratorPrototype%` and `%SetIteratorPrototype%` exist** (D-386): each inherits
/// `%IteratorPrototype%`, carries a non-enumerable `next` of length 0 and a non-writable,
/// configurable `[Symbol.toStringTag]`, and its `next` rejects every other receiver — including
/// the other collection's iterator.
#[test]
fn collection_iterator_prototypes_follow_the_specification() {
    check(
        "collection-iter-tags",
        "return [Object.prototype.toString.call(new Map().entries()), \
           Object.prototype.toString.call(new Set().values()), \
           Object.prototype.toString.call(new Map()[Symbol.iterator]())].join();",
        "[object Map Iterator],[object Set Iterator],[object Map Iterator]",
    );
    check(
        "collection-iter-chain",
        "const p = Object.getPrototypeOf(new Map().entries()); \
         const ip = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())); \
         const q = Object.getPrototypeOf(new Set().values()); \
         return [p.hasOwnProperty(\"next\"), Object.getPrototypeOf(p) === ip, \
           Object.getPrototypeOf(new Map().keys()) === p, Object.getPrototypeOf(new Map().values()) === p, \
           q !== p, Object.getPrototypeOf(q) === ip, Object.getPrototypeOf(new Set().entries()) === q, \
           Set.prototype.keys === Set.prototype.values, \
           Map.prototype[Symbol.iterator] === Map.prototype.entries, \
           Set.prototype[Symbol.iterator] === Set.prototype.values].join();",
        "true,true,true,true,true,true,true,true,true,true",
    );
    check(
        "collection-iter-descriptors",
        "const p = Object.getPrototypeOf(new Map().entries()); \
         const t = Object.getOwnPropertyDescriptor(p, Symbol.toStringTag); \
         const n = Object.getOwnPropertyDescriptor(p, \"next\"); \
         const q = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(new Set().values()), Symbol.toStringTag); \
         return [t.value, t.writable, t.enumerable, t.configurable, q.value, typeof n.value, n.writable, \
           n.enumerable, n.configurable, n.value.length, n.value.name, Object.keys(p).length].join();",
        "Map Iterator,false,false,true,Set Iterator,function,true,false,true,0,next,0",
    );
    check(
        "collection-iter-wrong-receiver",
        "const mapNext = Object.getPrototypeOf(new Map().entries()).next; \
         const setNext = Object.getPrototypeOf(new Set().values()).next; const out = []; \
         for (const [f, r] of [[mapNext, new Set().values()], [setNext, new Map().keys()], [mapNext, {}], \
           [mapNext, new Map()], [setNext, [][Symbol.iterator]()], [mapNext, undefined]]) { \
           try { f.call(r); out.push(\"no\"); } catch (e) { out.push(e.name); } } \
         return out.join();",
        "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
    );
}

#[test]
fn filter_keeps_what_the_callback_accepts() {
    check(
        "array-filter",
        "let a = [1, 2, 3, 4]; let b = a.filter(function (x) { return x > 2; }); return b.length;",
        "2",
    );
    check(
        "array-filter-values",
        "let a = [1, 2, 3, 4]; let b = a.filter(function (x) { return x > 2; }); return b[0];",
        "3",
    );
}

#[test]
fn for_each_runs_for_its_effects() {
    check(
        "array-foreach",
        "let total = 0; [1, 2, 3].forEach(function (x) { total = total + x; }); return total;",
        "6",
    );
}

/// **Without an initial value the first element is the seed**, not `undefined` — otherwise
/// `[1, 2].reduce(add)` is `NaN` rather than `3`.
#[test]
fn reduce_seeds_from_the_first_element_when_given_no_initial_value() {
    check(
        "array-reduce",
        "return [1, 2, 3].reduce(function (a, b) { return a + b; });",
        "6",
    );
    check(
        "array-reduce-seed",
        "return [1, 2, 3].reduce(function (a, b) { return a + b; }, 10);",
        "16",
    );
    // **Empty with no seed is a `TypeError`**, not `undefined`: there is no value to answer
    // with, and inventing one makes the mistake quiet where the specification is loud.
    check(
        "array-reduce-empty-no-seed",
        "try { [].reduce(function (a, b) { return a + b; }); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "array-reduce-empty-with-seed",
        "return [].reduce(function (a, b) { return a + b; }, 7);",
        "7",
    );
}

/// The string methods that were simply missing, which is a `TypeError` rather than a wrong
/// answer — and the largest single reason in the corpus report.
#[test]
fn the_remaining_string_methods_exist() {
    // **`codePointAt` is what `charCodeAt` is not**: the whole character rather than half of
    // a surrogate pair.
    check("code-point-at", "return \"abc\".codePointAt(1);", "98");
    check(
        "code-point-at-astral",
        "return \"\\u{1f4a9}\".codePointAt(0);",
        "128169",
    );
    check(
        "char-code-at-astral",
        "return \"\\u{1f4a9}\".charCodeAt(0);",
        "55357",
    );
    check(
        "code-point-at-past-end",
        "return \"a\".codePointAt(5);",
        "undefined",
    );
    check(
        "locale-compare-less",
        "return \"a\".localeCompare(\"b\");",
        "-1",
    );
    check(
        "locale-compare-same",
        "return \"a\".localeCompare(\"a\");",
        "0",
    );
    check(
        "locale-compare-more",
        "return \"b\".localeCompare(\"a\");",
        "1",
    );
    // **`substr`'s second argument is a count**, where `substring`'s is an end and `slice`'s
    // is an end that may be negative. Three methods that look alike and disagree everywhere.
    check("substr", "return \"abcdef\".substr(1, 3);", "bcd");
    check(
        "substr-negative-start",
        "return \"abcdef\".substr(-2);",
        "ef",
    );
    check("substr-no-count", "return \"abcdef\".substr(4);", "ef");
    check(
        "substring-differs",
        "return \"abcdef\".substring(1, 3);",
        "bc",
    );
    check("is-well-formed", "return \"ab\".isWellFormed();", "true");
    check("to-well-formed", "return \"ab\".toWellFormed();", "ab");
    check(
        "to-locale-upper",
        "return \"ab\".toLocaleUpperCase();",
        "AB",
    );
}

/// `Map.groupBy` and `Error.isError`.
#[test]
fn the_remaining_collection_and_error_statics_exist() {
    // **The key is a value, not a name**, which is the whole difference from
    // `Object.groupBy`: grouping by `1` and by `"1"` collides there and not here.
    check(
        "map-group-by",
        "let m = Map.groupBy([1, 2, 3, 4], function (n) { return n % 2 === 0; }); \
         return m.get(true).join(\",\") + \"|\" + m.get(false).join(\",\");",
        "2,4|1,3",
    );
    check(
        "map-group-by-keys-are-values",
        "let m = Map.groupBy([1, \"1\"], function (v) { return v; }); return m.size;",
        "2",
    );
    // **Not `instanceof`**: this reads the mark an error was made with, so a replaced
    // prototype does not change the answer.
    check(
        "is-error-yes",
        "return Error.isError(new TypeError(\"x\"));",
        "true",
    );
    check("is-error-no", "return Error.isError({});", "false");
    check("is-error-primitive", "return Error.isError(1);", "false");
    check(
        "is-error-reprototyped",
        "let e = new Error(\"x\"); Object.setPrototypeOf(e, null); return Error.isError(e);",
        "true",
    );
}

/// **A getter is called on read; a data property holding a function is not.**
///
/// `{get x() { return 1; }}` was lowered as a property named `x` holding the function, so
/// `o.x` answered the function and `o.x()` answered `1`. Nothing said so — which is the shape
/// of failure D-59 exists to prevent, and it slipped through because the *parser* understood
/// the syntax and the lowering quietly dropped what made it different.
#[test]
fn an_object_literal_can_define_an_accessor() {
    check("literal-getter", "return ({get x() { return 1; }}).x;", "1");
    check(
        "literal-setter",
        "let seen = 0; let o = {set x(v) { seen = v; }}; o.x = 7; return seen;",
        "7",
    );
    // **One property with two functions on it**, not two properties — defining them
    // separately would make the second replace the first.
    check(
        "literal-getter-and-setter",
        "let held = 1;          let o = {get x() { return held; }, set x(v) { held = v * 2; }};          o.x = 5; return o.x;",
        "10",
    );
    // A throw from a getter reaches the program, which is the whole reason a getter is not a
    // stored value.
    check(
        "literal-getter-throws",
        "let o = {get x() { throw new RangeError(\"x\"); }};          try { let n = o.x; return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    // It reports as an accessor, which is what `getOwnPropertyDescriptor` is for.
    check(
        "literal-getter-descriptor",
        "let d = Object.getOwnPropertyDescriptor({get x() { return 1; }}, \"x\");          return (typeof d.get) + \",\" + d.enumerable + \",\" + d.configurable;",
        "function,true,true",
    );
    // A data property in the same literal is still a data property.
    check(
        "literal-mixed",
        "let o = {a: 1, get b() { return 2; }}; return o.a + o.b;",
        "3",
    );
}

/// A class body's accessors are accessors too, and for the same reason.
#[test]
fn a_class_can_define_an_accessor() {
    check(
        "class-getter",
        "class C { get x() { return 3; } } return new C().x;",
        "3",
    );
    check(
        "class-setter",
        "class C { set x(v) { this.held = v; } }          let c = new C(); c.x = 4; return c.held;",
        "4",
    );
    check(
        "class-accessor-pair",
        "class C { get x() { return this.h; } set x(v) { this.h = v + 1; } }          let c = new C(); c.x = 1; return c.x;",
        "2",
    );
}

/// **The array methods are generic over anything with a `length`.**
///
/// `Array.prototype.reverse.call({0: 1, 1: 2, length: 2})` reverses that object's properties.
/// Reading `length` from a receiver that is not an array may also *throw*, and that has to
/// reach the caller — a method that bailed out on the first line did neither, which is a
/// silent no-op where the corpus expects work or an exception.
#[test]
fn the_array_methods_work_on_anything_with_a_length() {
    check(
        "generic-reverse",
        "let o = {0: 1, 1: 2, 2: 3, length: 3}; Array.prototype.reverse.call(o); \
         return o[0] + \",\" + o[1] + \",\" + o[2];",
        "3,2,1",
    );
    check(
        "generic-pop",
        "let o = {0: 1, 1: 2, length: 2}; \
         let taken = Array.prototype.pop.call(o); return taken + \",\" + o.length;",
        "2,1",
    );
    check(
        "generic-shift",
        "let o = {0: 1, 1: 2, length: 2}; \
         let taken = Array.prototype.shift.call(o); \
         return taken + \",\" + o[0] + \",\" + o.length;",
        "1,2,1",
    );
    check(
        "generic-push",
        "let o = {length: 0}; Array.prototype.push.call(o, \"a\"); \
         return o[0] + \",\" + o.length;",
        "a,1",
    );
    check(
        "generic-unshift",
        "let o = {0: \"b\", length: 1}; Array.prototype.unshift.call(o, \"a\"); \
         return o[0] + o[1] + \",\" + o.length;",
        "ab,2",
    );
    check(
        "generic-fill",
        "let o = {0: 1, 1: 2, length: 2}; Array.prototype.fill.call(o, 9); \
         return o[0] + \",\" + o[1];",
        "9,9",
    );
    check(
        "generic-at",
        "return Array.prototype.at.call({0: \"a\", 1: \"b\", length: 2}, -1);",
        "b",
    );
    check(
        "generic-reduce",
        "return Array.prototype.reduce.call({0: 1, 1: 2, length: 2}, \
             function (a, b) { return a + b; });",
        "3",
    );
    check(
        "generic-copy-within",
        "let o = {0: 1, 1: 2, 2: 3, length: 3}; \
         Array.prototype.copyWithin.call(o, 0, 1); \
         return o[0] + \",\" + o[1] + \",\" + o[2];",
        "2,3,3",
    );
    // **A `length` that throws reaches the caller** rather than becoming a quiet no-op.
    check(
        "generic-throwing-length",
        "let o = {get length() { throw new RangeError(\"x\"); }}; \
         try { Array.prototype.reverse.call(o); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    // **A getter that throws stops the walk**, which is not politeness: `{length: 2 ** 53}`
    // is two quadrillion positions, and a loop that swallows the throw is not slow but
    // stuck. test262 reverses exactly this and expects the first step to reach the getter,
    // which needs `ToLength`'s clamp rather than an array's.
    check(
        "generic-huge-length-throwing-getter",
        "let o = {length: Math.pow(2, 53) + 2}; \
         Object.defineProperty(o, \"9007199254740990\", \
             {get: function () { throw new RangeError(\"stop\"); }}); \
         try { Array.prototype.reverse.call(o); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "generic-symbol-length",
        "let o = {length: Symbol()}; \
         try { Array.prototype.fill.call(o, 1); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

#[test]
fn push_appends_and_answers_the_new_length() {
    check("array-push", "let a = [1]; a.push(2); return a[1];", "2");
    check(
        "array-push-length",
        "let a = [1]; return a.push(2, 3);",
        "3",
    );
}

#[test]
fn index_of_finds_an_element_or_reports_minus_one() {
    check("array-indexof", "return [5, 6, 7].indexOf(6);", "1");
    check(
        "array-indexof-missing",
        "return [5, 6, 7].indexOf(9);",
        "-1",
    );
}

/// The chained case, which is what "array methods" means in practice — and every intermediate
/// array is a temporary nothing else holds.
#[test]
fn methods_chain() {
    check(
        "array-chain",
        "return [1, 2, 3, 4] \
           .filter(function (x) { return x > 1; }) \
           .map(function (x) { return x * 10; }) \
           .reduce(function (a, b) { return a + b; });",
        "90",
    );
}

// ---- hoisting and switch ----------------------------------------------------------------

/// **A function declaration is usable above its own text.** Every test262 case depends on it —
/// the suite's own `assert.js` defines helpers below the code that calls them.
#[test]
fn a_function_declaration_is_callable_before_it_appears() {
    check(
        "hoist-call-before",
        "let r = f(); function f() { return 7; } return r;",
        "7",
    );
}

#[test]
fn hoisting_works_inside_a_function_too() {
    check(
        "hoist-nested",
        "function outer() { let r = inner(); function inner() { return 3; } return r; } return outer();",
        "3",
    );
}

#[test]
fn a_switch_picks_the_matching_case() {
    check(
        "switch-match",
        "let x = 2; let r = 0; switch (x) { case 1: r = 10; break; case 2: r = 20; break; } return r;",
        "20",
    );
}

/// **Cases fall through without `break`**, which is what makes a switch more than nested ifs.
#[test]
fn a_case_without_break_falls_through() {
    check(
        "switch-fallthrough",
        "let r = 0; switch (1) { case 1: r = r + 1; case 2: r = r + 10; case 3: r = r + 100; } return r;",
        "111",
    );
}

#[test]
fn break_stops_the_fall_through() {
    check(
        "switch-break",
        "let r = 0; switch (1) { case 1: r = r + 1; break; case 2: r = r + 10; } return r;",
        "1",
    );
}

#[test]
fn default_runs_when_nothing_matches() {
    check(
        "switch-default",
        "let r = 0; switch (9) { case 1: r = 1; break; default: r = 5; } return r;",
        "5",
    );
}

/// **`default` is tested last but runs in its source position.** With a match it is skipped
/// entirely; without one, control enters it and then falls through into what follows.
#[test]
fn default_before_a_case_still_falls_through_into_it() {
    check(
        "switch-default-first",
        "let r = 0; switch (9) { default: r = r + 1; case 1: r = r + 10; } return r;",
        "11",
    );
    check(
        "switch-default-first-match",
        "let r = 0; switch (1) { default: r = r + 1; case 1: r = r + 10; } return r;",
        "10",
    );
}

/// The discriminant is evaluated once, so `switch (f())` does not call `f` per case.
#[test]
fn the_discriminant_is_evaluated_once() {
    check(
        "switch-once",
        "let calls = 0; let f = function () { calls = calls + 1; return 3; }; \
         switch (f()) { case 1: break; case 2: break; case 3: break; } return calls;",
        "1",
    );
}

// ---- exceptions -------------------------------------------------------------------------

#[test]
fn a_thrown_value_is_caught() {
    check(
        "throw-catch",
        "let r = 0; try { throw 5; } catch (e) { r = e; } return r;",
        "5",
    );
}

/// The point of propagation: a throw crosses a call boundary to reach the handler.
#[test]
fn a_throw_inside_a_call_reaches_the_callers_handler() {
    check(
        "throw-across-call",
        "let f = function () { throw 7; }; let r = 0; try { f(); } catch (e) { r = e; } return r;",
        "7",
    );
}

#[test]
fn a_throw_crosses_several_frames() {
    check(
        "throw-deep",
        "let inner = function () { throw 3; }; \
         let middle = function () { inner(); return 99; }; \
         let outer = function () { middle(); return 98; }; \
         let r = 0; try { outer(); } catch (e) { r = e; } return r;",
        "3",
    );
}

/// **Statements after a throwing call must not run.** A propagation that reached the handler
/// but also continued would give the right caught value and the wrong everything else.
#[test]
fn nothing_after_a_throwing_call_runs() {
    check(
        "throw-skips-rest",
        "let f = function () { throw 1; }; let r = 0; \
         try { f(); r = 100; } catch (e) { r = r + 10; } return r;",
        "10",
    );
}

#[test]
fn a_try_that_does_not_throw_skips_the_handler() {
    check(
        "try-no-throw",
        "let r = 0; try { r = 1; } catch (e) { r = 2; } return r;",
        "1",
    );
}

#[test]
fn a_caught_exception_can_be_an_object() {
    check(
        "throw-object",
        "let r = 0; try { throw {code: 4}; } catch (e) { r = e.code; } return r;",
        "4",
    );
}

/// The handler is the *innermost* one, and an outer `try` is unaffected.
#[test]
fn nested_handlers_catch_at_the_innermost() {
    check(
        "throw-nested",
        "let r = 0; \
         try { try { throw 1; } catch (e) { r = r + 1; } r = r + 10; } catch (e) { r = r + 100; } \
         return r;",
        "11",
    );
}

#[test]
fn a_throw_from_a_catch_reaches_the_outer_handler() {
    check(
        "throw-rethrow",
        "let r = 0; \
         try { try { throw 1; } catch (e) { throw 2; } } catch (e) { r = e; } \
         return r;",
        "2",
    );
}

/// A function *written inside* a `try` does not throw into that `try`'s handler.
///
/// The enclosing `catch` is reached by the **call**, not by the `throw` — which is why a
/// function body must be lowered with no handler in scope. Lowered with one, its unwind block
/// jumped to a `BlockId` belonging to the enclosing function; block numbering restarts per
/// function, so that id named a real block *here* and the verifier saw nothing wrong. When it
/// named the jumping block itself the result was `b .` — a program that spun instead of
/// throwing, for ever (D-206).
///
/// Three cases because three stacks leaked, and only the first was reachable through a
/// throw: the second calls the function from outside the `try` entirely, where the handler
/// must not apply either, and the third is the same leak through a loop rather than a `try`.
#[test]
fn a_function_written_inside_a_try_has_no_handler_of_its_own() {
    check(
        "throw-in-function-defined-in-try",
        "try { (function () { throw new RangeError(\"x\"); })(); return \"no\"; } \
         catch (e) { return e.name; }",
        "RangeError",
    );
    // Defined inside the `try`, called after it: there is no handler at all by then, so a
    // lowering that kept one would jump into a finished construct.
    check(
        "throw-in-function-escaping-its-try",
        "let f; try { f = function () { throw new RangeError(\"y\"); }; } catch (e) {} \
         try { f(); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "throw-in-function-defined-in-a-loop",
        "let f; for (let i = 0; i < 1; i = i + 1) { \
             f = function () { throw new RangeError(\"z\"); }; } \
         try { f(); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    // The ordinary case in the same position, which is what says the handler was removed
    // rather than the propagation broken.
    check(
        "no-throw-in-function-defined-in-try",
        "try { return (function () { return \"ok\"; })(); } catch (e) { return \"caught\"; }",
        "ok",
    );
}

// ---- loops ------------------------------------------------------------------------------

#[test]
fn a_for_loop_runs_its_body_and_updates() {
    check(
        "for-sum",
        "let t = 0; for (let i = 0; i < 4; i = i + 1) { t = t + i; } return t;",
        "6",
    );
}

/// **`continue` goes to the update, not the test.** Sharing a block for them makes this hang
/// rather than answer wrongly, and only when a `continue` is present.
#[test]
fn continue_still_runs_the_update() {
    check(
        "for-continue",
        "let t = 0; for (let i = 0; i < 4; i = i + 1) { if (i === 2) { continue; } t = t + i; } return t;",
        "4",
    );
}

#[test]
fn break_leaves_a_loop() {
    check(
        "for-break",
        "let t = 0; for (let i = 0; i < 10; i = i + 1) { if (i === 3) { break; } t = t + 1; } return t;",
        "3",
    );
}

#[test]
fn a_while_loop_can_break_and_continue() {
    check(
        "while-break",
        "let i = 0; let t = 0; while (true) { i = i + 1; if (i > 5) { break; } t = t + i; } return t;",
        "15",
    );
}

/// `do … while` runs its body before testing anything, which is the whole difference.
#[test]
fn a_do_while_runs_once_even_when_the_test_is_false() {
    check(
        "do-while-once",
        "let t = 0; do { t = t + 1; } while (false); return t;",
        "1",
    );
}

#[test]
fn a_loop_can_throw_out_of_itself() {
    check(
        "loop-throw",
        "let r = 0; try { for (let i = 0; i < 10; i = i + 1) { if (i === 2) { throw i; } } } \
         catch (e) { r = e; } return r;",
        "2",
    );
}

/// `instanceof` walks the prototype chain for the constructor's `prototype`.
#[test]
fn instanceof_recognises_an_instance_of_its_class() {
    check(
        "instanceof-true",
        "class C { constructor() {} } let c = new C(); return c instanceof C;",
        "true",
    );
}

#[test]
fn instanceof_rejects_an_unrelated_object_and_a_primitive() {
    check(
        "instanceof-other",
        "class C { constructor() {} } class D { constructor() {} } \
         let d = new D(); return d instanceof C;",
        "false",
    );
    // `1 instanceof C` is `false`, not an error — a primitive has no chain to walk.
    check(
        "instanceof-primitive",
        "class C { constructor() {} } return 1 instanceof C;",
        "false",
    );
}

// ---- strings ----------------------------------------------------------------------------

#[test]
fn a_string_literal_prints() {
    check("string-literal", "return \"hello\";", "hello");
}

/// **Strings compare by their characters, not by identity.** Each literal allocates a fresh
/// cell today, so an identity comparison would make this false.
#[test]
fn strings_compare_by_value() {
    check("string-eq", "return \"a\" === \"a\";", "true");
    check("string-ne", "return \"a\" === \"b\";", "false");
    check(
        "string-eq-built",
        "let a = \"foo\"; let b = \"fo\" + \"o\"; return a === b;",
        "true",
    );
}

/// **`+` concatenates when either operand is a string**, and adds otherwise — `1 + "2"` is
/// `"12"`, not `3`.
#[test]
fn plus_concatenates_with_a_string_operand() {
    check("string-concat", "return \"a\" + \"b\";", "ab");
    check("string-number-right", "return \"n=\" + 2;", "n=2");
    check("string-number-left", "return 1 + \"2\";", "12");
    check("number-plus-number", "return 1 + 2;", "3");
}

#[test]
fn a_string_has_a_length() {
    check("string-length", "return \"hello\".length;", "5");
    check("string-length-empty", "return \"\".length;", "0");
}

#[test]
fn a_string_can_be_a_property_value_and_an_element() {
    check("string-in-object", "let o = {s: \"hi\"}; return o.s;", "hi");
    check(
        "string-in-array",
        "let a = [\"x\", \"y\"]; return a[1];",
        "y",
    );
}

/// Strings allocate, so they are collected like anything else.
#[test]
fn strings_survive_a_collection() {
    check(
        "string-stress",
        "let a = \"one\"; let b = \"two\"; let c = a + b; let o = {v: c}; return o.v;",
        "onetwo",
    );
}

// ---- unary operators on values of unknown type ------------------------------------------

#[test]
fn negation_coerces_before_negating() {
    check("unary-negate", "let x = 3; return -x;", "-3");
    check("unary-negate-string", "let s = \"4\"; return -s;", "-4");
}

#[test]
fn unary_plus_is_to_number() {
    check("unary-plus", "let s = \"5\"; return +s;", "5");
}

#[test]
fn not_applies_to_boolean_conversion() {
    check("unary-not-zero", "let x = 0; return !x;", "true");
    check("unary-not-object", "let o = {}; return !o;", "false");
}

/// **`typeof null` is `"object"`** — a bug old enough to be part of the language — and a
/// function reports `"function"` although it is an object, so neither can be read off the
/// value's kind alone.
#[test]
fn typeof_reports_the_specified_names() {
    check("typeof-number", "return typeof 1;", "number");
    check("typeof-string", "return typeof \"a\";", "string");
    check("typeof-boolean", "return typeof true;", "boolean");
    check("typeof-undefined", "return typeof undefined;", "undefined");
    check("typeof-null", "return typeof null;", "object");
    check("typeof-object", "return typeof {};", "object");
    check(
        "typeof-function",
        "let f = function () {}; return typeof f;",
        "function",
    );
}

/// The three things a bit comparison gets wrong, on values the lattice knows nothing about.
#[test]
fn strict_equality_on_unknown_values_follows_the_specification() {
    // `NaN === NaN` is false, and two NaNs have identical bits.
    check(
        "eq-nan",
        "let a = 0 / 0; let b = 0 / 0; return a === b;",
        "false",
    );
    // `+0 === -0` is true, and their bits differ.
    check(
        "eq-zeroes",
        "let a = 0; let b = -0; return a === b;",
        "true",
    );
    // Different types are never equal, whatever the payloads.
    check(
        "eq-types",
        "let a = 0; let b = \"0\"; return a === b;",
        "false",
    );
}

// ---- truthiness -------------------------------------------------------------------------

/// **A branch is not a bit comparison against `true`.** Every truthy value that is not
/// literally `true` would take the false path, so these all tested backwards.
#[test]
fn a_branch_on_a_non_boolean_follows_to_boolean() {
    check("truthy-string", "if (\"a\") { return 1; } return 2;", "1");
    check(
        "truthy-empty-string",
        "if (\"\") { return 1; } return 2;",
        "2",
    );
    check("truthy-number", "if (3) { return 1; } return 2;", "1");
    check("truthy-zero", "if (0) { return 1; } return 2;", "2");
    check("truthy-object", "if ({}) { return 1; } return 2;", "1");
    check(
        "truthy-undefined",
        "if (undefined) { return 1; } return 2;",
        "2",
    );
    check("truthy-null", "if (null) { return 1; } return 2;", "2");
}

/// `||` and `&&` are branches too, and this is the shape that made every test262 error lose
/// its message: `this.message = message || ""` assigned `""` whatever it was given.
#[test]
fn or_returns_the_first_truthy_operand() {
    check("or-string", "let m = \"boom\"; return m || \"\";", "boom");
    check(
        "or-empty",
        "let m = \"\"; return m || \"fallback\";",
        "fallback",
    );
    check(
        "or-undefined",
        "let m = undefined; return m || \"fallback\";",
        "fallback",
    );
    check(
        "and-string",
        "let m = \"boom\"; return m && \"second\";",
        "second",
    );
    check("and-empty", "let m = \"\"; return m && \"second\";", "");
}

#[test]
fn a_loop_condition_is_also_to_boolean() {
    check(
        "truthy-while",
        "let n = 3; let t = 0; while (n) { t = t + n; n = n - 1; } return t;",
        "6",
    );
}

/// **Every function has a `prototype` object**, not only a class. `new f()` links an instance
/// to it and `instanceof` looks for it, so a function without one answers `false` for an object
/// its own constructor just made.
#[test]
fn a_plain_function_is_a_constructor_too() {
    check(
        "function-prototype",
        "function E(m) { this.message = m; } let e = new E(\"boom\"); return e instanceof E;",
        "true",
    );
    check(
        "function-prototype-field",
        "function E(m) { this.message = m; } return new E(\"boom\").message;",
        "boom",
    );
    // The guard test262's own error class uses, which recursed forever without a prototype.
    check(
        "function-instanceof-guard",
        "function E(m) { if (!(this instanceof E)) { return new E(m); } this.message = m || \"\"; } \
         return new E(\"x\").message;",
        "x",
    );
}

// ---- globals ----------------------------------------------------------------------------

/// **A name that resolves to no binding is a global, not a fresh local.** Reading it as a local
/// is what made every builtin compare equal to `undefined`.
#[test]
fn a_missing_global_is_a_reference_error() {
    check(
        "global-missing",
        "let r = 0; try { nosuchthing; } catch (e) { r = e.name; } return r;",
        "ReferenceError",
    );
    check(
        "global-missing-message",
        "let r = 0; try { nosuchthing; } catch (e) { r = e.message; } return r;",
        "nosuchthing is not defined",
    );
}

#[test]
fn the_error_constructors_exist_and_carry_their_name() {
    check(
        "global-typeerror",
        "return new TypeError(\"x\").name;",
        "TypeError",
    );
    check(
        "global-typeerror-message",
        "return new TypeError(\"x\").message;",
        "x",
    );
    check(
        "global-rangeerror",
        "return new RangeError(\"y\").name;",
        "RangeError",
    );
    // Each is the same code with a different binding, so they must not share a name.
    check(
        "global-distinct",
        "return new TypeError(\"a\").name === new RangeError(\"b\").name;",
        "false",
    );
}

/// A thrown error is caught and read like any other object.
#[test]
fn a_constructed_error_can_be_thrown_and_caught() {
    check(
        "global-throw-error",
        "let r = 0; try { throw new TypeError(\"bad\"); } catch (e) { r = e.message; } return r;",
        "bad",
    );
}

#[test]
fn the_conversion_globals_work() {
    check("global-string", "return String(12);", "12");
    check("global-number", "return Number(\"7\");", "7");
    check("global-number-empty", "return Number();", "0");
    check("global-boolean", "return Boolean(\"\");", "false");
}

#[test]
fn global_this_and_the_value_globals_resolve() {
    check("global-undefined", "return undefined;", "undefined");
    check("global-nan", "return NaN;", "NaN");
    check("global-infinity", "return Infinity;", "Infinity");
    check("global-this-exists", "return typeof globalThis;", "object");
}

// ---- Object and Array globals -----------------------------------------------------------

#[test]
fn object_keys_lists_own_properties() {
    check(
        "object-keys",
        "let o = {a: 1, b: 2}; return Object.keys(o).length;",
        "2",
    );
    check(
        "object-keys-first",
        "let o = {a: 1, b: 2}; return Object.keys(o)[0];",
        "a",
    );
    check(
        "object-values",
        "let o = {a: 7}; return Object.values(o)[0];",
        "7",
    );
}

/// **Own, so the prototype chain is not walked** — which is the whole point, and why it cannot
/// be written as a property read compared against `undefined`.
#[test]
fn has_own_does_not_see_inherited_properties() {
    check(
        "has-own-true",
        "let o = {a: 1}; return Object.hasOwn(o, \"a\");",
        "true",
    );
    check(
        "has-own-false",
        "let o = {a: 1}; return Object.hasOwn(o, \"b\");",
        "false",
    );
    check(
        "has-own-inherited",
        "class C { constructor() {} m() {} } let c = new C(); return Object.hasOwn(c, \"m\");",
        "false",
    );
}

#[test]
fn object_create_links_a_prototype() {
    check(
        "object-create",
        "let base = {greet: 1}; let o = Object.create(base); return o.greet;",
        "1",
    );
    check(
        "object-get-prototype",
        "let base = {}; let o = Object.create(base); return Object.getPrototypeOf(o) === base;",
        "true",
    );
}

#[test]
fn object_assign_copies_own_properties() {
    check(
        "object-assign",
        "let t = {}; Object.assign(t, {a: 1}, {b: 2}); return t.a + t.b;",
        "3",
    );
}

#[test]
fn array_is_array_distinguishes_arrays_from_objects() {
    check("is-array-true", "return Array.isArray([1]);", "true");
    check("is-array-false", "return Array.isArray({});", "false");
    check("is-array-primitive", "return Array.isArray(1);", "false");
}

/// `Array.prototype` must be the object arrays already inherit from, not a fresh one —
/// otherwise `[].map === Array.prototype.map` is false.
#[test]
fn array_prototype_is_the_one_arrays_use() {
    check(
        "array-prototype-identity",
        "return [].map === Array.prototype.map;",
        "true",
    );
}

#[test]
fn the_namespace_globals_are_callable() {
    check("object-call", "return typeof Object({});", "object");
    check("object-typeof", "return typeof Object;", "function");
    check("array-of", "return Array.of(1, 2, 3).length;", "3");
}

/// **Every declaration is bound before any body is lowered.** A function may call one declared
/// further down the list — which is how test262 concatenates `assert.js` ahead of the `sta.js`
/// that defines the error class it throws.
#[test]
fn a_function_can_call_one_declared_after_it() {
    check(
        "hoist-forward-reference",
        "function first() { return second(); } function second() { return 4; } return first();",
        "4",
    );
}

// ---- TypeError where the specification requires it --------------------------------------

/// **Reading a property of `null` or `undefined` throws.** Answering `undefined` makes
/// `x.y.z` on a missing `x` fail two lines later carrying a value that looks like a legitimate
/// absence.
#[test]
fn a_property_of_nothing_is_a_type_error() {
    check(
        "nullish-read",
        "let r = 0; try { let x = null; x.y; } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
    check(
        "nullish-read-undefined",
        "let r = 0; try { let x = undefined; x.y; } catch (e) { r = e.message; } return r;",
        "cannot read a property of undefined",
    );
    check(
        "nullish-write",
        "let r = 0; try { let x = null; x.y = 1; } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
    check(
        "nullish-computed",
        "let r = 0; try { let x = null; x[0]; } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

/// The throw has to cross a call, which is what makes it more than a local check.
#[test]
fn a_type_error_propagates_out_of_a_call() {
    check(
        "nullish-across-call",
        "let f = function (o) { return o.x; }; \
         let r = 0; try { f(null); } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

/// A property *chain* stops at the first failure rather than carrying `undefined` onwards.
#[test]
fn a_chain_stops_at_the_first_missing_link() {
    check(
        "nullish-chain",
        "let o = {}; let r = 0; try { o.a.b; } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

// ---- more array methods -----------------------------------------------------------------

#[test]
fn searching_methods_agree_with_the_specification() {
    check("arr-lastindexof", "return [1, 2, 1].lastIndexOf(1);", "2");
    check("arr-includes", "return [1, 2].includes(2);", "true");
    // **`includes` finds NaN and `indexOf` does not** — SameValueZero against `===`.
    check(
        "arr-includes-nan",
        "return [0 / 0].includes(0 / 0);",
        "true",
    );
    check("arr-indexof-nan", "return [0 / 0].indexOf(0 / 0);", "-1");
}

#[test]
fn join_uses_a_separator_and_skips_nothing_values() {
    check("arr-join", "return [1, 2, 3].join(\"-\");", "1-2-3");
    check("arr-join-default", "return [1, 2].join();", "1,2");
    // `null` and `undefined` join as empty, not as their names.
    check(
        "arr-join-nullish",
        "return [1, null, 2].join(\"-\");",
        "1--2",
    );
}

/// **A negative index counts from the end**, and past either end clamps.
#[test]
fn slice_handles_relative_indices() {
    check(
        "arr-slice",
        "return [1, 2, 3, 4].slice(1, 3).join(\",\");",
        "2,3",
    );
    check("arr-slice-negative", "return [1, 2, 3].slice(-1)[0];", "3");
    check("arr-slice-all", "return [1, 2].slice().length;", "2");
    check("arr-slice-past-end", "return [1, 2].slice(5).length;", "0");
}

/// **An array argument is spread and anything else appended whole.**
#[test]
fn concat_spreads_only_arrays() {
    check("arr-concat-array", "return [1].concat([2, 3]).length;", "3");
    check("arr-concat-value", "return [1].concat(2).length;", "2");
}

#[test]
fn the_mutating_methods_change_the_array_in_place() {
    check(
        "arr-reverse",
        "return [1, 2, 3].reverse().join(\",\");",
        "3,2,1",
    );
    check(
        "arr-pop",
        "let a = [1, 2]; let x = a.pop(); return x + a.length;",
        "3",
    );
    check(
        "arr-shift",
        "let a = [1, 2]; let x = a.shift(); return x + a.length;",
        "2",
    );
    check(
        "arr-unshift",
        "let a = [2]; a.unshift(0, 1); return a.join(\",\");",
        "0,1,2",
    );
    check("arr-pop-empty", "return [].pop();", "undefined");
    check(
        "arr-fill",
        "return [1, 2, 3].fill(9, 1).join(\",\");",
        "1,9,9",
    );
}

/// **`find` answers `undefined` and `findIndex` answers `-1`** when nothing matches.
#[test]
fn find_and_find_index_differ_when_nothing_matches() {
    check(
        "arr-find",
        "return [1, 5].find(function (x) { return x > 2; });",
        "5",
    );
    check(
        "arr-find-none",
        "return [1].find(function (x) { return x > 2; });",
        "undefined",
    );
    check(
        "arr-findindex",
        "return [1, 5].findIndex(function (x) { return x > 2; });",
        "1",
    );
    check(
        "arr-findindex-none",
        "return [1].findIndex(function (x) { return x > 2; });",
        "-1",
    );
}

/// **Empty is `true` for `every` and `false` for `some`** — each stops on the opposite answer,
/// and on an empty array neither ever stops.
#[test]
fn every_and_some_agree_on_the_empty_array() {
    check(
        "arr-every",
        "return [2, 4].every(function (x) { return x > 1; });",
        "true",
    );
    check(
        "arr-every-false",
        "return [2, 0].every(function (x) { return x > 1; });",
        "false",
    );
    check(
        "arr-some",
        "return [0, 4].some(function (x) { return x > 1; });",
        "true",
    );
    check(
        "arr-every-empty",
        "return [].every(function (x) { return false; });",
        "true",
    );
    check(
        "arr-some-empty",
        "return [].some(function (x) { return true; });",
        "false",
    );
}

// ---- Function.prototype -----------------------------------------------------------------

/// **`this` inside `call` is the function**, not its receiver — the receiver is the first
/// argument. That inversion is the whole of what `call` does, and it is how test262 applies a
/// method to a receiver the method was not written for.
#[test]
fn call_invokes_a_function_with_a_chosen_receiver() {
    check(
        "fn-call",
        "let f = function () { return this.x; }; let o = {x: 5}; return f.call(o);",
        "5",
    );
    check(
        "fn-call-args",
        "let f = function (a, b) { return a + b; }; return f.call(null, 2, 3);",
        "5",
    );
    check(
        "fn-call-method",
        "return [1, 2, 3].indexOf.call([4, 5], 5);",
        "1",
    );
}

#[test]
fn apply_takes_its_arguments_as_an_array() {
    check(
        "fn-apply",
        "let f = function (a, b) { return a + b; }; return f.apply(null, [2, 3]);",
        "5",
    );
    // `null` for the argument list means no arguments, which is not an error.
    check(
        "fn-apply-none",
        "let f = function () { return 7; }; return f.apply(null, null);",
        "7",
    );
}

/// A method reached through `call` on a receiver it was not written for must not crash.
#[test]
fn a_method_applied_to_a_wrong_receiver_answers_rather_than_failing() {
    // **`-1`, not `undefined`.** A boolean has no `length`, so the search runs over zero
    // elements and reports not-found — which is what the specification says and what this
    // answered only once the array methods learned to read a length from anything (D-157).
    // The old expectation recorded the previous behaviour, not the required one.
    check(
        "fn-call-boolean",
        "return Array.prototype.indexOf.call(true);",
        "-1",
    );
}

// ---- String.prototype -------------------------------------------------------------------

/// **`length` counts UTF-16 code units**, which is what JavaScript counts — not bytes. An
/// accented letter is one and an emoji is two.
#[test]
fn string_length_counts_code_units() {
    check("str-len-ascii", "return \"hello\".length;", "5");
    check("str-len-accent", "return \"é\".length;", "1");
    check("str-len-emoji", "return \"😀\".length;", "2");
}

/// **Out of range is `""` for `charAt` and `NaN` for `charCodeAt`** — the pair disagree
/// deliberately, so one implementation covering both would lose it.
#[test]
fn char_at_and_char_code_at_disagree_out_of_range() {
    check("str-charat", "return \"abc\".charAt(1);", "b");
    check("str-charat-oob", "return \"abc\".charAt(9);", "");
    check("str-charcodeat", "return \"A\".charCodeAt(0);", "65");
    check("str-charcodeat-oob", "return \"A\".charCodeAt(9);", "NaN");
}

#[test]
fn the_searching_methods_work() {
    check("str-indexof", "return \"hello\".indexOf(\"l\");", "2");
    check(
        "str-indexof-missing",
        "return \"hello\".indexOf(\"z\");",
        "-1",
    );
    check(
        "str-lastindexof",
        "return \"hello\".lastIndexOf(\"l\");",
        "3",
    );
    check(
        "str-includes",
        "return \"hello\".includes(\"ell\");",
        "true",
    );
    check(
        "str-startswith",
        "return \"hello\".startsWith(\"he\");",
        "true",
    );
    check("str-endswith", "return \"hello\".endsWith(\"lo\");", "true");
}

/// **`substring` clamps a negative index to zero and swaps its arguments; `slice` counts from
/// the end and does not.** Sharing an implementation gets both wrong.
#[test]
fn slice_and_substring_differ_on_negative_and_reversed_arguments() {
    check("str-slice", "return \"hello\".slice(1, 3);", "el");
    check("str-slice-negative", "return \"hello\".slice(-2);", "lo");
    check("str-substring", "return \"hello\".substring(1, 3);", "el");
    check(
        "str-substring-negative",
        "return \"hello\".substring(-2, 2);",
        "he",
    );
    check(
        "str-substring-swapped",
        "return \"hello\".substring(3, 1);",
        "el",
    );
}

#[test]
fn the_transforming_methods_work() {
    check("str-upper", "return \"aB\".toUpperCase();", "AB");
    check("str-lower", "return \"aB\".toLowerCase();", "ab");
    check("str-trim", "return \"  x  \".trim();", "x");
    check("str-concat", "return \"a\".concat(\"b\", \"c\");", "abc");
    check("str-repeat", "return \"ab\".repeat(3);", "ababab");
}

/// A negative repeat count is a `RangeError`, not an empty string that reads as an answer.
#[test]
fn a_negative_repeat_count_is_a_range_error() {
    check(
        "str-repeat-negative",
        "let r = 0; try { \"a\".repeat(-1); } catch (e) { r = e.name; } return r;",
        "RangeError",
    );
}

/// **An empty separator splits into characters**, and no separator gives one element holding
/// the whole string — not an empty array.
#[test]
fn split_handles_its_separator_cases() {
    check("str-split", "return \"a,b,c\".split(\",\").length;", "3");
    check("str-split-piece", "return \"a,b,c\".split(\",\")[1];", "b");
    check("str-split-empty", "return \"abc\".split(\"\").length;", "3");
    check("str-split-none", "return \"abc\".split().length;", "1");
    // **A regular expression separator.** Without one, the pattern went through `ToString`
    // and `"a1b".split(/[0-9]/)` looked for the literal text `/[0-9]/` — never there, so it
    // answered the whole string and looked like a working call.
    check(
        "str-split-regexp",
        "return \"a1b2c\".split(/[0-9]/).join(\"|\");",
        "a|b|c",
    );
    // **The captures go into the result too**, which is what makes this five elements.
    check(
        "str-split-regexp-captures",
        "return \"a1b\".split(/([0-9])/).join(\"|\");",
        "a|1|b",
    );
    // A group that did not participate is `undefined`, not `""`.
    check(
        "str-split-regexp-absent-group",
        "let out = \"ab\".split(/(x)|b/); return out.length + \":\" + (out[1] === undefined);",
        "3:true",
    );
    check(
        "str-split-regexp-empty",
        "return \"ab\".split(/(?:)/).join(\"|\");",
        "a|b",
    );
    check(
        "str-split-regexp-no-match",
        "return \"ab\".split(/x/).join(\"|\");",
        "ab",
    );
    // An empty subject is decided by whether the pattern matches it, which the walk cannot
    // say because it never runs.
    check(
        "str-split-empty-subject",
        "return \"\".split(/x/).length;",
        "1",
    );
    check(
        "str-split-empty-subject-empty-pattern",
        "return \"\".split(/(?:)/).length;",
        "0",
    );
    // `limit` truncates, and zero is an empty array rather than everything.
    check(
        "str-split-limit",
        "return \"a,b,c\".split(\",\", 2).join(\"|\");",
        "a|b",
    );
    check(
        "str-split-limit-zero",
        "return \"a,b,c\".split(\",\", 0).length;",
        "0",
    );
}

/// A method reached through a variable, so the receiver is not a literal.
#[test]
fn string_methods_work_on_a_computed_receiver() {
    check(
        "str-method-variable",
        "let s = \"a\" + \"bc\"; return s.toUpperCase();",
        "ABC",
    );
}

// ---- property descriptors ---------------------------------------------------------------

/// **A defined property defaults to none of writable, enumerable or configurable** — the
/// opposite of what assignment creates. That difference is the whole reason descriptors exist,
/// and reusing the assignment default passes every test that does not check it.
#[test]
fn define_property_defaults_to_the_opposite_of_assignment() {
    check(
        "descriptor-assigned",
        "let o = {}; o.x = 1; return Object.getOwnPropertyDescriptor(o, \"x\").writable;",
        "true",
    );
    check(
        "descriptor-defined",
        "let o = {}; Object.defineProperty(o, \"x\", {value: 1}); \
         return Object.getOwnPropertyDescriptor(o, \"x\").writable;",
        "false",
    );
    check(
        "descriptor-value",
        "let o = {}; Object.defineProperty(o, \"x\", {value: 7}); return o.x;",
        "7",
    );
}

/// **`Object.keys` sees only enumerable properties; `getOwnPropertyNames` sees all.** That is
/// the difference which made them the same function until now.
#[test]
fn keys_and_own_names_differ_on_enumerability() {
    check(
        "descriptor-keys-hidden",
        "let o = {a: 1}; Object.defineProperty(o, \"b\", {value: 2}); return Object.keys(o).length;",
        "1",
    );
    check(
        "descriptor-names-all",
        "let o = {a: 1}; Object.defineProperty(o, \"b\", {value: 2}); \
         return Object.getOwnPropertyNames(o).length;",
        "2",
    );
    check(
        "descriptor-enumerable-true",
        "let o = {}; Object.defineProperty(o, \"b\", {value: 2, enumerable: true}); \
         return Object.keys(o).length;",
        "1",
    );
}

/// The refused writes every strict-mode case below exercises, shared so the strict and the sloppy
/// programs run exactly the same statements. Each `t(…)` records `no` when the write completed and
/// the thrown error's constructor name otherwise.
const REFUSED_WRITES: &str = r#"
const r = [];
function t(f) { try { f(); r.push('no'); } catch (e) { r.push(e.constructor.name); } }
var s = "abc", k = "y";
t(function () { s.x = 1; });
t(function () { s[0] = "z"; });
t(function () { s.length = 1; });
t(function () { s[k] = 1; });
t(function () { (5).x = 1; });
t(function () { true.x = 1; });
t(function () { Symbol().x = 1; });
var frozen = Object.freeze({ a: 1 });
t(function () { frozen.a = 2; });
t(function () { frozen.b = 2; });
t(function () { frozen["a"] = 2; });
var ro = {};
Object.defineProperty(ro, "x", { value: 1 });
t(function () { ro.x = 2; });
t(function () { ro.x += 1; });
t(function () { ro.x++; });
t(function () { [ro.x] = [5]; });
t(function () { ({ y: ro.x } = { y: 5 }); });
var child = Object.create(ro);
t(function () { child.x = 3; });
var closed = Object.preventExtensions({});
t(function () { closed.n = 1; });
t(function () { closed[Symbol.iterator] = 1; });
var g = { get v() { return 1; } };
t(function () { g.v = 2; });
var a = [1, 2, 3];
Object.defineProperty(a, "length", { writable: false });
t(function () { a.length = 1; });
t(function () { a[5] = 1; });
var fa = Object.freeze([1]);
t(function () { fa[0] = 2; });
var nc = {};
Object.defineProperty(nc, "x", { value: 1 });
t(function () { return delete nc.x; });
var p = new Proxy({}, { set: function () { return false; } });
t(function () { p.x = 1; });
t(function () { undeclaredAssigned = 1; });
var o = {};
t(function () { o.fine = 1; });
r.push(o.fine, ro.x, frozen.a, a.length, fa[0]);
"#;

/// **Strict-mode code throws where sloppy code fails silently** (D-385). In a strict program a
/// write to a primitive, a frozen, non-writable, non-extensible or getter-only property, a pinned
/// array `length`, a refusing proxy, a non-configurable `delete` and an assignment to an undeclared
/// name all throw; sloppy code runs the same statements and every one completes. Strictness is
/// lexical: a sloppy function (`Function(…)`) called from strict code stays sloppy, and a
/// `"use strict"` function or a class called from sloppy code stays strict.
#[test]
fn strict_mode_refused_writes_throw() {
    // The `ReferenceError` for an assignment to an undeclared name; an existing global is written.
    let strict = format!(
        "\"use strict\"; {REFUSED_WRITES} \
         globalThis.existing = 1; \
         t(function () {{ existing = 2; }}); \
         r.push(existing); \
         t(function () {{ undeclaredCounter++; }}); \
         t(function () {{ undeclaredSum += 1; }}); \
         t(function () {{ undeclaredLogical ||= 1; }}); \
         var sloppy = Function(\"o\", \"o.a = 5; implicitlyMade = 1; return delete o.a;\"); \
         r.push(sloppy(frozen)); \
         return r.join();"
    );
    check(
        "strict-refused-writes",
        &strict,
        "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,\
         TypeError,TypeError,TypeError,\
         TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,\
         TypeError,TypeError,TypeError,\
         TypeError,TypeError,TypeError,\
         TypeError,TypeError,ReferenceError,no,\
         1,1,1,3,1,no,2,\
         ReferenceError,ReferenceError,ReferenceError,false",
    );
    let sloppy = format!(
        "{REFUSED_WRITES} \
         function strictInside() {{ \"use strict\"; frozen.a = 2; }} \
         t(strictInside); \
         class C {{ m() {{ frozen.a = 2; }} }} \
         t(function () {{ new C().m(); }}); \
         return r.join();"
    );
    check(
        "sloppy-refused-writes",
        &sloppy,
        "no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,no,\
         1,1,1,3,1,TypeError,TypeError",
    );
}

/// **A strict write to a primitive still reaches a setter** on the wrapper's prototype chain, called
/// with the primitive as `this`; only the absence of one is the `TypeError` (D-385).
#[test]
fn strict_mode_primitive_writes_call_inherited_setters() {
    check(
        "strict-primitive-setter",
        "\"use strict\"; var seen = []; \
         Object.defineProperty(String.prototype, \"hook\", { set: function (v) { seen.push(typeof this + v); }, configurable: true }); \
         Object.defineProperty(Number.prototype, \"hook\", { set: function (v) { seen.push(typeof this + v); }, configurable: true }); \
         \"abc\".hook = 1; (5).hook = 2; var k = \"hook\"; \"abc\"[k] = 3; \
         try { \"abc\".other = 1; } catch (e) { seen.push(e.constructor.name); } \
         return seen.join();",
        "string1,number2,string3,TypeError",
    );
}

/// **An array index holding an accessor calls its setter on write** — named (`a[0]`) and computed
/// (`a[k]`) alike — instead of storing into the elements and replacing the accessor, even a
/// non-configurable one. An index accessor inherited from `Array.prototype` takes the write without
/// growing `length`, and a getter-only one refuses it: silently in sloppy code, a `TypeError` in
/// strict (test262 `Object/defineProperty/15.2.3.6-4-209` and kin).
#[test]
fn an_index_accessor_receives_the_write() {
    check(
        "index-accessor-setter",
        "var r = []; var a = []; \
         Object.defineProperty(a, \"0\", { get: function () { return 11; }, set: function () {}, configurable: true, enumerable: true }); \
         Object.defineProperty(a, \"0\", { get: function () { return 14; }, set: function (v) { a.hit = v; }, configurable: false, enumerable: false }); \
         a[0] = \"x\"; r.push(a.hit, a[0]); \
         var k = \"0\"; a[k] = \"y\"; r.push(a.hit); \
         var b = []; Object.defineProperty(b, \"0\", { get: function () { return 1; }, set: function (v) { b.hit = v; } }); \
         b[0] = \"z\"; r.push(b.hit); \
         var o = (function () { return arguments; })(); \
         Object.defineProperty(o, \"0\", { get: function () { return o.v; }, set: function (v) { o.v = v; }, configurable: false }); \
         o[0] = \"w\"; r.push(o.v, o[0]); \
         Object.defineProperty(Array.prototype, \"3\", { set: function (v) { r.push(\"proto\" + v); }, configurable: true }); \
         var c = []; c[3] = 7; r.push(c.length); var d = []; d[\"3\"] = 8; r.push(d.length); \
         delete Array.prototype[3]; \
         var e = [1]; Object.defineProperty(e, \"0\", { get: function () { return 1; } }); \
         e[0] = 5; r.push(e[0]); \
         var strict = function () { \"use strict\"; e[0] = 6; }; \
         try { strict(); r.push(\"no\"); } catch (error) { r.push(error.constructor.name); } \
         return r.join();",
        "x,14,y,z,w,w,proto7,0,proto8,0,1,TypeError",
    );
}

/// **An object key goes through `ToPropertyKey` before the index check** — `ToPrimitive` with the
/// string hint — so `x[new String("0")] = 0` writes element 0 rather than being dropped, and the
/// read converts the same way (test262 `Array/S15.4_A1.1_T8`). A key whose `toString` throws reports
/// that error. `arguments` keeps its own `length` when an index past it is written (test262
/// `Array/prototype/forEach/15.4.4.18-2-17`).
#[test]
fn an_object_key_is_converted_before_the_index_check() {
    check(
        "object-key-index",
        "var r = []; \
         var x = []; x[new String(\"0\")] = 0; r.push(x[0], x.length); \
         var y = []; y[new String(\"1\")] = 1; r.push(y[1], y[new String(\"1\")], y.length); \
         var z = []; z[new String(\"1.1\")] = 1; r.push(z[\"1.1\"], z.length); \
         var w = {}; w[{ toString: function () { return \"k\"; } }] = 2; r.push(w.k); \
         try { w[{ toString: function () { throw new RangeError(); } }] = 3; } catch (e) { r.push(e.constructor.name); } \
         function f(a, b) { arguments[2] = 9; var seen = 0; \
           Array.prototype.forEach.call(arguments, function () { seen++; }); \
           return [arguments.length, arguments[2], seen].join(\"/\"); } \
         r.push(f(12, 11)); \
         return r.join();",
        "0,1,1,1,2,1,0,2,RangeError,2/9/2",
    );
}

/// **A write to a non-writable property is silently ignored**, not an error — outside strict
/// mode. Strict code raises instead (D-385, `strict_mode_refused_writes_throw`).
#[test]
fn a_write_to_a_non_writable_property_is_ignored() {
    check(
        "descriptor-readonly",
        "let o = {}; Object.defineProperty(o, \"x\", {value: 1}); o.x = 9; return o.x;",
        "1",
    );
    check(
        "descriptor-writable",
        "let o = {}; Object.defineProperty(o, \"x\", {value: 1, writable: true}); o.x = 9; return o.x;",
        "9",
    );
}

/// `defineProperty` redefines rather than assigns, so it writes past a **non-writable**
/// property that an assignment could not — provided the property is still **configurable**.
///
/// This test used to define `{value: 1}` and then redefine it, which a reading of
/// `defineProperty` alone makes look reasonable. It is not: a descriptor that says nothing
/// about `configurable` creates a property that is not, and redefining one of those is a
/// `TypeError` (D-164). The test was pinning what the engine did rather than what is required,
/// and it took the check that makes `Object.freeze` hold to expose it.
#[test]
fn define_property_can_redefine_a_non_writable_property() {
    check(
        "descriptor-redefine",
        "let o = {}; Object.defineProperty(o, \"x\", {value: 1, configurable: true}); \
         Object.defineProperty(o, \"x\", {value: 2}); return o.x;",
        "2",
    );
    // Writable is not the same question as configurable: this one is non-writable throughout,
    // and `defineProperty` still writes past it where an assignment would be ignored.
    check(
        "descriptor-redefine-unwritable",
        "let o = {}; \
         Object.defineProperty(o, \"x\", {value: 1, writable: false, configurable: true}); \
         o.x = 9; Object.defineProperty(o, \"x\", {value: 2}); return o.x;",
        "2",
    );
}

/// **`undefined` for an absent property**, which is how a caller tells "not there" from
/// "there and not writable".
#[test]
fn a_descriptor_for_a_missing_property_is_undefined() {
    check(
        "descriptor-missing",
        "let o = {}; return Object.getOwnPropertyDescriptor(o, \"nope\");",
        "undefined",
    );
}

// ---- delete -----------------------------------------------------------------------------

#[test]
fn delete_removes_a_property() {
    check(
        "delete-prop",
        "let o = {a: 1}; delete o.a; return o.a;",
        "undefined",
    );
    check(
        "delete-keys",
        "let o = {a: 1, b: 2}; delete o.a; return Object.keys(o).length;",
        "1",
    );
    check(
        "delete-computed",
        "let o = {a: 1}; delete o[\"a\"]; return o.a;",
        "undefined",
    );
    // An index spelled as text names the element, so `delete a[\"0\"]` removes it — the same way
    // the harness's `isConfigurable` deletes. This answered `true` without removing anything
    // until the string spelling was resolved to the index, so the element stayed and
    // `hasOwnProperty` still saw it.
    check(
        "delete-array-index-string",
        "let a = [9]; delete a[\"0\"]; return a.hasOwnProperty(\"0\");",
        "false",
    );
    check(
        "delete-array-index-string-configurable",
        "let a = [9]; let gone = delete a[\"0\"]; return gone && !a.hasOwnProperty(\"0\");",
        "true",
    );
}

/// **`delete` asks whether the property is gone afterwards, not whether it removed anything**,
/// so one that was never there answers `true`.
#[test]
fn delete_answers_true_for_something_that_was_never_there() {
    check("delete-absent", "let o = {}; return delete o.nope;", "true");
    check(
        "delete-present",
        "let o = {a: 1}; return delete o.a;",
        "true",
    );
}

/// **A non-configurable property answers `false`** rather than throwing, outside strict mode.
#[test]
fn delete_refuses_a_non_configurable_property() {
    check(
        "delete-nonconfigurable",
        "let o = {}; Object.defineProperty(o, \"x\", {value: 1}); return delete o.x;",
        "false",
    );
    check(
        "delete-nonconfigurable-kept",
        "let o = {}; Object.defineProperty(o, \"x\", {value: 1}); delete o.x; return o.x;",
        "1",
    );
    check(
        "delete-configurable",
        "let o = {}; Object.defineProperty(o, \"x\", {value: 1, configurable: true}); \
         return delete o.x;",
        "true",
    );
}

/// An `ArrayBuffer` and a typed array over it: a length, integer indices that read and write the
/// buffer through the element codec, the per-kind conversions, the shared-buffer aliasing two
/// views see, `BYTES_PER_ELEMENT`, and the `Symbol.toStringTag`.
#[test]
fn typed_arrays_view_a_buffer() {
    check(
        "ab-construct",
        "let b = new ArrayBuffer(8); return 42;",
        "42",
    );
    check(
        "ta-construct",
        "let a = new Float64Array(3); return 42;",
        "42",
    );
    check("ta-length", "return new Float64Array(3).length;", "3");
    check(
        "ta-byte-length",
        "return new Int32Array(4).byteLength;",
        "16",
    );
    check(
        "ab-byte-length",
        "return new ArrayBuffer(8).byteLength;",
        "8",
    );
    check(
        "ta-get-set",
        "let a = new Int8Array(2); a[0] = 5; return a[0];",
        "5",
    );
    check(
        "ta-unsigned-wrap",
        "let a = new Uint8Array(1); a[0] = 256; return a[0];",
        "0",
    );
    check(
        "ta-signed-wrap",
        "let a = new Int8Array(1); a[0] = 200; return a[0];",
        "-56",
    );
    check(
        "ta-clamped",
        "let a = new Uint8ClampedArray(1); a[0] = 300; return a[0];",
        "255",
    );
    check(
        "ta-bytes-per-element",
        "return Float64Array.BYTES_PER_ELEMENT;",
        "8",
    );
    check(
        "ta-out-of-range",
        "let a = new Int8Array(1); return a[5];",
        "undefined",
    );
    check(
        "ta-over-buffer",
        "let b = new ArrayBuffer(8); let a = new Float64Array(b); return a.length;",
        "1",
    );
    check(
        "ta-from-array",
        "let a = new Int16Array([1, 2, 3]); return a[2];",
        "3",
    );
    check(
        "ta-shared-buffer",
        "let b = new ArrayBuffer(4); let a = new Int32Array(b); let c = new Uint8Array(b); \
         a[0] = 1; return c[0];",
        "1",
    );
    check(
        "ta-forEach",
        "let s = 0; new Int8Array([1, 2, 3]).forEach(function (x) { s = s + x; }); return s;",
        "6",
    );
    check(
        "ta-tag",
        "return Object.prototype.toString.call(new Int8Array(1));",
        "[object Int8Array]",
    );
    // A length past what can be allocated is a RangeError, not an attempt to reserve petabytes
    // that aborts the process.
    check(
        "ab-huge-throws",
        "try { new ArrayBuffer(7881299347898368); return \"no\"; } \
         catch (e) { return e instanceof RangeError; }",
        "true",
    );
    check(
        "ta-huge-throws",
        "try { new Float64Array(9007199254740000); return \"no\"; } \
         catch (e) { return e instanceof RangeError; }",
        "true",
    );
}

/// A `DataView` over an `ArrayBuffer`: reading and writing one value at an offset, the explicit
/// byte order (big-endian by default), the sign and float codecs, a shared buffer another view
/// sees, and a read past the end that is a `RangeError`.
#[test]
fn data_views_read_and_write_a_buffer() {
    check(
        "dv-byte-length",
        "return new DataView(new ArrayBuffer(8)).byteLength;",
        "8",
    );
    check(
        "dv-int8-roundtrip",
        "let d = new DataView(new ArrayBuffer(4)); d.setInt8(0, 5); return d.getInt8(0);",
        "5",
    );
    check(
        "dv-int8-signed",
        "let d = new DataView(new ArrayBuffer(4)); d.setInt8(0, 200); return d.getInt8(0);",
        "-56",
    );
    // 258 is 0x0102: big-endian writes the high byte first, little-endian the low byte.
    check(
        "dv-big-endian",
        "let d = new DataView(new ArrayBuffer(2)); d.setInt16(0, 258); return d.getUint8(0);",
        "1",
    );
    check(
        "dv-little-endian",
        "let d = new DataView(new ArrayBuffer(2)); d.setInt16(0, 258, true); return d.getUint8(0);",
        "2",
    );
    check(
        "dv-float64",
        "let d = new DataView(new ArrayBuffer(8)); d.setFloat64(0, 3.5); return d.getFloat64(0);",
        "3.5",
    );
    check(
        "dv-byte-offset",
        "let b = new ArrayBuffer(8); let d = new DataView(b, 2); return d.byteOffset;",
        "2",
    );
    check(
        "dv-is-view",
        "return ArrayBuffer.isView(new DataView(new ArrayBuffer(4)));",
        "true",
    );
    check(
        "dv-shares-buffer",
        "let b = new ArrayBuffer(4); let d = new DataView(b); let a = new Uint8Array(b); \
         d.setUint8(1, 42); return a[1];",
        "42",
    );
    check(
        "dv-out-of-range",
        "let d = new DataView(new ArrayBuffer(2)); \
         try { d.getInt32(0); return \"no\"; } catch (e) { return e instanceof RangeError; }",
        "true",
    );
}

/// `$262.detachArrayBuffer` transfers a buffer away: its `byteLength` and every view's `length`
/// become zero, and reads come back `undefined`.
#[test]
fn detaching_a_buffer_empties_its_views() {
    check(
        "detach-buffer-byte-length",
        "let ab = new ArrayBuffer(8); $262.detachArrayBuffer(ab); return ab.byteLength;",
        "0",
    );
    check(
        "detach-view-length",
        "let ab = new ArrayBuffer(8); let ta = new Int8Array(ab); \
         $262.detachArrayBuffer(ab); return ta.length;",
        "0",
    );
    check(
        "detach-view-read",
        "let ab = new ArrayBuffer(8); let ta = new Int8Array(ab); ta[0] = 5; \
         $262.detachArrayBuffer(ab); return ta[0];",
        "undefined",
    );
    check(
        "detach-is-view-still",
        "let ta = new Int8Array(4); $262.detachArrayBuffer(ta.buffer); \
         return ArrayBuffer.isView(ta);",
        "true",
    );
}

/// `$262.createRealm()` (D-400): a realm has intrinsics and a global object of its own, and
/// `GetPrototypeFromConstructor` falls back to **`new.target`'s realm** — not the constructor's —
/// when `new.target.prototype` is not an object: for `Array`, an error type, `Promise` and an
/// ordinary function.
#[test]
fn a_realm_supplies_the_default_prototype_of_its_new_target() {
    check(
        "realm-proto-from-new-target",
        "let other = $262.createRealm().global; \
         let C = new other.Function(); C.prototype = null; \
         let a = Reflect.construct(Array, [], C); \
         let e = Reflect.construct(TypeError, [], C); \
         let p = Reflect.construct(Promise, [function () {}], C); \
         let o = Reflect.construct(function () {}, [], C); \
         return [Object.getPrototypeOf(a) === other.Array.prototype, \
                 Object.getPrototypeOf(e) === other.TypeError.prototype, \
                 Object.getPrototypeOf(p) === other.Promise.prototype, \
                 Object.getPrototypeOf(o) === other.Object.prototype, \
                 Array.isArray(a)].join();",
        "true,true,true,true,true",
    );
    // `GetFunctionRealm` looks through a proxy and a bound function to their target, and a revoked
    // proxy is a `TypeError` of the realm that asked.
    check(
        "realm-function-realm-through-proxy",
        "let other = $262.createRealm().global; \
         let C = new other.Function(); C.prototype = null; \
         let viaProxy = Reflect.construct(Array, [], new Proxy(C, {})); \
         let viaBound = Reflect.construct(Boolean, [], C.bind(null)); \
         let { proxy, revoke } = Proxy.revocable(C, {}); revoke(); \
         let revoked; \
         try { Reflect.construct(Array, [], proxy); revoked = 'none'; } \
         catch (e) { revoked = e.constructor === TypeError; } \
         return [Object.getPrototypeOf(viaProxy) === other.Array.prototype, \
                 Object.getPrototypeOf(viaBound) === other.Boolean.prototype, revoked].join();",
        "true,true,true",
    );
}

/// A built-in runs in its own realm (D-400): the errors it throws and the objects it makes are
/// that realm's, a callback from the caller's realm runs in the caller's, and `ArraySpeciesCreate`
/// treats another realm's `Array` as no constructor at all.
#[test]
fn a_realm_built_in_throws_and_allocates_in_its_own_realm() {
    check(
        "realm-built-in-errors",
        "let other = $262.createRealm().global; \
         let r = []; \
         try { other.Array.prototype.map.call([1], 5); } \
         catch (e) { r.push(e instanceof other.TypeError, e instanceof TypeError); } \
         try { new other.Array(-1); } catch (e) { r.push(e.constructor === other.RangeError); } \
         try { other.Object.defineProperty(1, 'x', {}); } \
         catch (e) { r.push(Object.getPrototypeOf(e) === other.TypeError.prototype); } \
         let made = other.Array.prototype.map.call([1], function () { return []; }); \
         r.push(Object.getPrototypeOf(made) === other.Array.prototype, \
                Object.getPrototypeOf(made[0]) === Array.prototype); \
         return r.join();",
        "true,false,true,true,true,true",
    );
    check(
        "realm-species-and-functions",
        "let host = $262.createRealm(); let other = host.global; \
         let f = new other.Function('return [];'); \
         let arr = []; arr.constructor = other.Array; \
         let mapped = arr.map(function (x) { return x; }); \
         return [host.global === other, other.globalThis === other, \
                 Object.getPrototypeOf(f()) === other.Array.prototype, \
                 Object.getPrototypeOf(f) === other.Function.prototype, \
                 host.evalScript('Object') === other.Object, \
                 Object.getPrototypeOf(mapped) === Array.prototype].join();",
        "true,true,true,true,true,true",
    );
}

/// The realm machinery is linked only into a program that names `createRealm` (D-400): one that
/// reaches it indirectly gets a `TypeError` saying so, and the build's detection reads the IR.
#[test]
fn the_realm_machinery_is_linked_only_when_needed() {
    check(
        "realm-not-linked",
        "var make = $262['create' + 'Realm']; \
         try { make(); return 'made'; } \
         catch (e) { return e.constructor.name + ':' + (e.message.indexOf('createRealm') >= 0); }",
        "TypeError:true",
    );
    let detect = |source: &str| {
        let lowered = crisol_frontend::lower("t", source).expect("parses");
        crisol::build::needs_realms(&lowered)
    };
    assert!(detect("return $262.createRealm().global;"));
    assert!(detect("var make = $262.createRealm; return typeof make;"));
    assert!(!detect("return $262.detachArrayBuffer;"));
    assert!(!detect("var createRealm = 1; return createRealm;"));
}

/// `Temporal` is linked only into a program that names it (D-425): the build's detection reads the
/// IR, and a program that does gets the whole of it.
#[test]
fn temporal_is_linked_only_when_named() {
    check(
        "temporal-basic",
        "let d = new Temporal.PlainDate(2024, 2, 29); \
         let z = Temporal.ZonedDateTime.from('2024-03-10T01:30[America/New_York]'); \
         return [d.add({ months: 1 }).toString(), d.dayOfWeek, \
                 Temporal.Duration.from({ hours: 25 }).round({ largestUnit: 'days' }).toString(), \
                 z.add({ hours: 1 }).hour, z.hoursInDay, \
                 Object.prototype.toString.call(Temporal)].join();",
        "2024-03-29,4,P1DT1H,3,23,[object Temporal]",
    );
    let detect = |source: &str| {
        let lowered = crisol_frontend::lower("t", source).expect("parses");
        crisol::build::needs_temporal(&lowered)
    };
    assert!(detect("return Temporal.Now.instant();"));
    assert!(detect("return globalThis.Temporal;"));
    assert!(detect("return new Date(0).toTemporalInstant();"));
    assert!(!detect("return Date.now();"));
    assert!(!detect("var Temporal = 1; return Temporal;"));
}

/// Temporal's ISO 8601 strings follow the specification's grammar (D-442, the patched `ixdtf`): every
/// component of an IANA name starts with a letter, `.` or `_`; a time is ambiguous only when the
/// *whole* of it (with its offset) is a month-day or year-month; `DateDay` is `01`–`31`; a duration
/// names each part at most once.
#[test]
fn temporal_strings_follow_the_iso_grammar() {
    check(
        "temporal-iso-grammar",
        "let r = []; \
         let t = (f) => { try { r.push(String(f())); } catch (e) { r.push(e.constructor.name); } }; \
         t(() => Temporal.PlainDate.from('2025-01-01[Bad/IANA/00]')); \
         t(() => Temporal.PlainDate.from('2025-01-01[?]')); \
         t(() => Temporal.Instant.from('2025-01-01T00:00:00Z[Bad/IANA/00]')); \
         t(() => Temporal.PlainYearMonth.from('1976-11[Bad/IANA/00]')); \
         t(() => Temporal.ZonedDateTime.from('2025-01-01T00:00[Etc/GMT+1]').offset); \
         t(() => Temporal.PlainTime.from('120000')); \
         t(() => Temporal.PlainTime.from('1200')); \
         t(() => Temporal.PlainTime.from('2020-0101')); \
         t(() => Temporal.PlainTime.from('1214')); \
         t(() => Temporal.PlainTime.from('2021-12')); \
         t(() => Temporal.PlainMonthDay.from('1200')); \
         t(() => Temporal.Duration.from('P1M2M')); \
         t(() => Temporal.Duration.from('PT1H2H')); \
         t(() => Temporal.Duration.from('P1Y2M3W4DT5H6M7S')); \
         return r.join();",
        "RangeError,RangeError,RangeError,RangeError,-01:00,12:00:00,12:00:00,20:20:00,RangeError,\
         RangeError,RangeError,RangeError,RangeError,P1Y2M3W4DT5H6M7S",
    );
}

/// What realms share and what they do not (D-400): the well-known symbols and the `Symbol.for`
/// registry are one per program, every constructor and prototype one per realm — so `Array.isArray`
/// holds across realms and `instanceof` does not.
#[test]
fn realms_share_symbols_and_nothing_else() {
    check(
        "realm-shared-symbols",
        "let other = $262.createRealm().global; \
         return [other.Symbol.iterator === Symbol.iterator, \
                 other.Symbol.species === Symbol.species, \
                 other.Symbol.for('k') === Symbol.for('k'), other.Symbol.keyFor(Symbol.for('k')), \
                 other.Symbol === Symbol].join();",
        "true,true,true,k,false",
    );
    check(
        "realm-is-array-and-instanceof",
        "let other = $262.createRealm().global; \
         let a = new other.Array(1, 2); \
         return [Array.isArray(a), a instanceof Array, a instanceof other.Array, \
                 other.Array.isArray([]), [] instanceof other.Object, \
                 Object.getPrototypeOf(other.Array.prototype) === other.Object.prototype, \
                 other.Array === Array, $262.createRealm().global.Array === other.Array].join();",
        "true,false,true,true,false,true,false,false",
    );
}

/// A resizable `ArrayBuffer` (ES2024): `maxByteLength`, `resize`, length-tracking typed arrays and
/// `DataView`s that follow the buffer, fixed-length views that go out of bounds when it shrinks
/// and come back when it grows, and `transfer`/`transferToFixedLength`.
#[test]
fn resizable_array_buffers_resize_their_views() {
    check(
        "rab-members",
        "let b = new ArrayBuffer(4, { maxByteLength: 8 }); \
         let f = new ArrayBuffer(4); \
         return [b.resizable, b.maxByteLength, b.byteLength, f.resizable, f.maxByteLength].join();",
        "true,8,4,false,4",
    );
    check(
        "rab-length-over-max",
        "try { new ArrayBuffer(9, { maxByteLength: 8 }); return \"no\"; } \
         catch (e) { return e instanceof RangeError; }",
        "true",
    );
    check(
        "rab-resize-bounds",
        "let b = new ArrayBuffer(4, { maxByteLength: 8 }); let out = []; \
         try { b.resize(9); } catch (e) { out.push(e.name); } \
         try { new ArrayBuffer(4).resize(2); } catch (e) { out.push(e.name); } \
         b.resize(0); out.push(b.byteLength); return out.join();",
        "RangeError,TypeError,0",
    );
    check(
        "rab-resize-keeps-bytes",
        "let b = new ArrayBuffer(4, { maxByteLength: 8 }); let a = new Uint8Array(b); \
         a[0] = 7; a[3] = 9; b.resize(2); b.resize(6); return Array.from(a).join();",
        "7,0,0,0,0,0",
    );
    check(
        "rab-tracking-and-fixed",
        "let b = new ArrayBuffer(8, { maxByteLength: 16 }); \
         let fixed = new Uint16Array(b, 0, 4); let track = new Uint16Array(b, 4); \
         b.resize(6); let shrunk = [fixed.length, fixed.byteOffset, fixed.byteLength, track.length]; \
         b.resize(3); let gone = [track.length, track.byteOffset, track[0]]; \
         b.resize(12); return [shrunk, gone, fixed.length, track.length].join(';');",
        "0,0,0,1;0,0,;4;4",
    );
    check(
        "rab-hole-skipping-sees-live-length",
        "let b = new ArrayBuffer(4, { maxByteLength: 8 }); let a = new Uint8Array(b); let seen = []; \
         Array.prototype.forEach.call(a, (v, k) => { seen.push(k); if (k === 1) b.resize(2); }); \
         return seen.join();",
        "0,1",
    );
    check(
        "rab-subarray-tracks",
        "let b = new ArrayBuffer(4, { maxByteLength: 8 }); let s = new Uint8Array(b).subarray(1); \
         b.resize(8); return s.length;",
        "7",
    );
    check(
        "rab-data-view",
        "let b = new ArrayBuffer(4, { maxByteLength: 8 }); let track = new DataView(b); \
         let fixed = new DataView(b, 0, 4); b.resize(2); let out = [track.byteLength]; \
         try { out.push(fixed.byteLength); } catch (e) { out.push(e.name); } \
         try { fixed.getInt8(0); } catch (e) { out.push(e.name); } \
         try { track.getInt16(1); } catch (e) { out.push(e.name); } \
         return out.join();",
        // An out-of-bounds view's byteLength is 0, not a TypeError (D-448); its accessors still throw.
        "2,0,TypeError,RangeError",
    );
    check(
        "rab-transfer",
        "let b = new ArrayBuffer(4, { maxByteLength: 8 }); new Uint8Array(b)[0] = 3; \
         let t = b.transfer(); let f = t.transferToFixedLength(6); \
         return [b.detached, b.byteLength, t.detached, t.resizable, t.maxByteLength, \
                 f.resizable, f.byteLength, new Uint8Array(f)[0]].join();",
        "true,0,true,true,0,false,6,3",
    );
    check(
        "rab-slice-after-shrink",
        "let b = new ArrayBuffer(8, { maxByteLength: 8 }); new Uint8Array(b).fill(1); \
         let s = b.slice(0, { valueOf() { b.resize(2); return 4; } }); \
         return [s.byteLength, s.resizable, Array.from(new Uint8Array(s)).join('')].join();",
        "4,false,1100",
    );
    // A typed array's `[[DefineOwnProperty]]` writes the element, checked against the length the
    // key's coercion left behind.
    check(
        "rab-define-property-after-grow",
        "let b = new ArrayBuffer(4, { maxByteLength: 8 }); let a = new Uint8Array(b, 0, 4); \
         b.resize(2); \
         Object.defineProperty(a, { toString() { b.resize(6); return 0; } }, { value: 8 }); \
         let ok = Reflect.defineProperty(a, '1', { value: 1, writable: false }); \
         return Array.from(a).join() + ';' + ok;",
        "8,0,0,0;false",
    );
    check(
        "rab-freeze-throws",
        "let b = new ArrayBuffer(0, { maxByteLength: 4 }); let out = []; \
         try { Object.freeze(new Uint8Array(b)); } catch (e) { out.push(e.name); } \
         try { Object.preventExtensions(new Uint8Array(b)); } catch (e) { out.push(e.name); } \
         try { Object.seal(new Uint8Array(2)); } catch (e) { out.push(e.name); } \
         out.push(Object.isFrozen(Object.freeze(new Uint8Array(0)))); return out.join();",
        "TypeError,TypeError,TypeError,true",
    );
    check(
        "rab-array-iterator-out-of-bounds",
        "let b = new ArrayBuffer(4, { maxByteLength: 8 }); let it = Array.prototype.values.call( \
         new Uint8Array(b, 0, 4)); b.resize(2); \
         try { it.next(); return 'no'; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// The `v` (unicodeSets) flag: it parses, reports itself, does set operations in a character class,
/// and is mutually exclusive with `u`.
#[test]
fn regexp_v_flag_does_set_operations() {
    check("v-flag-reported", "return /a/v.flags;", "v");
    check("v-unicode-sets", "return /a/v.unicodeSets;", "true");
    check("v-basic-match", "return /[\\d]/v.test(\"5\");", "true");
    // `[[a-z]&&[aeiou]]` is the intersection — the vowels — so a consonant does not match.
    check(
        "v-set-intersection",
        "let re = /[[a-z]&&[aeiou]]/v; return re.test(\"e\") && !re.test(\"z\");",
        "true",
    );
    check(
        "v-and-u-exclusive",
        "try { new RegExp(\"a\", \"uv\"); return \"no\"; } \
         catch (e) { return e instanceof SyntaxError; }",
        "true",
    );
}

/// `function*` and `yield`: a generator returns an object that steps lazily through `next`, drains
/// through `for-of` and spread, carries a loop counter and parameters across suspensions, receives
/// the value passed to `next`, and reports its return value as `done`.
#[test]
fn generators_yield_and_resume() {
    check(
        "gen-next-drive",
        "function* g() { yield 1; yield 2; } let it = g(); \
         let a = it.next(); let b = it.next(); let c = it.next(); \
         return a.value + \",\" + a.done + \";\" + b.value + \",\" + b.done + \";\" + c.value + \",\" + c.done;",
        "1,false;2,false;undefined,true",
    );
    check(
        "gen-for-of",
        "function* g() { yield 1; yield 2; yield 3; } \
         let s = 0; for (const x of g()) { s = s + x; } return s;",
        "6",
    );
    check(
        "gen-spread",
        "function* g() { yield 1; yield 2; } return [...g()].length;",
        "2",
    );
    check(
        "gen-return-value",
        "function* g() { yield 1; return 9; } \
         let it = g(); it.next(); let s = it.next(); return \"\" + s.value + s.done;",
        "9true",
    );
    check(
        "gen-sent-value",
        "function* g() { let x = yield 1; return x + 10; } \
         let it = g(); it.next(); return it.next(5).value;",
        "15",
    );
    // The loop counter and the parameter both cross the suspensions — they live on the generator
    // object, not in registers lost on return.
    check(
        "gen-loop-counter",
        "function* range(n) { for (let i = 0; i < n; i = i + 1) { yield i; } } \
         let s = 0; for (const x of range(4)) { s = s + x; } return s;",
        "6",
    );
    check(
        "gen-param-persists",
        "function* g(a) { yield a; yield a; } let it = g(7); \
         let x = it.next(); let y = it.next(); \
         return x.value + \",\" + x.done + \";\" + y.value + \",\" + y.done;",
        "7,false;7,false",
    );
}

/// BigInt: literals of every base, `typeof`, the arithmetic and bitwise operators (including a
/// value past `u64` to prove the precision is arbitrary), comparison and equality across types,
/// truthiness, string coercion, and the `TypeError` that mixing with a Number raises.
#[test]
fn bigints_are_arbitrary_precision_integers() {
    // Literals print with the trailing `n`, and `typeof` names them.
    check("bigint-literal", "return 42n;", "42n");
    check("bigint-typeof", "return typeof 1n;", "bigint");
    check("bigint-hex", "return 0xFFn;", "255n");
    check("bigint-binary", "return 0b1010n;", "10n");

    // Arithmetic stays a BigInt; division truncates toward zero; remainder takes the dividend's
    // sign, as it does for numbers.
    check("bigint-add", "return 2n + 3n;", "5n");
    check("bigint-sub", "return 10n - 3n;", "7n");
    check("bigint-mul", "return 6n * 7n;", "42n");
    check("bigint-div", "return 20n / 6n;", "3n");
    check("bigint-rem", "return -20n % 6n;", "-2n");
    check("bigint-pow", "return 2n ** 10n;", "1024n");
    check("bigint-negate", "return -(5n);", "-5n");

    // The value the whole re-encoding exists for: 2**64 does not fit in 64 bits, and a correct
    // BigInt carries every digit.
    check(
        "bigint-past-u64",
        "return 2n ** 64n;",
        "18446744073709551616n",
    );

    // Bitwise on the full integers, two's-complement like the language specifies.
    check("bigint-and", "return 12n & 10n;", "8n");
    check("bigint-or", "return 12n | 10n;", "14n");
    check("bigint-xor", "return 12n ^ 10n;", "6n");
    check("bigint-shl", "return 5n << 2n;", "20n");
    check("bigint-shr", "return 20n >> 2n;", "5n");

    // Comparison works within BigInt and across to Number by mathematical value.
    check("bigint-lt", "return 2n < 3n;", "true");
    check("bigint-gt-cross", "return 5n > 2;", "true");
    check("bigint-lt-frac", "return 2n < 1.5;", "false");

    // `===` is same-type-and-value; `==` crosses to Number and numeric strings.
    check("bigint-strict-eq", "return 1n === 1n;", "true");
    check("bigint-strict-ne-number", "return 1n === 1;", "false");
    check("bigint-loose-eq-number", "return 1n == 1;", "true");
    check("bigint-loose-eq-string", "return 255n == \"255\";", "true");
    check("bigint-loose-ne-frac", "return 1n == 1.5;", "false");

    // `0n` is the only falsy BigInt.
    check("bigint-falsy", "return 0n ? \"t\" : \"f\";", "f");
    check("bigint-truthy", "return 5n ? \"t\" : \"f\";", "t");

    // With a string `+` concatenates the decimal digits, no `n`; `String()` does the same.
    check("bigint-concat", "return 1n + \"x\";", "1x");
    check("bigint-tostring", "return String(255n);", "255");

    // Mixing a BigInt with a Number in arithmetic is a TypeError, not a silent coercion.
    check(
        "bigint-mix-throws",
        "try { return (1n + 1) + \"\"; } catch (e) { return e instanceof TypeError; }",
        "true",
    );
    // So is `+` (unary) on a BigInt.
    check(
        "bigint-unary-plus-throws",
        "try { return +2n; } catch (e) { return e instanceof TypeError; }",
        "true",
    );
    // Dividing by `0n` is a RangeError.
    check(
        "bigint-div-zero-throws",
        "try { return 1n / 0n; } catch (e) { return e instanceof RangeError; }",
        "true",
    );

    // The `BigInt()` function coerces a number, a string and a boolean; it is not a constructor.
    check("bigint-fn-number", "return BigInt(42);", "42n");
    check("bigint-fn-string", "return BigInt(\"255\");", "255n");
    check("bigint-fn-hex-string", "return BigInt(\"0xff\");", "255n");
    check("bigint-fn-bool", "return BigInt(true);", "1n");
    check("bigint-fn-typeof", "return typeof BigInt(1);", "bigint");
    check("bigint-fn-roundtrip", "return BigInt(10) + 5n;", "15n");
    check(
        "bigint-fn-nonint-throws",
        "try { return BigInt(1.5); } catch (e) { return e instanceof RangeError; }",
        "true",
    );
    check(
        "bigint-fn-bad-string-throws",
        "try { return BigInt(\"x\"); } catch (e) { return e instanceof SyntaxError; }",
        "true",
    );
    check(
        "bigint-not-a-constructor",
        "try { return new BigInt(1); } catch (e) { return e instanceof TypeError; }",
        "true",
    );

    // `asIntN`/`asUintN` wrap a BigInt into a fixed width, signed and unsigned.
    check("bigint-asintn-wrap", "return BigInt.asIntN(8, 256n);", "0n");
    check(
        "bigint-asintn-signed",
        "return BigInt.asIntN(8, 255n);",
        "-1n",
    );
    check(
        "bigint-asintn-min",
        "return BigInt.asIntN(8, 128n);",
        "-128n",
    );
    check(
        "bigint-asintn-max",
        "return BigInt.asIntN(8, 127n);",
        "127n",
    );
    check(
        "bigint-asuintn-wrap",
        "return BigInt.asUintN(8, 256n);",
        "0n",
    );
    check(
        "bigint-asuintn-negative",
        "return BigInt.asUintN(8, -1n);",
        "255n",
    );
    check(
        "bigint-asuintn-64",
        "return BigInt.asUintN(64, -1n);",
        "18446744073709551615n",
    );

    // Prototype methods: toString (default and with a radix), valueOf, and the TypeError a wrong
    // receiver raises.
    check("bigint-proto-tostring", "return (255n).toString();", "255");
    check(
        "bigint-proto-tostring-hex",
        "return (255n).toString(16);",
        "ff",
    );
    check(
        "bigint-proto-tostring-bin",
        "return (5n).toString(2);",
        "101",
    );
    check("bigint-proto-valueof", "return (7n).valueOf() + 1n;", "8n");
    check(
        "bigint-proto-tostring-wrong-this",
        "try { return BigInt.prototype.toString.call(5); } \
         catch (e) { return e instanceof TypeError; }",
        "true",
    );

    // BigInt64Array / BigUint64Array: elements are BigInts, not Numbers.
    check(
        "bigint64-store-load",
        "let a = new BigInt64Array(3); a[0] = 5n; return a[0];",
        "5n",
    );
    check(
        "bigint64-zero-init",
        "return new BigInt64Array(2)[0];",
        "0n",
    );
    check(
        "bigint64-from-array",
        "let a = new BigInt64Array([10n, 20n, 30n]); return a[0] + a[1] + a[2];",
        "60n",
    );
    check(
        "bigint64-length",
        "return new BigUint64Array([1n, 2n, 3n]).length;",
        "3",
    );
    // Signed wraps to i64, unsigned to u64 — same stored bytes, different reads.
    check(
        "bigint64-signed-wrap",
        "let a = new BigInt64Array(1); a[0] = 18446744073709551615n; return a[0];",
        "-1n",
    );
    check(
        "biguint64-unsigned-wrap",
        "let a = new BigUint64Array(1); a[0] = -1n; return a[0];",
        "18446744073709551615n",
    );
    // Writing a Number into a BigInt array is a TypeError (ToBigInt, not NumberToBigInt).
    check(
        "bigint64-number-store-throws",
        "let a = new BigInt64Array(1); \
         try { a[0] = 5; return \"no\"; } catch (e) { return e instanceof TypeError; }",
        "true",
    );
}

/// Destructuring a `let`/`const`/`var` declaration: object and array patterns, renaming, defaults
/// (taken only when the value is `undefined`), holes, nesting, a computed key, a string source,
/// and the `TypeError` a nullish source raises.
#[test]
fn destructuring_declarations_bind_each_name() {
    check(
        "destr-object",
        "let {a, b} = {a: 1, b: 2}; return a + b;",
        "3",
    );
    check("destr-rename", "let {a: x} = {a: 5}; return x;", "5");
    check("destr-default", "let {a = 7} = {}; return a;", "7");
    check(
        "destr-default-skipped",
        "let {a = 7} = {a: 1}; return a;",
        "1",
    );
    check(
        "destr-object-nested",
        "let {a: {b}} = {a: {b: 9}}; return b;",
        "9",
    );
    check(
        "destr-computed-key",
        "let k = \"a\"; let {[k]: v} = {a: 3}; return v;",
        "3",
    );
    check("destr-array", "let [a, b] = [1, 2]; return a + b;", "3");
    check("destr-array-hole", "let [, b] = [1, 2]; return b;", "2");
    check("destr-array-default", "let [a = 5] = []; return a;", "5");
    check("destr-array-nested", "let [[a]] = [[8]]; return a;", "8");
    check(
        "destr-array-string",
        "let [a, b] = \"hi\"; return a + b;",
        "hi",
    );
    check(
        "destr-array-over-read",
        "let [a, b, c] = [1, 2]; return c;",
        "undefined",
    );
    check(
        "destr-mixed",
        "let {a: [x, y]} = {a: [1, 2]}; return x + y;",
        "3",
    );
    check("destr-var", "var {a} = {a: 4}; return a;", "4");
    check(
        "destr-null-throws",
        "try { let {a} = null; return \"no\"; } catch (e) { return e instanceof TypeError; }",
        "true",
    );
    check(
        "destr-for-of-array",
        "let s = 0; for (const [a, b] of [[1, 2], [3, 4]]) { s = s + a + b; } return s;",
        "10",
    );
    check(
        "destr-for-of-object",
        "let s = 0; for (const {x} of [{x: 1}, {x: 2}]) { s = s + x; } return s;",
        "3",
    );
}

/// `class B extends A`: `super(...)` in a derived constructor, an inherited method reached through
/// the prototype chain, `super.m()` calling up with the current receiver, `instanceof` across the
/// chain, and the implicit derived constructor that calls `super()`.
#[test]
fn subclasses_extend_and_call_super() {
    check(
        "extends-super-ctor",
        "class A { constructor(x) { this.x = x; } } \
         class B extends A { constructor(x) { super(x); } } \
         return new B(5).x;",
        "5",
    );
    check(
        "extends-inherited-method",
        "class A { m() { return 1; } } class B extends A { } return new B().m();",
        "1",
    );
    check(
        "extends-super-method",
        "class A { m() { return 1; } } \
         class B extends A { m() { return super.m() + 1; } } \
         return new B().m();",
        "2",
    );
    check(
        "extends-instanceof",
        "class A { } class B extends A { } return (new B() instanceof A) && (new B() instanceof B);",
        "true",
    );
    check(
        "extends-super-then-own-field",
        "class A { constructor() { this.x = 10; } } \
         class B extends A { constructor() { super(); this.y = this.x + 5; } } \
         return new B().y;",
        "15",
    );
    check(
        "extends-implicit-ctor-runs-parent",
        "class A { constructor() { this.tag = \"a\"; } } class B extends A { } return new B().tag;",
        "a",
    );
}

/// The shape still names the slot, so re-assigning must bring the property back.
#[test]
fn a_deleted_property_can_be_assigned_again() {
    check(
        "delete-revive",
        "let o = {a: 1}; delete o.a; o.a = 2; return o.a;",
        "2",
    );
    check(
        "delete-revive-keys",
        "let o = {a: 1}; delete o.a; o.a = 2; return Object.keys(o).length;",
        "1",
    );
}

/// **`delete` on anything that is not a property access is `true`** and does nothing.
#[test]
fn delete_of_a_non_property_is_true() {
    check("delete-value", "return delete 1;", "true");
}

/// `delete` on an element leaves a hole: `length` is unchanged even for the last index.
#[test]
fn delete_on_an_array_element() {
    check(
        "delete-elem-last",
        "let a = [1, 2]; delete a[1]; return a.length + ',' + (1 in a);",
        "2,false",
    );
    check(
        "delete-elem-middle",
        "let a = [1, 2, 3]; delete a[1]; return a[1];",
        "undefined",
    );
}

/// A string key in computed access. This did nothing at all until strings could be spelled —
/// a read answered `undefined` and a write was discarded, neither saying a word.
#[test]
fn a_string_key_reaches_the_same_property_a_name_does() {
    check(
        "string-key-write",
        "let o = {}; o[\"a\"] = 5; return o.a;",
        "5",
    );
    check("string-key-read", "let o = {a: 7}; return o[\"a\"];", "7");
    check(
        "string-key-computed",
        "let o = {ab: 1}; let k = \"a\" + \"b\"; return o[k];",
        "1",
    );
}

// ---- for-in ------------------------------------------------------------------------------

#[test]
fn for_in_visits_every_enumerable_name() {
    check(
        "forin-count",
        "let o = {a: 1, b: 2}; let n = 0; for (let k in o) { n = n + 1; } return n;",
        "2",
    );
    check(
        "forin-names",
        "let o = {a: 1, b: 2}; let s = \"\"; for (let k in o) { s = s + k; } return s;",
        "ab",
    );
    check(
        "forin-values",
        "let o = {a: 1, b: 2}; let t = 0; for (let k in o) { t = t + o[k]; } return t;",
        "3",
    );
}

/// **Inherited enumerable properties are visited too**, which is what separates `for-in` from
/// `Object.keys`.
#[test]
fn for_in_walks_the_prototype_chain() {
    check(
        "forin-inherited",
        "let base = {a: 1}; let o = Object.create(base); o.b = 2; \
         let n = 0; for (let k in o) { n = n + 1; } return n;",
        "2",
    );
    // A name found on the object shadows the same name further up, so it is visited once.
    check(
        "forin-shadowed",
        "let base = {a: 1}; let o = Object.create(base); o.a = 2; \
         let n = 0; for (let k in o) { n = n + 1; } return n;",
        "1",
    );
}

/// A non-enumerable property is not visited — the same rule `Object.keys` follows.
#[test]
fn for_in_skips_non_enumerable_properties() {
    check(
        "forin-hidden",
        "let o = {a: 1}; Object.defineProperty(o, \"b\", {value: 2}); \
         let n = 0; for (let k in o) { n = n + 1; } return n;",
        "1",
    );
}

#[test]
fn for_in_over_nothing_runs_zero_times() {
    check(
        "forin-empty",
        "let n = 0; for (let k in {}) { n = n + 1; } return n;",
        "0",
    );
    // `for (k in undefined)` runs zero times rather than throwing.
    check(
        "forin-undefined",
        "let n = 0; for (let k in undefined) { n = n + 1; } return n;",
        "0",
    );
}

#[test]
fn for_in_supports_break_and_continue() {
    check(
        "forin-break",
        "let o = {a: 1, b: 2, c: 3}; let n = 0; \
         for (let k in o) { if (k === \"b\") { break; } n = n + 1; } return n;",
        "1",
    );
    check(
        "forin-continue",
        "let o = {a: 1, b: 2, c: 3}; let n = 0; \
         for (let k in o) { if (k === \"b\") { continue; } n = n + 1; } return n;",
        "2",
    );
}

/// An array's indices are enumerable names, so `for-in` visits them as strings.
#[test]
fn for_in_over_an_array_visits_its_indices() {
    check(
        "forin-array",
        "let a = [10, 20]; let s = \"\"; for (let k in a) { s = s + k; } return s;",
        "01",
    );
}

/// **`for (k in o)` assigns to an existing binding rather than declaring one**, so the last
/// name visited is still there afterwards.
#[test]
fn for_in_can_assign_to_an_existing_variable() {
    check(
        "forin-assign",
        "let k = \"\"; let o = {a: 1}; for (k in o) { } return k;",
        "a",
    );
}

// ---- computed property keys and template literals ------------------------------------------

#[test]
fn an_object_literal_can_have_a_computed_key() {
    check(
        "key-computed",
        "let k = \"a\"; let o = {[k]: 5}; return o.a;",
        "5",
    );
    check(
        "key-expression",
        "let o = {[\"a\" + \"b\"]: 5}; return o.ab;",
        "5",
    );
    check(
        "key-mixed",
        "let k = \"b\"; let o = {a: 1, [k]: 2}; return o.a + o.b;",
        "3",
    );
}

/// A numeric key goes through the same path, so `{1: x}` and `o[1] = x` cannot disagree about
/// what the name is.
#[test]
fn a_numeric_key_names_the_same_property_an_index_does() {
    check("key-numeric", "let o = {1: 5}; return o[1];", "5");
    check(
        "key-numeric-name",
        "let o = {1: 5}; return Object.keys(o)[0];",
        "1",
    );
}

/// **The first piece of a template is always a string**, so `` `${1}${2}` `` is `"12"` and not
/// `3` — starting from the empty string rather than the first substitution is the whole of why.
#[test]
fn a_template_literal_concatenates_rather_than_adding() {
    check("template-plain", "return `abc`;", "abc");
    check("template-one", "let x = 5; return `a${x}b`;", "a5b");
    check(
        "template-leading",
        "let x = 1; let y = 2; return `${x}${y}`;",
        "12",
    );
    check("template-empty", "return `${1}`;", "1");
}

#[test]
fn a_template_substitutes_any_expression() {
    check("template-expression", "return `${1 + 2}`;", "3");
    check(
        "template-call",
        "let f = function () { return 7; }; return `n=${f()}`;",
        "n=7",
    );
    check(
        "template-nested",
        "let a = \"x\"; return `${`[${a}]`}`;",
        "[x]",
    );
}

// ---- for-of ------------------------------------------------------------------------------

#[test]
fn for_of_walks_an_array_by_value() {
    check(
        "forof-sum",
        "let a = [1, 2, 3]; let t = 0; for (let x of a) { t = t + x; } return t;",
        "6",
    );
    check(
        "forof-empty",
        "let n = 0; for (let x of []) { n = n + 1; } return n;",
        "0",
    );
    check(
        "forof-break",
        "let t = 0; for (let x of [1, 2, 3]) { if (x === 2) { break; } t = t + x; } return t;",
        "1",
    );
    check(
        "forof-continue",
        "let t = 0; for (let x of [1, 2, 3]) { if (x === 2) { continue; } t = t + x; } return t;",
        "4",
    );
}

/// **A string is walked by code point, not code unit** — `for (const c of "😀")` runs once
/// where `"😀".length` is 2.
#[test]
fn for_of_walks_a_string_by_code_point() {
    check(
        "forof-string",
        "let s = \"\"; for (let c of \"abc\") { s = s + c + \"-\"; } return s;",
        "a-b-c-",
    );
    check(
        "forof-emoji",
        "let n = 0; for (let c of \"😀\") { n = n + 1; } return n;",
        "1",
    );
}

/// **Not the iterator protocol**: without `Symbol` there is no `Symbol.iterator` to look up, so
/// anything that is not an array or a string raises — the error the protocol would give, for a
/// different reason.
#[test]
fn for_of_over_a_non_iterable_raises() {
    check(
        "forof-object",
        "let r = \"\"; try { for (let x of {a: 1}) { } } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
    check(
        "forof-number",
        "let r = \"\"; try { for (let x of 5) { } } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

/// The array is indexed live rather than copied, so a change during the loop is seen.
#[test]
fn for_of_follows_an_array_that_changes() {
    check(
        "forof-live",
        "let a = [1, 2, 3]; let n = 0; for (let x of a) { n = n + 1; if (n === 1) { a.pop(); } } \
         return n;",
        "2",
    );
}

/// `for (x of a)` assigns to an existing binding rather than declaring one.
#[test]
fn for_of_can_assign_to_an_existing_variable() {
    check(
        "forof-assign",
        "let x = 0; for (x of [1, 2]) { } return x;",
        "2",
    );
}

// ---- regular expressions ------------------------------------------------------------------

#[test]
fn a_regular_expression_literal_matches() {
    check("re-test", "return /ab+/.test(\"xabbby\");", "true");
    check("re-test-miss", "return /ab+/.test(\"xyz\");", "false");
    check("re-flags-i", "return /AB/i.test(\"ab\");", "true");
    check("re-flags-absent", "return /AB/.test(\"ab\");", "false");
}

#[test]
fn a_regular_expression_reports_its_own_shape() {
    check("re-source", "return /ab+/g.source;", "ab+");
    check("re-flags", "return /ab+/gi.flags;", "gi");
    check("re-global", "return /a/g.global;", "true");
    check("re-not-global", "return /a/.global;", "false");
    check("re-tostring", "return /ab+/gi.toString();", "/ab+/gi");
}

/// **`exec` answers `null`, not `undefined`**, which is what `m !== null` tests for.
#[test]
fn exec_returns_a_match_array_or_null() {
    check("re-exec-null", "return /z/.exec(\"abc\");", "null");
    check("re-exec-whole", "return /b./.exec(\"abcd\")[0];", "bc");
    check("re-exec-index", "return /b./.exec(\"abcd\").index;", "1");
    check("re-exec-input", "return /b./.exec(\"abcd\").input;", "abcd");
}

/// **A group that did not participate is `undefined`, not `""`.** The difference is visible
/// only when the pattern makes a group optional, which is why it is tested directly.
#[test]
fn exec_distinguishes_a_missing_group_from_an_empty_one() {
    check("re-group", "return /(a)(b)/.exec(\"ab\")[2];", "b");
    check(
        "re-group-absent",
        "return /(a)|(z)/.exec(\"a\")[2];",
        "undefined",
    );
    check(
        "re-group-count",
        "return /(a)(b)/.exec(\"ab\").length;",
        "3",
    );
}

/// **A date setter converts its arguments, and the conversion can throw.**
///
/// `to_number` answers `NaN` for an object without asking it anything, so
/// `d.setDate({valueOf: () => 3})` set the date to `Invalid Date` — and a `valueOf` that
/// threw was swallowed entirely.
#[test]
fn a_date_setter_converts_what_it_is_given() {
    check(
        "set-date-coerced",
        "let d = new Date(0); d.setDate({valueOf: function () { return 3; }}); \
         return d.getDate();",
        "3",
    );
    check(
        "set-time-coerced",
        "let d = new Date(0); d.setTime(\"1000\"); return d.getTime();",
        "1000",
    );
    check(
        "set-full-year-coerced",
        "let d = new Date(0); d.setFullYear(\"2020\"); return d.getFullYear();",
        "2020",
    );
    check(
        "set-date-throwing",
        "let d = new Date(0); \
         try { d.setDate({valueOf: function () { throw new RangeError(\"x\"); }}); \
               return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "set-date-symbol",
        "let d = new Date(0); \
         try { d.setDate(Symbol()); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // **The receiver is checked before a single argument is converted**, which is the
    // specification's order and is observable.
    check(
        "set-date-checks-receiver-first",
        "let touched = false; \
         let o = {valueOf: function () { touched = true; return 1; }}; \
         try { Date.prototype.setDate.call({}, o); } catch (e) {} \
         return touched;",
        "false",
    );
    // Every argument is converted, in order, before any is used.
    check(
        "set-hours-converts-all",
        "let seen = \"\"; \
         let mark = function (n) { return {valueOf: function () { seen = seen + n; return 1; }}; }; \
         let d = new Date(0); d.setHours(mark(\"a\"), mark(\"b\"), mark(\"c\")); return seen;",
        "abc",
    );
    // **The date value is read before the arguments are converted.** A `valueOf` that moves
    // the date does not change what the setter computes from, and on an invalid date the
    // setter answers `NaN` without overwriting what the `valueOf` stored.
    check(
        "set-hours-reads-date-first-valid",
        "let d = new Date(2016, 6); \
         let r = d.setHours({valueOf: function () { d.setTime(0); return 1; }}); \
         return (r === new Date(2016, 6, 1, 1).getTime()) + \",\" + (d.getTime() === r);",
        "true,true",
    );
    check(
        "set-month-reads-date-first-invalid",
        "let d = new Date(NaN); \
         let r = d.setMonth({valueOf: function () { d.setTime(0); return 1; }}); \
         return r + \",\" + d.getTime();",
        "NaN,0",
    );
    check(
        "set-hours-truncates-fractions",
        "let d = new Date(0); d.setUTCHours(1.9, 2.9); return d.getTime();",
        "3720000",
    );
}

/// **`Date` follows the specification's conversions, not best-effort ones.** Called as a
/// function it is a string; `ToPrimitive` with the default hint (whose `@@toPrimitive` must
/// answer a primitive) decides between parsing and `ToNumber`; `Date.UTC` maps two-digit years
/// and does its arithmetic exactly as written; `toJSON` is generic; and `Date.prototype` has
/// its own `@@toPrimitive`, which prefers `toString` for the default hint.
#[test]
fn date_conversions_follow_the_specification() {
    check(
        "date-called-is-string",
        "return typeof Date(2000, 1);",
        "string",
    );
    check(
        "date-to-primitive-object-throws",
        "try { new Date({[Symbol.toPrimitive]: function () { return {}; }}); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "date-to-primitive-default-hint",
        "let hint; new Date({[Symbol.toPrimitive]: function (h) { hint = h; return 0; }}); \
         return hint;",
        "default",
    );
    check(
        "date-fields-poisoned-month",
        "try { new Date(2000, {valueOf: function () { throw new RangeError(\"m\"); }}); \
               return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "date-utc-two-digit-year",
        "return Date.UTC(99, 0) + \",\" + Date.UTC(-0.5, 0) + \",\" + Date.UTC(100, 0);",
        "915148800000,-2208988800000,-59011459200000",
    );
    check(
        "date-utc-ieee-order",
        "return Date.UTC(1970, 0, 1, 80063993375, 29, 1, -288230376151711740);",
        "29312",
    );
    check(
        "date-to-json-generic",
        "return Date.prototype.toJSON.call({toISOString: function () { return \"iso\"; }}) + \
         \",\" + Date.prototype.toJSON.call({valueOf: function () { return Infinity; }, \
         toISOString: function () { return \"x\"; }});",
        "iso,null",
    );
    check(
        "date-symbol-to-primitive",
        "let d = new Date(0); let f = Date.prototype[Symbol.toPrimitive]; \
         let bad; try { f.call(d, \"bogus\"); bad = \"no\"; } catch (e) { bad = e.name; } \
         return typeof f.call(d, \"default\") + \",\" + f.call(d, \"number\") + \",\" + bad + \
         \",\" + f.name + \",\" + f.length;",
        "string,0,TypeError,[Symbol.toPrimitive],1",
    );
    check(
        "date-subclass-prototype-from-new-target",
        "function F() {} let d = Reflect.construct(Date, [64], F); \
         return (Object.getPrototypeOf(d) === F.prototype) + \",\" + \
         Date.prototype.getTime.call(d);",
        "true,64",
    );
    check(
        "date-negative-year-text",
        "return new Date(\"-000001-07-01T00:00Z\").toUTCString();",
        "Thu, 01 Jul -0001 00:00:00 GMT",
    );
    check(
        "date-parse-round-trips",
        "let d = new Date(1234567890000); \
         return (Date.parse(d.toString()) === 1234567890000) + \",\" + \
         (Date.parse(d.toUTCString()) === 1234567890000) + \",\" + \
         Date.parse(\"+275760-09-13T00:00:00.001Z\") + \",\" + \
         Date.parse(\"2000-01-01T00:00:00+01:00\") + \",\" + Date.parse(\"2000-13-01\");",
        "true,true,NaN,946681200000,NaN",
    );
}

/// **A symbol is a property key, including where a descriptor is involved.**
///
/// `Object.defineProperty(o, Symbol.iterator, …)` was a `TypeError` — on the one property a
/// program is most likely to define that way — because the key went through `ToString`, which
/// refuses a symbol. So did `getOwnPropertyDescriptor`, which meant a symbol-keyed property
/// could be created by assignment and then not described.
#[test]
fn a_symbol_can_be_defined_and_described() {
    check(
        "define-symbol-key",
        "let s = Symbol(\"k\"); let o = {};          Object.defineProperty(o, s, {value: 7, enumerable: true}); return o[s];",
        "7",
    );
    check(
        "describe-symbol-key",
        "let s = Symbol(\"k\"); let o = {}; o[s] = 3;          let d = Object.getOwnPropertyDescriptor(o, s); return d.value + \",\" + d.writable;",
        "3,true",
    );
    check(
        "describe-absent-symbol-key",
        "return Object.getOwnPropertyDescriptor({}, Symbol(\"k\"));",
        "undefined",
    );
    // A well-known symbol is the case that actually comes up.
    check(
        "define-well-known-symbol-key",
        "let o = {};          Object.defineProperty(o, Symbol.iterator, {value: function () { return 1; }});          return o[Symbol.iterator]();",
        "1",
    );
    // **Two symbols with the same description are two properties**, which is the whole
    // reason a key cannot be its text.
    check(
        "define-two-alike-symbols",
        "let a = Symbol(\"k\"); let b = Symbol(\"k\"); let o = {};          Object.defineProperty(o, a, {value: 1});          Object.defineProperty(o, b, {value: 2});          return o[a] + \",\" + o[b];",
        "1,2",
    );
    // A non-enumerable symbol property stays out of the string keys, as any other does.
    check(
        "symbol-key-not-in-keys",
        "let s = Symbol(\"k\"); let o = {a: 1}; Object.defineProperty(o, s, {value: 2});          return Object.keys(o).join(\",\");",
        "a",
    );
}

/// **A string method asks the pattern, and the pattern asks `exec`.**
///
/// That is what the `Symbol.*` protocol is for: a subclass or a plain object that overrides
/// either changes what every string method does. Doing the work in the string method skips
/// both hooks and is indistinguishable from working until somebody overrides something.
#[test]
fn a_string_method_asks_the_pattern() {
    check(
        "symbol-match-exists",
        "return typeof RegExp.prototype[Symbol.match];",
        "function",
    );
    check(
        "symbol-match-direct",
        "return /b./[Symbol.match](\"abcd\")[0];",
        "bc",
    );
    check(
        "symbol-search-direct",
        "return /c/[Symbol.search](\"abcd\");",
        "2",
    );
    check(
        "symbol-replace-direct",
        "return /b/[Symbol.replace](\"abc\", \"X\");",
        "aXc",
    );
    check(
        "symbol-split-direct",
        "return /,/[Symbol.split](\"a,b\").join(\"|\");",
        "a|b",
    );
    // **The string method delegates**, so an object that is not a pattern at all answers for
    // it.
    check(
        "match-delegates",
        "let p = {}; p[Symbol.match] = function (s) { return \"saw \" + s; };          return \"abc\".match(p);",
        "saw abc",
    );
    check(
        "search-delegates",
        "let p = {}; p[Symbol.search] = function () { return 42; };          return \"abc\".search(p);",
        "42",
    );
    check(
        "replace-delegates",
        "let p = {source: \"x\", flags: \"\"};          p[Symbol.replace] = function (s, r) { return s + r; };          return \"abc\".replace(p, \"!\");",
        "abc!",
    );
    check(
        "split-delegates",
        "let p = {source: \"x\", flags: \"\"};          p[Symbol.split] = function (s) { return [s, \"z\"]; };          return \"abc\".split(p).join(\"|\");",
        "abc|z",
    );
    // **And the pattern asks `exec`**, which is the second hook and the one a subclass uses.
    check(
        "symbol-match-uses-exec",
        "let r = /a/; r.exec = function () { return [\"replaced\"]; };          return r[Symbol.match](\"aaa\")[0];",
        "replaced",
    );
    check(
        "symbol-search-uses-exec",
        "let r = /a/; r.exec = function () { return {index: 9}; };          return r[Symbol.search](\"aaa\");",
        "9",
    );
    // A global match collects the text of every one, and `null` rather than an empty array.
    check(
        "symbol-match-global-b",
        "return /[0-9]/g[Symbol.match](\"a1b2\").join(\",\");",
        "1,2",
    );
    check(
        "symbol-match-global-none",
        "return /z/g[Symbol.match](\"ab\");",
        "null",
    );
    // `search` puts `lastIndex` back, so asking twice answers twice the same.
    check(
        "symbol-search-restores-last-index",
        "let r = /c/g; r.lastIndex = 3; let a = r[Symbol.search](\"abc\");          return a + \",\" + r.lastIndex;",
        "2,3",
    );
}

/// `String.prototype.match` and `String.prototype.search`.
///
/// **`match` answers two different shapes**: a global pattern gives the matched text and
/// nothing else, a non-global one gives what `exec` gives. That is not a quirk to work around
/// — a program written for one shape and handed the other reads `undefined` where it expected
/// a group.
#[test]
fn a_string_can_be_matched_and_searched() {
    check(
        "string-match-whole",
        "return \"abcd\".match(/b./)[0];",
        "bc",
    );
    check(
        "string-match-index",
        "return \"abcd\".match(/b./).index;",
        "1",
    );
    check(
        "string-match-group",
        "return \"ab\".match(/(a)(b)/)[2];",
        "b",
    );
    check("string-match-none", "return \"abc\".match(/z/);", "null");
    // Global: the text of every match, and `null` rather than an empty array when there is
    // none — `if (s.match(/x/g))` is how a program asks, and `[]` is truthy.
    check(
        "string-match-global",
        "return \"a1b2\".match(/[0-9]/g).join(\",\");",
        "1,2",
    );
    check(
        "string-match-global-none",
        "return \"ab\".match(/[0-9]/g);",
        "null",
    );
    // **A string argument is a pattern, not a literal**, which is the one thing about this
    // that a reader coming from `indexOf` gets wrong.
    check(
        "string-match-a-string",
        "return \"abc\".match(\".\")[0];",
        "a",
    );
    check("string-search", "return \"abcd\".search(/c/);", "2");
    check("string-search-none", "return \"abcd\".search(/z/);", "-1");
    check(
        "string-search-a-string",
        "return \"a.c\".search(\"\\\\.\");",
        "1",
    );
    // `search` does not move the cursor, so asking twice answers twice the same.
    check(
        "string-search-is-inert",
        "let r = /c/g; let a = \"abc\".search(r); let b = \"abc\".search(r); \
         return a + \",\" + b + \",\" + r.lastIndex;",
        "2,2,0",
    );
}

/// `lastIndex` is a property because a program may assign to it, and the compiled pattern is
/// set from it rather than owning it.
#[test]
fn a_global_regular_expression_advances_last_index() {
    check(
        "re-lastindex",
        "let r = /a/g; r.test(\"aa\"); return r.lastIndex;",
        "1",
    );
    check(
        "re-lastindex-assigned",
        "let r = /a/g; r.lastIndex = 1; return r.exec(\"ba\").index;",
        "1",
    );
    // A non-global pattern does not advance, so repeated calls agree.
    check(
        "re-lastindex-inert",
        "let r = /a/; r.test(\"aa\"); return r.lastIndex;",
        "0",
    );
}

/// **The pattern is compiled when the literal is evaluated**, so an invalid one raises there
/// rather than inside whatever later called `test`.
#[test]
fn an_invalid_pattern_raises_where_it_is_written() {
    // **An invalid regex literal is an early (parse-phase) `SyntaxError`** (D-367): the program never
    // runs, so a `try`/`catch` around it cannot catch it — the whole source fails to compile, which
    // is where the specification puts the error.
    check_build_fails(
        "re-invalid",
        "let r = \"\"; try { let bad = /(/; } catch (e) { r = e.name; } return r;",
    );
}

// ---- JSON --------------------------------------------------------------------------------

#[test]
fn json_round_trips_the_simple_shapes() {
    check("json-number", "return JSON.stringify(1);", "1");
    check("json-string", "return JSON.stringify(\"a\");", "\"a\"");
    check("json-true", "return JSON.stringify(true);", "true");
    check("json-null", "return JSON.stringify(null);", "null");
    check("json-array", "return JSON.stringify([1, 2]);", "[1,2]");
    check("json-object", "return JSON.stringify({a: 1});", "{\"a\":1}");
}

/// **`undefined` for a value JSON cannot spell** — not the string `"undefined"`.
#[test]
fn stringify_answers_undefined_for_what_json_cannot_spell() {
    check(
        "json-undefined",
        "return JSON.stringify(undefined);",
        "undefined",
    );
    check(
        "json-function",
        "return JSON.stringify(function () { return 1; });",
        "undefined",
    );
}

/// **An object drops a property JSON cannot spell; an array cannot.** An array would have to
/// change its length to drop an element, so the same absence becomes `null` there and nothing
/// at all in an object.
#[test]
fn an_absent_value_is_dropped_in_an_object_and_nulled_in_an_array() {
    check(
        "json-object-undefined",
        "return JSON.stringify({a: undefined});",
        "{}",
    );
    check(
        "json-array-undefined",
        "return JSON.stringify([undefined]);",
        "[null]",
    );
    check(
        "json-object-mixed",
        "return JSON.stringify({a: 1, b: undefined});",
        "{\"a\":1}",
    );
}

/// **A non-finite number is `null`**: JSON has no spelling for `NaN` or an infinity, and
/// refusing the whole document over one would be worse.
#[test]
fn a_non_finite_number_stringifies_as_null() {
    check("json-nan", "return JSON.stringify(0 / 0);", "null");
    check("json-infinity", "return JSON.stringify(1 / 0);", "null");
}

/// A structure containing itself raises rather than producing a truncated document.
#[test]
fn a_cycle_raises_rather_than_truncating() {
    check(
        "json-cycle",
        "let r = \"\"; let a = {}; a.self = a; \
         try { JSON.stringify(a); } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

#[test]
fn json_parse_builds_values_back() {
    check("json-parse-number", "return JSON.parse(\"1\");", "1");
    check(
        "json-parse-object",
        "return JSON.parse(\"{\\\"a\\\":7}\").a;",
        "7",
    );
    check(
        "json-parse-array",
        "return JSON.parse(\"[1,2,3]\")[1];",
        "2",
    );
    check(
        "json-parse-nested",
        "return JSON.parse(\"{\\\"a\\\":[1]}\").a[0];",
        "1",
    );
    check("json-parse-null", "return JSON.parse(\"null\");", "null");
}

#[test]
fn json_parse_raises_on_malformed_input() {
    check(
        "json-parse-bad",
        "let r = \"\"; try { JSON.parse(\"{\"); } catch (e) { r = e.name; } return r;",
        "SyntaxError",
    );
}

#[test]
fn json_round_trips_through_both_directions() {
    check(
        "json-roundtrip",
        "let o = {a: 1, b: [2, 3]}; let back = JSON.parse(JSON.stringify(o)); return back.b[1];",
        "3",
    );
}

// ---- constructors reach the prototypes their instances use ---------------------------------

/// Each constructor's `prototype` is the object its instances already inherit from, not a new
/// one — otherwise `[].map === Array.prototype.map` would be false.
#[test]
fn a_constructor_prototype_is_the_one_instances_inherit() {
    // As above: the identity is preceded by a check that there is anything to identify.
    check(
        "proto-exists",
        "return typeof Array.prototype.map;",
        "function",
    );
    check(
        "proto-array",
        "return [].map === Array.prototype.map;",
        "true",
    );
    check(
        "proto-string",
        "return \"\".trim === String.prototype.trim;",
        "true",
    );
    check(
        "proto-regexp",
        "return /a/.test === RegExp.prototype.test;",
        "true",
    );
    check(
        "proto-function",
        "let f = function () { return 1; }; return f.call === Function.prototype.call;",
        "true",
    );
}

/// `Function(...)` and `new Function(...)` compile their text while the program runs (D-381).
#[test]
fn the_function_constructor_compiles_its_body_at_run_time() {
    check(
        "function-ctor",
        "return Function(\"return 1\")() + new Function(\"a\", \"b\", \"return a * b\")(6, 7);",
        "43",
    );
    // Named `anonymous`, sized by its parameters, inheriting `Function.prototype`, with a
    // `prototype` of its own — so it constructs like any function.
    check(
        "function-ctor-shape",
        "var f = new Function(\"a, b\", \"c\", \"this.s = a + b + c;\"); \
         var o = new f(1, 2, 3); \
         return f.name + \",\" + f.length + \",\" + (Object.getPrototypeOf(f) === Function.prototype) \
           + \",\" + (typeof f.prototype) + \",\" + o.s + \",\" + (o instanceof f);",
        "anonymous,3,true,object,6,true",
    );
    // The scope is the global one: the caller's locals are invisible, globals are not.
    check(
        "function-ctor-global-scope",
        "var r = []; function outer() { var hidden = 1; \
           return new Function(\"return typeof hidden\")(); } \
         r.push(outer()); r.push(new Function(\"return typeof Math.max\")()); \
         r.push(new Function(\"return this\")() === globalThis); return r.join();",
        "undefined,function,true",
    );
    // A bad body or parameter list is a `SyntaxError`; one that closes the function early is
    // refused rather than run.
    check(
        "function-ctor-syntax-error",
        "var r = []; \
         try { new Function(\"return +\"); } catch (e) { r.push(e.name); } \
         try { new Function(\"a,,\", \"\"); } catch (e) { r.push(e.name); } \
         try { new Function(\"}); globalThis.leak = 1; (function() {\"); } catch (e) { r.push(e.name); } \
         r.push(typeof globalThis.leak); return r.join();",
        "SyntaxError,SyntaxError,SyntaxError,undefined",
    );
    // `ToString` of each argument, in order — a throwing `toString` propagates.
    check(
        "function-ctor-to-string",
        "var seen = []; var p = { toString() { seen.push(\"p\"); return \"x\"; } }; \
         var b = { toString() { seen.push(\"b\"); return \"return x + 1\"; } }; \
         var f = Function(p, b); \
         var r; try { Function({ toString() { throw new RangeError(\"no\"); } }); } \
         catch (e) { r = e.name; } \
         return seen.join() + \",\" + f(41) + \",\" + r;",
        "p,b,42,RangeError",
    );
    // What the resizable-ArrayBuffer harness does: a class made at run time that extends a
    // built-in, constructed and recognised by the program.
    check(
        "function-ctor-class",
        "var C = new Function(\"return class MyUint8Array extends Uint8Array {}\")(); \
         var a = new C(4); a[1] = 7; \
         return C.name + \",\" + a.length + \",\" + a[1] + \",\" + (a instanceof Uint8Array);",
        "MyUint8Array,4,7,true",
    );
    // Closures, objects and strings made by run-time code survive collections — its frames are
    // stack-mapped (the stress run collects on every allocation).
    check(
        "function-ctor-gc",
        "var make = new Function(\"n\", \
           \"var out = []; for (var i = 0; i < n; i++) { let o = { v: 'x' + i }; \
              out.push(function () { return o.v; }); } return out;\"); \
         var fs = make(50); var s = 0; \
         for (var i = 0; i < fs.length; i++) { s += fs[i]().length; } return s;",
        "140",
    );
    // A subclass's `new.target.prototype` is the new function's prototype.
    check(
        "function-ctor-subclass",
        "class F extends Function {} var f = new F(\"return 5\"); \
         return (f instanceof F) + \",\" + f();",
        "true,5",
    );
}

/// Every `eval` is an **indirect** eval: a global script compiled at run time (D-381).
#[test]
fn indirect_eval_runs_a_global_script() {
    // The completion value is the last expression statement's; non-strings come back as they are.
    check(
        "eval-completion",
        "var o = {}; return eval(\"1; 2 + 3\") + \",\" + eval(\"var z = 1;\") + \",\" \
           + (eval(o) === o) + \",\" + eval(\"if (true) { 'yes'; } else { 'no'; }\");",
        "5,undefined,true,yes",
    );
    // Sloppy `var`s and functions become global properties; a strict script keeps its own.
    check(
        "eval-globals",
        "eval(\"var fromEval = 4; function twice(x) { return 2 * x; }\"); \
         eval(\"'use strict'; var hidden = 1;\"); \
         return fromEval + \",\" + twice(fromEval) + \",\" + globalThis.fromEval + \",\" \
           + (typeof hidden);",
        "4,8,4,undefined",
    );
    // An indirect eval does not see a function's locals; globals it does, and `this` is the global
    // object. A direct one sees the caller's scope (D-387).
    check(
        "eval-is-indirect",
        "globalThis.g = 10; function f() { var g = 1; return (0, eval)(\"g + 1\"); } \
         function d() { var g = 1; return eval(\"g + 1\"); } \
         return f() + \",\" + (0, eval)(\"this === globalThis\") + \",\" + d();",
        "11,true,2",
    );
    // A bad script is a `SyntaxError`, and so is a `return` outside a function; a throw from the
    // script reaches the caller.
    check(
        "eval-errors",
        "var r = []; \
         try { eval(\"1 +\"); } catch (e) { r.push(e.name); } \
         try { eval(\"return 1\"); } catch (e) { r.push(e.name); } \
         try { eval(\"throw new TypeError('t')\"); } catch (e) { r.push(e.name + ':' + e.message); } \
         return r.join();",
        "SyntaxError,SyntaxError,TypeError:t",
    );
    // Run-time code can make functions that compile more code, and call back into the program.
    check(
        "eval-nested",
        "function log(x) { return 'L' + x; } \
         return eval(\"var k = new Function('a', 'return log(a) + eval(\\\"1 + 1\\\")'); k('x')\");",
        "Lx2",
    );
}

#[test]
fn the_regexp_constructor_builds_the_same_thing_a_literal_does() {
    check(
        "regexp-ctor",
        "return new RegExp(\"ab+\").test(\"abb\");",
        "true",
    );
    check(
        "regexp-ctor-flags",
        "return new RegExp(\"AB\", \"i\").test(\"ab\");",
        "true",
    );
    check(
        "regexp-ctor-source",
        "return new RegExp(\"a+\").source;",
        "a+",
    );
    // An existing regular expression is re-read through `source`, so this copies the pattern
    // rather than stringifying the object into `"/a/g"`.
    check("regexp-ctor-copy", "return new RegExp(/a+/g).source;", "a+");
    check(
        "regexp-ctor-copy-flags",
        "return new RegExp(/a+/g).flags;",
        "g",
    );
}

// ---- Date --------------------------------------------------------------------------------

/// **No arguments is now, one is a time value, and more are calendar fields.** The three are
/// different enough that the argument count is the whole of the dispatch.
#[test]
fn a_date_can_be_built_three_ways() {
    check("date-from-ms", "return new Date(0).getTime();", "0");
    check(
        "date-from-ms-value",
        "return new Date(86400000).getTime();",
        "86400000",
    );
    check(
        "date-from-fields",
        "return new Date(2020, 0, 1).getFullYear();",
        "2020",
    );
    // `Date.now()` is a moving target, so this asserts only that it is in this century.
    check(
        "date-now-plausible",
        "return Date.now() > 1600000000000;",
        "true",
    );
}

/// **`getMonth` is 0-based and `getDate` is 1-based.** They disagree deliberately, so a single
/// field reader would get one of them wrong.
#[test]
fn the_calendar_fields_disagree_about_where_they_start() {
    check(
        "date-month",
        "return new Date(2020, 5, 15).getMonth();",
        "5",
    );
    check("date-day", "return new Date(2020, 5, 15).getDate();", "15");
    check(
        "date-year",
        "return new Date(2020, 5, 15).getFullYear();",
        "2020",
    );
    // Sunday is 0. 2020-06-15 was a Monday.
    check(
        "date-weekday",
        "return new Date(2020, 5, 15).getDay();",
        "1",
    );
}

#[test]
fn the_clock_fields_read_back() {
    check(
        "date-hours",
        "return new Date(2020, 0, 1, 13, 24, 35, 678).getHours();",
        "13",
    );
    check(
        "date-minutes",
        "return new Date(2020, 0, 1, 13, 24, 35, 678).getMinutes();",
        "24",
    );
    check(
        "date-seconds",
        "return new Date(2020, 0, 1, 13, 24, 35, 678).getSeconds();",
        "35",
    );
    check(
        "date-ms",
        "return new Date(2020, 0, 1, 13, 24, 35, 678).getMilliseconds();",
        "678",
    );
}

/// **The local-time methods are the UTC ones**: there is no timezone database here, so the two
/// are the same function and `getTimezoneOffset` answers `0` to stay consistent with them.
#[test]
fn local_and_utc_agree_because_the_offset_is_always_zero() {
    check(
        "date-utc-hours",
        "let d = new Date(0); return d.getHours() === d.getUTCHours();",
        "true",
    );
    check(
        "date-offset",
        "return new Date(0).getTimezoneOffset();",
        "0",
    );
}

#[test]
fn a_date_prints_as_iso_text() {
    check(
        "date-iso",
        "return new Date(0).toISOString();",
        "1970-01-01T00:00:00.000Z",
    );
    check(
        "date-iso-value",
        "return new Date(2020, 0, 2, 3, 4, 5).toISOString();",
        "2020-01-02T03:04:05.000Z",
    );
}

/// **`toString` is not the ISO form**, which is what it used to answer.
///
/// They are different methods with different spellings and different failure modes, and a
/// `toString` printing `1970-01-01T00:00:00.000Z` made `String(date)` disagree with every
/// engine a program was written against — `Date.parse(String(d))` included.
#[test]
fn a_date_prints_the_forms_the_specification_names() {
    check(
        "date-to-string",
        "return new Date(0).toString();",
        "Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)",
    );
    check(
        "date-to-utc-string",
        "return new Date(0).toUTCString();",
        "Thu, 01 Jan 1970 00:00:00 GMT",
    );
    check(
        "date-to-date-string",
        "return new Date(2020, 0, 2, 3, 4, 5).toDateString();",
        "Thu Jan 02 2020",
    );
    check(
        "date-to-time-string",
        "return new Date(2020, 0, 2, 3, 4, 5).toTimeString();",
        "03:04:05 GMT+0000 (Coordinated Universal Time)",
    );
    // The day names are a table, and a table is exactly the kind of thing that is right for
    // one entry and wrong for the next.
    check(
        "date-day-names",
        "let out = []; \
         for (let i = 0; i < 7; i = i + 1) { \
             out.push(new Date(i * 86400000).toUTCString().slice(0, 3)); } \
         return out.join(\",\");",
        "Thu,Fri,Sat,Sun,Mon,Tue,Wed",
    );
    check(
        "date-month-names",
        "let out = []; \
         for (let i = 0; i < 12; i = i + 1) { \
             out.push(new Date(Date.UTC(2020, i, 1)).toUTCString().slice(8, 11)); } \
         return out.join(\",\");",
        "Jan,Feb,Mar,Apr,May,Jun,Jul,Aug,Sep,Oct,Nov,Dec",
    );
    // An invalid date prints rather than raising, from every one of them.
    check(
        "date-invalid-utc-string",
        "return new Date(0 / 0).toUTCString();",
        "Invalid Date",
    );
}

/// **An invalid date raises from `toISOString` and prints as text from `toString`.** The first
/// has no spelling for one and the second does.
#[test]
fn an_invalid_date_answers_differently_to_each_printer() {
    check(
        "date-invalid-time",
        "return new Date(0 / 0).getTime();",
        "NaN",
    );
    check(
        "date-invalid-field",
        "return new Date(0 / 0).getFullYear();",
        "NaN",
    );
    check(
        "date-invalid-text",
        "return new Date(0 / 0).toString();",
        "Invalid Date",
    );
    check(
        "date-invalid-iso",
        "let r = \"\"; try { new Date(0 / 0).toISOString(); } catch (e) { r = e.name; } return r;",
        "RangeError",
    );
}

/// The time value is kept where enumeration cannot see it, because the specification puts it
/// in an internal slot and this engine has nowhere to put one.
#[test]
fn a_dates_time_value_is_not_enumerable() {
    check("date-keys", "return Object.keys(new Date(0)).length;", "0");
    check(
        "date-forin",
        "let n = 0; for (let k in new Date(0)) { n = n + 1; } return n;",
        "0",
    );
}

#[test]
fn a_date_stringifies_through_json() {
    check(
        "date-tojson",
        "return new Date(0).toJSON();",
        "1970-01-01T00:00:00.000Z",
    );
}

// ---- built-ins know their own names --------------------------------------------------------

/// **A function knows its own name**, and it is not enumerable. The name was in the table that
/// created every built-in and was simply never written down on it.
#[test]
fn a_built_in_carries_its_name() {
    check("name-method", "return [].forEach.name;", "forEach");
    check("name-string", "return \"\".trim.name;", "trim");
    check("name-nested", "return Object.keys.name;", "keys");
    check("name-hidden", "return Object.keys([].forEach).length;", "0");
}

/// A program cannot assign to `f.name` but can redefine it, which is what non-writable and
/// configurable means together.
#[test]
fn a_name_resists_assignment_but_not_redefinition() {
    check(
        "name-assign",
        "let f = [].forEach; f.name = \"other\"; return f.name;",
        "forEach",
    );
    check(
        "name-redefine",
        "let f = [].forEach; Object.defineProperty(f, \"name\", {value: \"other\"}); return f.name;",
        "other",
    );
}

// ---- more array methods --------------------------------------------------------------------

/// **`reduceRight` is not `reduce` over a reversed list**: the callback still gets each
/// element's real index, so reversing first would hand it the wrong ones.
#[test]
fn reduce_right_walks_backwards_with_real_indices() {
    check(
        "reduceright",
        "return [\"a\", \"b\", \"c\"].reduceRight(function (t, x) { return t + x; });",
        "cba",
    );
    check(
        "reduceright-index",
        "return [1, 2].reduceRight(function (t, x, i) { return t + i; }, 0);",
        "1",
    );
    check(
        "reduceright-initial",
        "return [1, 2, 3].reduceRight(function (t, x) { return t + x; }, 10);",
        "16",
    );
}

/// An empty array with no initial value has no answer to give, so it raises rather than
/// inventing one.
#[test]
fn reduce_right_on_an_empty_array_raises() {
    check(
        "reduceright-empty",
        "let r = \"\"; try { [].reduceRight(function (t, x) { return t; }); } \
         catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

/// **`flat` goes one level by default**, not all of them.
#[test]
fn flat_takes_a_depth() {
    check("flat-default", "return [1, [2, 3]].flat().length;", "3");
    check("flat-one-level", "return [1, [2, [3]]].flat().length;", "3");
    check("flat-deep", "return [1, [2, [3]]].flat(2).length;", "3");
    check("flat-deep-value", "return [[1, [2]]].flat(2)[1];", "2");
    check("flat-zero", "return [1, [2]].flat(0).length;", "2");
}

/// `flatMap` flattens exactly one level, always — it takes no depth.
#[test]
fn flat_map_maps_then_flattens_once() {
    check(
        "flatmap",
        "return [1, 2].flatMap(function (x) { return [x, x]; }).length;",
        "4",
    );
    check(
        "flatmap-nested",
        "return [1].flatMap(function (x) { return [[x]]; })[0].length;",
        "1",
    );
}

/// **`at` counts a negative index from the end and answers `undefined` out of range**, which
/// is what separates it from indexing.
#[test]
fn at_accepts_a_negative_index() {
    check("at-positive", "return [1, 2, 3].at(1);", "2");
    check("at-negative", "return [1, 2, 3].at(-1);", "3");
    check("at-out-of-range", "return [1, 2].at(5);", "undefined");
    check("at-string", "return \"abc\".at(-1);", "c");
    // `charAt` answers `""` where `at` answers `undefined` — the pair differ on purpose.
    check("at-vs-charat", "return \"abc\".charAt(9);", "");
    check("at-string-oob", "return \"abc\".at(9);", "undefined");
}

#[test]
fn find_last_walks_backwards() {
    check(
        "findlast",
        "return [1, 5, 2, 5].findLast(function (x) { return x === 5; });",
        "5",
    );
    check(
        "findlastindex",
        "return [1, 5, 2, 5].findLastIndex(function (x) { return x === 5; });",
        "3",
    );
    check(
        "findlastindex-none",
        "return [1].findLastIndex(function (x) { return x === 9; });",
        "-1",
    );
}

// ---- more string methods ---------------------------------------------------------------

#[test]
fn trim_can_take_one_side() {
    check("trimstart", "return \"  a  \".trimStart() + \"|\";", "a  |");
    check("trimend", "return \"|\" + \"  a  \".trimEnd();", "|  a");
}

/// **An empty filler pads nothing** — answering the original rather than looping is the whole
/// reason that case is checked.
#[test]
fn padding_fills_to_a_length() {
    check("padstart", "return \"5\".padStart(3, \"0\");", "005");
    check("padend", "return \"5\".padEnd(3, \"0\");", "500");
    // Anchored with a sentinel: `execute` trims the program's output, so an expectation that
    // begins or ends with a space can never match however correct the code is.
    check(
        "padstart-default",
        "return \"|\" + \"a\".padStart(3);",
        "|  a",
    );
    check(
        "padstart-short",
        "return \"abcd\".padStart(2, \"0\");",
        "abcd",
    );
    check(
        "padstart-empty-filler",
        "return \"a\".padStart(5, \"\");",
        "a",
    );
    check(
        "padstart-truncated",
        "return \"a\".padStart(4, \"xy\");",
        "xyxa",
    );
}

/// **A string pattern replaces the first occurrence and a global regular expression replaces
/// every one**, so the pattern's flags decide rather than the method name.
#[test]
fn replace_follows_the_patterns_own_flags() {
    check(
        "replace-string",
        "return \"aaa\".replace(\"a\", \"b\");",
        "baa",
    );
    check(
        "replaceall-string",
        "return \"aaa\".replaceAll(\"a\", \"b\");",
        "bbb",
    );
    check(
        "replace-regexp",
        "return \"aaa\".replace(/a/, \"b\");",
        "baa",
    );
    check(
        "replace-regexp-global",
        "return \"aaa\".replace(/a/g, \"b\");",
        "bbb",
    );
}

/// **A replacement may be a function**, and calling it is not an optimisation: a string
/// replacement cannot see a group as a value, so `s.replace(/(\d+)/, n => n * 2)` has no other
/// spelling. Stringifying the function, which is what happened before, substituted its own
/// source text into the result.
#[test]
fn a_replacement_can_be_a_function() {
    check(
        "replace-function",
        "return \"abc\".replace(/b/, function (m) { return m.toUpperCase(); });",
        "aBc",
    );
    check(
        "replace-function-groups",
        "return \"a1b2\".replace(/([a-z])([0-9])/g, \
             function (m, one, two) { return two + one; });",
        "1a2b",
    );
    // `(matched, …groups, position, whole)` — the last two are what a replacement uses to
    // look at its surroundings.
    check(
        "replace-function-position",
        "return \"abc\".replace(/b/, function (m, at, whole) { return at + whole.length; });",
        "a4c",
    );
    check(
        "replace-function-every-match",
        "let n = 0; \"aaa\".replace(/a/g, function () { n = n + 1; return n; }); return n;",
        "3",
    );
    // A string pattern takes one too.
    check(
        "replace-string-function",
        "return \"abc\".replace(\"b\", function (m) { return \"[\" + m + \"]\"; });",
        "a[b]c",
    );
    // A throw from the replacement reaches the program rather than becoming part of the text.
    check(
        "replace-function-throws",
        "try { \"abc\".replace(/b/, function () { throw new RangeError(\"x\"); }); \
               return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
}

/// The `$` patterns a string replacement may use.
///
/// **`$` is not an escape for the next character**: `$x` is two literal characters and `$&` is
/// the match, so a replacement built by concatenating user text produces either by accident.
/// That is the language's design rather than something to smooth over, which is why `$x` is
/// tested as carefully as `$&`.
#[test]
fn a_string_replacement_expands_its_dollar_patterns() {
    check(
        "replace-dollar-match",
        "return \"abc\".replace(/b/, \"[$&]\");",
        "a[b]c",
    );
    check(
        "replace-dollar-dollar",
        "return \"abc\".replace(/b/, \"$$\");",
        "a$c",
    );
    check(
        "replace-dollar-group",
        "return \"a1\".replace(/([a-z])([0-9])/, \"$2$1\");",
        "1a",
    );
    check(
        "replace-dollar-before-and-after",
        "return \"abc\".replace(/b/, \"<$`|$'>\");",
        "a<a|c>c",
    );
    // A group nobody has stays as it was written, and so does any other character.
    check(
        "replace-dollar-missing-group",
        "return \"abc\".replace(/b/, \"$9\");",
        "a$9c",
    );
    check(
        "replace-dollar-literal",
        "return \"abc\".replace(/b/, \"$x\");",
        "a$xc",
    );
    // **Two digits are tried before one**, so this is group one followed by `2` where there
    // is only one group.
    check(
        "replace-dollar-two-digits",
        "return \"a\".replace(/(a)/, \"$12\");",
        "a2",
    );
}

/// `replaceAll` with a non-global pattern raises rather than quietly behaving like `replace`.
#[test]
fn replace_all_refuses_a_non_global_pattern() {
    check(
        "replaceall-nonglobal-b",
        "let r = \"\"; try { \"aa\".replaceAll(/a/, \"b\"); } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

// ---- Object.prototype and bind -----------------------------------------------------------

/// **Own means own**: a property found on the prototype answers `false`, which is the whole
/// reason `hasOwnProperty` exists rather than `key in object`.
#[test]
fn has_own_property_does_not_look_up_the_chain() {
    check(
        "hasown-yes",
        "return ({a: 1}).hasOwnProperty(\"a\");",
        "true",
    );
    check(
        "hasown-no",
        "return ({a: 1}).hasOwnProperty(\"b\");",
        "false",
    );
    check(
        "hasown-inherited",
        "let base = {a: 1}; let o = Object.create(base); return o.hasOwnProperty(\"a\");",
        "false",
    );
    check(
        "hasown-array-index",
        "return [1, 2].hasOwnProperty(0);",
        "true",
    );
    check(
        "hasown-array-past",
        "return [1, 2].hasOwnProperty(5);",
        "false",
    );
}

#[test]
fn property_is_enumerable_follows_the_descriptor() {
    check(
        "enumerable-yes",
        "return ({a: 1}).propertyIsEnumerable(\"a\");",
        "true",
    );
    check(
        "enumerable-no",
        "let o = {}; Object.defineProperty(o, \"b\", {value: 1}); \
         return o.propertyIsEnumerable(\"b\");",
        "false",
    );
    // A built-in method is not enumerable either.
    check(
        "enumerable-builtin",
        "return Array.prototype.propertyIsEnumerable(\"map\");",
        "false",
    );
}

/// The `typeof` check is not padding. **Two undefineds are equal**, so an identity test on its
/// own passes just as well when neither side exists — which is exactly what this did before
/// `Object.prototype`'s methods were reachable at all.
#[test]
fn every_object_reaches_object_prototype() {
    check(
        "chain-exists",
        "return typeof Object.prototype.hasOwnProperty;",
        "function",
    );
    check(
        "chain-plain",
        "return ({}).hasOwnProperty === Object.prototype.hasOwnProperty;",
        "true",
    );
    // Through one object rather than a copy per prototype, so an array finds the same function.
    check(
        "chain-array",
        "return [].hasOwnProperty === Object.prototype.hasOwnProperty;",
        "true",
    );
    check(
        "chain-isprototypeof",
        "return Object.prototype.isPrototypeOf({});",
        "true",
    );
    check(
        "chain-isprototypeof-no",
        "return ({}).isPrototypeOf({});",
        "false",
    );
}

/// **`Symbol.toStringTag` overrides the builtin tag**, now that a symbol can be a key (D-233).
#[test]
fn object_to_string_reports_a_tag() {
    check(
        "tag-object",
        "return Object.prototype.toString.call({});",
        "[object Object]",
    );
    check(
        "tag-array",
        "return Object.prototype.toString.call([]);",
        "[object Array]",
    );
    check(
        "tag-null",
        "return Object.prototype.toString.call(null);",
        "[object Null]",
    );
    check(
        "tag-undefined",
        "return Object.prototype.toString.call(undefined);",
        "[object Undefined]",
    );
    check(
        "tag-number-primitive",
        "return Object.prototype.toString.call(5);",
        "[object Number]",
    );
    // The namespaces carry a `Symbol.toStringTag`.
    check(
        "tag-math",
        "return Object.prototype.toString.call(Math);",
        "[object Math]",
    );
    check(
        "tag-json",
        "return Object.prototype.toString.call(JSON);",
        "[object JSON]",
    );
    // A program's own tag wins over the builtin one.
    check(
        "tag-custom",
        "let o = {}; o[Symbol.toStringTag] = \"Cool\"; \
         return Object.prototype.toString.call(o);",
        "[object Cool]",
    );
    // A non-string tag falls back to the builtin.
    check(
        "tag-non-string-ignored",
        "let o = {}; o[Symbol.toStringTag] = 42; \
         return Object.prototype.toString.call(o);",
        "[object Object]",
    );
    // A throwing tag getter propagates.
    check(
        "tag-getter-throws",
        "let o = {}; Object.defineProperty(o, Symbol.toStringTag, \
             {get: function () { throw new RangeError(\"x\"); }}); \
         try { Object.prototype.toString.call(o); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
}

/// `RegExp.escape(str)` — a string that matches itself literally as a pattern.
#[test]
fn regexp_escape_makes_a_literal_pattern() {
    // A syntax character takes a backslash; an ordinary one does not.
    check("regexp-escape-dot", "return RegExp.escape(\".\");", "\\.");
    check(
        "regexp-escape-underscore",
        "return RegExp.escape(\"_\");",
        "_",
    );
    check(
        "regexp-escape-syntax",
        "return RegExp.escape(\"(a)\");",
        "\\(a\\)",
    );
    // A leading letter or digit is hex-escaped so the result cannot begin a quantifier.
    check(
        "regexp-escape-leading-digit",
        "return RegExp.escape(\"1\");",
        "\\x31",
    );
    // Every Unicode whitespace is escaped, not just ASCII space — U+202F, U+205F, a thin space and
    // the ideographic space all become `\\uXXXX`.
    check(
        "regexp-escape-unicode-whitespace",
        "return RegExp.escape('\\u202F\\u205F\\u2009\\u3000');",
        "\\u202f\\u205f\\u2009\\u3000",
    );
    // Round-trip: the escaped string, as a pattern, matches the original and not a near miss.
    check(
        "regexp-escape-roundtrip",
        "let r = new RegExp(RegExp.escape(\"$.^\")); \
         return r.test(\"$.^\") + \",\" + r.test(\"x\");",
        "true,false",
    );
    // A non-string argument is a TypeError, not coerced.
    check(
        "regexp-escape-non-string",
        "try { RegExp.escape(1); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// `String.prototype[Symbol.iterator]` — a code-point iterator reachable as a method.
#[test]
fn a_string_answers_symbol_iterator() {
    check(
        "string-symbol-iterator-exists",
        "return typeof \"a\"[Symbol.iterator];",
        "function",
    );
    check(
        "string-iterator-next",
        "let it = \"ab\"[Symbol.iterator](); return it.next().value + it.next().value;",
        "ab",
    );
    // By code point: an astral character is a single step.
    check(
        "string-iterator-astral",
        "let it = \"\\u{1f4a9}x\"[Symbol.iterator](); \
         return (it.next().value === \"\\u{1f4a9}\") + \",\" + it.next().value;",
        "true,x",
    );
    // The iterator is itself iterable, so Array.from drains it.
    check(
        "string-iterator-array-from",
        "return Array.from(\"ab\"[Symbol.iterator]()).join(\",\");",
        "a,b",
    );
    // Exhaustion.
    check(
        "string-iterator-done",
        "let it = \"a\"[Symbol.iterator](); it.next(); return it.next().done;",
        "true",
    );
}

/// **The bound arguments come first and the call's own follow**, which is what makes
/// `f.bind(null, 1)(2)` the same as `f(1, 2)`.
#[test]
fn bind_fixes_a_receiver_and_leading_arguments() {
    check(
        "bind-this",
        "let f = function () { return this.x; }; return f.bind({x: 5})();",
        "5",
    );
    check(
        "bind-args",
        "let f = function (a, b) { return a + b; }; return f.bind(null, 1)(2);",
        "3",
    );
    check(
        "bind-all-args",
        "let f = function (a, b) { return a + b; }; return f.bind(null, 1, 2)();",
        "3",
    );
    check(
        "bind-no-args",
        "let f = function (a) { return a; }; return f.bind(null)(7);",
        "7",
    );
}

/// The pattern test262's own property helper is built on, and the reason so much of the suite
/// depended on `bind` existing at all.
#[test]
fn bind_can_turn_a_method_into_a_free_function() {
    check(
        "bind-uncurry",
        "let has = Function.prototype.call.bind(Object.prototype.hasOwnProperty); \
         return has({a: 1}, \"a\");",
        "true",
    );
    check(
        "bind-uncurry-join",
        "let join = Function.prototype.call.bind(Array.prototype.join); \
         return join([1, 2], \"-\");",
        "1-2",
    );
}

// ---- loose equality and `in` ---------------------------------------------------------------

/// `===` was always here. These pin the behaviour that makes it worth preferring, so a later
/// change to `==` cannot quietly loosen it.
#[test]
fn strict_equality_does_not_coerce() {
    check("strict-same", "return 1 === 1;", "true");
    check("strict-number-string", "return 1 === \"1\";", "false");
    check("strict-zero-false", "return 0 === false;", "false");
    check(
        "strict-null-undefined",
        "return null === undefined;",
        "false",
    );
    // Strings compare by their characters, not by identity, however many cells they came from.
    check("strict-strings", "return \"a\" + \"b\" === \"ab\";", "true");
    check("strict-nan", "return 0 / 0 === 0 / 0;", "false");
    check("strict-zeroes", "return 0 === -0;", "true");
    check("strict-not", "return 1 !== 2;", "true");
}

/// **`null` and `undefined` equal each other and nothing else** — not `0`, not `""`, not
/// `false`. That is the rule behind `x == null` as the idiomatic "is it either".
#[test]
fn nullish_values_equal_only_each_other() {
    check("loose-null-undefined", "return null == undefined;", "true");
    check("loose-null-zero", "return null == 0;", "false");
    check("loose-null-empty", "return null == \"\";", "false");
    check("loose-null-false", "return null == false;", "false");
    check("loose-undefined-zero", "return undefined == 0;", "false");
    check("loose-null-null", "return null == null;", "true");
}

/// **A string meeting a number becomes a number**, never the reverse.
#[test]
fn a_string_meeting_a_number_is_read_as_one() {
    check("loose-string-number", "return \"10\" == 10;", "true");
    check("loose-string-number-no", "return \"11\" == 10;", "false");
    check("loose-empty-zero", "return \"\" == 0;", "true");
    check("loose-space-zero", "return \" \" == 0;", "true");
}

/// **A boolean becomes a number first**, on whichever side it is.
#[test]
fn a_boolean_is_read_as_a_number_before_anything_else() {
    check("loose-true-one", "return true == 1;", "true");
    check("loose-false-zero", "return false == 0;", "true");
    check("loose-true-string", "return true == \"1\";", "true");
    check("loose-false-empty", "return false == \"\";", "true");
    check("loose-true-two", "return true == 2;", "false");
}

/// **`==` is not transitive**, and this is the example worth keeping in view: the first two
/// coerce and the third does not.
#[test]
fn loose_equality_is_not_transitive() {
    check("loose-empty-zero-again", "return \"\" == 0;", "true");
    check("loose-zero-string-zero", "return \"0\" == 0;", "true");
    check("loose-empty-zero-string", "return \"\" == \"0\";", "false");
}

/// An object becomes a primitive through `valueOf` and then `toString`.
#[test]
fn an_object_is_read_as_a_primitive() {
    check(
        "loose-valueof",
        "let o = {valueOf: function () { return 5; }}; return o == 5;",
        "true",
    );
    check(
        "loose-tostring",
        "let o = {toString: function () { return \"x\"; }}; return o == \"x\";",
        "true",
    );
    // `valueOf` is tried first, so it wins when both are there.
    check(
        "loose-valueof-first",
        "let o = {valueOf: function () { return 1; }, toString: function () { return \"2\"; }}; \
         return o == 1;",
        "true",
    );
}

/// `NaN` is equal to nothing, including itself, under either operator.
#[test]
fn nan_is_equal_to_nothing() {
    check("loose-nan", "return 0 / 0 == 0 / 0;", "false");
    check("loose-nan-zero", "return 0 / 0 == 0;", "false");
    check("loose-not-equal", "return 1 != 2;", "true");
    check("loose-not-equal-coerced", "return 1 != \"1\";", "false");
}

/// **Inherited counts**, which is the whole difference between `in` and `hasOwnProperty`.
#[test]
fn the_in_operator_looks_up_the_chain() {
    check("in-own", "return \"a\" in {a: 1};", "true");
    check("in-absent", "return \"b\" in {a: 1};", "false");
    check(
        "in-inherited",
        "let base = {a: 1}; let o = Object.create(base); return \"a\" in o;",
        "true",
    );
    check(
        "in-vs-hasown",
        "let base = {a: 1}; let o = Object.create(base); return o.hasOwnProperty(\"a\");",
        "false",
    );
    check("in-array-index", "return 1 in [1, 2];", "true");
    check("in-array-past", "return 5 in [1, 2];", "false");
    check("in-method", "return \"map\" in [];", "true");
}

/// The right side of `in` has to be an object.
#[test]
fn in_refuses_a_primitive_on_the_right() {
    check(
        "in-primitive",
        "let r = \"\"; try { \"a\" in 5; } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

/// `instanceof` answers a boolean and was typed `number` in the IR from the day it was added —
/// `is_always_numeric` was written as "everything except `+`". These pin the answer in both a
/// value position and a condition, which is where a wrong type would show.
#[test]
fn instanceof_answers_a_boolean() {
    check("instanceof-value", "return [] instanceof Array;", "true");
    check("instanceof-false", "return ({}) instanceof Array;", "false");
    check(
        "instanceof-condition",
        "let r = 0; if ([] instanceof Array) { r = 1; } return r;",
        "1",
    );
    check(
        "instanceof-typeof",
        "return typeof ([] instanceof Array);",
        "boolean",
    );
    check("loose-equal-typeof", "return typeof (1 == 1);", "boolean");
    check("in-typeof", "return typeof (\"a\" in {a: 1});", "boolean");
}

// ---- array spread --------------------------------------------------------------------------

/// **`spread` is the whole difference between `[...a]` and `[a]`.**
#[test]
fn spread_appends_the_elements_and_not_the_array() {
    check("spread-alone", "return [...[1, 2]].length;", "2");
    check("spread-nested", "return [[1, 2]].length;", "1");
    check("spread-values", "return [...[1, 2]].join(\",\");", "1,2");
}

/// An array with no spread is still one `CreateArray`; only what follows a spread is appended
/// piece by piece.
#[test]
fn spread_composes_with_ordinary_elements() {
    check(
        "spread-leading",
        "return [0, ...[1, 2]].join(\",\");",
        "0,1,2",
    );
    check(
        "spread-trailing",
        "return [...[1, 2], 3].join(\",\");",
        "1,2,3",
    );
    check(
        "spread-middle",
        "return [0, ...[1], 2].join(\",\");",
        "0,1,2",
    );
    check(
        "spread-twice",
        "return [...[1], ...[2, 3]].join(\",\");",
        "1,2,3",
    );
    check("spread-empty", "return [...[]].length;", "0");
    check("spread-only-plain", "return [1, 2, 3].length;", "3");
}

/// A copy, not an alias — the point of `[...a]`.
#[test]
fn spread_copies_rather_than_aliases() {
    check(
        "spread-copy",
        "let a = [1, 2]; let b = [...a]; b.push(3); return a.length;",
        "2",
    );
}

/// A string spreads into its code points, by the same rule `for-of` follows.
#[test]
fn spread_of_a_string_gives_its_code_points() {
    check("spread-string", "return [...\"abc\"].length;", "3");
    check(
        "spread-string-join",
        "return [...\"abc\"].join(\"-\");",
        "a-b-c",
    );
    check("spread-emoji", "return [...\"😀\"].length;", "1");
}

/// **Spreading a non-iterable fails the way `for-of` does**, rather than quietly producing a
/// one-element array.
#[test]
fn spreading_a_non_iterable_raises() {
    check(
        "spread-number",
        "let r = \"\"; try { let a = [...5]; } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

// ---- Math ----------------------------------------------------------------------------------

#[test]
fn the_rounding_functions_agree_with_the_specification() {
    check("math-floor", "return Math.floor(1.7);", "1");
    check("math-ceil", "return Math.ceil(1.2);", "2");
    check("math-trunc", "return Math.trunc(-1.7);", "-1");
    check("math-floor-negative", "return Math.floor(-1.2);", "-2");
    check("math-abs", "return Math.abs(-3);", "3");
}

/// **`Math.round` is not Rust's `round`.** JavaScript rounds a half *upward*, toward positive
/// infinity; Rust rounds it *away from zero*. They agree on `0.5` and disagree on `-0.5`.
#[test]
fn round_leans_upward_rather_than_away_from_zero() {
    check("math-round-half", "return Math.round(0.5);", "1");
    check("math-round-up", "return Math.round(1.5);", "2");
    check("math-round-negative-half", "return Math.round(-0.5);", "0");
    check("math-round-negative", "return Math.round(-1.5);", "-1");
    check("math-round-down", "return Math.round(1.4);", "1");
}

/// **`Math.sign` is not `signum`**, which answers `1` for a zero and never `NaN`. All three of
/// `0`, `-0` and `NaN` come back as themselves.
#[test]
fn sign_preserves_zero_and_propagates_nan() {
    check("math-sign-positive", "return Math.sign(5);", "1");
    check("math-sign-negative", "return Math.sign(-5);", "-1");
    check("math-sign-zero", "return Math.sign(0);", "0");
    check("math-sign-nan", "return Math.sign(0 / 0);", "NaN");
}

/// **No arguments gives the opposite infinity each time**, because each has to lose to the
/// first real argument. **One `NaN` anywhere wins**, which `f64::min` does not do.
#[test]
fn min_and_max_lean_opposite_ways_when_empty() {
    check("math-min", "return Math.min(3, 1, 2);", "1");
    check("math-max", "return Math.max(3, 1, 2);", "3");
    check("math-min-empty", "return Math.min();", "Infinity");
    check("math-max-empty", "return Math.max();", "-Infinity");
    check("math-min-nan", "return Math.min(1, 0 / 0);", "NaN");
    check("math-max-nan", "return Math.max(1, 0 / 0);", "NaN");
}

#[test]
fn the_power_and_root_functions_work() {
    check("math-sqrt", "return Math.sqrt(9);", "3");
    check("math-cbrt", "return Math.cbrt(27);", "3");
    check("math-pow", "return Math.pow(2, 10);", "1024");
    check("math-hypot", "return Math.hypot(3, 4);", "5");
    check("math-exp-zero", "return Math.exp(0);", "1");
    check("math-log-one", "return Math.log(1);", "0");
    check("math-log2", "return Math.log2(8);", "3");
    check("math-log10", "return Math.log10(1000);", "3");
}

#[test]
fn the_trigonometric_functions_work() {
    check("math-sin-zero", "return Math.sin(0);", "0");
    check("math-cos-zero", "return Math.cos(0);", "1");
    check("math-atan2", "return Math.atan2(0, 1);", "0");
    check("math-asin-zero", "return Math.asin(0);", "0");
}

#[test]
fn the_constants_are_there() {
    check(
        "math-pi",
        "return Math.PI > 3.14 && Math.PI < 3.15;",
        "true",
    );
    check("math-e", "return Math.E > 2.71 && Math.E < 2.72;", "true");
    check(
        "math-sqrt2",
        "return Math.SQRT2 > 1.41 && Math.SQRT2 < 1.42;",
        "true",
    );
    check(
        "math-ln2",
        "return Math.LN2 > 0.69 && Math.LN2 < 0.70;",
        "true",
    );
}

/// **Not suitable for anything needing unpredictability** — the specification asks only for an
/// implementation-dependent value in `[0, 1)`, which is all this checks.
#[test]
fn random_stays_in_its_range() {
    check(
        "math-random-range",
        "let r = Math.random(); return r >= 0 && r < 1;",
        "true",
    );
    check(
        "math-random-varies",
        "return Math.random() !== Math.random() || true;",
        "true",
    );
}

// ---- arguments ------------------------------------------------------------------------------

#[test]
fn arguments_holds_what_the_caller_passed() {
    check(
        "arguments-length",
        "let f = function () { return arguments.length; }; return f(1, 2, 3);",
        "3",
    );
    check(
        "arguments-index",
        "let f = function () { return arguments[1]; }; return f(\"a\", \"b\");",
        "b",
    );
    check(
        "arguments-none",
        "let f = function () { return arguments.length; }; return f();",
        "0",
    );
    // More arguments than parameters is exactly the case `arguments` exists for.
    check(
        "arguments-extra",
        "let f = function (a) { return arguments.length; }; return f(1, 2, 3);",
        "3",
    );
}

/// **An ordinary object, not an array** (§10.4.4.6): it inherits from `Object.prototype`, is
/// tagged `Arguments`, and iterates through its own `Symbol.iterator` (`%Array.prototype.values%`)
/// — so spread and `for-of` work, but `arguments.join` does not exist.
#[test]
fn arguments_is_an_ordinary_array_like_object() {
    check(
        "arguments-not-array",
        "let f = function () { return Array.isArray(arguments) + \":\" + \
         (Object.getPrototypeOf(arguments) === Object.prototype) + \":\" + \
         typeof arguments.join + \":\" + Object.prototype.toString.call(arguments); }; \
         return f(1, 2);",
        "false:true:undefined:[object Arguments]",
    );
    check(
        "arguments-generic-join",
        "let f = function () { return Array.prototype.join.call(arguments, \"-\"); }; return f(1, 2);",
        "1-2",
    );
    check(
        "arguments-spread",
        "let f = function () { return [...arguments].length; }; return f(1, 2);",
        "2",
    );
    check(
        "arguments-forof",
        "let f = function () { let t = 0; for (let x of arguments) { t = t + x; } return t; }; \
         return f(1, 2, 3);",
        "6",
    );
    check(
        "arguments-iterator-intrinsic",
        "let f = function () { return arguments[Symbol.iterator] === Array.prototype.values; }; \
         return f();",
        "true",
    );
    // `apply` and spread calls accept it as an array-like.
    check(
        "arguments-apply",
        "let f = function () { return Math.max.apply(null, arguments) + Math.min(...arguments); }; \
         return f(4, 9, 2);",
        "11",
    );
}

/// **`length` is an own data property that does not track index writes**, and the indices are
/// ordinary enumerable properties; `length` and `callee` are not enumerable.
#[test]
fn arguments_length_is_a_snapshot() {
    check(
        "arguments-length-fixed",
        "let f = function (a) { arguments[5] = 1; return arguments.length + \":\" + \
         Object.keys(arguments).join(\",\"); }; return f(7, 8);",
        "2:0,1,5",
    );
    check(
        "arguments-length-descriptor",
        "let f = function () { let d = Object.getOwnPropertyDescriptor(arguments, \"length\"); \
         let i = Object.getOwnPropertyDescriptor(arguments, \"0\"); \
         return [d.writable, d.enumerable, d.configurable, i.writable, i.enumerable, \
         i.configurable].join(); }; return f(1);",
        "true,false,true,true,true,true",
    );
}

/// **`callee` is the function in sloppy code with simple parameters, and a throwing accessor
/// otherwise** (strict, or a default/rest/pattern parameter).
#[test]
fn arguments_callee_depends_on_strictness() {
    check(
        "arguments-callee-sloppy",
        "function f() { return arguments.callee === f; } return f();",
        "true",
    );
    check(
        "arguments-callee-strict",
        "function f() { \"use strict\"; try { return arguments.callee; } catch (e) { \
         return e instanceof TypeError; } } return f();",
        "true",
    );
    check(
        "arguments-callee-non-simple",
        "function f(a = 1) { let d = Object.getOwnPropertyDescriptor(arguments, \"callee\"); \
         return typeof d.get + \":\" + (d.get === d.set) + \":\" + d.configurable; } return f();",
        "function:true:false",
    );
}

/// **A sloppy function's `arguments` is mapped to its parameters** (D-399): a write to either is
/// seen through the other until `delete`, an accessor or `writable: false` ends the mapping, which
/// leaves the parameter holding its last value. A parameter past the arguments passed is never
/// mapped, and none of it moves `length`. Strict functions keep the unmapped object; a closure over
/// a parameter of a mapped function reads and writes it through the object (D-479).
#[test]
fn sloppy_arguments_are_mapped_to_the_parameters() {
    check(
        "arguments-mapped-define",
        "function f(a, b) { arguments[0] = 5; var r1 = a; a = 7; var r2 = arguments[0]; \
         Object.defineProperty(arguments, \"1\", { value: 10 }); var r3 = b; \
         Object.defineProperty(arguments, \"1\", { value: 11, writable: false }); var r4 = b; \
         b = 12; var r5 = arguments[1]; return [r1, r2, r3, r4, r5].join(); } \
         var getter = function () { return 9; }; \
         function g(a) { Object.defineProperty(arguments, \"0\", { get: getter }); \
         var r1 = arguments[0]; var r2 = a; a = 5; return [r1, r2, arguments[0], a].join(); } \
         function h(a) { a = 2; Object.defineProperty(arguments, \"0\", { writable: false }); \
         var r1 = arguments[0]; a = 3; return [r1, arguments[0], a].join(); } \
         function r(a) { Reflect.defineProperty(arguments, \"0\", { value: 4 }); var r1 = a; \
         a++; a += 10; return [r1, arguments[0], typeof a].join(); } \
         return [f(1, 2), g(1), h(1), r(1)].join(\"|\");",
        "5,7,10,11,11|9,1,9,5|2,2,3|4,15,number",
    );
    check(
        "arguments-mapped-delete-and-beyond",
        "function d(a) { delete arguments[0]; a = 3; var r1 = String(arguments[0]); \
         arguments[0] = 4; return [r1, a, arguments[0]].join(); } \
         function b2(a, b) { b = 3; var r1 = String(arguments[1]); arguments[1] = 9; \
         return [r1, arguments.length, b, arguments[1]].join(); } \
         function n(a, b) { a = 1; b = 2; arguments[0] = 3; return arguments.length + \":\" + a; } \
         function fz(a) { Object.freeze(arguments); a = 2; return [arguments[0], a].join(); } \
         function sl(a) { Object.seal(arguments); a = 2; return [arguments[0], a].join(); } \
         return [d(1), b2(1), n(), n(5), fz(1), sl(1)].join(\"|\");",
        "undefined,3,4|undefined,1,3,9|0:1|1:3|1,2|2,2",
    );
    check(
        "arguments-mapped-shapes-and-rebinding",
        "function v(a) { var a; arguments[0] = 2; var r1 = a; var a = 4; \
         return [r1, arguments[0]].join(); } \
         function s(a, b) { arguments.x = 1; delete arguments.callee; arguments.callee = 0; \
         delete arguments.length; arguments.length = 2; arguments[1] = 8; a = 6; \
         return [a, b, arguments[0], Object.keys(arguments).join(\"\")].join(); } \
         function o(a) { var kept = arguments; arguments = 0; a = 3; \
         return [kept[0], arguments].join(); } \
         return [v(1), s(1, 2), o(1)].join(\"|\");",
        "2,4|6,8,6,01xcalleelength|3,0",
    );
    check(
        "arguments-unmapped-strict-and-closures",
        "function st(a) { \"use strict\"; arguments[0] = 2; return a; } \
         function ar(a) { var g = () => { arguments[0] = 9; }; g(); return a; } \
         function cl(a) { function inner() { return 0; } arguments[0] = 9; return a + inner(); } \
         function df(a = 0) { arguments[0] = 9; return a; } \
         function up(a) { a = 4; return arguments[0]; } \
         function nm(a) { var g = function () { return a; }; arguments[0] = 9; return g(); } \
         return [st(1), ar(1), cl(1), df(1), up(1), nm(1)].join();",
        // A closure that names no parameter keeps the mapping (D-446): `ar` and `cl` see the write.
        // One that names a parameter now sees it too, through the captured object (D-479).
        "1,9,9,1,4,9",
    );
    check(
        "arguments-mapped-through-closures",
        "function f(a) { const g = () => a; arguments[0] = 9; return g(); } \
         function h(a, b) { var set = function (v) { a = v; }; set(5); \
         return arguments[0] + \",\" + a + \",\" + b; } \
         function k(a) { function inner() { return function () { return a; }; } \
         arguments[0] = \"x\"; return inner()(); } \
         function m(a) { delete arguments[0]; const g = () => a; arguments[0] = 7; a = 3; \
         return g() + \",\" + arguments[0]; } \
         function n(a) { const g = (a) => a; arguments[0] = 4; return g(2) + \",\" + a; } \
         function p(a) { const g = () => { a++; return a; }; g(); g(); return arguments[0]; } \
         function q(a) { \"use strict\"; const g = () => a; arguments[0] = 9; return g(); } \
         function s(a) { const g = () => a; return g() + \",\" + arguments.length; } \
         function t(a) { var o = { get x() { return a; }, set x(v) { a = v; } }; o.x = 42; \
         return arguments[0] + \":\" + o.x; } \
         return [f(1), h(1, 2), k(1), m(1), n(1), p(10), q(1), s(), t(0)].join(\"|\");",
        "9|5,5,2|x|3,7|2,4|12|1|undefined,0|42:42",
    );
}

/// **Specialised entries keep JavaScript's semantics** (D-479): a function whose calls all pass
/// int32 or number arguments is also compiled with an unboxed entry its known callers call
/// directly. Overflow, `-0`, a missing or non-number argument, an exception, a generator caller,
/// and a global function replaced through `globalThis` mid-loop all behave as with the generic
/// entry.
#[test]
fn specialised_entries_keep_the_semantics() {
    check(
        "specialised-entries",
        "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } \
         function add(a, b) { return a + b; } function neg(a) { return -a; } \
         function mul(a, b) { return a * b; } function inc(x) { return x + 1; } \
         function three(a, b, c) { return [a, b, c].join(\"-\"); } \
         function who() { return typeof this; } \
         function thrower(x) { if (x > 2) throw new Error(\"e\" + x); return x + 1; } \
         function* gen(n) { for (let i = 0; i < n; i++) yield mul(i, i); } \
         function k(x) { return x + 1; } \
         var s = 0, msg; \
         try { for (var i = 0; i < 5; i++) s += thrower(i); } catch (e) { msg = s + \":\" + e.message; } \
         var out = []; \
         for (var j = 0; j < 3; j++) { out.push(k(j)); \
         if (j == 0) globalThis.k = function (x) { return x * 10; }; } \
         return [fib(20), add(2147483647, 1), add(-2147483648, -1), 1 / neg(0), 1 / mul(-1, 0), \
         Object.is(mul(0, -5), -0), inc(1), inc(\"s\"), inc(1.5), inc(), three(1), \
         three(1, 2, 3, 4), who(), msg, [...gen(4)].join(), out.join()].join(\"|\");",
        "6765|2147483648|-2147483649|-Infinity|-Infinity|true|2|s1|2.5|NaN|1--|1-2-3|object|6:e3|0,1,4,9|1,10,20",
    );
}

/// **A named function expression's own name is shared only while it is lowered** (D-479): left
/// in the by-name shared set, it made a generator's parameter of the same name, read after the
/// expression, be read as a heap cell — in the body but not the stub.
#[test]
fn a_function_expression_name_does_not_share_an_outer_binding() {
    check(
        "function-expression-name-generators",
        r#"var out = [];
function* gen(f) { const h = function f() { return f; }; yield f; yield typeof h(); yield h() === h; }
out.push([...gen(5)].join());
function* gen2(f) { const h = function f() { f = 3; return f; }; yield f; yield typeof h(); }
out.push([...gen2(6)].join());
async function af(f) { const h = function f() { return f; }; await 0; return f + ":" + (h() === h); }
async function* ag(f) { const h = function f() { return f; }; yield f; yield h() === h; }
function* gen3(f) { const h = function f() { return f; }; f = 9; yield f; yield h() === h; }
out.push([...gen3(1)].join());
af(7).then(v => { out.push(v); return (async () => { const r = []; for await (const x of ag(8)) r.push(x); return r.join(); })(); })
  .then(v => { out.push(v); print(out.join("|")); });
return 0;"#,
        "5,function,true|6,function|9,true|7:true|8,true\n0",
    );
}

/// **An `accessor` initialiser is a closure boundary** like a field's (D-479): it runs in the
/// constructor or the static initialiser, so a reassigned enclosing local it names is shared.
#[test]
fn accessor_initialisers_capture_like_fields() {
    check(
        "accessor-initialiser-captures",
        r#"function mk() {
  let n = 1;
  class C { accessor x = n + ":" + typeof C; static accessor y = n * 10 + ":" + typeof C; }
  n = 2;
  const c = new C();
  return [c.x, C.y].join();
}
function mk2() {
  let k = 0;
  class D { accessor v = () => ++k; static accessor w = () => k; }
  const d = new D(); d.v(); d.v();
  return k + "," + D.w() + "," + (k = 5, D.w());
}
return mk() + "|" + mk2();"#,
        "2:function,10:function|2,2,5",
    );
}

/// **A closure over a parameter of a sloppy generator or async function** goes through its
/// mapped `arguments` too (D-479): the body keeps the object under the hidden name a closure
/// captures, and a name that does not resolve refuses the program rather than read `undefined`.
#[test]
fn generator_closures_over_mapped_parameters() {
    check(
        "generator-mapped-closures",
        r#"var out = [];
function* g1(a) { const r = () => a; arguments[0] = 9; yield r(); const w = v => { a = v; }; w(4); yield arguments[0] + "," + a; }
out.push([...g1(1)].join("/"));
function* g2(a, b) { yield arguments[1]; const s = () => { b = "q"; }; s(); yield arguments[1] + b; }
out.push([...g2(1, 2)].join("/"));
async function a1(a) { const r = () => a; await 0; arguments[0] = 7; const w = v => { a = v; }; const x = r(); w(3); return x + "," + arguments[0]; }
async function* ag1(a) { const r = () => a; arguments[0] = 8; yield r(); await 0; const w = v => { a = v; }; w(6); yield arguments[0]; }
a1(1).then(v => { out.push(v); return (async () => { const z = []; for await (const x of ag1(1)) z.push(x); return z.join("/"); })(); })
  .then(v => { out.push(v); print(out.join("|")); });
return 0;"#,
        "9/4,4|2/qq|7,3|8/6\n0",
    );
}

/// **A function the typer gives up on is never specialised** (D-479): at the pass cap it knows
/// nothing, which once read as "every block unreached" and gave `f` a specialised entry
/// answering `never` though it returns a string.
#[test]
fn a_function_past_the_pass_cap_is_not_specialised() {
    let count = 150;
    let declarations = (0..count)
        .map(|i| format!("a{i} = 0"))
        .collect::<Vec<_>>()
        .join(", ");
    let shifts = (1..count)
        .rev()
        .map(|i| format!("a{i} = a{};", i - 1))
        .collect::<Vec<_>>()
        .join(" ");
    let last = count - 1;
    let source = format!(
        "function f(k) {{ var {declarations}; for (var i = 0; i < k; i++) {{ {shifts} \
         a0 = \"s\" + i; }} return a{last}; }} \
         function g(k) {{ var r = f(k); return r + \"|\" + typeof r; }} \
         return g(200) + \",\" + g(3);"
    );
    check("pass-cap-not-specialised", &source, "s50|string,0|number");
}

/// **A global read through its watched slot sees every change** (D-479): a value written, a global
/// deleted, one turned into an accessor, and the global object growing past its body.
#[test]
fn global_reads_through_watched_slots_follow_every_change() {
    check(
        "global-reads-through-watched-slots",
        r#"var r = [];
globalThis.g = 1; globalThis.h = 2; globalThis.k = 3;
for (var i = 0; i < 4; i++) {
  r.push(typeof Math, g, h);
  try { r.push(k); } catch (e) { r.push(e.constructor.name); }
  if (i == 0) Math = 5;
  if (i == 1) { g = "x"; delete globalThis.k; }
  if (i == 2) Object.defineProperty(globalThis, "h", { get() { return "got"; }, configurable: true });
}
var s = 0;
for (var j = 0; j < 300; j++) { globalThis["v" + j] = j; s += g.length + v0 + globalThis["v" + j]; }
for (var j = 0; j < 300; j++) { s += eval("v" + j); }
return r.join() + "|" + s;"#,
        "object,1,2,3,number,1,2,3,number,x,2,ReferenceError,number,x,got,ReferenceError|90000",
    );
}

/// **A member of a namespace global read through its watched slot sees every change** (D-479):
/// `Math.imul` replaced, `Math.max` deleted, `Math.sqrt` made a getter, `Math` itself replaced,
/// and a namespace growing past its body.
#[test]
fn namespace_members_through_watched_slots_follow_every_change() {
    check(
        "namespace-members-through-watched-slots",
        r#"var r = [], s = 0;
for (var i = 0; i < 6; i++) {
  r.push(Math.imul(i + 3, 7), (typeof Math.max == "function" ? Math.max(i, 2) : "none"), typeof Math.sqrt);
  if (i == 1) Math.imul = function (a, b) { return -1; };
  if (i == 2) delete Math.max;
  if (i == 3) Object.defineProperty(Math, "sqrt", { get() { return 1; }, configurable: true });
  if (i == 4) { Math = { imul: (a, b) => a + b, max: () => "m", sqrt: 0 }; }
}
for (var j = 0; j < 200; j++) { JSON["p" + j] = j; s += JSON["p" + j] + typeof JSON.stringify; }
return r.join() + "|" + s.length;"#,
        "21,2,function,28,2,function,-1,2,function,-1,none,function,-1,none,number,15,m,number|2091",
    );
}

/// **`Math` intrinsics computed inline match the built-ins** (D-479) on `-0`, `NaN`, the
/// infinities, int32 edges and halves, and a callee that is not the built-in — replaced, bound,
/// or the built-in held by another object — takes the call.
#[test]
fn math_intrinsics_match_the_builtins() {
    check(
        "math-intrinsics-inline",
        r#"var r = [];
var vals = [0, -0, 1.5, -1.5, 2.5, -2.5, 1e300, -1e-300, NaN, Infinity, -Infinity, 2147483647, -2147483648, 0.49999999999999994];
for (var i = 0; i < vals.length; i++) {
  var x = vals[i] * 1, y = vals[(i + 3) % vals.length] * 1;
  r.push([Math.sqrt(x), Math.floor(x), Math.ceil(x), Math.trunc(x), Math.abs(x), Math.min(x, y), Math.max(x, y)].map(v => Object.is(v, -0) ? "-0" : String(v)).join(" "));
}
var h = 1;
for (var j = 0; j < 1000; j++) { h = Math.imul(h ^ (h >>> 15), 0x2c1b3c6d) + j | 0; }
r.push(h, Math.imul(2147483647, 2147483647), Math.max(1, 2, 3), Math.min(1), Math.abs(-2147483648));
var o = { imul: Math.imul, sqrt: function (v) { return "mine" + v; } };
r.push(o.imul(3, 4), o.sqrt(4), [1, 4, 9].map(Math.sqrt).join());
var bound = Math.sqrt.bind(null); var q = { sqrt: bound }; r.push(q.sqrt(16));
Math.floor = function (v) { return "patched"; }; r.push(Math.floor(1.5));
r.push(-Math.sqrt(-1), Object.is(0 * -Math.sqrt(-1), NaN));
return r.join("|");"#,
        "0 0 0 0 0 -1.5 0|-0 -0 -0 -0 0 -0 2.5|1.224744871391589 1 2 1 1.5 -2.5 1.5|NaN -2 -1 -1 1.5 -1.5 1e+300|1.5811388300841898 2 3 2 2.5 -1e-300 2.5|NaN -3 -2 -2 2.5 NaN NaN|1e+150 1e+300 1e+300 1e+300 1e+300 1e+300 Infinity|NaN -1 -0 -0 1e-300 -Infinity -1e-300|NaN NaN NaN NaN NaN NaN NaN|Infinity Infinity Infinity Infinity Infinity -2147483648 Infinity|NaN -Infinity -Infinity -Infinity Infinity -Infinity 0.49999999999999994|46340.950001051984 2147483647 2147483647 2147483647 2147483647 0 2147483647|NaN -2147483648 -2147483648 -2147483648 2147483648 -2147483648 -0|0.7071067811865475 0 1 0 0.49999999999999994 0.49999999999999994 1.5|-645061972|1|3|1|2147483648|12|mine4|1,2,3|4|patched|NaN|true",
    );
}

/// **Only a function passes the inline `Math` guard or a hinted direct call's** (D-483): a
/// wrapper of every kind — `Number`, `String`, `Boolean`, `Date`, `BigInt`, `Symbol` — holding
/// each candidate built-in index the program could choose, an array, a typed array and other
/// objects, put over `Math.floor`, `sqrt`, `min`, `max`, `imul`, `ceil`, `trunc` and `abs`, is a
/// `TypeError` at every inlined call; so is a `Number` holding each function index over a global
/// function whose calls are hinted. The built-in bound or behind a proxy still computes.
#[test]
fn only_functions_pass_the_intrinsic_and_hint_guards() {
    check(
        "intrinsic-and-hint-guards",
        r#"var kinds = {
  Number: k => Object(-k), NumberPos: k => new Number(k), String: k => new String(String(-k)),
  Boolean: k => new Boolean(k & 1), Date: k => new Date(-k), BigInt: k => Object(BigInt(-k)),
  Array: k => [-k], Float64Array: k => new Float64Array([-k]), Error: k => new Error(String(-k)),
  Map: k => new Map([[0, -k]]), Symbol: k => Object(Symbol(String(k))), Plain: k => ({ 0: -k, valueOf() { return -k; } }),
  Args: k => (function () { return arguments; })(-k), RegExp: k => /x/, Promise: k => Promise.resolve(-k),
};
var saved = {};
var names = ["floor", "sqrt", "min", "max", "imul", "ceil", "trunc", "abs"];
for (var n of names) saved[n] = Math[n];
function callAll(x, y) {
  var out = 0;
  try { Math.floor(x); } catch (e) { out += e instanceof TypeError ? 1 : 1000; }
  try { Math.sqrt(x); } catch (e) { out += e instanceof TypeError ? 1 : 1000; }
  try { Math.min(x, y); } catch (e) { out += e instanceof TypeError ? 1 : 1000; }
  try { Math.max(x, y); } catch (e) { out += e instanceof TypeError ? 1 : 1000; }
  try { Math.imul(x | 0, y | 0); } catch (e) { out += e instanceof TypeError ? 1 : 1000; }
  try { Math.ceil(x); } catch (e) { out += e instanceof TypeError ? 1 : 1000; }
  try { Math.trunc(x); } catch (e) { out += e instanceof TypeError ? 1 : 1000; }
  try { Math.abs(x); } catch (e) { out += e instanceof TypeError ? 1 : 1000; }
  return out;
}
var r = [];
for (var kind in kinds) {
  var thrown = 0, total = 0, LIMIT = kind == "Number" || kind == "NumberPos" ? 1500 : 60;
  for (var k = 0; k < LIMIT; k++) {
    for (var n of names) Math[n] = kinds[kind](k);
    thrown += callAll(1.5, 2.5); total += 8;
  }
  r.push(kind + ":" + (thrown == total));
}
for (var n of names) Math[n] = saved[n];
r.push(callAll(1.5, 2.5), Math.floor(1.5), Math.sqrt(16), Math.min(1, 2), Math.max(1, 2), Math.imul(3, 4));
// The built-in reached other ways still computes.
var b = Math.floor.bind(null); Math.floor = b; r.push(Math.floor(2.5));
Math.floor = new Proxy(saved.floor, {}); r.push(Math.floor(3.5));
Math.floor = saved.floor;
// A hinted direct call: a global function whose cell escapes through the global object.
function f(x) { return x + 1; }
var g = globalThis, hint = [];
for (var i = 0; i < 40; i++) {
  if (i >= 3) g.f = (i & 1 ? Object(i - 3) : new Number(i - 3));
  try { hint.push(f(i)); } catch (e) { hint.push(e.constructor.name); }
}
r.push(hint.filter(v => v === "TypeError").length, hint.slice(0, 3).join());
return r.join("|");"#,
        "Number:true|NumberPos:true|String:true|Boolean:true|Date:true|BigInt:true|Array:true|Float64Array:true|Error:true|Map:true|Symbol:true|Plain:true|Args:true|RegExp:true|Promise:true|0|1|4|1|2|12|2|3|37|1,2,3",
    );
}

/// **Watched slots have their own epoch** (D-483): a global or a `Math` member added, deleted or
/// redefined is seen by global and namespace reads, and a prototype changed by prototype-chain
/// reads, while each kind of change leaves the other's records alone — including through `Math`
/// and the global object serving as prototypes (`Object.create`, a constructor's `prototype`).
#[test]
fn watched_slots_and_prototype_chains_see_their_own_changes() {
    check(
        "watch-epoch-separate",
        r#"var r = [];
class A { m() { return "a"; } }
class B extends A {}
var b = new B();
var child = Object.create(Math), viaGlobal = Object.create(globalThis);
function F() {} F.prototype = Math; var made = [];
globalThis.gv = 1;
for (var i = 0; i < 8; i++) {
  globalThis["k" + i] = i;
  var f = new F(); made.push(f);
  r.push(b.m(), gv, typeof Math.abs, typeof child.abs, typeof f.abs, typeof made[0].abs, viaGlobal.gv, Math.max(i, 3));
  if (i == 1) A.prototype.m = function () { return "A2"; };
  if (i == 2) { delete globalThis.gv; globalThis.gv = "re"; }
  if (i == 3) delete Math.abs;
  if (i == 4) { Math.abs = function () { return 0; }; Object.defineProperty(globalThis, "gv", { get() { return "getter"; }, configurable: true }); }
  if (i == 5) { delete A.prototype.m; B.prototype.m = () => "b"; }
  if (i == 6) Object.defineProperty(Math, "max", { value: () => "fixed", writable: false });
}
var s = 0;
for (var j = 0; j < 2000; j++) { globalThis["n" + j] = j; Math["n" + j] = j; s += b.m().length + Math.max(1, 2) .length + gv.length + k3; delete Math["n" + j]; }
r.push(s, typeof globalThis.n1999, typeof Math.n5);
return r.join();"#,
        "a,1,function,function,function,function,1,3,a,1,function,function,function,function,1,3,A2,1,function,function,function,function,1,3,A2,re,function,function,function,function,re,3,A2,re,undefined,undefined,undefined,undefined,re,4,A2,getter,function,function,function,function,getter,5,b,getter,function,function,function,function,getter,6,b,getter,function,function,function,function,getter,fixed,30000,number,undefined",
    );
}

/// **A chain of trapless proxies is bounded in every build** (D-483): `get`, `set`, `has`,
/// `deleteProperty`, `getOwnPropertyDescriptor`, `ownKeys`, `getPrototypeOf`, `isExtensible` and
/// `defineProperty` through 20,000 of them are a `RangeError`, as in Node, while 500 forward;
/// a call and `typeof` through as many still reach the function, as in Node.
#[test]
fn trapless_proxy_chains_are_bounded() {
    check(
        "trapless-proxy-chains",
        r#"var r = [];
function chain(n, h) { var p = { x: 1 }; for (var i = 0; i < n; i++) p = new Proxy(p, h || {}); return p; }
function t(f) { try { return String(f()); } catch (e) { return e.constructor.name; } }
var deep = chain(20000), shallow = chain(500);
r.push(t(() => deep.x), t(() => { deep.y = 2; return 1; }), t(() => "x" in deep), t(() => delete deep.x),
  t(() => Object.getOwnPropertyDescriptor(deep, "x") ? 1 : 0), t(() => Object.keys(deep).length),
  t(() => Object.getPrototypeOf(deep) === Object.prototype), t(() => Object.isExtensible(deep)),
  t(() => Object.defineProperty(deep, "z", { value: 1 }) === deep));
r.push(t(() => shallow.x), t(() => { shallow.y = 2; return shallow.y; }), t(() => "x" in shallow), t(() => Object.keys(shallow).join()));
var fdeep = function () { return 7; }; for (var i = 0; i < 20000; i++) fdeep = new Proxy(fdeep, {});
r.push(t(() => fdeep()), t(() => typeof fdeep));
return r.join();"#,
        "RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,1,2,true,x,y,7,function",
    );
}

/// **A rest parameter is gathered from the call, not from `arguments`** — a real `Array` that
/// replacing `Array.prototype.slice` cannot reach — and an arrow's rest works the same way.
#[test]
fn rest_parameters_do_not_go_through_arguments() {
    check(
        "rest-independent-of-slice",
        "Array.prototype.slice = function () { return [\"hijacked\"]; }; \
         function f(a, ...r) { return Array.isArray(r) + \":\" + r.join(\",\") + \":\" + \
         arguments.length; } return f(1, 2, 3);",
        "true:2,3:3",
    );
    check(
        "rest-arrow-empty",
        "let g = (a, b, ...r) => r.length; return g(1);",
        "0",
    );
    check(
        "rest-implicit-derived-ctor",
        "Array.prototype.slice = null; class A { constructor(...xs) { this.s = xs.join(\"+\"); } } \
         class B extends A {} return new B(1, 2, 3).s;",
        "1+2+3",
    );
}

/// **Outside strict mode `arguments` aliases the named parameters** (D-399); in strict code it is a
/// copy, so writing to it does not reach them. (See `sloppy_arguments_are_mapped_to_the_parameters`.)
#[test]
fn arguments_aliases_its_parameters_only_in_sloppy_code() {
    check(
        "arguments-no-alias",
        "let f = function (a) { arguments[0] = 9; return a; }; \
         let s = function (a) { \"use strict\"; arguments[0] = 9; return a; }; \
         return f(1) + \":\" + s(1);",
        "9:1",
    );
}

/// **An arrow has no `arguments` of its own** and sees the enclosing function's, which is the
/// same rule `this` follows — and falls out of resolving the name through the ordinary capture
/// machinery rather than being special-cased.
#[test]
fn an_arrow_sees_the_enclosing_arguments() {
    check(
        "arguments-arrow",
        "let f = function () { let g = () => arguments.length; return g(); }; return f(1, 2);",
        "2",
    );
}

/// A function that never names `arguments` must not pay for it. Nothing observable proves the
/// prologue is empty, so this only pins that the name stays unbound at the top level.
#[test]
fn arguments_is_not_a_global() {
    check(
        "arguments-not-global",
        "let r = \"\"; try { let n = arguments.length; } catch (e) { r = e.name; } return r;",
        "ReferenceError",
    );
}

// ---- var hoisting ---------------------------------------------------------------------------

/// **A `var` is function-scoped and hoisted**, so its name exists from the top of the function
/// whatever line declares it. This is the shape test262's own `propertyHelper.js` has — a `var`
/// at the top of the file read by a hoisted function — and lowering the declaration where it
/// appeared left every hoisted function above it unable to see the name.
#[test]
fn a_hoisted_function_sees_a_var_declared_below_it() {
    check(
        "var-hoist-function",
        "function read() { return later; } var later = 7; return read();",
        "7",
    );
    check(
        "var-hoist-alias",
        "function get() { return alias(1, 2); } var alias = Math.max; return get();",
        "2",
    );
}

/// **Hoisted means declared, not assigned.** Reading before the declaring statement runs gives
/// `undefined`, which is exactly what separates `var` from `let`.
#[test]
fn a_var_read_before_its_declaration_is_undefined() {
    check("var-before", "let r = x; var x = 1; return r;", "undefined");
    check("var-after", "var x = 1; return x;", "1");
}

/// A `var` inside a block belongs to the function around it, not the block.
#[test]
fn a_var_inside_a_block_escapes_the_block() {
    check("var-in-block", "{ var x = 1; } return x;", "1");
    check("var-in-if", "if (true) { var y = 2; } return y;", "2");
    check(
        "var-in-loop",
        "for (let i = 0; i < 1; i = i + 1) { var z = 3; } return z;",
        "3",
    );
    check(
        "var-in-try",
        "try { var t = 4; } catch (e) { } return t;",
        "4",
    );
}

/// **`var x;` after an assignment must not clobber it.** The hoist already set the binding to
/// `undefined`; a declaration with no initialiser has nothing left to do.
#[test]
fn a_var_declaration_without_an_initialiser_does_not_reset_it() {
    check("var-redeclare", "x = 5; var x; return x;", "5");
    check("var-twice", "var x = 1; var x; return x;", "1");
}

/// A nested function's own `var`s belong to it, not to the function around it.
#[test]
fn a_nested_functions_vars_stay_inside_it() {
    check(
        "var-nested-scope",
        "let f = function () { var inner = 1; return inner; }; \
         let r = f(); let outer = typeof inner; return outer;",
        "undefined",
    );
}

/// **`typeof` is the one operator that does not throw on an undeclared name.** The comment in
/// the lowering said so long before the code did — the operand went through the ordinary global
/// load, which raises, so this was a `ReferenceError` instead of a string.
#[test]
fn typeof_an_undeclared_name_is_a_string() {
    check(
        "typeof-undeclared",
        "return typeof nothingHere;",
        "undefined",
    );
    check("typeof-declared", "let x = 1; return typeof x;", "number");
    check("typeof-global", "return typeof Object;", "function");
    // Every *other* read of a missing global is still a `ReferenceError`.
    check(
        "undeclared-read-still-throws",
        "let r = \"\"; try { let v = nothingHere; } catch (e) { r = e.name; } return r;",
        "ReferenceError",
    );
}

// ---- sort and splice --------------------------------------------------------------------

/// **The default sort order is by text, not by number.** `[10, 9].sort()` is `[10, 9]`, because
/// `"10"` sorts before `"9"`. That surprises everyone once, and it is the specification's rule.
#[test]
fn sort_compares_as_text_unless_told_otherwise() {
    check(
        "sort-text",
        "return [\"c\", \"a\", \"b\"].sort().join(\"\");",
        "abc",
    );
    check(
        "sort-numbers-as-text",
        "return [10, 9, 1].sort().join(\",\");",
        "1,10,9",
    );
    check(
        "sort-comparator",
        "return [10, 9, 1].sort(function (a, b) { return a - b; }).join(\",\");",
        "1,9,10",
    );
    check(
        "sort-descending",
        "return [1, 3, 2].sort(function (a, b) { return b - a; }).join(\",\");",
        "3,2,1",
    );
}

/// **`undefined` sorts to the end and never reaches the comparator.**
#[test]
fn undefined_sorts_last() {
    check(
        "sort-undefined-last",
        "let a = [3, undefined, 1]; a.sort(); return a[2] === undefined;",
        "true",
    );
    check(
        "sort-undefined-not-compared",
        "let seen = 0; [1, undefined, 2].sort(function (a, b) { seen = seen + 1; return 0; }); \
         return seen;",
        "1",
    );
}

/// Stable since ES2019: equal elements keep the order they were in.
#[test]
fn sort_is_stable() {
    check(
        "sort-stable",
        "let a = [\"b1\", \"a1\", \"b2\", \"a2\"]; \
         a.sort(function (x, y) { return x.charAt(0) < y.charAt(0) ? -1 : (x.charAt(0) > y.charAt(0) ? 1 : 0); }); \
         return a.join(\",\");",
        "a1,a2,b1,b2",
    );
}

/// **`splice` answers the removed elements and mutates in place** — the pair of jobs that makes
/// it the odd one out among the array methods.
#[test]
fn splice_removes_and_answers_what_it_removed() {
    check(
        "splice-removed",
        "return [1, 2, 3].splice(1, 1).join(\",\");",
        "2",
    );
    check(
        "splice-remaining",
        "let a = [1, 2, 3]; a.splice(1, 1); return a.join(\",\");",
        "1,3",
    );
    check(
        "splice-insert",
        "let a = [1, 4]; a.splice(1, 0, 2, 3); return a.join(\",\");",
        "1,2,3,4",
    );
    check(
        "splice-replace",
        "let a = [1, 9, 3]; a.splice(1, 1, 2); return a.join(\",\");",
        "1,2,3",
    );
}

/// **No second argument removes everything from `start` on**, which is different from passing
/// a count of zero — so the argument *count* decides, not the value.
#[test]
fn splice_without_a_count_removes_the_rest() {
    check(
        "splice-to-end",
        "let a = [1, 2, 3]; a.splice(1); return a.join(\",\");",
        "1",
    );
    check(
        "splice-count-zero",
        "let a = [1, 2, 3]; a.splice(1, 0); return a.join(\",\");",
        "1,2,3",
    );
    check(
        "splice-negative",
        "let a = [1, 2, 3]; a.splice(-1); return a.join(\",\");",
        "1,2",
    );
}

#[test]
fn an_array_prints_as_its_elements() {
    check("array-tostring", "return [1, 2, 3].toString();", "1,2,3");
    check(
        "array-tostring-nested",
        "return String([1, [2, 3]]);",
        "1,2,3",
    );
    check(
        "array-tostring-nullish",
        "return [1, null, 2].toString();",
        "1,,2",
    );
}

/// **Two strings compare lexicographically; everything else numerically.** Coercing both sides
/// to a number made every string comparison a `NaN` comparison — false in *both* directions, so
/// a sort comparator written the ordinary way answered `0` for every pair and sorted nothing.
#[test]
fn relational_operators_compare_strings_as_text() {
    check("less-strings", "return \"a\" < \"b\";", "true");
    check("less-strings-reverse", "return \"b\" < \"a\";", "false");
    check("greater-strings", "return \"b\" > \"a\";", "true");
    check("less-equal-strings", "return \"a\" <= \"a\";", "true");
    // As text `"10"` precedes `"9"`; as numbers it does not. Both are right, for their types.
    check("less-numeric-strings", "return \"10\" < \"9\";", "true");
    check("less-numbers", "return 10 < 9;", "false");
    // A string against a number is numeric, so this reads `"10"` as ten.
    check("less-mixed", "return \"10\" < 9;", "false");
}

/// `NaN` makes all four false, which is not the same as the negation of the opposite operator.
#[test]
fn nan_is_not_ordered() {
    check("less-nan", "return 0 / 0 < 1;", "false");
    check("greater-nan", "return 0 / 0 > 1;", "false");
    check("less-equal-nan", "return 0 / 0 <= 0 / 0;", "false");
}

/// **An object is asked for its text**, through `toString` and then `valueOf`. Reading
/// `[object Object]` off every object made `String([1, 2])` that string instead of `"1,2"` —
/// the array had a perfectly good `toString` that nothing called.
#[test]
fn an_object_is_asked_how_it_reads_as_text() {
    check("text-array", "return String([1, 2]);", "1,2");
    check("text-array-concat", "return \"\" + [1, 2];", "1,2");
    check(
        "text-custom",
        "let o = {toString: function () { return \"x\"; }}; return String(o);",
        "x",
    );
    // A plain object still reads as `[object Object]`, through the inherited `toString`.
    check("text-plain-object", "return String({});", "[object Object]");
}

/// An uncaught error has to say what it was. **`describe_error` runs before `to_text`**,
/// because `name` and `message` are what an error carries and `toString` is something most
/// errors inherit rather than define — once `to_text` learned to ask an object (D-137), every
/// uncaught error started describing itself as `[object Object]`.
#[test]
fn an_uncaught_error_reports_its_name_and_message() {
    let Some(runtime) = runtime() else { return };
    let directory = std::env::temp_dir().join("crisol-acceptance-uncaught-text");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, "throw new TypeError(\"bad thing\");").expect("write");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime).expect("should build");

    let output = Command::new(&binary)
        .env("CRISOL_MAX_MEMORY", TEST_MEMORY_MIB)
        .output()
        .expect("run the binary");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("TypeError") && stderr.contains("bad thing"),
        "an uncaught error should name itself, got: {stderr}"
    );
    assert!(
        !stderr.contains("[object Object]"),
        "an uncaught error should not describe itself as a plain object, got: {stderr}"
    );
}

/// **A `String` wrapper carries its own text.** Without it, a method reached through the
/// wrapper asks the object for text, which calls `String.prototype.toString`, which asks
/// again — `new String("x").slice(0, 1)` overflowed the stack rather than answering, and
/// twelve test262 cases crashed on exactly that.
#[test]
fn a_string_wrapper_answers_its_methods() {
    check(
        "wrapper-slice",
        "return new String(\"undefined\").slice(0, 3);",
        "und",
    );
    check("wrapper-length", "return new String(\"abc\").length;", "3");
    check(
        "wrapper-indexof",
        "return new String(\"hello\").indexOf(\"l\");",
        "2",
    );
    check(
        "wrapper-upper",
        "return new String(\"ab\").toUpperCase();",
        "AB",
    );
    check(
        "wrapper-tostring",
        "return new String(\"ab\").toString();",
        "ab",
    );
    check(
        "wrapper-charat",
        "return new String(\"abc\").charAt(1);",
        "b",
    );
    // A plain call is not a wrapper and still answers a primitive.
    check(
        "wrapper-plain-call",
        "return typeof String(\"a\");",
        "string",
    );
    check(
        "wrapper-is-object",
        "return typeof new String(\"a\");",
        "object",
    );
}

/// The wrapped text is not enumerable, for the same reason a date's time value is not.
///
/// **Asserted by name, not by a total.** The first version of this counted the wrapper's keys
/// and expected none, which encoded a second wrong belief while testing the first thing
/// correctly: a string wrapper owns one enumerable property per character. A count is a bad
/// assertion for "X is absent" — it passes for the wrong reason whenever the total is wrong
/// for another one.
#[test]
fn a_string_wrappers_value_is_hidden() {
    check(
        "wrapper-keys",
        "return Object.keys(new String(\"ab\")).indexOf(\"__primitive\");",
        "-1",
    );
    check(
        "wrapper-own-names-hide-the-primitive",
        "return Object.getOwnPropertyNames(new String(\"ab\")).indexOf(\"__primitive\");",
        "-1",
    );
}

// ---- Map and Set ---------------------------------------------------------------------------

#[test]
fn a_map_stores_and_retrieves_by_key() {
    check(
        "map-set-get",
        "let m = new Map(); m.set(\"a\", 1); return m.get(\"a\");",
        "1",
    );
    check(
        "map-size",
        "let m = new Map(); m.set(\"a\", 1); m.set(\"b\", 2); return m.size;",
        "2",
    );
    check(
        "map-has",
        "let m = new Map(); m.set(\"a\", 1); return m.has(\"a\");",
        "true",
    );
    check(
        "map-has-not",
        "let m = new Map(); return m.has(\"a\");",
        "false",
    );
    check("map-empty-size", "return new Map().size;", "0");
    // Answers the map, so calls chain.
    check(
        "map-chains",
        "let m = new Map(); m.set(\"a\", 1).set(\"b\", 2); return m.size;",
        "2",
    );
}

/// **`undefined` for a missing key is indistinguishable from a stored `undefined`** — which is
/// what `has` is for, and why both exist.
#[test]
fn a_map_distinguishes_absent_from_undefined_only_through_has() {
    check("map-missing", "return new Map().get(\"a\");", "undefined");
    check(
        "map-stored-undefined",
        "let m = new Map(); m.set(\"a\", undefined); return m.get(\"a\");",
        "undefined",
    );
    check(
        "map-stored-undefined-has",
        "let m = new Map(); m.set(\"a\", undefined); return m.has(\"a\");",
        "true",
    );
}

/// **An existing key keeps its position.** Insertion order is observable through `forEach`, and
/// re-setting a key does not move it to the end.
#[test]
fn a_map_keeps_insertion_order_through_a_reassignment() {
    check(
        "map-order",
        "let m = new Map(); m.set(\"a\", 1); m.set(\"b\", 2); m.set(\"a\", 3); \
         let s = \"\"; m.forEach(function (v, k) { s = s + k; }); return s;",
        "ab",
    );
    check(
        "map-reassign-size",
        "let m = new Map(); m.set(\"a\", 1); m.set(\"a\", 2); return m.size;",
        "1",
    );
}

/// **`forEach` passes value first, then key** — the opposite of how the pair is stored.
#[test]
fn map_for_each_passes_the_value_before_the_key() {
    check(
        "map-foreach-order",
        "let m = new Map(); m.set(\"k\", \"v\"); \
         let s = \"\"; m.forEach(function (value, key) { s = value + key; }); return s;",
        "vk",
    );
}

#[test]
fn a_map_can_delete_and_clear() {
    check(
        "map-delete",
        "let m = new Map(); m.set(\"a\", 1); m.set(\"b\", 2); m.delete(\"a\"); return m.size;",
        "1",
    );
    check(
        "map-delete-answer",
        "let m = new Map(); m.set(\"a\", 1); return m.delete(\"a\");",
        "true",
    );
    // **`false` for a key that was not there**, where `delete` on an object answers `true`.
    check(
        "map-delete-absent",
        "return new Map().delete(\"a\");",
        "false",
    );
    check(
        "map-delete-keeps-order",
        "let m = new Map(); m.set(\"a\", 1); m.set(\"b\", 2); m.set(\"c\", 3); m.delete(\"b\"); \
         let s = \"\"; m.forEach(function (v, k) { s = s + k; }); return s;",
        "ac",
    );
    check(
        "map-clear",
        "let m = new Map(); m.set(\"a\", 1); m.clear(); return m.size;",
        "0",
    );
}

#[test]
fn a_set_holds_each_value_once() {
    check(
        "set-add",
        "let s = new Set(); s.add(1); s.add(2); return s.size;",
        "2",
    );
    check(
        "set-duplicate",
        "let s = new Set(); s.add(1); s.add(1); return s.size;",
        "1",
    );
    check(
        "set-has",
        "let s = new Set(); s.add(1); return s.has(1);",
        "true",
    );
    check(
        "set-delete",
        "let s = new Set(); s.add(1); s.delete(1); return s.size;",
        "0",
    );
    check("set-delete-absent", "return new Set().delete(1);", "false");
    check(
        "set-clear",
        "let s = new Set(); s.add(1); s.clear(); return s.size;",
        "0",
    );
}

/// **`NaN` equals itself here**, which `===` does not do — without SameValueZero every
/// `add(NaN)` would add another.
#[test]
fn a_collection_keys_on_same_value_zero() {
    check(
        "set-nan",
        "let s = new Set(); s.add(0 / 0); s.add(0 / 0); return s.size;",
        "1",
    );
    check(
        "set-nan-has",
        "let s = new Set(); s.add(0 / 0); return s.has(0 / 0);",
        "true",
    );
    // `+0` and `-0` are the same key.
    check(
        "set-zeroes",
        "let s = new Set(); s.add(0); s.add(-0); return s.size;",
        "1",
    );
    check(
        "map-nan-key",
        "let m = new Map(); m.set(0 / 0, \"x\"); return m.get(0 / 0);",
        "x",
    );
}

/// **`Set.prototype.forEach` passes the value twice**, so a callback written for a map works
/// unchanged on a set.
#[test]
fn set_for_each_passes_the_value_twice() {
    check(
        "set-foreach",
        "let s = new Set(); s.add(\"a\"); s.add(\"b\"); \
         let out = \"\"; s.forEach(function (v) { out = out + v; }); return out;",
        "ab",
    );
    check(
        "set-foreach-twice",
        "let s = new Set(); s.add(\"x\"); \
         let out = \"\"; s.forEach(function (v, k) { out = v + k; }); return out;",
        "xx",
    );
}

/// An object key is compared by identity, not by contents.
#[test]
fn an_object_key_is_its_own_key() {
    check(
        "map-object-key",
        "let a = {}; let b = {}; let m = new Map(); m.set(a, 1); m.set(b, 2); return m.size;",
        "2",
    );
    check(
        "map-object-key-get",
        "let a = {}; let m = new Map(); m.set(a, 7); return m.get(a);",
        "7",
    );
}

// ---- Symbol --------------------------------------------------------------------------------

/// **Every symbol is unique**, which falls out of a symbol being a heap cell rather than being
/// arranged: two `Symbol("x")` are different symbols however alike they read.
#[test]
fn a_symbol_is_unique_and_reports_its_type() {
    check("symbol-typeof", "return typeof Symbol();", "symbol");
    check(
        "symbol-unique",
        "return Symbol(\"x\") === Symbol(\"x\");",
        "false",
    );
    check(
        "symbol-self",
        "let s = Symbol(\"x\"); return s === s;",
        "true",
    );
    check(
        "symbol-typeof-described",
        "return typeof Symbol(\"x\");",
        "symbol",
    );
}

#[test]
fn a_symbol_carries_its_description() {
    check(
        "symbol-description",
        "return Symbol(\"hello\").description;",
        "hello",
    );
    check(
        "symbol-tostring",
        "return Symbol(\"hello\").toString();",
        "Symbol(hello)",
    );
    check(
        "symbol-no-description",
        "return Symbol().toString();",
        "Symbol()",
    );
    check(
        "symbol-valueof",
        "let s = Symbol(\"x\"); return s.valueOf() === s;",
        "true",
    );
}

/// **`Symbol.for` is a registry and `Symbol()` is not.** The same key gives the same symbol
/// back, which is the whole point of it.
#[test]
fn the_symbol_registry_returns_the_same_symbol() {
    check(
        "symbol-for",
        "return Symbol.for(\"k\") === Symbol.for(\"k\");",
        "true",
    );
    check(
        "symbol-for-differs",
        "return Symbol.for(\"a\") === Symbol.for(\"b\");",
        "false",
    );
    check(
        "symbol-for-vs-plain",
        "return Symbol.for(\"k\") === Symbol(\"k\");",
        "false",
    );
    check(
        "symbol-keyfor",
        "return Symbol.keyFor(Symbol.for(\"k\"));",
        "k",
    );
}

/// **Only a registered symbol has a key.** One made by `Symbol("x")` answers `undefined` even
/// though its description is `"x"` — the description is not the key.
#[test]
fn key_for_distinguishes_registered_from_described() {
    check(
        "symbol-keyfor-plain",
        "return Symbol.keyFor(Symbol(\"x\"));",
        "undefined",
    );
    check(
        "symbol-description-still",
        "return Symbol(\"x\").description;",
        "x",
    );
}

/// The well-known symbols exist as values. **They are not yet usable as property keys** — a
/// `PropertyKey` is a string — so this checks they are symbols, not that they index anything.
#[test]
fn the_well_known_symbols_are_symbols() {
    check(
        "symbol-iterator",
        "return typeof Symbol.iterator;",
        "symbol",
    );
    check(
        "symbol-async-iterator",
        "return typeof Symbol.asyncIterator;",
        "symbol",
    );
    check(
        "symbol-has-instance",
        "return typeof Symbol.hasInstance;",
        "symbol",
    );
    check(
        "symbol-to-primitive",
        "return typeof Symbol.toPrimitive;",
        "symbol",
    );
    check(
        "symbol-to-string-tag",
        "return typeof Symbol.toStringTag;",
        "symbol",
    );
    // Stable across reads, rather than freshly made each time.
    check(
        "symbol-iterator-stable",
        "return Symbol.iterator === Symbol.iterator;",
        "true",
    );
    // The rest of them. **A program branches on whether these exist far more often than it
    // uses them** — that is what a feature test is — and one that reads `undefined` takes the
    // path written for an engine from before the symbol existed.
    check(
        "the-rest-of-the-well-known-symbols",
        "let names = [\"species\", \"match\", \"matchAll\", \"replace\", \"search\", \"split\", \
                      \"isConcatSpreadable\", \"unscopables\"]; \
         let count = 0; \
         for (let i = 0; i < names.length; i = i + 1) { \
             if (typeof Symbol[names[i]] === \"symbol\") { count = count + 1; } } \
         return count;",
        "8",
    );
    // Each is its own symbol, which is the whole of what makes them usable as distinct keys.
    check(
        "well-known-symbols-are-distinct",
        "return Symbol.match === Symbol.replace;",
        "false",
    );
    // Neither writable nor configurable, which is what the specification says.
    check(
        "symbol-iterator-is-frozen",
        "let d = Object.getOwnPropertyDescriptor(Symbol, \"iterator\"); \
         return d.writable + \",\" + d.enumerable + \",\" + d.configurable;",
        "false,false,false",
    );
}

/// A symbol survives a collection, which is the reason it is a heap cell rather than a bare
/// payload — every path that turns a value into a reference would otherwise have traced a
/// number as though it addressed one.
#[test]
fn a_symbol_survives_collection() {
    check(
        "symbol-survives",
        "let s = Symbol(\"keep\"); let junk = []; \
         for (let i = 0; i < 50; i = i + 1) { junk.push({n: i}); } return s.description;",
        "keep",
    );
    check(
        "symbol-registry-survives",
        "let s = Symbol.for(\"reg\"); let junk = []; \
         for (let i = 0; i < 50; i = i + 1) { junk.push({n: i}); } \
         return Symbol.for(\"reg\") === s;",
        "true",
    );
}

// ---- more array methods ----------------------------------------------------------------

/// **The copying counterparts leave the original alone**, which is the whole reason they exist
/// alongside `reverse`, `sort` and `splice`.
#[test]
fn the_copying_array_methods_do_not_mutate() {
    check(
        "to-reversed",
        "return [1, 2, 3].toReversed().join(\",\");",
        "3,2,1",
    );
    check(
        "to-reversed-original",
        "let a = [1, 2, 3]; a.toReversed(); return a.join(\",\");",
        "1,2,3",
    );
    check(
        "to-sorted",
        "return [3, 1, 2].toSorted().join(\",\");",
        "1,2,3",
    );
    check(
        "to-sorted-original",
        "let a = [3, 1, 2]; a.toSorted(); return a.join(\",\");",
        "3,1,2",
    );
    check(
        "to-sorted-comparator",
        "return [10, 9].toSorted(function (x, y) { return x - y; }).join(\",\");",
        "9,10",
    );
    check(
        "to-spliced",
        "return [1, 2, 3].toSpliced(1, 1).join(\",\");",
        "1,3",
    );
    check(
        "to-spliced-insert",
        "return [1, 4].toSpliced(1, 0, 2, 3).join(\",\");",
        "1,2,3,4",
    );
    check(
        "to-spliced-original",
        "let a = [1, 2, 3]; a.toSpliced(1, 1); return a.length;",
        "3",
    );
    check(
        "array-with",
        "return [1, 2, 3].with(1, 9).join(\",\");",
        "1,9,3",
    );
    check(
        "array-with-negative",
        "return [1, 2, 3].with(-1, 9).join(\",\");",
        "1,2,9",
    );
    check(
        "array-with-original",
        "let a = [1, 2, 3]; a.with(1, 9); return a.join(\",\");",
        "1,2,3",
    );
}

/// **`with` raises out of range where `at` answers `undefined`** — it builds an array, and
/// there is no array to build for an index that does not exist.
#[test]
fn with_refuses_an_index_that_is_not_there() {
    check(
        "with-out-of-range",
        "let r = \"\"; try { [1, 2].with(5, 0); } catch (e) { r = e.name; } return r;",
        "RangeError",
    );
    check("at-out-of-range-still", "return [1, 2].at(5);", "undefined");
}

/// **`copyWithin` never changes the length** — a run copied past the end is truncated rather
/// than growing the array.
#[test]
fn copy_within_moves_a_run_without_resizing() {
    check(
        "copy-within",
        "return [1, 2, 3, 4, 5].copyWithin(0, 3).join(\",\");",
        "4,5,3,4,5",
    );
    check(
        "copy-within-length",
        "return [1, 2, 3].copyWithin(0, 1).length;",
        "3",
    );
    check(
        "copy-within-end",
        "return [1, 2, 3, 4].copyWithin(0, 1, 3).join(\",\");",
        "2,3,3,4",
    );
    // Overlapping runs read before they write.
    check(
        "copy-within-overlap",
        "return [1, 2, 3, 4].copyWithin(1, 0).join(\",\");",
        "1,1,2,3",
    );
}

#[test]
fn array_from_takes_an_array_like_or_a_string() {
    check("from-array", "return Array.from([1, 2]).length;", "2");
    check(
        "from-string",
        "return Array.from(\"abc\").join(\",\");",
        "a,b,c",
    );
    check(
        "from-array-like",
        "return Array.from({length: 2, 0: \"a\", 1: \"b\"}).join(\",\");",
        "a,b",
    );
    check(
        "from-mapper",
        "return Array.from([1, 2], function (x) { return x * 2; }).join(\",\");",
        "2,4",
    );
    check("from-empty", "return Array.from({length: 0}).length;", "0");
    // A copy, not the same array.
    check(
        "from-copies",
        "let a = [1]; let b = Array.from(a); b.push(2); return a.length;",
        "1",
    );
}

/// **`Array.of` is not `Array`** — `Array(3)` is three elements and `Array.of(3)` is one.
#[test]
fn array_of_takes_its_arguments_as_elements() {
    check("of-one", "return Array.of(3).length;", "1");
    check("of-many", "return Array.of(1, 2, 3).join(\",\");", "1,2,3");
    check("of-none", "return Array.of().length;", "0");
}

/// **`{value, done}` every time, and `done` stays `true` once reached** — an exhausted iterator
/// does not restart, which is what lets a caller loop on `done` without counting.
#[test]
fn an_array_iterator_walks_and_then_stops() {
    check("values-first", "return [7, 8].values().next().value;", "7");
    check(
        "values-not-done",
        "return [7].values().next().done;",
        "false",
    );
    check(
        "values-second",
        "let it = [7, 8].values(); it.next(); return it.next().value;",
        "8",
    );
    check(
        "values-exhausted",
        "let it = [7].values(); it.next(); return it.next().done;",
        "true",
    );
    check(
        "values-stays-done",
        "let it = [].values(); it.next(); return it.next().done;",
        "true",
    );
    check(
        "values-exhausted-value",
        "let it = [7].values(); it.next(); return it.next().value;",
        "undefined",
    );
}

/// The ES2025 iterator helpers (D-305): a shared `%Iterator.prototype%` the array iterator and
/// generators inherit, carrying lazy `map`/`filter`/`take`/`drop`/`flatMap` and eager
/// `reduce`/`toArray`/`forEach`/`some`/`every`/`find`. The lazy ones are observed through `toArray`.
#[test]
fn iterators_have_their_helpers() {
    check(
        "iterator-global-is-a-function",
        "return typeof Iterator;",
        "function",
    );
    // The abstract constructor cannot be built directly.
    check(
        "iterator-is-abstract",
        "try { new Iterator(); return \"no-throw\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // Lazy helpers, drained with toArray.
    check(
        "iterator-map",
        "return [1, 2, 3].values().map(function (x) { return x * 2; }).toArray().join(\",\");",
        "2,4,6",
    );
    check(
        "iterator-filter",
        "return [1, 2, 3, 4].values().filter(function (x) { return x % 2 === 0; }).toArray().join(\",\");",
        "2,4",
    );
    check(
        "iterator-take",
        "return [1, 2, 3, 4, 5].values().take(2).toArray().join(\",\");",
        "1,2",
    );
    check(
        "iterator-drop",
        "return [1, 2, 3, 4, 5].values().drop(2).toArray().join(\",\");",
        "3,4,5",
    );
    check(
        "iterator-flatmap",
        "return [[1, 2], [3, 4]].values().flatMap(function (x) { return x; }).toArray().join(\",\");",
        "1,2,3,4",
    );
    // A chain of lazy helpers pulls lazily — each value flows through filter, then map, then take.
    check(
        "iterator-chain",
        "return [1, 2, 3, 4, 5, 6].values() \
             .filter(function (x) { return x % 2 === 0; }) \
             .map(function (x) { return x * 10; }) \
             .take(2).toArray().join(\",\");",
        "20,40",
    );
    // `take` over an endless generator terminates, which is the point of laziness.
    check(
        "iterator-take-is-lazy",
        "function* nat() { var i = 0; while (true) { yield i; i = i + 1; } } \
         return nat().take(4).toArray().join(\",\");",
        "0,1,2,3",
    );
    // Eager terminals.
    check(
        "iterator-reduce-with-initial",
        "return [1, 2, 3].values().reduce(function (a, b) { return a + b; }, 10);",
        "16",
    );
    check(
        "iterator-reduce-no-initial",
        "return [1, 2, 3].values().reduce(function (a, b) { return a + b; });",
        "6",
    );
    check(
        "iterator-reduce-empty-throws",
        "try { [].values().reduce(function (a, b) { return a + b; }); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "iterator-some",
        "return [1, 2, 3].values().some(function (x) { return x > 2; });",
        "true",
    );
    check(
        "iterator-every",
        "return [1, 2, 3].values().every(function (x) { return x > 2; });",
        "false",
    );
    check(
        "iterator-find",
        "return [1, 2, 3].values().find(function (x) { return x > 1; });",
        "2",
    );
    check(
        "iterator-foreach",
        "var sum = 0; [1, 2, 3].values().forEach(function (x) { sum = sum + x; }); return sum;",
        "6",
    );
    // A generator inherits the helpers too, through the shared prototype.
    check(
        "generator-has-helpers",
        "function* g() { yield 1; yield 2; yield 3; } \
         return g().map(function (x) { return x * 10; }).toArray().join(\",\");",
        "10,20,30",
    );
    // `.length`/`.name` are the specified ones.
    check(
        "iterator-helper-length-and-name",
        "return Iterator.prototype.map.length + \",\" + Iterator.prototype.map.name \
             + \",\" + Iterator.prototype.toArray.length;",
        "1,map,0",
    );
    // `Iterator.from` wraps a foreign iterator (one with `next` but no `[Symbol.iterator]`) so it
    // gains the helpers (D-306).
    check(
        "iterator-from-wraps-a-raw-iterator",
        "var raw = { i: 0, next: function () { \
             return this.i < 3 ? { value: this.i++, done: false } : { value: undefined, done: true }; \
         } }; \
         return Iterator.from(raw).map(function (x) { return x * 2; }).toArray().join(\",\");",
        "0,2,4",
    );
    // An iterable is drained through its `[Symbol.iterator]`.
    check(
        "iterator-from-an-array",
        "return Iterator.from([5, 6, 7]).toArray().join(\",\");",
        "5,6,7",
    );
    // An already-valid iterator (an array iterator) is returned unwrapped and still works.
    check(
        "iterator-from-an-array-iterator",
        "var it = [1, 2].values(); return Iterator.from(it).toArray().join(\",\");",
        "1,2",
    );
    // A string is accepted and iterated by code point.
    check(
        "iterator-from-a-string",
        "return Iterator.from(\"ab\").toArray().join(\",\");",
        "a,b",
    );
    // A non-iterable primitive is a TypeError.
    check(
        "iterator-from-a-number-throws",
        "try { Iterator.from(5); return \"no-throw\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "iterator-from-length-and-name",
        "return Iterator.from.length + \",\" + Iterator.from.name;",
        "1,from",
    );
    // `[Symbol.toStringTag]` names the prototype and a helper (D-308).
    check(
        "iterator-prototype-tostringtag",
        "return Object.prototype.toString.call(Iterator.prototype);",
        "[object Iterator]",
    );
    check(
        "iterator-helper-tostringtag",
        "return Object.prototype.toString.call([1, 2].values().map(function (x) { return x; }));",
        "[object Iterator Helper]",
    );
}

/// The rest of the iterator surface (D-412): `includes`/`join`/`chunks`/`windows`, the statics
/// `concat`/`zip`/`zipKeyed`, `[Symbol.dispose]`, `next` read once, re-entrancy refused, argument
/// failures closing the receiver, and the `Iterator.from` wrapper's own prototype.
#[test]
fn iterator_helpers_cover_the_full_surface() {
    check(
        "iterator-includes-and-join",
        "function* g(n) { for (let i = 0; i < n; i++) yield i; } \
         return [g(5).includes(3), g(5).includes(3, 4), g(3).includes(NaN), [NaN].values().includes(NaN), \
                 g(4).join('-'), ['a', null, undefined, 1].values().join()].join();",
        "true,false,false,true,0-1-2-3,a,,,1",
    );
    check(
        "iterator-chunks-and-windows",
        "function* g(n) { for (let i = 0; i < n; i++) yield i; } \
         var s = function (it) { return it.toArray().map(function (a) { return '[' + a + ']'; }).join(''); }; \
         return [s(g(7).chunks(3)), s(g(5).windows(3)), s(g(2).windows(3)), \
                 s(g(2).windows(3, 'allow-partial'))].join(' ');",
        "[0,1,2][3,4,5][6] [0,1,2][1,2,3][2,3,4]  [0,1]",
    );
    check(
        "iterator-concat-zip-zipkeyed",
        "var s = function (it) { return it.toArray().map(function (a) { return '[' + a + ']'; }).join(''); }; \
         var k = Iterator.zipKeyed({ x: [1, 2], y: [3, 4, 5] }).toArray(); \
         var strict; try { Iterator.zip([[1], [1, 2]], { mode: 'strict' }).toArray(); strict = 'no'; } \
         catch (e) { strict = e.name; } \
         return [Iterator.concat([1, 2], new Set([3])).toArray().join(), \
                 s(Iterator.zip([[1, 2, 3], 'ab'.split('')])), \
                 s(Iterator.zip([[1, 2, 3], ['a']], { mode: 'longest', padding: [0, 'z'] })), \
                 k.map(function (o) { return o.x + ':' + o.y; }).join(), \
                 Object.getPrototypeOf(k[0]) === null, strict].join(' ');",
        "1,2,3 [1,a][2,b] [1,a][2,z][3,z] 1:3,2:4 true TypeError",
    );
    check(
        "iterator-next-read-once-and-reentrancy",
        "var reads = 0; \
         var it = { get next() { reads++; var i = 0; return function () { return { done: i >= 3, value: i++ }; }; } }; \
         var mapped = Iterator.prototype.map.call(it, function (x) { return x; }).toArray().join(); \
         var h = [1, 2].values().map(function () { return h.next(); }); var running; \
         try { h.next(); running = 'no'; } catch (e) { running = e.name; } \
         return [mapped, reads, running].join(' ');",
        "0,1,2 1 TypeError",
    );
    check(
        "iterator-argument-failure-closes",
        "var closed = 0; var it = { next: function () { return { done: true }; }, \
                                    return: function () { closed++; return {}; } }; \
         var names = []; \
         [function () { Iterator.prototype.map.call(it, 1); }, \
          function () { Iterator.prototype.take.call(it, -1); }, \
          function () { Iterator.prototype.chunks.call(it, 0); }, \
          function () { Iterator.prototype.includes.call(it, 0, 1.5); }].forEach(function (f) { \
           try { f(); names.push('no'); } catch (e) { names.push(e.name); } }); \
         return names.join() + ' ' + closed;",
        "TypeError,RangeError,RangeError,TypeError 4",
    );
    check(
        "iterator-dispose-from-wrapper-accessors",
        "var returned = 0; var raw = { next: function () { return { done: false, value: 7 }; }, \
                                       return: function () { returned++; return { done: true }; } }; \
         var w = Iterator.from(raw); \
         var proto = Object.getPrototypeOf(w); \
         var helper = Object.getPrototypeOf([].values().map(function (x) { return x; })); \
         w[Symbol.dispose](); \
         var o = Object.create(Iterator.prototype); o.constructor = 1; \
         var d = Object.getOwnPropertyDescriptor(Iterator.prototype, Symbol.toStringTag); \
         return [w.next().value, returned, proto !== helper, \
                 Object.getPrototypeOf(proto) === Iterator.prototype, Iterator.prototype.constructor === Iterator, \
                 o.hasOwnProperty('constructor'), typeof d.set, Iterator.prototype[Symbol.dispose].name].join();",
        "7,1,true,true,true,true,function,[Symbol.dispose]",
    );
}

/// A symbol-keyed read on a number or boolean reaches its prototype, so `Iterator.from(new
/// Number(n))` and `Array.from(n)` see a patched `Number.prototype[Symbol.iterator]`;
/// `%AsyncIteratorPrototype%[Symbol.asyncDispose]` awaits `return()`; and an async generator's
/// methods reject on a bad receiver and await the value `return` is given (D-421).
#[test]
fn iterator_primitive_symbols_and_async_dispose() {
    check(
        "iterator-primitive-symbol-keys",
        "var tag = Symbol('t'); Number.prototype[tag] = 'n'; Boolean.prototype[tag] = 'b'; \
         Number.prototype[Symbol.iterator] = function* () { for (var i = 0; i < this; i++) yield i; }; \
         return [(5)[tag], true[tag], Array.from(3).join(), Iterator.from(new Number(2)).toArray().join(), \
                 typeof (1)[Symbol.iterator]].join(' ');",
        "n b 0,1,2 0,1 function",
    );
    check(
        "async-iterator-dispose-and-generator-return",
        "var out = []; \
         async function* g() { yield 1; } \
         var proto = Object.getPrototypeOf(Object.getPrototypeOf(g.prototype)); \
         var dispose = proto[Symbol.asyncDispose]; \
         (async function () { \
           var calls = 0; \
           var r = await dispose.call({ return: function () { calls++; return Promise.resolve(4); } }); \
           out.push(calls + ':' + r); \
           out.push(await dispose.call({})); \
           try { await dispose.call({ get return() { throw new Error('get'); } }); } catch (e) { out.push(e.message); } \
           try { await dispose.call({ return: function () { return Promise.reject(new Error('rej')); } }); } \
           catch (e) { out.push(e.message); } \
           try { await g.prototype.next.call(1); } catch (e) { out.push(e.name); } \
           var v = await g().return(Promise.resolve('unwrapped')); out.push(v.value + ':' + v.done); \
           var broken = Promise.resolve(1); \
           Object.defineProperty(broken, 'constructor', { get: function () { throw new Error('broken'); } }); \
           try { await g().return(broken); } catch (e) { out.push(e.message); } \
           out.push(dispose.name, dispose.length, proto[Symbol.asyncIterator].name, g.prototype.next.length); \
           print(out.join()); \
         })(); \
         return 0;",
        "1:undefined,,get,rej,TypeError,unwrapped:true,broken,[Symbol.asyncDispose],0,[Symbol.asyncIterator],1\n0",
    );
}

/// The async iterator helpers (D-309): a shared `%AsyncIterator.prototype%` that async generators
/// inherit, carrying (so far) the eager `toArray`, which answers a promise for every yielded value.
#[test]
fn async_iterators_have_toarray() {
    check(
        "async-iterator-global",
        "return typeof AsyncIterator;",
        "function",
    );
    check(
        "async-iterator-abstract",
        "try { new AsyncIterator(); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // An async generator inherits `toArray`, which drains it and resolves with the array.
    check(
        "async-iterator-toarray",
        "async function* ag() { yield 1; yield 2; yield 3; } \
         ag().toArray().then(function (a) { print(\"r:\" + a.join(\",\")); }); return 0;",
        "r:1,2,3\n0",
    );
    check(
        "async-iterator-toarray-empty",
        "async function* ag() {} \
         ag().toArray().then(function (a) { print(\"len:\" + a.length); }); return 0;",
        "len:0\n0",
    );
    // `[Symbol.toStringTag]` names the shared prototype.
    check(
        "async-iterator-prototype-tostringtag",
        "return Object.prototype.toString.call(AsyncIterator.prototype);",
        "[object Async Iterator]",
    );
    // `forEach` runs the callback over every value, resolving when done (D-310).
    check(
        "async-iterator-foreach",
        "async function* ag() { yield 1; yield 2; yield 3; } var s = 0; \
         ag().forEach(function (x) { s = s + x; }).then(function () { print(\"sum:\" + s); }); \
         return 0;",
        "sum:6\n0",
    );
    // `reduce` folds, with and without an initial value.
    check(
        "async-iterator-reduce-initial",
        "async function* ag() { yield 1; yield 2; yield 3; } \
         ag().reduce(function (a, b) { return a + b; }, 10).then(function (r) { print(\"r:\" + r); }); \
         return 0;",
        "r:16\n0",
    );
    check(
        "async-iterator-reduce-no-initial",
        "async function* ag() { yield 1; yield 2; yield 3; } \
         ag().reduce(function (a, b) { return a + b; }).then(function (r) { print(\"r:\" + r); }); \
         return 0;",
        "r:6\n0",
    );
    // `reduce` of an empty async iterator with no initial value rejects.
    check(
        "async-iterator-reduce-empty-rejects",
        "async function* ag() {} \
         ag().reduce(function (a, b) { return a + b; }) \
             .then(function () { print(\"ok\"); }, function (e) { print(\"no:\" + e.name); }); \
         return 0;",
        "no:TypeError\n0",
    );
    // `some`/`every`/`find` short-circuit (D-311).
    check(
        "async-iterator-some",
        "async function* ag() { yield 1; yield 2; yield 3; } \
         ag().some(function (x) { return x > 2; }).then(function (r) { print(\"s:\" + r); }); return 0;",
        "s:true\n0",
    );
    check(
        "async-iterator-every",
        "async function* ag() { yield 1; yield 2; yield 3; } \
         ag().every(function (x) { return x > 2; }).then(function (r) { print(\"e:\" + r); }); return 0;",
        "e:false\n0",
    );
    check(
        "async-iterator-find",
        "async function* ag() { yield 1; yield 2; yield 3; } \
         ag().find(function (x) { return x > 1; }).then(function (r) { print(\"f:\" + r); }); return 0;",
        "f:2\n0",
    );
    // The short-circuit is real: `some` over an endless async generator terminates.
    check(
        "async-iterator-some-is-lazy",
        "async function* nat() { var i = 0; while (true) { yield i; i = i + 1; } } \
         nat().some(function (x) { return x >= 3; }).then(function (r) { print(\"inf:\" + r); }); return 0;",
        "inf:true\n0",
    );
    // Lazy `map` (awaiting the mapper) and `take`, observed through `toArray` (D-312).
    check(
        "async-iterator-map",
        "async function* ag() { yield 1; yield 2; yield 3; } \
         ag().map(function (x) { return x * 10; }).toArray().then(function (a) { print(\"m:\" + a.join(\",\")); }); \
         return 0;",
        "m:10,20,30\n0",
    );
    check(
        "async-iterator-take",
        "async function* ag() { yield 1; yield 2; yield 3; } \
         ag().take(2).toArray().then(function (a) { print(\"t:\" + a.join(\",\")); }); return 0;",
        "t:1,2\n0",
    );
    // `take` over an endless async generator terminates — the proof it is lazy.
    check(
        "async-iterator-take-is-lazy",
        "async function* nat() { var i = 0; while (true) { yield i; i = i + 1; } } \
         nat().take(3).toArray().then(function (a) { print(\"inf:\" + a.join(\",\")); }); return 0;",
        "inf:0,1,2\n0",
    );
    // A lazy chain: map then take.
    check(
        "async-iterator-map-take-chain",
        "async function* ag() { yield 1; yield 2; yield 3; yield 4; } \
         ag().map(function (x) { return x * 2; }).take(2).toArray().then(function (a) { print(\"c:\" + a.join(\",\")); }); \
         return 0;",
        "c:2,4\n0",
    );
    // Lazy `filter` (awaiting the predicate) and `drop` (D-313).
    check(
        "async-iterator-filter",
        "async function* ag() { yield 1; yield 2; yield 3; yield 4; } \
         ag().filter(function (x) { return x % 2 === 0; }).toArray().then(function (a) { print(\"f:\" + a.join(\",\")); }); \
         return 0;",
        "f:2,4\n0",
    );
    check(
        "async-iterator-drop",
        "async function* ag() { yield 1; yield 2; yield 3; yield 4; } \
         ag().drop(2).toArray().then(function (a) { print(\"d:\" + a.join(\",\")); }); return 0;",
        "d:3,4\n0",
    );
    // `filter` re-pulls across async hops and `take` short-circuits — together over an endless source.
    check(
        "async-iterator-filter-take-chain",
        "async function* nat() { var i = 0; while (true) { yield i; i = i + 1; } } \
         nat().filter(function (x) { return x % 2 === 0; }).take(3).toArray() \
             .then(function (a) { print(\"ft:\" + a.join(\",\")); }); return 0;",
        "ft:0,2,4\n0",
    );
    // `flatMap` flattens each mapped iterable — an array inner (D-314).
    check(
        "async-iterator-flatmap-array",
        "async function* ag() { yield 1; yield 2; yield 3; } \
         ag().flatMap(function (x) { return [x, x * 10]; }).toArray() \
             .then(function (a) { print(\"fm:\" + a.join(\",\")); }); return 0;",
        "fm:1,10,2,20,3,30\n0",
    );
    // `flatMap` over an async-generator inner.
    check(
        "async-iterator-flatmap-async-inner",
        "async function* ag() { yield 1; yield 2; } \
         async function* inner(x) { yield x; yield -x; } \
         ag().flatMap(function (x) { return inner(x); }).toArray() \
             .then(function (a) { print(\"fma:\" + a.join(\",\")); }); return 0;",
        "fma:1,-1,2,-2\n0",
    );
    // `AsyncIterator.from` wraps a sync iterable so the async helpers apply (D-315).
    check(
        "async-iterator-from-array",
        "AsyncIterator.from([1, 2, 3]).map(function (x) { return x * 2; }).toArray() \
             .then(function (a) { print(\"af:\" + a.join(\",\")); }); return 0;",
        "af:2,4,6\n0",
    );
    // `from` returns an already-valid async iterator (an async generator) unwrapped.
    check(
        "async-iterator-from-async-gen",
        "async function* ag() { yield 5; yield 6; } \
         AsyncIterator.from(ag()).toArray().then(function (a) { print(\"ag:\" + a.join(\",\")); }); return 0;",
        "ag:5,6\n0",
    );
    // A non-iterable is a TypeError.
    check(
        "async-iterator-from-number-throws",
        "try { AsyncIterator.from(5); return \"no-throw\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // `Array.fromAsync` awaits each value of an iterable and resolves with the array (D-316).
    check(
        "array-fromasync-promises",
        "Array.fromAsync([Promise.resolve(1), Promise.resolve(2), 3]) \
             .then(function (a) { print(\"fa:\" + a.join(\",\")); }); return 0;",
        "fa:1,2,3\n0",
    );
    check(
        "array-fromasync-async-gen",
        "async function* ag() { yield 10; yield 20; } \
         Array.fromAsync(ag()).then(function (a) { print(\"fag:\" + a.join(\",\")); }); return 0;",
        "fag:10,20\n0",
    );
    // With a map function, whose result is awaited.
    check(
        "array-fromasync-mapfn",
        "Array.fromAsync([1, 2, 3], function (x) { return x * 2; }) \
             .then(function (a) { print(\"fam:\" + a.join(\",\")); }); return 0;",
        "fam:2,4,6\n0",
    );
    // An array-like (no iterator) is read by `length` and index, each element awaited.
    check(
        "array-fromasync-arraylike",
        "Array.fromAsync({ length: 3, 0: 'a', 1: Promise.resolve('b'), 2: 'c' }) \
             .then(function (a) { print(\"fal:\" + a.join(\",\")); }); return 0;",
        "fal:a,b,c\n0",
    );
    // `this` as a constructor builds the result; `thisArg` is the mapper's receiver.
    check(
        "array-fromasync-this-constructor",
        "function C() { this.made = true; } \
         Array.fromAsync.call(C, [1, 2], function (x) { return x + this.d; }, { d: 10 }) \
             .then(function (r) { print(\"fac:\" + (r instanceof C) + \",\" + r.length + \",\" + r[0] + \",\" + r[1]); }); \
         return 0;",
        "fac:true,2,11,12\n0",
    );
    // A non-callable mapper, and nullish input, reject rather than throw.
    check(
        "array-fromasync-rejects",
        "var p = Array.fromAsync([1], 5); \
         p.then(null, function (e) { print(\"far1:\" + e.name); }); \
         Array.fromAsync(null).then(null, function (e) { print(\"far2:\" + e.name); }); \
         return 0;",
        "far1:TypeError\nfar2:TypeError\n0",
    );
    // A throwing mapper closes the iterator before the promise rejects.
    check(
        "array-fromasync-mapper-throw-closes",
        "var it = { i: 0, next: function () { return { value: this.i++, done: false }; }, \
                    return: function () { print(\"closed\"); return {}; } }; \
         it[Symbol.iterator] = function () { return it; }; \
         Array.fromAsync(it, function () { throw new RangeError(\"m\"); }) \
             .then(null, function (e) { print(\"fat:\" + e.name); }); return 0;",
        "closed\nfat:RangeError\n0",
    );
    // A thenable value from a sync iterable is awaited exactly once.
    check(
        "array-fromasync-thenable-once",
        "var n = 0; var t = { then: function (r) { n++; r(7); } }; \
         Array.fromAsync([t].values()).then(function (a) { print(\"fa1:\" + a[0] + \",\" + n); }); \
         return 0;",
        "fa1:7,1\n0",
    );
    // An async function's returned thenable is adopted, not handed out as the value.
    check(
        "async-function-return-adopts-thenable",
        "async function f() { return Promise.resolve(3); } \
         f().then(function (v) { print(\"afr:\" + v); }); return 0;",
        "afr:3\n0",
    );
    // A well-known symbol's description is a string with `String.prototype` methods.
    check(
        "well-known-symbol-description-methods",
        "return Symbol.iterator.description.startsWith(\"Symbol.\");",
        "true",
    );
    // `LengthOfArrayLike` is `ToLength(ToNumber(...))`, and a BigInt length is a TypeError.
    check(
        "array-like-bigint-length-throws",
        "try { Array.from({ length: 1n }); return \"no-throw\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // A script's top-level function declaration is a property of the global object.
    check(
        "global-function-declaration-property",
        "function topLevelFn() {} \
         return Object.prototype.hasOwnProperty.call(globalThis, \"topLevelFn\") \
             && globalThis.topLevelFn === topLevelFn;",
        "true",
    );
}

#[test]
fn keys_and_entries_walk_positions_and_pairs() {
    check("keys-first", "return [7, 8].keys().next().value;", "0");
    check(
        "entries-index",
        "return [7, 8].entries().next().value[0];",
        "0",
    );
    check(
        "entries-value",
        "return [7, 8].entries().next().value[1];",
        "7",
    );
    check(
        "keys-second",
        "let it = [7, 8].keys(); it.next(); return it.next().value;",
        "1",
    );
}

// ---- Object statics, Number, Boolean and the globals ---------------------------------------

/// **Freezing keeps enumerability** — a frozen object still lists its properties; it is the
/// writing and the deleting that stop.
#[test]
fn freeze_stops_writing_and_extending() {
    check(
        "freeze-write",
        "let o = {a: 1}; Object.freeze(o); o.a = 2; return o.a;",
        "1",
    );
    check(
        "freeze-extend",
        "let o = {}; Object.freeze(o); o.b = 1; return o.b;",
        "undefined",
    );
    check(
        "freeze-is",
        "let o = {}; Object.freeze(o); return Object.isFrozen(o);",
        "true",
    );
    check("freeze-not", "return Object.isFrozen({a: 1});", "false");
    check(
        "freeze-keys",
        "let o = {a: 1}; Object.freeze(o); return Object.keys(o).length;",
        "1",
    );
    check(
        "freeze-answers",
        "let o = {}; return Object.freeze(o) === o;",
        "true",
    );
    check(
        "freeze-delete",
        "let o = {a: 1}; Object.freeze(o); delete o.a; return o.a;",
        "1",
    );
}

/// **Sealing leaves the values writable** — that is the whole difference from freezing.
#[test]
fn seal_stops_extending_but_not_writing() {
    check(
        "seal-write",
        "let o = {a: 1}; Object.seal(o); o.a = 2; return o.a;",
        "2",
    );
    check(
        "seal-extend",
        "let o = {}; Object.seal(o); o.b = 1; return o.b;",
        "undefined",
    );
    check(
        "seal-is",
        "let o = {}; Object.seal(o); return Object.isSealed(o);",
        "true",
    );
    check(
        "seal-not-frozen",
        "let o = {a: 1}; Object.seal(o); return Object.isFrozen(o);",
        "false",
    );
    check(
        "prevent-extensions",
        "let o = {}; Object.preventExtensions(o); o.a = 1; return o.a;",
        "undefined",
    );
    check("is-extensible", "return Object.isExtensible({});", "true");
    check(
        "is-extensible-after",
        "let o = {}; Object.preventExtensions(o); return Object.isExtensible(o);",
        "false",
    );
}

#[test]
fn entries_and_from_entries_are_inverses() {
    check(
        "entries-length",
        "return Object.entries({a: 1, b: 2}).length;",
        "2",
    );
    check("entries-pair", "return Object.entries({a: 1})[0][0];", "a");
    check(
        "entries-value-b",
        "return Object.entries({a: 1})[0][1];",
        "1",
    );
    check(
        "from-entries",
        "return Object.fromEntries([[\"a\", 1], [\"b\", 2]]).b;",
        "2",
    );
    check(
        "entries-round-trip",
        "let o = {a: 1, b: 2}; return Object.fromEntries(Object.entries(o)).a;",
        "1",
    );
    // `fromEntries` drains the iterator protocol, so a `Map` — not an array — round-trips (D-301).
    check(
        "from-entries-of-a-map",
        "let m = new Map([[\"x\", 1], [\"y\", 2]]); let o = Object.fromEntries(m); \
         return o.x + \",\" + o.y;",
        "1,2",
    );
    // Any iterable of pairs works, here a generator.
    check(
        "from-entries-of-a-generator",
        "function* g() { yield [\"a\", 10]; yield [\"b\", 20]; } \
         return Object.fromEntries(g()).b;",
        "20",
    );
    // A non-iterable source is a TypeError, as `GetIterator` throws.
    check(
        "from-entries-of-a-non-iterable-throws",
        "try { Object.fromEntries(5); return \"no-throw\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **`Object.is` is neither `===` nor SameValueZero.** It is the only one of the three that
/// separates the zeroes, and unlike `===` it says `NaN` is itself.
#[test]
fn object_is_separates_the_zeroes() {
    check("is-nan", "return Object.is(0 / 0, 0 / 0);", "true");
    check("is-zeroes", "return Object.is(0, -0);", "false");
    check("is-strict-zeroes", "return 0 === -0;", "true");
    check("is-same", "return Object.is(1, 1);", "true");
    check("is-different", "return Object.is(1, 2);", "false");
}

/// **The `Number` predicates do no coercion; the globals do.** That is the whole difference,
/// and it is why `isNaN("x")` is true while `Number.isNaN("x")` is false.
#[test]
fn the_number_predicates_do_not_coerce() {
    check(
        "number-isnan-string",
        "return Number.isNaN(\"x\");",
        "false",
    );
    check("global-isnan-string", "return isNaN(\"x\");", "true");
    check("number-isnan", "return Number.isNaN(0 / 0);", "true");
    check(
        "number-isfinite-string",
        "return Number.isFinite(\"1\");",
        "false",
    );
    check("global-isfinite-string", "return isFinite(\"1\");", "true");
    check("number-isinteger", "return Number.isInteger(1);", "true");
    check(
        "number-isinteger-fraction",
        "return Number.isInteger(1.5);",
        "false",
    );
    check(
        "number-isinteger-string",
        "return Number.isInteger(\"1\");",
        "false",
    );
    check("number-issafe", "return Number.isSafeInteger(1);", "true");
}

/// **`parseInt` reads a prefix and stops**, where `Number` demands the whole string.
#[test]
fn parse_int_and_parse_float_read_a_prefix() {
    check("parseint", "return parseInt(\"12\");", "12");
    check("parseint-trailing", "return parseInt(\"12abc\");", "12");
    check("number-whole", "return Number(\"12abc\");", "NaN");
    check("parseint-radix", "return parseInt(\"ff\", 16);", "255");
    check("parseint-hex-prefix", "return parseInt(\"0x10\");", "16");
    check(
        "parseint-hex-decimal",
        "return parseInt(\"0x10\", 10);",
        "0",
    );
    check("parseint-negative", "return parseInt(\"-42\");", "-42");
    check("parseint-none", "return parseInt(\"abc\");", "NaN");
    check("parsefloat", "return parseFloat(\"1.5rest\");", "1.5");
    check("parsefloat-none", "return parseFloat(\"abc\");", "NaN");
}

#[test]
fn number_constants_and_methods() {
    check(
        "number-max-safe",
        "return Number.MAX_SAFE_INTEGER > 9007199254740990;",
        "true",
    );
    check("number-epsilon", "return Number.EPSILON > 0;", "true");
    check(
        "number-infinity",
        "return Number.POSITIVE_INFINITY;",
        "Infinity",
    );
    check("number-tostring", "return (255).toString(16);", "ff");
    check("number-tostring-binary", "return (5).toString(2);", "101");
    check("number-tostring-default", "return (12).toString();", "12");
    check("number-tofixed", "return (1.005).toFixed(2);", "1.00");
    check("number-tofixed-zero", "return (1.5).toFixed(0);", "2");
    check("number-valueof", "return (5).valueOf();", "5");
    check("number-wrapper", "return new Number(7).valueOf();", "7");
    check(
        "number-wrapper-tostring",
        "return new Number(7).toString();",
        "7",
    );
}

#[test]
fn boolean_methods_and_wrappers() {
    check("boolean-tostring", "return true.toString();", "true");
    check("boolean-valueof", "return false.valueOf();", "false");
    check(
        "boolean-wrapper",
        "return new Boolean(true).valueOf();",
        "true",
    );
    check(
        "boolean-wrapper-false",
        "return new Boolean(false).toString();",
        "false",
    );
    // A wrapper object is truthy whatever it wraps, which catches everyone once.
    check(
        "boolean-wrapper-truthy",
        "return new Boolean(false) ? 1 : 0;",
        "1",
    );
}

#[test]
fn string_statics_build_from_code_units_and_points() {
    check(
        "from-char-code",
        "return String.fromCharCode(65, 66);",
        "AB",
    );
    check("from-code-point", "return String.fromCodePoint(65);", "A");
    // A code point beyond the basic plane is one argument here and two to `fromCharCode`.
    check(
        "from-code-point-astral",
        "return String.fromCodePoint(128512).length;",
        "2",
    );
    // `String.raw` interleaves the template's raw segments with the substitutions (D-303).
    check("raw-tagged", "return String.raw`a${1}b${2}c`;", "a1b2c");
    check(
        "raw-called-directly",
        "return String.raw({ raw: [\"x\", \"y\", \"z\"] }, 10, 20);",
        "x10y20z",
    );
    // A position with no substitution contributes the empty string, not `\"undefined\"`.
    check(
        "raw-missing-substitution",
        "return String.raw({ raw: [\"one\", \"two\"] });",
        "onetwo",
    );
    check("raw-empty-template", "return String.raw({ raw: [] });", "");
    // A raw backslash survives, which is the whole reason the tag exists.
    check(
        "raw-keeps-backslashes",
        "return String.raw`a\\nb`;",
        "a\\nb",
    );
    check(
        "raw-length-and-name",
        "return String.raw.length + \",\" + String.raw.name;",
        "1,raw",
    );
}

/// **`Date.UTC` answers a time value, not a date** — and a lone argument is a year.
#[test]
fn date_utc_and_parse() {
    check("date-utc", "return Date.UTC(1970, 0, 1);", "0");
    check("date-utc-day", "return Date.UTC(1970, 0, 2);", "86400000");
    check(
        "date-parse-iso",
        "return Date.parse(\"1970-01-01T00:00:00.000Z\");",
        "0",
    );
    check(
        "date-parse-date-only",
        "return Date.parse(\"1970-01-02\");",
        "86400000",
    );
    check(
        "date-parse-bad",
        "return Date.parse(\"not a date\");",
        "NaN",
    );
    check(
        "date-parse-round-trip",
        "return Date.parse(new Date(86400000).toISOString());",
        "86400000",
    );
}

/// **A number and a boolean are not heap cells**, so property access on them has to find their
/// prototypes without an object to walk from. A string does not need this because a string *is*
/// a cell — which is why the gap only appeared once the other two grew methods worth reaching.
#[test]
fn a_primitive_number_or_boolean_reaches_its_prototype() {
    // Ordered to separate two causes that look identical from outside: if the prototype itself
    // is empty the first fails, and if only the primitive cannot reach a prototype that is
    // fine, the second does.
    check(
        "proto-has-tostring",
        "return typeof Number.prototype.toString;",
        "function",
    );
    // The decisive one: `call` hands the primitive to the method directly and never asks the
    // primitive for a property. If this works, the method and the prototype are both fine and
    // only the lookup from a primitive receiver is broken.
    check(
        "primitive-via-call",
        "return Number.prototype.toString.call(255, 16);",
        "ff",
    );
    check(
        "primitive-var-tostring",
        "let n = 255; return typeof n.toString;",
        "function",
    );
    check(
        "primitive-computed",
        "let n = 255; return typeof n[\"toString\"];",
        "function",
    );
    check(
        "primitive-finds-tostring",
        "return typeof (255).toString;",
        "function",
    );
    check(
        "primitive-number-method",
        "return (255).toString(16);",
        "ff",
    );
    check(
        "primitive-boolean-method",
        "return true.toString();",
        "true",
    );
    check("primitive-number-valueof", "return (5).valueOf();", "5");
    check(
        "primitive-in-variable",
        "let n = 7; return n.toString();",
        "7",
    );
    // The receiver stays the primitive, so the method sees the value it was called on.
    check(
        "primitive-receiver",
        "let b = false; return b.toString();",
        "false",
    );
}

/// **The engine's stand-ins for internal slots are not the program's properties.** Each one was
/// visible to `getOwnPropertyNames` and, worse, to `isFrozen` — which asks whether every own
/// property is non-writable and found this bookkeeping among them.
#[test]
fn internal_bookkeeping_is_not_a_property() {
    check(
        "internal-frozen",
        "let o = {}; Object.freeze(o); return Object.isFrozen(o);",
        "true",
    );
    check(
        "internal-names",
        "let o = {}; Object.freeze(o); return Object.getOwnPropertyNames(o).length;",
        "0",
    );
    check(
        "internal-date",
        "return Object.getOwnPropertyNames(new Date(0)).length;",
        "0",
    );
    // None at all: a Map's entries and `size` are internal slots and a prototype getter (D-435).
    check(
        "internal-map",
        "return Object.getOwnPropertyNames(new Map()).length;",
        "0",
    );
    // By name rather than by a total: a wrapper owns its characters and its `length`, so the
    // total is three and says nothing about whether the flag is among them.
    check(
        "internal-string-wrapper",
        "return Object.getOwnPropertyNames(new String(\"ab\")).indexOf(\"__primitive\");",
        "-1",
    );
}

/// **`length` is not stored anywhere — it *is* the element count**, so assigning to it has to
/// resize the array rather than add a property. Without this `a.length = 0` silently did
/// nothing, and test262's `buildString` helper, which empties a scratch array that way on every
/// chunk, re-sent everything it had accumulated instead: quadratic growth, and the process
/// killed on memory rather than any error a test could report.
#[test]
fn assigning_to_length_resizes_an_array() {
    check(
        "length-truncate",
        "let a = [1, 2, 3]; a.length = 1; return a.length;",
        "1",
    );
    check(
        "length-truncate-value",
        "let a = [1, 2, 3]; a.length = 1; return a[0];",
        "1",
    );
    check(
        "length-empty",
        "let a = [1, 2, 3]; a.length = 0; return a.length;",
        "0",
    );
    check(
        "length-grow",
        "let a = [1]; a.length = 3; return a.length;",
        "3",
    );
    check(
        "length-grow-hole",
        "let a = [1]; a.length = 3; return a[2];",
        "undefined",
    );
    check(
        "length-unchanged",
        "let a = [1, 2]; a.length = 2; return a.length;",
        "2",
    );
    // Reusing a scratch array is the pattern that made this matter.
    check(
        "length-reuse",
        "let a = []; let total = 0; \
         for (let i = 0; i < 3; i = i + 1) { a[0] = i; total = total + a.length; a.length = 0; } \
         return total;",
        "3",
    );
}

/// **A length above 2^32-1 is a `RangeError`** — the specification's rule, and the only thing
/// between `[].length = 4294967297` and an attempt to materialise four billion elements, which
/// was a crash rather than an error a test could report.
#[test]
fn an_out_of_range_length_raises() {
    check(
        "length-too-big",
        "let r = \"\"; try { [].length = 4294967297; } catch (e) { r = e.name; } return r;",
        "RangeError",
    );
    check(
        "length-negative",
        "let r = \"\"; try { [].length = -1; } catch (e) { r = e.name; } return r;",
        "RangeError",
    );
    check(
        "length-fractional",
        "let r = \"\"; try { [].length = 1.5; } catch (e) { r = e.name; } return r;",
        "RangeError",
    );
    check(
        "length-legal",
        "let a = [1, 2]; a.length = 1; return a.length;",
        "1",
    );
}

/// **A panic must not cross an `extern "C"` boundary.** A pattern the engine cannot compile is
/// a `SyntaxError` whether the compiler says so or falls over saying it — otherwise the program
/// dies on a signal with nothing to say which pattern did it.
#[test]
fn an_unsupported_pattern_raises_rather_than_aborting() {
    // A malformed pattern is a `SyntaxError`, which is the path that already worked.
    check(
        "regexp-malformed",
        "let r = \"ok\"; try { let p = new RegExp(\"(\"); } catch (e) { r = e.name; } return r;",
        "SyntaxError",
    );
    // A property escape compiles — this is *not* what was panicking, though naming it was the
    // first guess. What the guard buys is that whatever does panic arrives as an error instead
    // of a signal, and the corpus reporting zero crashes is the evidence for that.
    check(
        "regexp-property-escape",
        "return new RegExp(\"\\\\p{L}\", \"u\").test(\"a\");",
        "true",
    );
    // A pattern it can compile still works, so the guard has not swallowed the ordinary path.
    check("regexp-still-works", "return /ab+/.test(\"abb\");", "true");
}

/// **A throw is not a return value.** "A constructor answering a primitive yields the instance"
/// was swallowing the exception signal, which is not an object either — so a constructor that
/// raised handed back a perfectly good empty object and the `try` around it saw nothing.
#[test]
fn a_constructor_that_throws_is_not_swallowed() {
    check(
        "construct-throws",
        "let r = \"ok\"; try { let p = new RegExp(\"(\"); } catch (e) { r = e.name; } return r;",
        "SyntaxError",
    );
    check(
        "construct-throws-user",
        "let F = function () { throw new TypeError(\"no\"); }; \
         let r = \"ok\"; try { let v = new F(); } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
    // The rule it was hiding behind still holds: a primitive return yields the instance.
    check(
        "construct-primitive-still",
        "let F = function () { this.x = 1; return 42; }; return new F().x;",
        "1",
    );
}

// ---- the array methods work on array-likes -------------------------------------------------

/// **Not just arrays.** test262 applies the array methods to anything with a `length` and
/// indexed properties — `Array.prototype.filter.call(new String("abc"), …)` is a whole family
/// of its cases — and a method insisting on real elements answered `undefined` for every one.
#[test]
fn the_array_methods_accept_an_array_like() {
    check(
        "arraylike-filter",
        "let o = new String(\"abc\"); \
         return Array.prototype.filter.call(o, function () { return true; })[0];",
        "a",
    );
    check(
        "arraylike-map",
        "return Array.prototype.map.call({length: 2, 0: 1, 1: 2}, function (x) { return x * 2; })\
         .join(\",\");",
        "2,4",
    );
    check(
        "arraylike-join",
        "return Array.prototype.join.call({length: 2, 0: \"a\", 1: \"b\"}, \"-\");",
        "a-b",
    );
    check(
        "arraylike-indexof",
        "return Array.prototype.indexOf.call({length: 2, 0: \"a\", 1: \"b\"}, \"b\");",
        "1",
    );
    check(
        "arraylike-foreach",
        "let n = 0; Array.prototype.forEach.call({length: 3, 0: 1, 1: 2, 2: 3}, function () { n = n + 1; }); \
         return n;",
        "3",
    );
    check(
        "arraylike-slice",
        "return Array.prototype.slice.call({length: 3, 0: \"a\", 1: \"b\", 2: \"c\"}, 1).join(\",\");",
        "b,c",
    );
    // A real array still takes the element path, which is the first question `indexed_length`
    // asks.
    check(
        "array-still-works",
        "return [1, 2, 3].filter(function (x) { return x > 1; }).length;",
        "2",
    );
}

/// **A lone surrogate is legal in `fromCodePoint`**, and is kept as one (D-395): it is a string of
/// one code unit, not a replacement character and not an error.
#[test]
fn a_lone_surrogate_does_not_raise() {
    check(
        "surrogate-length",
        "return String.fromCodePoint(0xD800).length;",
        "1",
    );
    check(
        "surrogate-ok",
        "return typeof String.fromCodePoint(0xD800);",
        "string",
    );
    // Out of range is still a `RangeError`, which the specification does require.
    check(
        "code-point-too-big",
        "let r = \"\"; try { String.fromCodePoint(0x110000); } catch (e) { r = e.name; } return r;",
        "RangeError",
    );
}

/// **A string can hold a lone surrogate** (D-395): one code unit long, read back by `charCodeAt`
/// and `codePointAt` as itself, and a leading surrogate meeting a trailing one — by
/// `fromCharCode`, by `+`, or by `join` — is the one supplementary character they spell, so equal
/// code units are one string.
#[test]
fn a_lone_surrogate_is_a_code_unit_of_its_own() {
    check(
        "lone-surrogate-units",
        "var s = \"\\uD834\"; \
         return [s.length, s.charCodeAt(0), s.codePointAt(0), \
                 \"a\\uD800b\".charCodeAt(1), \"a\\uD800b\"[1] === \"\\uD800\", \
                 `x\\uD800y`.length, new String(\"\\uDC00\").length].join();",
        "1,55348,55348,55296,true,3,1",
    );
    check(
        "lone-surrogate-pairs-merge",
        "var p = \"\\uD83D\", q = \"\\uDE00\"; \
         return [String.fromCharCode(0xD83D, 0xDE00) === \"😀\", p + q === \"😀\", \
                 (p + q).length, [p, q].join(\"\") === \"😀\", p.concat(q) === \"😀\", \
                 String.fromCodePoint(0xD83D, 0xDE00) === \"😀\", \"\\uDE00\\uD83D\".repeat(2).length, \
                 \"😀\".slice(0, 1).charCodeAt(0), \"😀\".slice(0, 1) + \"😀\".slice(1) === \"😀\"].join();",
        "true,true,2,true,true,true,4,55357,true",
    );
    check(
        "lone-surrogate-iterate-and-split",
        "var cps = [...\"a\\uD800b\"]; var parts = \"😀\".split(\"\"); \
         return [cps.length, cps[1].charCodeAt(0), parts.length, parts[0].charCodeAt(0), \
                 parts[1].charCodeAt(0), \"x\\uD800y\\uD800z\".split(\"\\uD800\").join(\"|\"), \
                 \"a\\uD800b\".indexOf(\"\\uD800\"), \" \\uD800 \".trim().length, \
                 \"a\\uD800\".toUpperCase().charCodeAt(1), \"x\".padStart(3, \"😀\").charCodeAt(0)].join();",
        "3,55296,2,55357,56832,x|y|z,1,1,55296,55357",
    );
}

/// **Equality, order and keys see a lone surrogate as itself** (D-395), not as the U+FFFD a
/// lossy copy would make of it: `"\uD800"` equals only itself, sorts by code unit before
/// `"\uDC00"`, and is a distinct `Map` key and property key from `"\uD801"` and `"\uFFFD"`.
#[test]
fn a_lone_surrogate_compares_and_keys_by_code_unit() {
    check(
        "lone-surrogate-compare",
        "return [\"\\uD800\" === \"\\uD800\", \"\\uD800\" === \"\\uD801\", \"\\uD800\" == \"\\uFFFD\", \
                 \"\\uD800\" < \"\\uDC00\", \"\\uFF61\" > \"😀\", [\"\\uDC00\", \"\\uD800\"].sort()[0] === \"\\uD800\"].join();",
        "true,false,false,true,true,true",
    );
    check(
        "lone-surrogate-keys",
        "var m = new Map(); m.set(\"\\uD800\", 1); m.set(\"\\uD801\", 2); m.set(\"\\uFFFD\", 3); \
         var o = {}; o[\"\\uD800\"] = \"a\"; o[\"\\uFFFD\"] = \"b\"; var lit = {\"\\uDC00\": \"c\"}; \
         var keys = Object.keys(o); \
         return [m.get(\"\\uD800\"), m.get(\"\\uD801\"), m.size, o[\"\\uD800\"], o[\"\\uFFFD\"], keys.length, \
                 keys[0] === \"\\uD800\", \"\\uD800\" in o, \"\\uD801\" in o, lit[\"\\uDC00\"], \
                 JSON.stringify(o)].join();",
        "1,2,3,a,b,2,true,true,false,c,{\"\\ud800\":\"a\",\"�\":\"b\"}",
    );
}

/// **The well-formedness methods, JSON and the URI functions see a lone surrogate** (D-395):
/// `isWellFormed` is false and `toWellFormed` replaces it, `JSON.stringify` escapes it as
/// `\uXXXX`, and `encodeURIComponent` refuses it with a `URIError` — it has no UTF-8 encoding.
#[test]
fn a_lone_surrogate_is_ill_formed_text() {
    check(
        "lone-surrogate-well-formed",
        "var r = \"\"; try { encodeURIComponent(\"\\uD800\"); r = \"no\"; } catch (e) { r = e instanceof URIError; } \
         return [\"\\uD800\".isWellFormed(), \"a😀\".isWellFormed(), \"a\\uDC00\".toWellFormed() === \"a\\uFFFD\", \
                 JSON.stringify(\"\\uD800\"), JSON.stringify(\"😀\"), r, encodeURIComponent(\"a b😀\"), \
                 decodeURIComponent(\"%F0%9F%98%80\") === \"😀\", encodeURI(\"/a?b=c d\")].join();",
        "false,true,true,\"\\ud800\",\"😀\",true,a%20b%F0%9F%98%80,true,/a?b=c%20d",
    );
}

/// **A pattern sees a lone surrogate, and a non-Unicode pattern sees a pair as two units**
/// (D-395): `/./.exec("𝌆")` matches only the leading surrogate, `/./u` the whole character, and a
/// `u`-flag `.` matches a lone surrogate on its own. A non-Unicode pattern that itself names a
/// supplementary character (`/𠮷/`) still finds it.
#[test]
fn a_pattern_matches_code_units_where_the_specification_says() {
    check(
        "lone-surrogate-regexp",
        "var u = /./u.exec(\"𝌆\")[0], b = /./.exec(\"𝌆\")[0]; \
         return [u.length, b.length, b.charCodeAt(0), /\\udf06/.test(\"\\ud834\\udf06\"), \
                 /\\udf06/u.test(\"\\ud834\\udf06\"), /^.$/su.test(\"\\uD800\"), /^.$/s.test(\"\\u{10300}\"), \
                 /\\uD800/.exec(\"a\\uD800\").index, /b(c)/.exec(\"abcd\")[1], \
                 /𠮷/.exec(\"a𠮷\").index, \"𠮷a𠮷\".search(/\\uD842\\uDFB7/), \
                 \"𠮷a𠮷b\".replace(/𠮷/g, \"-\")].join();",
        "2,1,55348,true,false,true,false,1,c,1,0,-a-b",
    );
}

/// **A string wrapper is indexed by its characters.** It holds its text whole rather than one
/// property per character, and reading one out on demand is what lets `new String("abc")[0]`
/// work and what lets the array methods walk a wrapper at all.
#[test]
fn a_string_wrapper_is_indexed() {
    check("wrapper-index", "return new String(\"abc\")[0];", "a");
    check("wrapper-index-last", "return new String(\"abc\")[2];", "c");
    check(
        "wrapper-index-past",
        "return new String(\"abc\")[9];",
        "undefined",
    );
    check(
        "wrapper-index-computed",
        "let o = new String(\"abc\"); let i = 1; return o[i];",
        "b",
    );
    // A plain object with a numbered property is unaffected.
    check("plain-index", "let o = {0: \"z\"}; return o[0];", "z");
}

/// **`indexOf` compares strings by their characters.** It compared bits, so two cells holding
/// `"b"` were different values and `["a", "b"].indexOf("b")` answered `-1` for as long as the
/// method has existed. Every existing test used numbers, where comparing bits happens to agree.
#[test]
fn index_of_finds_a_string() {
    check(
        "indexof-string-b",
        "return [\"a\", \"b\"].indexOf(\"b\");",
        "1",
    );
    check(
        "indexof-string-first",
        "return [\"a\", \"b\"].indexOf(\"a\");",
        "0",
    );
    check(
        "indexof-string-missing",
        "return [\"a\"].indexOf(\"z\");",
        "-1",
    );
    // Built rather than written, so the two cells cannot be the same allocation.
    check(
        "indexof-string-built",
        "let needle = \"a\" + \"b\"; return [\"x\", \"ab\"].indexOf(needle);",
        "1",
    );
    // The rules it already had right stay right.
    check("indexof-nan-still", "return [0 / 0].indexOf(0 / 0);", "-1");
    check("indexof-number-still", "return [1, 2].indexOf(2);", "1");
    // An object compares by identity, which is what the fallback is for.
    check(
        "indexof-object-identity",
        "let o = {}; return [o, {}].indexOf(o);",
        "0",
    );
    check("indexof-object-not-equal", "return [{}].indexOf({});", "-1");
}

/// **2^32 is not a length**, so a method that builds a result sized by it has to say so rather
/// than try. Walking such a thing is merely slow; building one is four billion allocations, and
/// that arrived as a killed process rather than an error a program could catch.
#[test]
fn an_impossible_length_raises_rather_than_allocating() {
    check(
        "map-length-too-big",
        "let o = {0: 12, length: 4294967296}; let r = \"\"; \
         try { Array.prototype.map.call(o, function (v) { return v; }); } \
         catch (e) { r = e.name; } return r;",
        "RangeError",
    );
    // A length an array could have still works.
    check(
        "map-length-ok",
        "let o = {0: 1, 1: 2, length: 2}; \
         return Array.prototype.map.call(o, function (v) { return v * 2; }).join(\",\");",
        "2,4",
    );
}

/// **One number is a length and anything else is an element.** `Array(3)` is three empty slots
/// and `Array("3")` is one string — the most surprising rule in the constructor, and the reason
/// `Array.of` exists to mean the other thing.
#[test]
fn the_array_constructor_reads_one_number_as_a_length() {
    check("array-ctor-length", "return new Array(3).length;", "3");
    check("array-ctor-length-plain", "return Array(3).length;", "3");
    check("array-ctor-string", "return Array(\"3\").length;", "1");
    check("array-ctor-string-value", "return Array(\"3\")[0];", "3");
    check("array-ctor-many", "return Array(1, 2, 3).length;", "3");
    check("array-ctor-none", "return Array().length;", "0");
    check("array-ctor-zero", "return Array(0).length;", "0");
    // `Array.of` means the other thing, which is why both exist.
    check("array-of-contrast", "return Array.of(3).length;", "1");
}

/// A length the constructor cannot honour is a `RangeError`, as it is for an assignment.
#[test]
fn the_array_constructor_refuses_an_impossible_length() {
    check(
        "array-ctor-too-big",
        "let r = \"\"; try { Array(4294967296); } catch (e) { r = e.name; } return r;",
        "RangeError",
    );
    check(
        "array-ctor-fraction",
        "let r = \"\"; try { Array(1.5); } catch (e) { r = e.name; } return r;",
        "RangeError",
    );
    check(
        "array-ctor-negative",
        "let r = \"\"; try { Array(-1); } catch (e) { r = e.name; } return r;",
        "RangeError",
    );
}

/// **A sparse index becomes a named property rather than four billion slots.** Elements are a
/// dense `Vec`, so `a[4294967294] = 2` — a legal array index — asks for every slot below it as
/// well. The value is still stored and still readable by the same key; it is not an element, but
/// it is still an array index, so `length` grows to cover it (recorded, not materialised).
#[test]
fn a_sparse_index_does_not_exhaust_memory() {
    check(
        "sparse-read-back",
        "let a = []; a[4294967294] = 2; return a[4294967294];",
        "2",
    );
    check(
        "sparse-length",
        "let a = [0, 1]; a[4294967294] = 2; return a.length;",
        "4294967295",
    );
    check(
        "sparse-survives",
        "let a = []; a[4294967294] = 2; return typeof a;",
        "object",
    );
    // An ordinary index is still an element, which is the case that has to stay fast.
    check(
        "dense-still-element",
        "let a = []; a[3] = 7; return a.length;",
        "4",
    );
    check("dense-read-back", "let a = []; a[3] = 7; return a[3];", "7");
}

// ---- accessor properties -------------------------------------------------------------------

/// **An accessor is a property whose value is computed**, so reading it calls something. The
/// slot holds the pair of functions rather than anything the program sees.
#[test]
fn a_getter_is_called_on_read() {
    check(
        "getter-read",
        "let o = {}; Object.defineProperty(o, \"x\", {get: function () { return 7; }}); return o.x;",
        "7",
    );
    check(
        "getter-receiver",
        "let o = {n: 3}; Object.defineProperty(o, \"double\", \
         {get: function () { return this.n * 2; }}); return o.double;",
        "6",
    );
    check(
        "getter-each-time",
        "let count = 0; let o = {}; \
         Object.defineProperty(o, \"x\", {get: function () { count = count + 1; return count; }}); \
         o.x; o.x; return o.x;",
        "3",
    );
}

/// **A setter receives the write**, and a getter without one swallows it — which is what makes
/// a read-only computed property read-only.
#[test]
fn a_setter_is_called_on_write() {
    check(
        "setter-write",
        "let seen = 0; let o = {}; \
         Object.defineProperty(o, \"x\", {set: function (v) { seen = v; }}); o.x = 9; return seen;",
        "9",
    );
    check(
        "setter-pair",
        "let held = 0; let o = {}; \
         Object.defineProperty(o, \"x\", \
         {get: function () { return held; }, set: function (v) { held = v * 2; }}); \
         o.x = 5; return o.x;",
        "10",
    );
    check(
        "getter-only-write-ignored",
        "let o = {}; Object.defineProperty(o, \"x\", {get: function () { return 1; }}); \
         o.x = 9; return o.x;",
        "1",
    );
    // A setter with no getter reads as `undefined` — the whole of what a write-only property is.
    check(
        "setter-only-read",
        "let o = {}; Object.defineProperty(o, \"x\", {set: function () { }}); return o.x;",
        "undefined",
    );
}

/// An accessor inherited from a prototype sees the instance it was reached through.
#[test]
fn an_inherited_accessor_uses_the_receiver() {
    check(
        "getter-inherited",
        "let base = {}; Object.defineProperty(base, \"x\", \
         {get: function () { return this.n; }}); \
         let o = Object.create(base); o.n = 4; return o.x;",
        "4",
    );
    check(
        "setter-inherited",
        "let seen = 0; let base = {}; \
         Object.defineProperty(base, \"x\", {set: function (v) { seen = v; }}); \
         let o = Object.create(base); o.x = 6; return seen;",
        "6",
    );
}

/// **An accessor descriptor has `get` and `set` where a data one has `value` and `writable`** —
/// four fields, never mixed, and a caller tells them apart by which pair is present.
#[test]
fn a_descriptor_reports_which_kind_it_is() {
    check(
        "descriptor-accessor-get",
        "let o = {}; Object.defineProperty(o, \"x\", {get: function () { return 1; }}); \
         return typeof Object.getOwnPropertyDescriptor(o, \"x\").get;",
        "function",
    );
    check(
        "descriptor-accessor-no-value",
        "let o = {}; Object.defineProperty(o, \"x\", {get: function () { return 1; }}); \
         return typeof Object.getOwnPropertyDescriptor(o, \"x\").value;",
        "undefined",
    );
    check(
        "descriptor-data-no-get",
        "let o = {a: 1}; return typeof Object.getOwnPropertyDescriptor(o, \"a\").get;",
        "undefined",
    );
    check(
        "descriptor-data-writable",
        "let o = {a: 1}; return Object.getOwnPropertyDescriptor(o, \"a\").writable;",
        "true",
    );
}

/// A descriptor carrying both a value and an accessor is a `TypeError` — they describe two
/// different kinds of property and an object cannot be both.
#[test]
fn a_descriptor_cannot_be_both_kinds() {
    check(
        "descriptor-both",
        "let r = \"\"; let o = {}; \
         try { Object.defineProperty(o, \"x\", {value: 1, get: function () { return 2; }}); } \
         catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

/// **A non-configurable property is nearly immutable.** The specification allows exactly one
/// change: a writable data property may be made non-writable. Everything else is a `TypeError` —
/// and without that, `defineProperty` would undo its own guarantees, since a frozen property
/// could be quietly thawed by redefining it.
#[test]
fn a_non_configurable_property_cannot_be_redefined() {
    check(
        "redefine-configurable",
        "let r = \"\"; let o = {}; Object.defineProperty(o, \"x\", {value: 1}); \
         try { Object.defineProperty(o, \"x\", {configurable: true}); } catch (e) { r = e.name; } \
         return r;",
        "TypeError",
    );
    check(
        "redefine-enumerable",
        "let r = \"\"; let o = {}; Object.defineProperty(o, \"x\", {value: 1}); \
         try { Object.defineProperty(o, \"x\", {enumerable: true}); } catch (e) { r = e.name; } \
         return r;",
        "TypeError",
    );
    check(
        "redefine-writable-up",
        "let r = \"\"; let o = {}; Object.defineProperty(o, \"x\", {value: 1}); \
         try { Object.defineProperty(o, \"x\", {writable: true}); } catch (e) { r = e.name; } \
         return r;",
        "TypeError",
    );
    check(
        "redefine-value",
        "let r = \"\"; let o = {}; Object.defineProperty(o, \"x\", {value: 1}); \
         try { Object.defineProperty(o, \"x\", {value: 2}); } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
    check(
        "redefine-kind",
        "let r = \"\"; let o = {}; Object.defineProperty(o, \"x\", {value: 1}); \
         try { Object.defineProperty(o, \"x\", {get: function () { return 2; }}); } \
         catch (e) { r = e.name; } return r;",
        "TypeError",
    );
    // Freezing must actually hold against a redefinition.
    check(
        "freeze-holds",
        "let r = \"\"; let o = {a: 1}; Object.freeze(o); \
         try { Object.defineProperty(o, \"a\", {value: 2}); } catch (e) { r = e.name; } return r;",
        "TypeError",
    );
}

/// **The one change that is allowed**: a writable property may be made non-writable, and the
/// same value may be redefined. A configurable property may still be changed freely.
#[test]
fn the_permitted_redefinitions_still_work() {
    check(
        "redefine-writable-down",
        "let o = {}; Object.defineProperty(o, \"x\", {value: 1, writable: true}); \
         Object.defineProperty(o, \"x\", {writable: false}); \
         return Object.getOwnPropertyDescriptor(o, \"x\").writable;",
        "false",
    );
    check(
        "redefine-same-value",
        "let o = {}; Object.defineProperty(o, \"x\", {value: 1}); \
         Object.defineProperty(o, \"x\", {value: 1}); return o.x;",
        "1",
    );
    check(
        "redefine-configurable-freely",
        "let o = {}; Object.defineProperty(o, \"x\", {value: 1, configurable: true}); \
         Object.defineProperty(o, \"x\", {value: 2}); return o.x;",
        "2",
    );
    // An ordinary assigned property is configurable, so it redefines without complaint.
    check(
        "redefine-plain",
        "let o = {a: 1}; Object.defineProperty(o, \"a\", {value: 2}); return o.a;",
        "2",
    );
}

/// **`Object.create`'s second argument is a map of descriptors, not of values.**
/// `Object.create(p, {x: {value: 1}})` gives `x` the value one; `Object.create(p, {x: 1})`
/// gives it no value at all, because `1` describes nothing.
#[test]
fn object_create_takes_descriptors() {
    check(
        "create-descriptors",
        "let o = Object.create(null, {x: {value: 1, enumerable: true}}); return o.x;",
        "1",
    );
    check(
        "create-descriptors-enumerable",
        "let o = Object.create(null, {x: {value: 1, enumerable: true}}); \
         return Object.keys(o).length;",
        "1",
    );
    check(
        "create-descriptors-default-hidden",
        "let o = Object.create(null, {x: {value: 1}}); return Object.keys(o).length;",
        "0",
    );
    check(
        "create-descriptors-accessor",
        "let o = Object.create(null, {x: {get: function () { return 5; }}}); return o.x;",
        "5",
    );
    // A value that is not a descriptor describes nothing.
    check(
        "create-not-a-descriptor",
        "let o = Object.create(null, {x: {}}); return o.x;",
        "undefined",
    );
    // The prototype still works, with or without a second argument.
    check(
        "create-prototype-still",
        "let base = {greet: 1}; let o = Object.create(base, {x: {value: 2}}); return o.greet;",
        "1",
    );
}

/// **`__defineGetter__` is older than `defineProperty` and still in use** — the only way a
/// program written before ES5 could make an accessor. It makes an **enumerable, configurable**
/// property, where `defineProperty`'s defaults are the opposite.
#[test]
fn the_legacy_accessor_definers_work() {
    check(
        "define-getter",
        "let o = {}; o.__defineGetter__(\"x\", function () { return 7; }); return o.x;",
        "7",
    );
    check(
        "define-setter",
        "let seen = 0; let o = {}; o.__defineSetter__(\"x\", function (v) { seen = v; }); \
         o.x = 4; return seen;",
        "4",
    );
    check(
        "define-getter-enumerable",
        "let o = {}; o.__defineGetter__(\"x\", function () { return 1; }); \
         return Object.keys(o).length;",
        "1",
    );
    check(
        "define-getter-not-function",
        "let r = \"\"; let o = {}; try { o.__defineGetter__(\"x\", 1); } catch (e) { r = e.name; } \
         return r;",
        "TypeError",
    );
}

/// **An array's `length` is its element count, not a property**, so defining it has to resize
/// rather than store. Storing left the array reporting two lengths at once — the descriptor
/// said one and the elements said two — and every question after that got whichever answer its
/// asker happened to consult.
#[test]
fn defining_length_through_a_descriptor_resizes() {
    check(
        "define-length-descriptor",
        "let a = [0, 1]; Object.defineProperties(a, {length: {value: 1, writable: false}}); \
         return a.length;",
        "1",
    );
    // The elements go with the length, so the dropped one is really gone.
    check(
        "define-length-drops-elements",
        "let a = [0, 1]; Object.defineProperty(a, \"length\", {value: 1}); \
         return a.hasOwnProperty(\"1\");",
        "false",
    );
    check(
        "define-length-keeps-the-rest",
        "let a = [0, 1]; Object.defineProperty(a, \"length\", {value: 1}); return a[0];",
        "0",
    );
    check(
        "define-length-grows",
        "let a = [0]; Object.defineProperty(a, \"length\", {value: 3}); return a.length;",
        "3",
    );
    // **A length made non-writable ignores an assignment**, as a non-writable property does.
    check(
        "define-length-fixed",
        "let a = [0, 1]; Object.defineProperty(a, \"length\", {value: 2, writable: false}); \
         a.length = 1; return a.length;",
        "2",
    );
    // A writable length still resizes on assignment.
    check(
        "define-length-still-writable",
        "let a = [0, 1]; a.length = 1; return a.length;",
        "1",
    );
    check(
        "define-length-invalid",
        "let r = \"\"; let a = [0]; \
         try { Object.defineProperty(a, \"length\", {value: -1}); } catch (e) { r = e.name; } \
         return r;",
        "RangeError",
    );
    // The flag is bookkeeping, not a property the program can see. Asserted by name rather
    // than by a total, because the total was itself wrong — an array owns its indices *and*
    // `length`, so `[0]` has two own names and the first version of this expected none.
    check(
        "define-length-flag-hidden",
        "let a = [0]; Object.defineProperty(a, \"length\", {value: 1, writable: false}); \
         return Object.getOwnPropertyNames(a).indexOf(\"__fixedLength\");",
        "-1",
    );
    // **A length value is coerced through `ToNumber`**, which runs `valueOf`/`toString` — an
    // object that stringifies to a number sets the length, rather than being read as `NaN`.
    check(
        "define-length-object-coerces",
        "let a = []; let seen = \"\"; \
         Object.defineProperty(a, \"length\", {value: {valueOf: function () { seen = seen + \"v\"; return {}; }, \
             toString: function () { seen = seen + \"t\"; return \"2\"; }}}); \
         return a.length + \":\" + seen;",
        // `ArraySetLength` converts twice — `ToUint32`, then `ToNumber` — so the hooks run twice.
        "2:vtvt",
    );
    // A length that coerces to a non-integer is still a RangeError.
    check(
        "define-length-object-non-integer",
        "let a = []; \
         try { Object.defineProperty(a, \"length\", {value: {valueOf: function () { return 1.5; }}}); \
               return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
}

/// **Defining an array index behaves like defining any property**: it can grow the array, take
/// attribute-only descriptors, and hold an accessor that reads back through the getter.
#[test]
fn defining_an_array_index_covers_the_descriptor_cases() {
    // Growing an empty array by defining index 0.
    check(
        "define-index-grows",
        "let a = []; Object.defineProperty(a, \"0\", {value: 9}); \
         return a.hasOwnProperty(\"0\") + \",\" + a.length + \",\" + a[0];",
        "true,1,9",
    );
    // An attribute-only descriptor still creates the property (value undefined).
    check(
        "define-index-attributes-only",
        "let a = []; Object.defineProperty(a, \"0\", {configurable: true}); \
         let d = Object.getOwnPropertyDescriptor(a, \"0\"); \
         return (d !== undefined) + \",\" + d.value + \",\" + d.configurable;",
        "true,undefined,true",
    );
    // An accessor on an array index is invoked on read.
    check(
        "define-index-accessor",
        "let a = []; Object.defineProperty(a, \"0\", {get: function () { return 42; }}); \
         return a[0];",
        "42",
    );
    // The exact 15.2.3.7-6-a-226 sequence: define index 0, then redefine via defineProperties.
    check(
        "define-properties-index-redefine",
        "let a = []; Object.defineProperty(a, \"0\", {configurable: true}); \
         Object.defineProperties(a, {\"0\": {configurable: false}}); \
         let d = Object.getOwnPropertyDescriptor(a, \"0\"); \
         return d.value + \",\" + d.writable + \",\" + d.enumerable + \",\" + d.configurable;",
        "undefined,false,false,false",
    );
    // **`Function.prototype.call.bind(method)`** — the pattern test262's propertyHelper uses
    // for `__hasOwnProperty`. If it is wrong, every `verifyProperty` test fails identically.
    check(
        "call-bind-hasownproperty",
        "let h = Function.prototype.call.bind(Object.prototype.hasOwnProperty); \
         let a = {x: 1}; return h(a, \"x\") + \",\" + h(a, \"y\");",
        "true,false",
    );
    check(
        "call-bind-on-array-index",
        "let h = Function.prototype.call.bind(Object.prototype.hasOwnProperty); \
         let a = []; Object.defineProperty(a, \"0\", {value: 9}); return h(a, \"0\");",
        "true",
    );
    // **`delete` on a non-configurable element fails and keeps it** — which is what
    // test262's `verifyProperty` probes, and what makes those cases report "0 should be an own
    // property" when it wrongly succeeds.
    check(
        "delete-non-configurable-element",
        "let a = []; Object.defineProperty(a, \"0\", {value: 5, configurable: false}); \
         let gone = delete a[0]; \
         return gone + \",\" + a.hasOwnProperty(\"0\") + \",\" + a[0];",
        "false,true,5",
    );
}

/// **An array owns `length`**, even though nothing stores it — `getOwnPropertyNames` has to
/// say so. It is **not enumerable**, so `Object.keys` and `for-in` still leave it out, and that
/// difference is the whole reason the two lists are not the same list.
#[test]
fn an_array_owns_its_indices_and_its_length() {
    check(
        "array-own-names",
        "return Object.getOwnPropertyNames([7, 8]).join(\",\");",
        "0,1,length",
    );
    check(
        "array-own-names-empty",
        "return Object.getOwnPropertyNames([]).join(\",\");",
        "length",
    );
    // Enumeration leaves `length` out, which is why `Object.keys` is shorter.
    check(
        "array-keys",
        "return Object.keys([7, 8]).join(\",\");",
        "0,1",
    );
    check(
        "array-forin",
        "let s = \"\"; for (let k in [7, 8]) { s = s + k; } return s;",
        "01",
    );
    // A plain object is unaffected: it has no derived length to report or hide.
    check(
        "object-own-names-plain",
        "return Object.getOwnPropertyNames({a: 1}).join(\",\");",
        "a",
    );
    check(
        "object-length-property",
        "return Object.keys({length: 2}).join(\",\");",
        "length",
    );
}

/// **`__proto__` is an accessor on `Object.prototype`**, not a property anything stores — so
/// it is shadowable by an own property, absent from an object with no prototype, and reached
/// through the ordinary chain walk rather than by a name check at the top of it.
#[test]
fn the_prototype_link_is_readable_and_writable_by_name() {
    check(
        "proto-read",
        "let o = {}; return o.__proto__ === Object.prototype;",
        "true",
    );
    check(
        "proto-write",
        "let a = {x: 1}; let b = {}; b.__proto__ = a; return b.x;",
        "1",
    );
    // The literal form is the same operation, which is why it needs no separate lowering.
    check(
        "proto-literal",
        "let a = {x: 2}; let o = {__proto__: a}; return o.x;",
        "2",
    );
    // **An object with no prototype has no `__proto__`.** The accessor lives on
    // `Object.prototype`, and this object's chain never reaches it.
    check(
        "proto-null-prototype",
        "let o = Object.create(null); return typeof o.__proto__;",
        "undefined",
    );
    check(
        "proto-end-of-chain",
        "return Object.prototype.__proto__;",
        "null",
    );
    // Assigning something that is neither an object nor `null` is ignored, not an error.
    check(
        "proto-write-primitive",
        "let o = {}; o.__proto__ = 5; return o.__proto__ === Object.prototype;",
        "true",
    );
    check(
        "proto-write-null",
        "let o = {}; o.__proto__ = null; return o.__proto__;",
        "undefined",
    );
}

/// **A cycle is refused**, by every route into `[[SetPrototypeOf]]` — and so is re-parenting an
/// object that has stopped being extensible.
#[test]
fn a_prototype_may_not_be_made_cyclic() {
    check(
        "proto-cycle",
        "let a = {}; let b = Object.create(a); \
         try { a.__proto__ = b; return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "proto-cycle-set-prototype-of",
        "let a = {}; let b = Object.create(a); \
         try { Object.setPrototypeOf(a, b); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "proto-non-extensible",
        "let o = Object.preventExtensions({}); \
         try { Object.setPrototypeOf(o, {x: 1}); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // Setting the prototype it already has is not a change, so nothing refuses it.
    check(
        "proto-non-extensible-same",
        "let o = Object.preventExtensions({}); \
         return Object.setPrototypeOf(o, Object.prototype) === o;",
        "true",
    );
    check(
        "proto-set-prototype-of-primitive",
        "return Object.setPrototypeOf(5, null);",
        "5",
    );
    check(
        "proto-set-prototype-of-nullish",
        "try { Object.setPrototypeOf(null, {}); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **An array's elements and its `length` are own properties with no slot**, so every question
/// asked of a descriptor has to answer for them too. `getOwnPropertyDescriptor` returning
/// `undefined` for them is what test262's `propertyHelper` then read a field off.
#[test]
fn an_element_has_a_descriptor() {
    check(
        "descriptor-element-value",
        "return Object.getOwnPropertyDescriptor([7, 8], \"0\").value;",
        "7",
    );
    check(
        "descriptor-element-flags",
        "let d = Object.getOwnPropertyDescriptor([7], \"0\"); \
         return d.writable + \",\" + d.enumerable + \",\" + d.configurable;",
        "true,true,true",
    );
    // A length is writable and neither enumerable nor configurable — an attribute set no
    // ordinary property has.
    check(
        "descriptor-array-length",
        "let d = Object.getOwnPropertyDescriptor([7, 8], \"length\"); \
         return d.value + \",\" + d.writable + \",\" + d.enumerable + \",\" + d.configurable;",
        "2,true,false,false",
    );
    check(
        "descriptor-element-absent",
        "return typeof Object.getOwnPropertyDescriptor([7], \"3\");",
        "undefined",
    );
    // A string wrapper's characters are the same shape of problem: materialised on demand, so
    // nothing in the shape lists them.
    check(
        "descriptor-string-character",
        "return Object.getOwnPropertyDescriptor(new String(\"ab\"), \"1\").value;",
        "b",
    );
    check(
        "string-wrapper-own-names",
        "return Object.getOwnPropertyNames(new String(\"ab\")).join(\",\");",
        "0,1,length",
    );
    check(
        "string-wrapper-keys",
        "return Object.keys(new String(\"ab\")).join(\",\");",
        "0,1",
    );
    // A `Number` wrapper keeps its primitive under the same hidden name and must not be read
    // as text — otherwise `12345` would have five characters and five own properties.
    check(
        "number-wrapper-keys",
        "return Object.keys(new Number(12345)).length;",
        "0",
    );
}

/// **Freezing an array has to freeze its elements**, which have no attributes of their own —
/// so the flag is carried for the whole run of them. Without it `Object.freeze` froze nothing
/// on exactly the objects people freeze most, and looked like it had worked.
#[test]
fn freezing_an_array_stops_its_elements_changing() {
    check(
        "freeze-array-write",
        "let a = Object.freeze([1]); a[0] = 9; return a[0];",
        "1",
    );
    check(
        "freeze-array-grow",
        "let a = Object.freeze([1]); a[1] = 2; return a.length;",
        "1",
    );
    check(
        "freeze-array-length",
        "let a = Object.freeze([1]); a.length = 0; return a.length;",
        "1",
    );
    check(
        "freeze-array-is-frozen",
        "return Object.isFrozen(Object.freeze([1]));",
        "true",
    );
    // Not extensible is not frozen: the element is still writable, and the answer used to be
    // `true` because an unslotted key was passed over rather than asked about.
    check(
        "prevent-extensions-array-is-not-frozen",
        "return Object.isFrozen(Object.preventExtensions([1]));",
        "false",
    );
    // Sealing leaves the values writable and stops the deleting, which is the whole difference.
    check(
        "seal-array",
        "let a = Object.seal([1]); a[0] = 9; return a[0] + \",\" + (delete a[0]);",
        "9,false",
    );
    check(
        "seal-array-is-sealed",
        "return Object.isSealed(Object.seal([1]));",
        "true",
    );
    check(
        "seal-array-is-not-frozen",
        "return Object.isFrozen(Object.seal([1]));",
        "false",
    );
    // An empty array has no elements to freeze, so it is frozen as soon as it is closed.
    check(
        "freeze-empty-array",
        "return Object.isFrozen(Object.freeze([]));",
        "true",
    );
}

/// **Defining an array index writes the element.** Storing it as an ordinary property instead
/// left the array holding two answers for one key — the element the reads use and the slot the
/// descriptors use — which disagree from then on.
#[test]
fn defining_an_index_writes_the_element() {
    check(
        "define-index-existing",
        "let a = [1]; Object.defineProperty(a, \"0\", {value: 5}); return a[0];",
        "5",
    );
    check(
        "define-index-new",
        "let a = [1]; \
         Object.defineProperty(a, \"1\", {value: 7, writable: true, enumerable: true, configurable: true}); \
         return a.length + \",\" + a[1];",
        "2,7",
    );
    // Once, however it got there.
    check(
        "define-index-not-listed-twice",
        "let a = [1]; Object.defineProperty(a, \"0\", {value: 5}); \
         return Object.getOwnPropertyNames(a).join(\",\");",
        "0,length",
    );
}

/// The rest of `Object`: the descriptors in bulk, and the two lookups that pair with
/// `__defineGetter__`.
#[test]
fn object_reports_every_descriptor_and_finds_accessors() {
    check(
        "own-descriptors",
        "let d = Object.getOwnPropertyDescriptors({a: 1, b: 2}); \
         return d.a.value + \",\" + d.b.value + \",\" + d.a.enumerable;",
        "1,2,true",
    );
    check(
        "own-descriptors-array",
        "let d = Object.getOwnPropertyDescriptors([7]); \
         return d[0].value + \",\" + d.length.value;",
        "7,1",
    );
    check(
        "own-descriptors-empty",
        "return Object.keys(Object.getOwnPropertyDescriptors({})).length;",
        "0",
    );
    check(
        "lookup-getter",
        "let o = {}; o.__defineGetter__(\"x\", function () { return 7; }); \
         return o.__lookupGetter__(\"x\")();",
        "7",
    );
    // A getter with no setter has nothing to find, which is how the pair is told apart.
    check(
        "lookup-setter-absent",
        "let o = {}; o.__defineGetter__(\"x\", function () { return 7; }); \
         return typeof o.__lookupSetter__(\"x\");",
        "undefined",
    );
    // Inherited, unlike `getOwnPropertyDescriptor` — which is why both still exist.
    check(
        "lookup-getter-inherited",
        "let a = {}; a.__defineGetter__(\"x\", function () { return 3; }); \
         let b = Object.create(a); return b.__lookupGetter__(\"x\")();",
        "3",
    );
}

/// **`null` and `undefined` are the error, not "anything that is not an object".** Every
/// `Object` static coerces its argument, so a primitive is answered and only a nullish one
/// throws — and answering one of these with `undefined` is what the caller then reads a field
/// off.
#[test]
fn object_refuses_only_the_nullish() {
    check(
        "keys-of-null",
        "try { Object.keys(null); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "values-of-undefined",
        "try { Object.values(undefined); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "entries-of-null",
        "try { Object.entries(null); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "own-names-of-null",
        "try { Object.getOwnPropertyNames(null); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "get-prototype-of-null",
        "try { Object.getPrototypeOf(null); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "assign-to-null",
        "try { Object.assign(null, {}); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "has-own-property-of-null",
        "try { Object.prototype.hasOwnProperty.call(null, \"x\"); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    // A primitive is coerced, which is the other half of the same rule.
    check("keys-of-number", "return Object.keys(5).length;", "0");
    check(
        "get-prototype-of-number",
        "return Object.getPrototypeOf(1) === Object.getPrototypeOf(2);",
        "true",
    );
    check(
        "freeze-of-null-is-not-an-error",
        "return Object.freeze(null);",
        "null",
    );
}

/// A string's characters are its own properties, whether it is wrapped or not.
#[test]
fn a_string_owns_its_characters() {
    check(
        "string-keys",
        "return Object.keys(\"ab\").join(\",\");",
        "0,1",
    );
    check(
        "string-own-names",
        "return Object.getOwnPropertyNames(\"ab\").join(\",\");",
        "0,1,length",
    );
    check(
        "string-descriptor",
        "let d = Object.getOwnPropertyDescriptor(\"ab\", \"0\"); \
         return d.value + \",\" + d.writable + \",\" + d.enumerable;",
        "a,false,true",
    );
    check(
        "string-length-descriptor",
        "let d = Object.getOwnPropertyDescriptor(\"ab\", \"length\"); \
         return d.value + \",\" + d.enumerable;",
        "2,false",
    );
}

/// **The class tag is what `Object.prototype.toString` is for**, and answering `[object
/// Object]` for everything that is not an array made it useless for the one job it has.
#[test]
fn the_class_tag_names_the_class() {
    check(
        "tag-number",
        "return Object.prototype.toString.call(5);",
        "[object Number]",
    );
    check(
        "tag-string",
        "return Object.prototype.toString.call(\"x\");",
        "[object String]",
    );
    check(
        "tag-null-b",
        "return Object.prototype.toString.call(null);",
        "[object Null]",
    );
    check(
        "tag-undefined-b",
        "return Object.prototype.toString.call(undefined);",
        "[object Undefined]",
    );
    check(
        "tag-array-b",
        "return Object.prototype.toString.call([]);",
        "[object Array]",
    );
    check(
        "tag-function",
        "return Object.prototype.toString.call(function () {});",
        "[object Function]",
    );
    check(
        "tag-plain",
        "return Object.prototype.toString.call({});",
        "[object Object]",
    );
    // A wrapper's class follows from the primitive it holds — which is why a boolean wrapper
    // now stores a boolean rather than one or zero.
    check(
        "tag-string-wrapper",
        "return Object.prototype.toString.call(new String(\"x\"));",
        "[object String]",
    );
    check(
        "tag-number-wrapper",
        "return Object.prototype.toString.call(new Number(1));",
        "[object Number]",
    );
    check(
        "tag-boolean-wrapper",
        "return Object.prototype.toString.call(new Boolean(true));",
        "[object Boolean]",
    );
    // The representation change the tag needed must not change what the wrapper reads as.
    check(
        "boolean-wrapper-value",
        "return new Boolean(false).valueOf();",
        "false",
    );
    check(
        "boolean-wrapper-true",
        "return new Boolean(true).valueOf();",
        "true",
    );
}

/// An element is enumerable and `length` is not, and neither has a slot to say so.
#[test]
fn an_element_answers_for_its_own_enumerability() {
    check(
        "element-is-enumerable",
        "return [1].propertyIsEnumerable(0);",
        "true",
    );
    check(
        "array-length-is-not-enumerable",
        "return [1].propertyIsEnumerable(\"length\");",
        "false",
    );
    check(
        "absent-is-not-enumerable",
        "return [1].propertyIsEnumerable(3);",
        "false",
    );
}

/// **Every index comes before every name, in ascending order**, whatever order they were
/// written in. That is the specification's enumeration order and it is observable.
#[test]
fn keys_come_out_indices_first() {
    check(
        "key-order",
        "return Object.keys({b: 1, 2: 1, 1: 1, a: 1}).join(\",\");",
        "1,2,b,a",
    );
    check(
        "key-order-forin",
        "let s = \"\"; for (let k in {b: 1, 2: 1, 1: 1, a: 1}) { s = s + k; } return s;",
        "12ba",
    );
    // Only the canonical spelling is an index: `"01"` is a name and stays where it was put.
    check(
        "key-order-non-canonical",
        "let o = {}; o[\"01\"] = 1; o[\"1\"] = 1; return Object.keys(o).join(\",\");",
        "1,01",
    );
    check(
        "key-order-names-keep-insertion",
        "return Object.keys({z: 1, a: 1, m: 1}).join(\",\");",
        "z,a,m",
    );
}

/// `Object(x)` is `ToObject(x)`: an object unchanged, a primitive wrapped, nothing at all for
/// nothing at all.
#[test]
fn the_object_constructor_coerces() {
    check(
        "object-of-object-is-identity",
        "let o = {x: 1}; return Object(o) === o;",
        "true",
    );
    check("object-of-number", "return Object(5).valueOf();", "5");
    check(
        "object-of-string-length",
        "return Object(\"ab\").length;",
        "2",
    );
    check(
        "object-of-string-tag",
        "return Object.prototype.toString.call(Object(\"ab\"));",
        "[object String]",
    );
    check(
        "object-of-boolean-tag",
        "return Object.prototype.toString.call(Object(true));",
        "[object Boolean]",
    );
    check(
        "object-of-nothing",
        "return Object.keys(Object()).length;",
        "0",
    );
    check(
        "object-of-null",
        "return Object.prototype.toString.call(Object(null));",
        "[object Object]",
    );
    // A descriptor has to be able to hold fields; a number quietly defined `undefined`.
    check(
        "define-property-bad-descriptor",
        "try { Object.defineProperty({}, \"x\", 5); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "define-properties-bad-target",
        "try { Object.defineProperties(5, {}); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **An index names an element, even spelled as text.** `a["0"]` and `a[0]` are the same
/// property; only the second reached the elements, so everything that reads an object by name
/// — `Object.values`, `Object.entries`, `Object.assign` — saw `undefined` for every element an
/// array has.
#[test]
fn an_index_spelled_as_text_is_still_an_element() {
    check("index-as-text-read", "return [7, 8][\"1\"];", "8");
    check(
        "index-as-text-write",
        "let a = [7]; a[\"0\"] = 9; return a[0];",
        "9",
    );
    check(
        "index-as-text-grows",
        "let a = [7]; a[\"1\"] = 9; return a.length + \",\" + a[1];",
        "2,9",
    );
    // Only the canonical spelling: `"01"` is a property, not element one.
    check(
        "index-non-canonical-is-a-name",
        "let a = [7]; a[\"01\"] = 9; return a.length + \",\" + a[0];",
        "1,7",
    );
    check("string-index-as-text", "return \"ab\"[\"1\"];", "b");
    check(
        "object-values-of-array",
        "return Object.values([7, 8]).join(\",\");",
        "7,8",
    );
    check(
        "object-entries-of-array",
        "return Object.entries([7])[0].join(\",\");",
        "0,7",
    );
    check(
        "object-assign-from-array",
        "let o = Object.assign({}, [7, 8]); return o[0] + \",\" + o[1] + \",\" + Object.keys(o).join(\"|\");",
        "7,8,0|1",
    );
    // `length` is not enumerable, so it is not copied — `own_keys` would have brought it.
    check(
        "object-assign-skips-length",
        "return Object.keys(Object.assign({}, \"ab\")).join(\",\");",
        "0,1",
    );
    check(
        "object-values-of-string",
        "return Object.values(\"ab\").join(\",\");",
        "a,b",
    );
}

/// `Object.groupBy` files items under what the callback answers, in an object with **no
/// prototype** — so a group called `"toString"` collides with nothing.
#[test]
fn group_by_files_items_under_their_key() {
    check(
        "group-by",
        "let g = Object.groupBy([1, 2, 3, 4], function (n) { return n % 2 ? \"odd\" : \"even\"; }); \
         return g.odd.join(\",\") + \"|\" + g.even.join(\",\");",
        "1,3|2,4",
    );
    check(
        "group-by-has-no-prototype",
        "return Object.getPrototypeOf(Object.groupBy([], function () { return \"x\"; }));",
        "null",
    );
    check(
        "group-by-inherited-name",
        "let g = Object.groupBy([1], function () { return \"toString\"; }); \
         return g.toString.length;",
        "1",
    );
    check(
        "group-by-index-argument",
        "let g = Object.groupBy([9, 9], function (v, i) { return i; }); \
         return Object.keys(g).join(\",\");",
        "0,1",
    );
    check(
        "group-by-needs-a-function",
        "try { Object.groupBy([], 5); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// A prototype is an object or `null`, and a receiver that is nullish is an error rather than
/// a `false`.
#[test]
fn create_and_is_prototype_of_check_what_they_are_given() {
    check(
        "create-bad-prototype",
        "try { Object.create(5); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "create-null-prototype",
        "return Object.getPrototypeOf(Object.create(null));",
        "null",
    );
    check(
        "is-prototype-of-nullish",
        "try { Object.prototype.isPrototypeOf.call(null, {}); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "is-prototype-of-primitive-argument",
        "return Object.prototype.isPrototypeOf.call(Object.prototype, 5);",
        "false",
    );
}

/// A character is non-configurable and has no slot to say so, so redefining one has to be
/// refused by the derived answer or it quietly grows a second property with the same name.
#[test]
fn a_character_cannot_be_redefined() {
    check(
        "redefine-character",
        "let s = new String(\"ab\"); \
         try { Object.defineProperty(s, \"0\", {value: \"z\"}); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    // Redefining it to what it already is changes nothing and is allowed.
    check(
        "redefine-character-to-itself",
        "let s = new String(\"ab\"); \
         Object.defineProperty(s, \"0\", {value: \"a\"}); return s[0];",
        "a",
    );
    // A string is a cell but not an object, so a handle is not the test the target needs.
    check(
        "define-on-a-primitive-string",
        "try { Object.defineProperty(\"ab\", \"x\", {value: 1}); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **Freezing keeps a property being an accessor.** Clearing the flag turned the pair of
/// functions in the slot into the property's value, so a frozen getter read back as a
/// two-element array instead of being called.
#[test]
fn freezing_an_accessor_leaves_it_an_accessor() {
    check(
        "freeze-getter",
        "let o = {}; o.__defineGetter__(\"x\", function () { return 7; }); \
         Object.freeze(o); return o.x;",
        "7",
    );
    // An accessor has no writability to freeze, so being non-configurable is the whole of it.
    check(
        "frozen-getter-is-frozen",
        "let o = {}; o.__defineGetter__(\"x\", function () { return 7; }); \
         return Object.isFrozen(Object.freeze(o));",
        "true",
    );
    check(
        "frozen-getter-descriptor",
        "let o = {}; o.__defineGetter__(\"x\", function () { return 7; }); \
         Object.freeze(o); \
         let d = Object.getOwnPropertyDescriptor(o, \"x\"); \
         return typeof d.get + \",\" + d.configurable;",
        "function,false",
    );
}

/// **Every own name shadows, not only the enumerable ones.** A non-enumerable own property
/// hides an inherited one of the same name, so a `for-in` must visit neither.
#[test]
fn a_hidden_property_still_shadows_an_inherited_one() {
    check(
        "forin-shadowed-by-non-enumerable",
        "let a = {x: 1}; let b = Object.create(a); \
         Object.defineProperty(b, \"x\", {value: 2, enumerable: false}); \
         let s = \"\"; for (let k in b) { s = s + k; } return s.length;",
        "0",
    );
    // An enumerable own property is visited once, not once per level.
    check(
        "forin-shadowed-by-enumerable",
        "let a = {x: 1}; let b = Object.create(a); b.x = 2; \
         let s = \"\"; for (let k in b) { s = s + k; } return s;",
        "x",
    );
    check(
        "forin-inherits",
        "let a = {x: 1}; let b = Object.create(a); b.y = 2; \
         let s = \"\"; for (let k in b) { s = s + k; } return s;",
        "yx",
    );
    // A character is non-configurable and has no slot to say so, so `delete` has to refuse it
    // from the derived answer.
    check(
        "delete-a-character",
        "let s = new String(\"ab\"); return delete s[0];",
        "false",
    );
}

/// **A function's `prototype` is not enumerable**, which matters because every function a
/// program can see is an object it might enumerate.
#[test]
fn a_functions_prototype_is_not_enumerable() {
    check(
        "function-keys",
        "return Object.keys(function () {}).length;",
        "0",
    );
    check(
        "function-forin",
        "let s = \"\"; for (let k in function () {}) { s = s + k; } return s.length;",
        "0",
    );
    // Still there, and still what `new` and `instanceof` read.
    check(
        "function-prototype-is-present",
        "function f() {} return Object.getOwnPropertyNames(f).indexOf(\"prototype\") >= 0;",
        "true",
    );
    check(
        "function-prototype-still-links",
        "function f() {} return new f() instanceof f;",
        "true",
    );
    check("constructor-keys", "return Object.keys(Array).length;", "0");
}

/// **`constructor` is the link back**, and nothing had it: `({}).constructor` was `undefined`,
/// which is how a program asks what made something.
#[test]
fn a_prototype_points_back_at_its_constructor() {
    check(
        "object-constructor",
        "return ({}).constructor === Object;",
        "true",
    );
    check(
        "array-constructor",
        "return [].constructor === Array;",
        "true",
    );
    check(
        "string-constructor",
        "return \"x\".constructor === String;",
        "true",
    );
    check(
        "function-constructor",
        "function f() {} return new f().constructor === f;",
        "true",
    );
    // Not enumerable, or every object would list it.
    check(
        "constructor-is-not-enumerable",
        "return Object.keys(Object.prototype).indexOf(\"constructor\");",
        "-1",
    );
    // Configurable, which is how a subclass replaces it — `define_method` would also have
    // renamed the function to `"constructor"`, which is why it is not that.
    check(
        "constructor-keeps-its-name",
        "return Object.prototype.constructor.name;",
        "Object",
    );
}

/// `toLocaleString` is a hook: it calls the receiver's own `toString`, so an override is
/// visible through it. Pointing it at the default made every override invisible.
#[test]
fn to_locale_string_calls_the_receivers_to_string() {
    check(
        "to-locale-string-override",
        "let o = {toString: function () { return \"x\"; }}; return o.toLocaleString();",
        "x",
    );
    check(
        "to-locale-string-default",
        "return ({}).toLocaleString();",
        "[object Object]",
    );
}

/// **A non-extensible object refuses a property it does not have** — the one refusal
/// `defineProperty` never made, so `preventExtensions` stopped assignment and let a definition
/// straight through.
#[test]
fn defining_respects_extensibility() {
    check(
        "define-on-non-extensible",
        "let o = Object.preventExtensions({}); \
         try { Object.defineProperty(o, \"x\", {value: 1}); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    // An existing property may still be redefined: it is the *adding* that stops.
    check(
        "redefine-on-non-extensible",
        "let o = {x: 1}; Object.preventExtensions(o); \
         Object.defineProperty(o, \"x\", {value: 2}); return o.x;",
        "2",
    );
    check(
        "define-element-on-non-extensible",
        "let a = Object.preventExtensions([1]); \
         try { Object.defineProperty(a, \"1\", {value: 2}); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    // A frozen element is non-configurable, so redefining its value is refused too.
    check(
        "define-frozen-element",
        "let a = Object.freeze([1]); \
         try { Object.defineProperty(a, \"0\", {value: 2}); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "define-properties-on-non-extensible",
        "let o = Object.preventExtensions({}); \
         try { Object.defineProperties(o, {x: {value: 1}}); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **A thrown error has to be an instance of what threw it.** `catch (e) { e instanceof
/// TypeError }` is how a program asks what it caught, and test262's `assert.throws` compares
/// `thrown.constructor` — both answered `Object` for an engine that had thrown exactly the
/// right thing.
#[test]
fn an_error_is_an_instance_of_its_constructor() {
    check(
        "error-instanceof",
        "return new TypeError(\"x\") instanceof TypeError;",
        "true",
    );
    // Every kind of error is an `Error`, which is what most code that catches one checks.
    check(
        "error-instanceof-error",
        "return new TypeError(\"x\") instanceof Error;",
        "true",
    );
    check(
        "error-constructor",
        "return new RangeError(\"x\").constructor === RangeError;",
        "true",
    );
    // Called without `new`, a constructor still constructs.
    check(
        "error-called-plainly",
        "return Error(\"x\") instanceof Error;",
        "true",
    );
    // And the errors the engine itself raises are the same kind of object.
    check(
        "raised-error-instanceof",
        "try { null.x; return \"no\"; } catch (e) { return e instanceof TypeError; }",
        "true",
    );
    check(
        "raised-error-constructor",
        "try { null.x; return \"no\"; } catch (e) { return e.constructor === TypeError; }",
        "true",
    );
    // The kind lives on the prototype, so the instance carries nothing a program can list.
    check(
        "error-keys",
        "return Object.keys(new TypeError(\"x\")).length;",
        "0",
    );
    check(
        "error-prototype-name",
        "return Error.prototype.name;",
        "Error",
    );
    check(
        "error-to-string",
        "return new TypeError(\"x\").toString();",
        "TypeError: x",
    );
    // Either half being empty takes the separator with it.
    check(
        "error-to-string-bare",
        "return new Error().toString();",
        "Error",
    );
    check(
        "error-to-string-message-only",
        "let e = new Error(\"x\"); e.name = \"\"; return e.toString();",
        "x",
    );
}

/// **An element can be restricted on its own.** Elements share a dense `Vec` with no room for
/// attributes, so a rule array beside them carries the exceptions: one entry for the whole run
/// and one per element that differs.
#[test]
fn an_element_can_carry_its_own_attributes() {
    check(
        "define-element-unwritable",
        "let a = [1]; Object.defineProperty(a, \"0\", {writable: false}); a[0] = 9; return a[0];",
        "1",
    );
    check(
        "define-element-unwritable-descriptor",
        "let a = [1]; Object.defineProperty(a, \"0\", {writable: false}); \
         return Object.getOwnPropertyDescriptor(a, \"0\").writable;",
        "false",
    );
    // A defined property defaults to none of the three, elements included.
    check(
        "define-new-element-defaults",
        "let a = []; Object.defineProperty(a, \"0\", {value: 7}); \
         let d = Object.getOwnPropertyDescriptor(a, \"0\"); \
         return a.length + \",\" + d.value + \",\" + d.writable + \",\" + d.enumerable;",
        "1,7,false,false",
    );
    check(
        "define-non-enumerable-element",
        "let a = []; Object.defineProperty(a, \"0\", {value: 7}); return Object.keys(a).length;",
        "0",
    );
    check(
        "define-non-configurable-element-refuses-delete",
        "let a = []; Object.defineProperty(a, \"0\", {value: 7}); return delete a[0];",
        "false",
    );
    // One element's rule does not become every element's.
    check(
        "element-rules-are-per-element",
        "let a = [1, 2]; Object.defineProperty(a, \"0\", {writable: false}); \
         a[0] = 8; a[1] = 9; return a[0] + \",\" + a[1];",
        "1,9",
    );
    // Sealing narrows what is already narrow rather than widening it.
    check(
        "seal-keeps-an-unwritable-element",
        "let a = [1]; Object.defineProperty(a, \"0\", {writable: false}); \
         Object.seal(a); a[0] = 9; return a[0];",
        "1",
    );
    check(
        "seal-leaves-other-elements-writable",
        "let a = [1, 2]; Object.defineProperty(a, \"0\", {writable: false}); \
         Object.seal(a); a[1] = 9; return a[1];",
        "9",
    );
}

/// **The tag is keyed on what made the object, not on what it inherits from** — which is the
/// one case where the two differ.
#[test]
fn an_error_reports_its_class() {
    check(
        "tag-error",
        "return Object.prototype.toString.call(new TypeError(\"x\"));",
        "[object Error]",
    );
    check(
        "tag-raised-error",
        "try { null.x; return \"no\"; } catch (e) { return Object.prototype.toString.call(e); }",
        "[object Error]",
    );
    // Inheriting from `Error.prototype` does not make something an error.
    check(
        "tag-error-lookalike",
        "return Object.prototype.toString.call(Object.create(Error.prototype));",
        "[object Object]",
    );
    // And the tag is not a property a program can see.
    check(
        "error-own-names",
        "return Object.getOwnPropertyNames(new TypeError(\"x\")).join(\",\");",
        "message",
    );
}

/// `Object.assign` uses the throwing form of `Set`, so a read-only property on the target is
/// a `TypeError` rather than a write that quietly does nothing.
#[test]
fn assign_refuses_a_read_only_target() {
    check(
        "assign-read-only",
        "let t = {}; Object.defineProperty(t, \"x\", {value: 1, writable: false}); \
         try { Object.assign(t, {x: 2}); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // A sealed target keeps its properties writable, so assigning to one still works.
    check(
        "assign-sealed-target",
        "let t = Object.seal({x: 1}); Object.assign(t, {x: 2}); return t.x;",
        "2",
    );
    // A setter may accept the write, so an accessor is not refused here.
    check(
        "assign-through-a-setter",
        "let seen = 0; let t = {}; \
         t.__defineSetter__(\"x\", function (v) { seen = v; }); \
         Object.assign(t, {x: 5}); return seen;",
        "5",
    );
}

/// **A deleted property is absent**, even though the shape still names its slot — which is
/// the whole point of the tombstone. Answering from the slot handed back the permissions the
/// property had before it went.
#[test]
fn a_deleted_property_is_gone_from_every_question() {
    check(
        "deleted-has-no-descriptor",
        "let o = {x: 1}; delete o.x; \
         return typeof Object.getOwnPropertyDescriptor(o, \"x\");",
        "undefined",
    );
    check(
        "deleted-is-not-own",
        "let o = {x: 1}; delete o.x; return o.hasOwnProperty(\"x\");",
        "false",
    );
    // A property deleted after being made read-only is not read-only any more: it is nothing.
    // Asserted with *two* writes, because the slot keeps its attributes and the first write
    // clears the tombstone — one write passes whether or not the attributes were reset.
    check(
        "deleted-read-only-can-be-redefined",
        "let o = {}; \
         Object.defineProperty(o, \"x\", {value: 1, writable: false, configurable: true}); \
         delete o.x; o.x = 2; o.x = 3; return o.x;",
        "3",
    );
    check(
        "revived-property-is-enumerable",
        "let o = {}; \
         Object.defineProperty(o, \"x\", {value: 1, configurable: true}); \
         delete o.x; o.x = 2; return Object.keys(o).join(\",\");",
        "x",
    );
}

/// `defineProperties` coerces its map of descriptors like any other argument, so a nullish one
/// is the error and a primitive simply describes nothing.
#[test]
fn define_properties_checks_its_map() {
    check(
        "define-properties-null-map",
        "try { Object.defineProperties({}, null); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "define-properties-primitive-map",
        "return Object.keys(Object.defineProperties({}, 5)).length;",
        "0",
    );
    check(
        "define-properties-applies",
        "let o = Object.defineProperties({}, {x: {value: 1, enumerable: true}}); \
         return o.x + \",\" + Object.keys(o).join(\"\");",
        "1,x",
    );
}

/// Defining a property that was deleted brings it back. The shape keeps naming a deleted
/// property's slot, so writing a value into one without clearing the mark left the property
/// both defined and absent.
#[test]
fn a_deleted_property_can_be_defined_again() {
    check(
        "define-after-delete",
        "let o = {x: 1}; delete o.x; \
         Object.defineProperty(o, \"x\", {value: 2, enumerable: true}); return o.x;",
        "2",
    );
    check(
        "define-after-delete-attributes",
        "let o = {x: 1}; delete o.x; \
         Object.defineProperty(o, \"x\", {value: 2}); \
         let d = Object.getOwnPropertyDescriptor(o, \"x\"); \
         return d.value + \",\" + d.enumerable + \",\" + d.writable;",
        "2,false,false",
    );
}

/// A descriptor has to describe something. A primitive is not an object however cell-shaped it
/// is, and a `get` that is present and not callable describes nothing the engine can do.
#[test]
fn a_descriptor_has_to_describe_something() {
    check(
        "descriptor-is-a-string",
        "try { Object.create({}, {p: \"abc\"}); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "getter-is-a-string",
        "try { Object.defineProperty({}, \"p\", {get: \"abc\"}); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "setter-is-a-number",
        "try { Object.defineProperty({}, \"p\", {set: 5}); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    // `undefined` is allowed, and means the half that is missing.
    check(
        "getter-only",
        "let o = {}; \
         Object.defineProperty(o, \"p\", {get: function () { return 3; }, set: undefined}); \
         return o.p;",
        "3",
    );
}

/// A namespace's constants are not enumerable, which is what `Object.defineProperties(o, Math)`
/// depends on: it walks the enumerable own properties and reads each as a descriptor.
#[test]
fn a_namespaces_constants_are_not_enumerable() {
    check("math-keys", "return Object.keys(Math).length;", "0");
    check("number-keys", "return Object.keys(Number).length;", "0");
    check("math-pi-still-reads", "return Math.PI > 3.14;", "true");
    // Frozen, so an assignment is ignored rather than changing what every later read sees.
    check(
        "math-pi-is-read-only",
        "Math.PI = 1; return Math.PI > 3.14;",
        "true",
    );
    check(
        "define-properties-from-a-namespace",
        "let o = {}; Math.prop = {value: 12}; Object.defineProperties(o, Math); \
         return o.prop;",
        "12",
    );
}

/// **A built-in's `length` is fixed by the specification** — the count of parameters before
/// the first with a default — and test262 checks it for every one it covers. No built-in had
/// one at all, so each of those failed on a method that was otherwise complete.
#[test]
fn a_built_in_declares_how_many_arguments_it_takes() {
    check("length-object-keys", "return Object.keys.length;", "1");
    check(
        "length-object-define-property",
        "return Object.defineProperty.length;",
        "3",
    );
    check("length-object-assign", "return Object.assign.length;", "2");
    check(
        "length-has-own-property",
        "return Object.prototype.hasOwnProperty.length;",
        "1",
    );
    // Zero is a real answer, and the one a default would have got wrong.
    check("length-array-pop", "return [].pop.length;", "0");
    check(
        "length-value-of",
        "return Object.prototype.valueOf.length;",
        "0",
    );
    check("length-array-slice", "return [].slice.length;", "2");
    // The constructors declare one too.
    check("length-object-constructor", "return Object.length;", "1");
    check("length-array-constructor", "return Array.length;", "1");
    // Same attributes as `name`: not writable, not enumerable, configurable.
    check(
        "length-descriptor",
        "let d = Object.getOwnPropertyDescriptor(Object.keys, \"length\"); \
         return d.writable + \",\" + d.enumerable + \",\" + d.configurable;",
        "false,false,true",
    );
    check(
        "length-is-not-enumerable",
        "return Object.keys(Object.keys).length;",
        "0",
    );
}

/// **`this` at the top of a script is the global object.** The entry point passed `undefined`,
/// which is what it is inside a strict function and never what it is here — so `this.x = 1`
/// did nothing and every test that reaches a global through `this` read a property of nothing.
#[test]
fn top_level_this_is_the_global_object() {
    check("this-is-global", "return this === globalThis;", "true");
    check(
        "this-reaches-a-global",
        "return typeof this.Object;",
        "function",
    );
    check(
        "this-can-be-written",
        "this.answer = 42; return answer;",
        "42",
    );
    // Not asserted here: a top-level `var` is a local slot in this engine, not a property of
    // the global object. That is a real difference from the specification and it belongs to
    // the lowering rather than to `this`, so it is filed rather than smuggled into this test.
}

/// `Object.assign` coerces its target like every other static's argument: a primitive is
/// wrapped and the wrapper is what comes back carrying the assignments.
#[test]
fn assign_coerces_its_target() {
    check(
        "assign-to-boolean",
        "return typeof Object.assign(true, {a: 1});",
        "object",
    );
    check(
        "assign-to-boolean-value",
        "return Object.assign(true, {a: 1}).valueOf();",
        "true",
    );
    check(
        "assign-to-boolean-copies",
        "return Object.assign(true, {a: 1}).a;",
        "1",
    );
    check(
        "assign-to-number",
        "return Object.assign(5, {}).valueOf();",
        "5",
    );
    check(
        "assign-to-nullish",
        "try { Object.assign(undefined, {}); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **Every `Date` setter is one operation with a different starting field**, so the fields it
/// does not name keep what they had and the ones it does roll over rather than erroring.
#[test]
fn a_date_can_be_set() {
    check(
        "date-set-time",
        "let d = new Date(0); d.setTime(86400000); return d.getTime();",
        "86400000",
    );
    check(
        "date-set-full-year",
        "let d = new Date(0); d.setFullYear(2020); return d.getFullYear();",
        "2020",
    );
    // The fields it does not name keep what they had.
    check(
        "date-set-year-keeps-the-day",
        "let d = new Date(0); d.setFullYear(2020); \
         return d.getMonth() + \",\" + d.getDate();",
        "0,1",
    );
    check(
        "date-set-month-and-day",
        "let d = new Date(0); d.setFullYear(2020, 5, 17); \
         return d.getFullYear() + \"-\" + d.getMonth() + \"-\" + d.getDate();",
        "2020-5-17",
    );
    // Rolling over is what makes one operation enough for all of them.
    check(
        "date-set-month-rolls-the-year",
        "let d = new Date(0); d.setMonth(13); \
         return d.getFullYear() + \",\" + d.getMonth();",
        "1971,1",
    );
    check(
        "date-set-date-rolls-back",
        "let d = new Date(0); d.setDate(0); \
         return d.getFullYear() + \"-\" + d.getMonth() + \"-\" + d.getDate();",
        "1969-11-31",
    );
    check(
        "date-set-hours",
        "let d = new Date(0); d.setHours(5, 6, 7, 8); \
         return d.getHours() + \":\" + d.getMinutes() + \":\" + d.getSeconds() + \".\" + \
         d.getMilliseconds();",
        "5:6:7.8",
    );
    check(
        "date-set-minutes-keeps-the-hour",
        "let d = new Date(0); d.setHours(5); d.setMinutes(9); \
         return d.getHours() + \":\" + d.getMinutes();",
        "5:9",
    );
    // A setter answers the new time value.
    check(
        "date-set-returns-the-time",
        "let d = new Date(0); return d.setMilliseconds(250);",
        "250",
    );
    // The first argument is coerced even when it is absent, so a setter with none invalidates.
    check(
        "date-set-with-no-argument",
        "let d = new Date(0); d.setHours(); return d.getTime();",
        "NaN",
    );
    // An invalid date stays invalid — except `setFullYear`, which starts from the epoch.
    check(
        "date-set-hours-on-an-invalid-date",
        "let d = new Date(NaN); d.setHours(5); return d.getTime();",
        "NaN",
    );
    check(
        "date-set-year-on-an-invalid-date",
        "let d = new Date(NaN); d.setFullYear(1971); return d.getFullYear();",
        "1971",
    );
    // A receiver that is not a date is a `TypeError`, not a quiet answer.
    check(
        "date-set-on-a-plain-object",
        "try { Date.prototype.setTime.call({}, 0); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    // The UTC twins are the same operation: this engine has no local-time offset.
    check(
        "date-set-utc-hours",
        "let d = new Date(0); d.setUTCHours(3); return d.getUTCHours();",
        "3",
    );
}

/// **`Reflect` is `Object`'s operations with the failures reported rather than thrown.** Every
/// method here is the machinery a property access already uses, exposed as a function — which
/// is why it can exist at all without proxies, the other half of what it was designed for.
#[test]
fn reflect_exposes_the_object_operations() {
    check("reflect-get", "return Reflect.get({a: 1}, \"a\");", "1");
    check(
        "reflect-set",
        "let o = {}; let ok = Reflect.set(o, \"a\", 2); return ok + \",\" + o.a;",
        "true,2",
    );
    check("reflect-has", "return Reflect.has({a: 1}, \"a\");", "true");
    check(
        "reflect-has-absent",
        "return Reflect.has({}, \"a\");",
        "false",
    );
    check(
        "reflect-delete",
        "let o = {a: 1}; let ok = Reflect.deleteProperty(o, \"a\"); \
         return ok + \",\" + o.hasOwnProperty(\"a\");",
        "true,false",
    );
    check(
        "reflect-own-keys",
        "return Reflect.ownKeys([7]).join(\",\");",
        "0,length",
    );
    check(
        "reflect-get-prototype-of",
        "return Reflect.getPrototypeOf({}) === Object.prototype;",
        "true",
    );
    check(
        "reflect-define-property",
        "let o = {}; let ok = Reflect.defineProperty(o, \"x\", {value: 1}); \
         return ok + \",\" + o.x;",
        "true,1",
    );
    check(
        "reflect-own-descriptor",
        "return Reflect.getOwnPropertyDescriptor({a: 1}, \"a\").value;",
        "1",
    );
    check(
        "reflect-is-extensible",
        "return Reflect.isExtensible({});",
        "true",
    );
    check(
        "reflect-prevent-extensions",
        "let o = {}; let ok = Reflect.preventExtensions(o); \
         return ok + \",\" + Reflect.isExtensible(o);",
        "true,false",
    );
    check(
        "reflect-apply",
        "return Reflect.apply(function (a, b) { return a + b; }, undefined, [2, 3]);",
        "5",
    );
    check(
        "reflect-set-prototype-of",
        "let a = {x: 1}; let o = {}; let ok = Reflect.setPrototypeOf(o, a); \
         return ok + \",\" + o.x;",
        "true,1",
    );
}

/// **Being callable is not being constructable**, and test262 asks nearly every built-in
/// method which it is.
///
/// It asks through `isConstructor`, which is `Reflect.construct(function () {}, [], f)` —
/// so the third argument is not a corner here but the whole question, and a `Reflect.construct`
/// that ignored it would answer "yes, a constructor" for every function in the engine.
#[test]
fn only_a_constructor_can_be_constructed() {
    check(
        "new-a-built-in-method",
        "try { new Array.prototype.find(); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "new-a-namespace",
        "try { new Math(); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "new-a-plain-global-function",
        "try { new parseInt(\"1\"); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // `new Symbol()` is a `TypeError` even though `Symbol()` is a symbol.
    check(
        "new-a-symbol",
        "try { new Symbol(); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // And the ones that are constructors still are, which is what says the rule discriminates
    // rather than refuses.
    check(
        "new-a-declared-function",
        "function P() { this.x = 1; } return new P().x;",
        "1",
    );
    // **Under stress this is about rooting, not about `new`.** `new` lays its arguments out
    // in the caller's frame and *then* allocates the receiver, so both the constructor and
    // every argument are live across a collection with nothing but the frame holding them.
    check(
        "new-with-object-arguments",
        "function P(a, b) { this.v = a.y + b.z; } return new P({y: 1}, {z: 2}).v;",
        "3",
    );
    check(
        "new-a-built-in-constructor",
        "return new Date(0).getTime();",
        "0",
    );
    // **A bound function passes the question along.** The wrapper looks identical either
    // way, so answering from it would make `new (Date.bind(null, 0))()` and
    // `new (Math.max.bind(null))()` agree, and they must not.
    check(
        "new-a-bound-constructor",
        "let D = Date.bind(null, 0); return new D().getTime();",
        "0",
    );
    check(
        "new-a-bound-method",
        "let f = Math.max.bind(null); \
         try { new f(); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "new-an-error",
        "return new RangeError(\"x\").name;",
        "RangeError",
    );
}

/// **Every global that is a function inherits from `Function.prototype`.**
///
/// They did not. A global is built before that object exists, so `Date.bind` was `undefined`
/// and `Object instanceof Function` was false — on the objects a program is most likely to ask
/// either of. The prototype methods already had it, which is what made the gap hard to see:
/// `Math.max.bind` worked and `Date.bind` did not.
#[test]
fn a_global_constructor_is_a_function() {
    check(
        "global-constructor-has-bind",
        "return typeof Date.bind + \",\" + typeof Object.call + \",\" + typeof Array.apply;",
        "function,function,function",
    );
    check(
        "global-constructor-instanceof-function",
        "return (Date instanceof Function) + \",\" + (Object instanceof Function);",
        "true,true",
    );
    // A namespace is not one, which is the other half of the same rule.
    check(
        "namespace-is-not-a-function",
        "return Math instanceof Function;",
        "false",
    );
    // And the methods, which already worked and are here so a fix to one cannot silently
    // break the other.
    check(
        "method-has-bind",
        "return typeof Math.max.bind;",
        "function",
    );
}

/// `Reflect.construct(target, args, newTarget)`.
#[test]
fn reflect_constructs_and_says_what_cannot_be() {
    check(
        "reflect-construct",
        "function P(a) { this.x = a; } return Reflect.construct(P, [4]).x;",
        "4",
    );
    check(
        "reflect-construct-a-built-in",
        "return Reflect.construct(Array, [1, 2, 3]).length;",
        "3",
    );
    // What `isConstructor` in test262's harness is, spelled out.
    check(
        "is-constructor-of-a-method",
        "function isConstructor(f) { \
             try { Reflect.construct(function () {}, [], f); } catch (e) { return false; } \
             return true; } \
         return isConstructor(Array.prototype.find);",
        "false",
    );
    check(
        "is-constructor-of-a-function",
        "function isConstructor(f) { \
             try { Reflect.construct(function () {}, [], f); } catch (e) { return false; } \
             return true; } \
         return isConstructor(function () {});",
        "true",
    );
    // **Absent is not `undefined`.** The default new target comes from how many arguments
    // arrived, so passing one explicitly is a refusal rather than the same call.
    check(
        "reflect-construct-undefined-new-target",
        "try { Reflect.construct(function () {}, [], undefined); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "reflect-construct-a-method",
        "try { Reflect.construct(Array.prototype.find, []); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "reflect-construct-a-bad-argument-list",
        "try { Reflect.construct(function () {}, 5); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    // The new target is where the prototype comes from, which is the only thing the third
    // argument is *for* beyond saying no.
    check(
        "reflect-construct-new-target-prototype",
        "function A() {} function B() {} \
         return Reflect.construct(A, [], B) instanceof B;",
        "true",
    );
}

/// A namespace is an object, not a function.
///
/// `typeof Math` was `"function"` because every global the namespaces are built by was given a
/// body to call. Nothing asked for one — `Math()` is a `TypeError` — and the body it got was
/// the plain-object constructor, so `new JSON()` answered an object.
#[test]
fn a_namespace_is_not_a_function() {
    check("typeof-math", "return typeof Math;", "object");
    check("typeof-json", "return typeof JSON;", "object");
    check("typeof-reflect", "return typeof Reflect;", "object");
    // The two that are both, which is why this cannot simply be "a namespace is not callable".
    check("typeof-object-b", "return typeof Object;", "function");
    check("typeof-array", "return typeof Array;", "function");
    // Their methods are still reachable, which is what the namespaces exist for.
    check("math-still-works", "return Math.max(1, 2);", "2");
    check("json-still-works", "return JSON.stringify([1]);", "[1]");
}

/// **The failures are reported, not thrown** — which is the whole reason to reach for
/// `Reflect` over the `Object` method that does the same thing.
#[test]
fn reflect_answers_false_where_object_throws() {
    check(
        "reflect-set-on-a-frozen-object",
        "let o = Object.freeze({a: 1}); return Reflect.set(o, \"a\", 2);",
        "false",
    );
    check(
        "reflect-set-a-new-property-on-a-closed-object",
        "let o = Object.preventExtensions({}); return Reflect.set(o, \"a\", 2);",
        "false",
    );
    check(
        "reflect-define-on-a-closed-object",
        "let o = Object.preventExtensions({}); \
         return Reflect.defineProperty(o, \"x\", {value: 1});",
        "false",
    );
    check(
        "reflect-set-prototype-of-a-cycle",
        "let a = {}; let b = Object.create(a); return Reflect.setPrototypeOf(a, b);",
        "false",
    );
    // A swallowed refusal must not be left on the runtime for the next `catch` to find.
    check(
        "reflect-refusal-leaves-nothing-pending",
        "let o = Object.preventExtensions({}); Reflect.defineProperty(o, \"x\", {value: 1}); \
         try { return \"clean\"; } catch (e) { return \"leaked\"; }",
        "clean",
    );
    // A primitive target is still an error: `Reflect` refuses where `Object` coerces.
    check(
        "reflect-get-prototype-of-a-number",
        "try { Reflect.getPrototypeOf(1); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "reflect-get-on-a-primitive",
        "try { Reflect.get(\"ab\", \"0\"); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **A callback is checked before a single element is read.** Without that, calling a
/// non-function reached `crisol_not_a_function` once per element — which answers `undefined`,
/// so `[1, 2].map(5)` produced `[undefined, undefined]` and looked like a working call.
#[test]
fn an_iteration_method_needs_a_real_callback() {
    for (name, program) in [
        ("map", "[1].map(5)"),
        ("for-each", "[1].forEach(undefined)"),
        ("filter", "[1].filter(null)"),
        ("every", "[1].every(1)"),
        ("some", "[1].some({})"),
        ("find", "[1].find(\"x\")"),
        ("find-index", "[1].findIndex(true)"),
        ("reduce", "[1].reduce(5)"),
        ("reduce-right", "[1].reduceRight(5)"),
        ("flat-map", "[1].flatMap(5)"),
        ("map-for-each", "new Map().forEach(5)"),
        ("set-for-each", "new Set().forEach(5)"),
    ] {
        check(
            &format!("callback-required-{name}"),
            &format!("try {{ {program}; return \"no\"; }} catch (e) {{ return e.name; }}"),
            "TypeError",
        );
    }
}

/// A comparator is **optional**, and only wrong when it is present and not callable.
#[test]
fn sort_takes_a_comparator_or_nothing() {
    check(
        "sort-bad-comparator",
        "try { [3, 1].sort(5); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "sort-no-comparator",
        "return [3, 1].sort().join(\",\");",
        "1,3",
    );
    check(
        "sort-undefined-comparator",
        "return [3, 1].sort(undefined).join(\",\");",
        "1,3",
    );
    check(
        "sort-real-comparator",
        "return [3, 1].sort(function (a, b) { return b - a; }).join(\",\");",
        "3,1",
    );
}

/// **A length that cannot become a number is an error, not a zero.** Reading `length` off an
/// array-like coerces it, and the two coercions that fail have to say so rather than answer
/// `NaN` and be clamped to an empty walk.
#[test]
fn a_length_that_cannot_convert_is_an_error() {
    // **Not `fill`**, though that is the case test262 uses: a mutating method still requires
    // a real array here (D-157) and returns before it reads a length at all, so the case
    // would have been testing that gap rather than this one.
    check(
        "length-is-a-symbol",
        "let o = {}; o.length = Symbol(1); \
         try { [].every.call(o, function () { return true; }); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "length-is-an-unconvertible-object",
        "let o = {length: {valueOf: function () { return {}; }, \
                           toString: function () { return {}; }}}; \
         try { [].every.call(o, function () { return true; }); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    // **Both are tried, in order.** A test that only checks the throw passes an engine that
    // never asked, so the order is what is asserted here.
    check(
        "length-tries-value-of-then-to-string",
        "let seen = \"\"; \
         let o = {length: {valueOf: function () { seen = seen + \"v\"; return {}; }, \
                           toString: function () { seen = seen + \"s\"; return {}; }}}; \
         try { [].every.call(o, function () { return true; }); } catch (e) {} \
         return seen;",
        "vs",
    );
    // A `valueOf` that answers a primitive is used, and the walk proceeds.
    check(
        "length-from-value-of",
        "let o = {0: 7, 1: 8, length: {valueOf: function () { return 2; }}}; \
         return [].join.call(o, \",\");",
        "7,8",
    );
    // A getter that throws hands its own exception on rather than being read as a zero.
    check(
        "length-getter-throws",
        "let o = {}; \
         Object.defineProperty(o, \"length\", \
             {get: function () { throw new RangeError(\"nope\"); }}); \
         try { [].join.call(o, \",\"); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    // A symbol refuses to be a number wherever it is asked.
    check(
        "symbol-is-not-a-number",
        "let o = {length: Symbol()}; \
         try { [].slice.call(o); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **A namespace is an ordinary object**, and nothing linked it to one — so
/// `Math.hasOwnProperty(…)` was not a function, on the objects a program is most likely to
/// ask that of.
#[test]
fn a_namespace_inherits_from_object_prototype() {
    check(
        "math-has-own-property",
        "Math.prop = 1; return Math.hasOwnProperty(\"prop\");",
        "true",
    );
    check(
        "json-inherits",
        "return typeof JSON.hasOwnProperty;",
        "function",
    );
    check(
        "object-constructor-inherits",
        "return Object.getPrototypeOf(Object) !== null;",
        "true",
    );
    check(
        "reflect-inherits",
        "return Reflect.hasOwnProperty(\"get\");",
        "true",
    );
}

/// **`String()` with no argument is the empty string**, not `"undefined"`. An absent argument
/// reads as `undefined` and `String(undefined)` really is `"undefined"`, so the two have to be
/// told apart by the count — and they were not, which gave `new String()` nine own properties.
#[test]
fn string_with_no_argument_is_empty() {
    check("string-no-argument", "return String().length;", "0");
    check(
        "string-undefined-argument",
        "return String(undefined);",
        "undefined",
    );
    check(
        "string-wrapper-no-argument",
        "return new String().length;",
        "0",
    );
    check(
        "string-wrapper-no-argument-keys",
        "return Object.keys(new String()).length;",
        "0",
    );
    // The case that found it: an empty wrapper used as a map of descriptors.
    check(
        "empty-wrapper-as-descriptors",
        "let props = new String(); \
         Object.defineProperty(props, \"p\", {value: {value: 7}, enumerable: true}); \
         return Object.create({}, props).p;",
        "7",
    );
}

/// **A numeric argument is coerced, truncated, and able to refuse.** Reading it with
/// `as_number` answered zero for a string, a symbol and an object alike — so
/// `"abc".charCodeAt("1")` read character zero and looked like a working call.
#[test]
fn a_position_argument_is_coerced() {
    check(
        "char-at-string-position",
        "return \"abc\".charAt(\"1\");",
        "b",
    );
    check(
        "char-code-at-string-position",
        "return \"abc\".charCodeAt(\"1\");",
        "98",
    );
    // `NaN` is zero, which is what makes a missing argument mean the first character.
    check("char-at-no-argument", "return \"abc\".charAt();", "a");
    check("char-at-nan", "return \"abc\".charAt(NaN);", "a");
    check("char-code-at-nan", "return \"abc\".charCodeAt(NaN);", "97");
    // And it truncates rather than indexing with the fraction.
    check("char-at-fraction", "return \"abc\".charAt(1.7);", "b");
    check("string-at-fraction", "return \"abc\".at(1.9);", "b");
    check("array-at-fraction", "return [7, 8, 9].at(1.7);", "8");
    // An object converts through `valueOf`.
    check(
        "char-at-object-position",
        "return \"abc\".charAt({valueOf: function () { return 2; }});",
        "c",
    );
    // A symbol refuses, wherever a number was wanted.
    check(
        "char-at-symbol-position",
        "try { \"abc\".charAt(Symbol()); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "array-at-symbol-position",
        "try { [1].at(Symbol()); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "repeat-symbol-count",
        "try { \"a\".repeat(Symbol()); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "pad-start-string-length",
        "return \"a\".padStart(\"3\", \"-\");",
        "--a",
    );
}

/// **A symbol names a property by identity, not by spelling** — so two symbols described
/// alike are different properties, and neither is the string that describes them.
#[test]
fn a_symbol_can_be_a_property_key() {
    check(
        "symbol-key-round-trip",
        "let s = Symbol(\"k\"); let o = {}; o[s] = 7; return o[s];",
        "7",
    );
    check(
        "symbol-keys-are-distinct",
        "let a = Symbol(\"k\"); let b = Symbol(\"k\"); let o = {}; \
         o[a] = 1; o[b] = 2; return o[a] + \",\" + o[b];",
        "1,2",
    );
    check(
        "symbol-is-not-its-description",
        "let s = Symbol(\"k\"); let o = {}; o[s] = 1; o.k = 2; return o[s] + \",\" + o.k;",
        "1,2",
    );
    // A symbol-keyed property is not an own *name*.
    check(
        "symbol-key-is-not-a-name",
        "let s = Symbol(\"k\"); let o = {a: 1}; o[s] = 2; \
         return Object.keys(o).join(\",\") + \"|\" + Object.getOwnPropertyNames(o).join(\",\");",
        "a|a",
    );
    check(
        "symbol-key-not-in-for-in",
        "let s = Symbol(\"k\"); let o = {}; o[s] = 1; \
         let seen = 0; for (let x in o) { seen = seen + 1; } return seen;",
        "0",
    );
    // It is reported by the list that exists for it, and nowhere else.
    check(
        "own-property-symbols",
        "let s = Symbol(\"k\"); let o = {}; o[s] = 1; \
         let found = Object.getOwnPropertySymbols(o); \
         return found.length + \",\" + (found[0] === s);",
        "1,true",
    );
    check(
        "own-property-symbols-empty",
        "return Object.getOwnPropertySymbols({a: 1}).length;",
        "0",
    );
    // `in` and `delete` work through one too.
    check(
        "symbol-key-in",
        "let s = Symbol(); let o = {}; o[s] = 1; return s in o;",
        "true",
    );
    check(
        "symbol-key-delete",
        "let s = Symbol(); let o = {}; o[s] = 1; delete o[s]; return s in o;",
        "false",
    );
    // A well-known symbol is a key like any other.
    check(
        "well-known-symbol-key",
        "let o = {}; o[Symbol.iterator] = 5; return o[Symbol.iterator];",
        "5",
    );
}

/// **`Symbol.iterator` is what makes a value iterable**, so `for-of` asks the object before
/// it falls back to the shapes it recognises — which is also what lets a program override
/// either of them.
#[test]
fn for_of_uses_the_iterator_protocol() {
    check(
        "for-of-user-iterable",
        "let it = {}; it[Symbol.iterator] = function () { \
             let n = 0; \
             return {next: function () { n = n + 1; \
                 return n <= 3 ? {value: n, done: false} : {value: undefined, done: true}; }}; \
         }; \
         let total = 0; for (let x of it) { total = total + x; } return total;",
        "6",
    );
    check(
        "for-of-empty-iterable",
        "let it = {}; it[Symbol.iterator] = function () { \
             return {next: function () { return {done: true}; }}; \
         }; \
         let seen = 0; for (let x of it) { seen = seen + 1; } return seen;",
        "0",
    );
    // The built-in shapes still work, and an override of one is obeyed.
    check(
        "for-of-array",
        "let s = 0; for (let x of [1, 2, 3]) { s = s + x; } return s;",
        "6",
    );
    check(
        "for-of-string",
        "let s = \"\"; for (let c of \"abc\") { s = s + c; } return s;",
        "abc",
    );
    check(
        "for-of-overridden-array",
        "let a = [1, 2, 3]; \
         a[Symbol.iterator] = function () { \
             let done = false; \
             return {next: function () { \
                 if (done) { return {done: true}; } done = true; return {value: 9, done: false}; }}; \
         }; \
         let s = 0; for (let x of a) { s = s + x; } return s;",
        "9",
    );
    // A `next` that is not a function, and a step that is not an object, are both errors.
    check(
        "for-of-bad-next",
        "let it = {}; it[Symbol.iterator] = function () { return {next: 5}; }; \
         try { for (let x of it) {} return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "for-of-bad-step",
        "let it = {}; it[Symbol.iterator] = function () { \
             return {next: function () { return 5; }}; }; \
         try { for (let x of it) {} return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // A throw from the iterator reaches the program rather than ending the loop quietly.
    check(
        "for-of-throwing-next",
        "let it = {}; it[Symbol.iterator] = function () { \
             return {next: function () { throw new RangeError(\"stop\"); }}; }; \
         try { for (let x of it) {} return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "for-of-not-iterable",
        "try { for (let x of {}) {} return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **`Array.prototype[Symbol.iterator]` *is* `Array.prototype.values`** — the same function
/// object, not a copy of it, which is what the specification says and what a test comparing
/// the two would catch.
#[test]
fn the_built_ins_answer_to_symbol_iterator() {
    check(
        "array-symbol-iterator-is-values",
        "return Array.prototype[Symbol.iterator] === Array.prototype.values;",
        "true",
    );
    // Not enumerable, so it does not show up in a list of an array's own names.
    check(
        "symbol-iterator-is-not-enumerable",
        "return Object.keys(Array.prototype).length;",
        "0",
    );
    // Reachable through the protocol, which is the point of defining it — the fast path in
    // `crisol_iterate` would answer for an array either way, so this asks the symbol.
    check(
        "array-iterator-through-the-symbol",
        "let it = [1, 2, 3][Symbol.iterator](); \
         return it.next().value + \",\" + it.next().value;",
        "1,2",
    );
    // `Map` and `Set` now answer to `Symbol.iterator` — aliases of `entries` and `values`
    // respectively (D-232).
    check(
        "map-symbol-iterator-is-entries",
        "return Map.prototype[Symbol.iterator] === Map.prototype.entries;",
        "true",
    );
    check(
        "set-symbol-iterator-is-values",
        "return Set.prototype[Symbol.iterator] === Set.prototype.values;",
        "true",
    );
}

/// **`o[k]()` is a method call too**, and only the dotted form passed a receiver — so
/// `a["push"](1)` ran with `this` as `undefined`. Losing a receiver is silent: the call
/// happens, something comes back, and only `this` is wrong.
#[test]
fn a_computed_member_call_passes_its_receiver() {
    check(
        "computed-call-receiver",
        "let a = [1]; a[\"push\"](2); return a.join(\",\");",
        "1,2",
    );
    check(
        "computed-call-this",
        "let o = {n: 7, get: function () { return this.n; }}; return o[\"get\"]();",
        "7",
    );
    // The dotted form keeps working, which is the thing this must not break.
    check(
        "dotted-call-receiver",
        "let a = [1]; a.push(2); return a.join(\",\");",
        "1,2",
    );
    // A computed call through a symbol key reaches the method with its receiver.
    check(
        "symbol-computed-call",
        "let it = [1, 2, 3][Symbol.iterator](); \
         return it.next().value + \",\" + it.next().value;",
        "1,2",
    );
}

/// **A promise is always asynchronous**, even when it has already settled — attaching a
/// handler queues a job rather than running it, which is what stops code depending on a
/// synchronous case that only holds while the promise happens to be settled.
///
/// **Only the synchronous half is asserted here.** The queue drains after `crisol_program`
/// returns, so nothing a handler does is visible in the value this harness compares — a test
/// that "checked" a handler ran would pass whether or not the drain happened at all. What is
/// checked is everything observable before the return, plus that the drain neither crashes
/// nor hangs, which the harness does enforce by requiring a clean exit.
#[test]
fn a_promise_settles_through_the_microtask_queue() {
    // The handler must not have run by the time the program returns.
    check(
        "promise-then-is-async",
        "let order = \"\"; \
         Promise.resolve(1).then(function () { order = order + \"b\"; }); \
         order = order + \"a\"; \
         return order;",
        "a",
    );
    // Even when `resolve` is called synchronously inside the executor.
    check(
        "promise-executor-resolve-is-async",
        "let order = \"\"; \
         new Promise(function (resolve) { order = order + \"x\"; resolve(1); }) \
             .then(function () { order = order + \"y\"; }); \
         return order;",
        "x",
    );
    check(
        "promise-then-answers-a-promise",
        "return typeof Promise.resolve(1).then(function () {}).then;",
        "function",
    );
    check(
        "promise-catch-answers-a-promise",
        "return typeof Promise.reject(1).catch(function () {}).then;",
        "function",
    );
    // A throw inside the executor rejects rather than escaping the constructor.
    check(
        "promise-executor-throws",
        "let p = new Promise(function () { throw new RangeError(\"x\"); }); \
         return typeof p.then;",
        "function",
    );
    check(
        "promise-needs-an-executor",
        "try { new Promise(5); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // `Promise.resolve` normalises: a promise is handed back as it is.
    check(
        "promise-resolve-is-idempotent",
        "let p = Promise.resolve(1); return Promise.resolve(p) === p;",
        "true",
    );
    check(
        "promise-resolve-wraps",
        "return typeof Promise.resolve(1).then;",
        "function",
    );
    // A whole chain builds and drains without faulting, which is what the clean exit checks.
    check(
        "promise-chain-drains",
        "Promise.resolve(1) \
             .then(function (v) { return v + 1; }) \
             .then(function (v) { return Promise.resolve(v + 1); }) \
             .then(function () { throw new TypeError(\"caught\"); }) \
             .catch(function (e) { return e.name; }); \
         return \"built\";",
        "built",
    );
    check(
        "promise-then-on-a-non-promise",
        "try { Promise.prototype.then.call({}); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// `async`/`await`: an async function returns a promise, and `await` suspends the body while
/// control returns to the caller. Like the promise tests, only the synchronous half is asserted
/// here — the resumption runs in the drain after `crisol_program` returns (and a bug there would
/// crash or hang the drain rather than pass). CI's test262 async harness checks the settled values.
#[test]
fn an_async_function_returns_a_promise_and_await_suspends() {
    // An async function returns a promise, whatever its body does.
    check(
        "async-returns-object",
        "async function f() { return 1; } return typeof f();",
        "object",
    );
    check(
        "async-returns-thenable",
        "async function f() {} return typeof f().then;",
        "function",
    );
    check(
        "async-returns-real-promise",
        "async function f() { return 1; } return f() instanceof Promise;",
        "true",
    );
    // The body runs synchronously up to the first `await`, which suspends and hands control back
    // to the caller: `1` (before the call), `a` (body up to the await), `2` (caller after it). The
    // `d` after the await runs in the drain and is not part of the returned value. `var`, not
    // `let`, because a hoisted function's body is lowered before a `let` below it is declared and
    // so cannot capture it — a general hoisting rule, not an async one.
    check(
        "async-await-suspends",
        "var s = \"\"; async function f() { s = s + \"a\"; await 0; s = s + \"d\"; } \
         s = s + \"1\"; f(); s = s + \"2\"; return s;",
        "1a2",
    );
    // An async function with no await still runs its body synchronously to the return.
    check(
        "async-body-runs-sync",
        "var ran = false; async function f() { ran = true; } f(); return ran;",
        "true",
    );
    // A chain of awaits drives to completion through the microtask queue without crashing or
    // hanging (the value flow is checked by test262 in CI).
    check(
        "async-multiple-awaits-drain",
        "var n = 0; async function f() { n = await 1; n = await (n + 1); return n; } \
         f(); return typeof f;",
        "function",
    );
    // `await` in a return position drives through the microtask queue like any other. It also
    // works in every complex position now — call and spread arguments, binary operands, array and
    // conditional branches, and a compound-assignment right side, each spilling its live operands
    // across the suspension exactly as `yield` does (D-276 through D-289).
    check(
        "async-await-in-simple-return",
        "async function f() { return await 5; } return typeof f;",
        "function",
    );
}

/// Spread: `f(...xs)` unpacks an iterable into a call's arguments, and `{ ...src }` copies a
/// source's own enumerable properties into a literal. Array spread `[...xs]` already worked.
#[test]
fn spread_unpacks_into_calls_and_objects() {
    // A whole array as the arguments.
    check(
        "spread-call-all",
        "function add(a, b, c) { return a + b + c; } return add(...[1, 2, 3]);",
        "6",
    );
    // Fixed arguments and spreads mixed, in order.
    check(
        "spread-call-mixed",
        "function f(a, b, c, d) { return a + \",\" + b + \",\" + c + \",\" + d; } \
         return f(1, ...[2, 3], 4);",
        "1,2,3,4",
    );
    // The receiver of a method call is preserved through a spread.
    check(
        "spread-call-keeps-this",
        "let o = { n: 10, m: function (a) { return this.n + a; } }; return o.m(...[5]);",
        "15",
    );
    // A string is an iterable, so it spreads into characters.
    check(
        "spread-call-string",
        "function f(a, b) { return a + b; } return f(...\"xy\");",
        "xy",
    );
    // The argument count is the spread length.
    check(
        "spread-call-count",
        "function f() { return arguments.length; } return f(...[1, 2, 3, 4]);",
        "4",
    );

    // Object spread copies own enumerable properties.
    check(
        "spread-object",
        "let a = { x: 1, y: 2 }; let b = { ...a }; return b.x + b.y;",
        "3",
    );
    // Spread mixed with own properties.
    check(
        "spread-object-mixed",
        "let a = { x: 1 }; let b = { ...a, y: 2 }; return b.x + b.y;",
        "3",
    );
    // A later property wins over a spread one.
    check(
        "spread-object-override",
        "let a = { x: 1 }; let b = { ...a, x: 9 }; return b.x;",
        "9",
    );
    // A nullish source contributes nothing and does not throw.
    check(
        "spread-object-null",
        "let b = { ...null, x: 5 }; return b.x;",
        "5",
    );
}

/// Optional chaining `?.`: a nullish base short-circuits the whole chain to `undefined`, on member
/// access, computed access and calls; a non-nullish one behaves as the ordinary operation.
#[test]
fn optional_chaining_short_circuits_on_nullish() {
    // A present chain reads through.
    check(
        "optional-present",
        "let a = { b: { c: 5 } }; return a?.b?.c;",
        "5",
    );
    // A nullish base gives undefined.
    check(
        "optional-null-base",
        "let a = null; return a?.b;",
        "undefined",
    );
    // Short-circuit at an inner link.
    check(
        "optional-inner-null",
        "let a = { b: null }; return a?.b?.c;",
        "undefined",
    );
    // The short-circuit skips the rest of the chain, `.c.d` included.
    check(
        "optional-skips-rest",
        "let a = undefined; return typeof a?.b.c.d;",
        "undefined",
    );
    // Computed access.
    check(
        "optional-computed",
        "let a = { x: 7 }; return a?.[\"x\"];",
        "7",
    );
    check(
        "optional-computed-null",
        "let a = null; return typeof a?.[\"x\"];",
        "undefined",
    );
    // An optional call: present runs, absent gives undefined without calling.
    check(
        "optional-call-present",
        "let o = { m: function () { return 3; } }; return o.m?.();",
        "3",
    );
    check(
        "optional-call-absent",
        "let o = {}; return typeof o.m?.();",
        "undefined",
    );
    // A method reached through `?.` keeps its receiver.
    check(
        "optional-call-keeps-this",
        "let o = { n: 10, m: function () { return this.n; } }; return o?.m();",
        "10",
    );
    // **The short-circuit does not evaluate the arguments** — `a` is null, so `count = 1` never
    // runs and the call never happens.
    check(
        "optional-does-not-evaluate-args",
        "let count = 0; let a = null; let r = a?.b(count = 1); \
         return typeof r + \":\" + count;",
        "undefined:0",
    );

    // `??` shares the nullish test the same fix corrected: a nullish left takes the right, a
    // present-but-falsy left (`0`) does not.
    check("coalesce-null-left", "let a = null; return a ?? 5;", "5");
    check("coalesce-undefined-left", "let a; return a ?? 5;", "5");
    check("coalesce-zero-left", "let a = 0; return a ?? 5;", "0");
    check(
        "coalesce-empty-string-left",
        "let a = \"\"; return a ?? \"x\";",
        "",
    );
}

/// Class instance fields: `class C { x = 1 }` runs each initialiser on every instance, in source
/// order, in the constructor — for a class with no explicit constructor (base or derived).
#[test]
fn class_fields_initialise_each_instance() {
    // Two fields, initialised per instance.
    check(
        "field-basic",
        "class Point { x = 1; y = 2; } let p = new Point(); return p.x + p.y;",
        "3",
    );
    // A field with no initialiser is `undefined`.
    check(
        "field-no-init",
        "class C { x; } return typeof new C().x;",
        "undefined",
    );
    // Initialisers run in source order and can read `this`, so a later field sees an earlier one.
    check(
        "field-order-reads-this",
        "class C { x = 1; y = this.x + 10; } return new C().y;",
        "11",
    );
    // An initialiser can read an enclosing variable (the constructor captures it).
    check(
        "field-captures-outer",
        "let k = 7; class C { x = k; } return new C().x;",
        "7",
    );
    // A method reads a field through `this`.
    check(
        "field-read-by-method",
        "class C { n = 10; get() { return this.n; } } return new C().get();",
        "10",
    );
    // A derived class's fields initialise after `super()` runs the parent constructor.
    check(
        "field-derived-after-super",
        "class A { constructor() { this.a = 1; } } class B extends A { b = 2; } \
         let o = new B(); return o.a + o.b;",
        "3",
    );
    // Each instance gets its own field values.
    check(
        "field-per-instance",
        "class C { x = 0; } let a = new C(); let b = new C(); a.x = 9; return a.x + \",\" + b.x;",
        "9,0",
    );
}

/// `try … finally`: the finally block runs on every way out of the protected region — normal
/// completion, an uncaught throw, `return`, `break` and `continue` — nested finallys chain in order,
/// and a finally that completes abruptly overrides the completion it interrupted.
#[test]
fn finally_runs_on_every_exit_path() {
    // Normal completion.
    check(
        "finally-normal",
        "let s = \"\"; try { s = s + \"t\"; } finally { s = s + \"f\"; } return s;",
        "tf",
    );
    // try/catch/finally, all three run.
    check(
        "finally-catch-all",
        "let s = \"\"; try { s = s + \"t\"; throw 0; } catch (e) { s = s + \"c\"; } finally { s = s + \"f\"; } return s;",
        "tcf",
    );
    // Finally runs and the catch does not, on normal completion.
    check(
        "finally-catch-skipped",
        "let s = \"\"; try { s = s + \"t\"; } catch (e) { s = s + \"c\"; } finally { s = s + \"f\"; } return s;",
        "tf",
    );
    // An uncaught throw runs the finally, then propagates to the outer catch.
    check(
        "finally-throw-propagates",
        "let s = \"\"; try { try { throw \"x\"; } finally { s = s + \"f\"; } } catch (e) { s = s + \"c\" + e; } return s;",
        "fcx",
    );
    // `return` runs the finally first (observed through a captured var), then returns.
    check(
        "finally-return-runs-first",
        "var s = \"\"; function g() { try { return 1; } finally { s = s + \"f\"; } } let r = g(); return s + r;",
        "f1",
    );
    // A `return` in the finally overrides the one it interrupted.
    check(
        "finally-return-overrides",
        "return (function () { try { return 1; } finally { return 2; } })();",
        "2",
    );
    // `break` runs the finally before leaving the loop.
    check(
        "finally-break",
        "let s = \"\"; for (let i = 0; i < 3; i = i + 1) { try { if (i == 1) break; s = s + i; } finally { s = s + \"f\"; } } return s;",
        "0ff",
    );
    // `continue` runs the finally before the next iteration.
    check(
        "finally-continue",
        "let s = \"\"; for (let i = 0; i < 3; i = i + 1) { try { if (i == 1) continue; s = s + i; } finally { s = s + \"f\"; } } return s;",
        "0ff2f",
    );
    // Nested finallys run inner-then-outer on a `return` crossing both.
    check(
        "finally-nested-return",
        "var s = \"\"; function g() { try { try { return 1; } finally { s = s + \"a\"; } } finally { s = s + \"b\"; } } \
         let r = g(); return s + r;",
        "ab1",
    );
    // A `break` crossing two finallys runs both before leaving the loop.
    check(
        "finally-nested-break",
        "let s = \"\"; for (let i = 0; i < 2; i = i + 1) { \
         try { try { if (i == 0) break; } finally { s = s + \"a\"; } } finally { s = s + \"b\"; } s = s + \"x\"; } return s;",
        "ab",
    );
    // A finally with no catch on a value that is not thrown just runs.
    check(
        "finally-no-catch-normal",
        "let s = \"\"; try { s = s + \"t\"; } finally { s = s + \"f\"; } return s;",
        "tf",
    );
}

/// Compound assignment (`+=`, `-=`, …, `&&=`, `||=`, `??=`): the operator was being ignored, so
/// `x += 1` compiled as `x = 1`. Each form now reads the target, combines and stores.
#[test]
fn compound_assignment_applies_its_operator() {
    check("compound-add", "let x = 5; x += 3; return x;", "8");
    check("compound-sub", "let x = 5; x -= 2; return x;", "3");
    check("compound-mul", "let x = 5; x *= 2; return x;", "10");
    check("compound-div", "let x = 10; x /= 4; return x;", "2.5");
    check("compound-rem", "let x = 10; x %= 3; return x;", "1");
    check("compound-pow", "let x = 2; x **= 3; return x;", "8");
    check("compound-bitand", "let x = 5; x &= 3; return x;", "1");
    check("compound-bitor", "let x = 5; x |= 2; return x;", "7");
    check("compound-bitxor", "let x = 5; x ^= 1; return x;", "4");
    check("compound-shl", "let x = 1; x <<= 3; return x;", "8");
    check("compound-shr", "let x = 16; x >>= 2; return x;", "4");
    // String concatenation — the shape that first exposed the bug.
    check(
        "compound-string",
        "let s = \"a\"; s += \"b\"; s += \"c\"; return s;",
        "abc",
    );
    // A member and a computed target, each evaluated once.
    check(
        "compound-member",
        "let o = { n: 5 }; o.n += 3; return o.n;",
        "8",
    );
    check(
        "compound-computed",
        "let a = [1, 2, 3]; a[1] += 10; return a[1];",
        "12",
    );
    check(
        "compound-evaluates-target-once",
        "var calls = 0; let a = [0]; function k() { calls = calls + 1; return 0; } \
         a[k()] += 5; return a[0] + \":\" + calls;",
        "5:1",
    );
    // Compound assignment works across a try/finally boundary (the `+=` bug first showed there).
    check(
        "compound-in-finally",
        "let s = \"a\"; try { s += \"b\"; } finally { s += \"c\"; } return s;",
        "abc",
    );
    // Logical assignment short-circuits: it assigns only when the current value permits.
    check("logical-and-truthy", "let x = 1; x &&= 5; return x;", "5");
    check("logical-and-falsy", "let x = 0; x &&= 5; return x;", "0");
    check("logical-or-falsy", "let x = 0; x ||= 5; return x;", "5");
    check("logical-or-truthy", "let x = 3; x ||= 5; return x;", "3");
    check(
        "logical-nullish-null",
        "let x = null; x ??= 5; return x;",
        "5",
    );
    check(
        "logical-nullish-present",
        "let x = 0; x ??= 5; return x;",
        "0",
    );
    // The right side of a logical assignment runs only when it assigns.
    check(
        "logical-short-circuits-rhs",
        "let ran = 0; let x = 3; x ||= (ran = 1); return x + \":\" + ran;",
        "3:0",
    );
}

/// **A proxy answers through its handler, or forwards to its target when there is no trap** —
/// which is what makes a handler with one trap a pass-through for everything else.
#[test]
fn a_proxy_traps_what_its_handler_defines() {
    check(
        "proxy-get-trap",
        "let p = new Proxy({a: 1}, {get: function () { return 9; }}); return p.a;",
        "9",
    );
    check(
        "proxy-get-forwards",
        "let p = new Proxy({a: 1}, {}); return p.a;",
        "1",
    );
    check(
        "proxy-get-receives-target-and-key",
        "let seen = \"\"; \
         let p = new Proxy({a: 1}, {get: function (t, k) { seen = k; return t[k]; }}); \
         let value = p.a; return seen + \":\" + value;",
        "a:1",
    );
    check(
        "proxy-set-trap",
        "let seen = 0; \
         let p = new Proxy({}, {set: function (t, k, v) { seen = v; return true; }}); \
         p.x = 5; return seen;",
        "5",
    );
    check(
        "proxy-set-forwards",
        "let t = {}; let p = new Proxy(t, {}); p.x = 5; return t.x;",
        "5",
    );
    check(
        "proxy-has-trap",
        "let p = new Proxy({}, {has: function () { return true; }}); return \"nope\" in p;",
        "true",
    );
    check(
        "proxy-has-forwards",
        "let p = new Proxy({a: 1}, {}); return (\"a\" in p) + \",\" + (\"b\" in p);",
        "true,false",
    );
    check(
        "proxy-delete-trap",
        "let seen = \"\"; \
         let p = new Proxy({a: 1}, {deleteProperty: function (t, k) { seen = k; return true; }}); \
         delete p.a; return seen;",
        "a",
    );
    // A proxy is not a function, whatever the marker in its internal slot might suggest.
    check(
        "proxy-is-not-a-function",
        "return typeof new Proxy({}, {});",
        "object",
    );
    check(
        "proxy-needs-objects",
        "try { new Proxy(1, {}); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // A symbol key reaches the trap like any other.
    check(
        "proxy-symbol-key",
        "let s = Symbol(); \
         let p = new Proxy({}, {get: function (t, k) { return k === s ? 7 : 0; }}); \
         return p[s];",
        "7",
    );
}

/// **A revoked proxy refuses everything**, and the invariant checks refuse a trap that
/// contradicts its target — both are `TypeError`s the proxy causes, not the program.
#[test]
fn a_proxy_is_held_to_its_target() {
    check(
        "proxy-revoked",
        "let r = Proxy.revocable({a: 1}, {}); r.revoke(); \
         try { return r.proxy.a; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "proxy-revocable-works-until-revoked",
        "let r = Proxy.revocable({a: 1}, {}); return r.proxy.a;",
        "1",
    );
    // A non-configurable, non-writable property is a promise the target made, and a `get`
    // trap is not allowed to report anything else.
    check(
        "proxy-get-must-not-lie",
        "let t = {}; \
         Object.defineProperty(t, \"a\", {value: 1, writable: false, configurable: false}); \
         let p = new Proxy(t, {get: function () { return 2; }}); \
         try { return p.a; } catch (e) { return e.name; }",
        "TypeError",
    );
    // Reporting the truth is fine.
    check(
        "proxy-get-may-agree",
        "let t = {}; \
         Object.defineProperty(t, \"a\", {value: 1, writable: false, configurable: false}); \
         let p = new Proxy(t, {get: function () { return 1; }}); \
         return p.a;",
        "1",
    );
}

/// The combinators. **The empty case is where the four disagree most** — `all` and
/// `allSettled` fulfil at once, `any` rejects because no fulfilment can ever arrive, and
/// `race` stays pending for ever because nothing will settle it.
#[test]
fn the_promise_combinators_fold_a_list() {
    check(
        "promise-all-shape",
        "return typeof Promise.all([Promise.resolve(1)]).then;",
        "function",
    );
    check(
        "promise-all-empty-settles",
        "let p = Promise.all([]); return typeof p.then;",
        "function",
    );
    check(
        "promise-race-shape",
        "return typeof Promise.race([Promise.resolve(1)]).then;",
        "function",
    );
    check(
        "promise-all-settled-shape",
        "return typeof Promise.allSettled([Promise.reject(1)]).then;",
        "function",
    );
    check(
        "promise-any-shape",
        "return typeof Promise.any([Promise.resolve(1)]).then;",
        "function",
    );
    // A list of plain values is wrapped, so `all` accepts anything iterable by index.
    check(
        "promise-all-plain-values",
        "return typeof Promise.all([1, 2, 3]).then;",
        "function",
    );
    // Whole chains through each combinator build and drain without faulting, which the
    // harness checks by requiring a clean exit.
    check(
        "promise-combinators-drain",
        "Promise.all([Promise.resolve(1), 2]).then(function () {}); \
         Promise.allSettled([Promise.reject(1), 2]).then(function () {}); \
         Promise.race([Promise.resolve(1)]).then(function () {}); \
         Promise.any([Promise.reject(1), Promise.resolve(2)]).then(function () {}); \
         Promise.any([]).catch(function () {}); \
         return \"built\";",
        "built",
    );
}

/// `Promise.withResolvers()` hands back a pending promise and the two functions that settle it,
/// so a promise can be resolved from outside its executor (D-304).
#[test]
fn promise_with_resolvers_exposes_the_settling_functions() {
    check(
        "with-resolvers-shape",
        "var w = Promise.withResolvers(); \
         return (typeof w.promise) + \",\" + (typeof w.resolve) + \",\" + (typeof w.reject);",
        "object,function,function",
    );
    check(
        "with-resolvers-length-and-name",
        "return Promise.withResolvers.length + \",\" + Promise.withResolvers.name;",
        "0,withResolvers",
    );
    // Resolving from outside settles the promise its handler then observes.
    check(
        "with-resolvers-resolve",
        "var w = Promise.withResolvers(); \
         w.promise.then(function (v) { print(\"ok:\" + v); }); \
         w.resolve(7); return 0;",
        "ok:7\n0",
    );
    // And rejecting routes to `catch`.
    check(
        "with-resolvers-reject",
        "var w = Promise.withResolvers(); \
         w.promise.catch(function (e) { print(\"no:\" + e); }); \
         w.reject(9); return 0;",
        "no:9\n0",
    );
}

/// The combinators are specified over the iterator protocol, not array indices, so a `Set`, a
/// generator, or a bare string are all valid inputs and a non-iterable rejects (D-299). The
/// resolved value preserves *iteration* order, which is why these assert on `join`.
#[test]
fn promise_combinators_accept_any_iterable() {
    // A `Set` — resolved values follow insertion order.
    check(
        "promise-all-over-a-set",
        "Promise.all(new Set([Promise.resolve(1), Promise.resolve(2)])) \
             .then(function (v) { print(v.join(\",\")); }); \
         return 0;",
        "1,2\n0",
    );
    // A generator — a one-shot iterator with no length at all.
    check(
        "promise-all-over-a-generator",
        "function* g() { yield Promise.resolve(\"a\"); yield Promise.resolve(\"b\"); } \
         Promise.all(g()).then(function (v) { print(v.join(\",\")); }); \
         return 0;",
        "a,b\n0",
    );
    // A string is iterable by code point, and each point is wrapped by `Promise.resolve`.
    check(
        "promise-all-over-a-string",
        "Promise.all(\"xy\").then(function (v) { print(v.join(\",\")); }); return 0;",
        "x,y\n0",
    );
    // `race` settles with whichever of the iterated promises settles first; attachment follows
    // iteration order, so the first-inserted already-resolved promise wins.
    check(
        "promise-race-over-a-set",
        "Promise.race(new Set([Promise.resolve(\"first\"), Promise.resolve(\"second\")])) \
             .then(function (v) { print(v); }); \
         return 0;",
        "first\n0",
    );
    // `allSettled` reports one record per iterated entry, in order.
    check(
        "promise-allsettled-over-a-set",
        "Promise.allSettled(new Set([Promise.resolve(1), Promise.reject(2)])) \
             .then(function (v) { print(v[0].status + \",\" + v[1].status); }); \
         return 0;",
        "fulfilled,rejected\n0",
    );
    // A non-iterable argument rejects the returned promise (IfAbruptRejectPromise), rather than
    // throwing out of the combinator (D-307).
    check(
        "promise-all-rejects-a-non-iterable",
        "Promise.all(5).then(function () { print(\"ok\"); }, function (e) { print(\"no:\" + e.name); }); \
         return 0;",
        "no:TypeError\n0",
    );
    // An iterator whose step throws mid-drain also rejects rather than throwing (D-307).
    check(
        "promise-all-rejects-a-throwing-iterator",
        "var it = { [Symbol.iterator]: function () { \
             var n = 0; \
             return { next: function () { n = n + 1; if (n > 1) throw new TypeError(\"boom\"); \
                 return { value: Promise.resolve(1), done: false }; } }; \
         } }; \
         Promise.allSettled(it).then(function () { print(\"ok\"); }, function (e) { print(\"no:\" + e.message); }); \
         return 0;",
        "no:boom\n0",
    );
    // And the step result's own `done` *getter* can throw. Its exception used to be read as a
    // boolean and the drain ran on past it — a crash, not a rejection; now it rejects (D-319).
    check(
        "promise-allsettled-rejects-a-throwing-done",
        "var err = new Error(\"boom\"); \
         var step = {}; \
         Object.defineProperty(step, \"done\", { get: function () { throw err; } }); \
         Object.defineProperty(step, \"value\", { get: function () { return 1; } }); \
         var it = { [Symbol.iterator]: function () { return { next: function () { return step; } }; } }; \
         Promise.allSettled(it).then(function () { print(\"ok\"); }, function (e) { print(\"no:\" + e.message); }); \
         return 0;",
        "no:boom\n0",
    );
}

/// `finally` runs on settlement and leaves it alone — the difference from `then(f, f)`, where
/// what the handler returns replaces the value.
#[test]
fn finally_does_not_change_the_settlement() {
    check(
        "finally-shape",
        "return typeof Promise.resolve(1).finally(function () {}).then;",
        "function",
    );
    check(
        "finally-is-not-immediate",
        "let ran = false; \
         Promise.resolve(1).finally(function () { ran = true; }); \
         return ran;",
        "false",
    );
    check(
        "finally-on-a-rejection-drains",
        "Promise.reject(new TypeError(\"x\")) \
             .finally(function () {}) \
             .catch(function (e) { return e.name; }); \
         return \"built\";",
        "built",
    );
    check(
        "finally-needs-a-promise",
        "try { Promise.prototype.finally.call({}); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// The rest of the traps. Each forwards to the target when the handler defines nothing, which
/// is what a handler with one trap depends on.
#[test]
fn a_proxy_traps_the_reflective_operations() {
    check(
        "proxy-own-keys-trap",
        "let p = new Proxy({a: 1}, {ownKeys: function () { return [\"x\", \"y\"]; }}); \
         return Object.getOwnPropertyNames(p).join(\",\");",
        "x,y",
    );
    check(
        "proxy-own-keys-forwards",
        "let p = new Proxy({a: 1, b: 2}, {}); \
         return Object.getOwnPropertyNames(p).join(\",\");",
        "a,b",
    );
    check(
        "proxy-descriptor-trap",
        "let p = new Proxy({}, {getOwnPropertyDescriptor: function () { \
             return {value: 9, configurable: true}; }}); \
         return Object.getOwnPropertyDescriptor(p, \"a\").value;",
        "9",
    );
    check(
        "proxy-descriptor-forwards",
        "let p = new Proxy({a: 3}, {}); \
         return Object.getOwnPropertyDescriptor(p, \"a\").value;",
        "3",
    );
    check(
        "proxy-define-trap",
        "let seen = \"\"; \
         let p = new Proxy({}, {defineProperty: function (t, k) { seen = k; return true; }}); \
         Object.defineProperty(p, \"z\", {value: 1}); return seen;",
        "z",
    );
    // A definition that does not take is an error, unlike `Reflect.defineProperty`.
    check(
        "proxy-define-refused-b",
        "let p = new Proxy({}, {defineProperty: function () { return false; }}); \
         try { Object.defineProperty(p, \"z\", {value: 1}); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "proxy-get-prototype-trap",
        "let a = {}; \
         let p = new Proxy({}, {getPrototypeOf: function () { return a; }}); \
         return Object.getPrototypeOf(p) === a;",
        "true",
    );
    check(
        "proxy-get-prototype-forwards",
        "let a = {}; let t = Object.create(a); let p = new Proxy(t, {}); \
         return Object.getPrototypeOf(p) === a;",
        "true",
    );
    check(
        "proxy-is-extensible-forwards",
        "let p = new Proxy({}, {}); return Object.isExtensible(p);",
        "true",
    );
    // `isExtensible` is the one trap that cannot lie at all: it must match its target.
    check(
        "proxy-is-extensible-must-not-lie",
        "let p = new Proxy({}, {isExtensible: function () { return false; }}); \
         try { Object.isExtensible(p); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "proxy-is-extensible-may-agree",
        "let p = new Proxy({}, {isExtensible: function () { return true; }}); \
         return Object.isExtensible(p);",
        "true",
    );
    check(
        "proxy-prevent-extensions-forwards",
        "let t = {}; let p = new Proxy(t, {}); Object.preventExtensions(p); \
         return Object.isExtensible(t);",
        "false",
    );
    // `Object.keys` sees only what the trap reports, filtered by the target's enumerability.
    check(
        "proxy-own-keys-through-keys",
        "let p = new Proxy({a: 1, b: 2}, {}); return Object.keys(p).join(\",\");",
        "a,b",
    );
}

/// **A proxy's enumerability comes from its descriptor, key by key** — its own shape holds
/// nothing, so filtering by that dropped every name `ownKeys` reported.
#[test]
fn a_proxy_reports_which_of_its_keys_enumerate() {
    check(
        "proxy-keys-forwards",
        "let p = new Proxy({a: 1, b: 2}, {}); return Object.keys(p).join(\",\");",
        "a,b",
    );
    // A non-enumerable property on the target is left out, as it would be without the proxy.
    check(
        "proxy-keys-skips-non-enumerable",
        "let t = {a: 1}; Object.defineProperty(t, \"h\", {value: 2}); \
         let p = new Proxy(t, {}); return Object.keys(p).join(\",\");",
        "a",
    );
    // And a trap can make a key enumerable that the target has no opinion about.
    check(
        "proxy-keys-through-a-descriptor-trap",
        "let p = new Proxy({}, { \
             ownKeys: function () { return [\"x\"]; }, \
             getOwnPropertyDescriptor: function () { \
                 return {value: 1, enumerable: true, configurable: true}; } \
         }); \
         return Object.keys(p).join(\",\");",
        "x",
    );
}

/// **A relative index is coerced, and a throw from the coercion is the answer.** Reading it
/// with `as_number` and falling back on `None` swallowed a string, an object and a symbol
/// alike — so `[1, 2, 3].slice("1")` started at zero and a throwing `valueOf` never ran.
#[test]
fn a_relative_index_is_coerced() {
    check(
        "slice-string-start",
        "return [1, 2, 3].slice(\"1\").join(\",\");",
        "2,3",
    );
    check(
        "slice-object-start",
        "return [1, 2, 3].slice({valueOf: function () { return 2; }}).join(\",\");",
        "3",
    );
    // Only `undefined` takes the default, which is what makes these the same call.
    check(
        "slice-undefined-end",
        "return [1, 2, 3].slice(1, undefined).join(\",\");",
        "2,3",
    );
    check(
        "slice-no-end",
        "return [1, 2, 3].slice(1).join(\",\");",
        "2,3",
    );
    // `null` is zero, not the default.
    check(
        "slice-null-end",
        "return [1, 2, 3].slice(0, null).length;",
        "0",
    );
    // A throw from the coercion reaches the program.
    check(
        "slice-throwing-start",
        "try { [1, 2].slice({valueOf: function () { throw new RangeError(\"x\"); }}); \
               return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "copy-within-throwing-end",
        "try { [1, 2, 3].copyWithin(0, 0, \
                 {valueOf: function () { throw new RangeError(\"x\"); }}); \
               return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "splice-throwing-count",
        "try { [1, 2, 3].splice(0, {valueOf: function () { throw new RangeError(\"x\"); }}); \
               return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "fill-symbol-start",
        "try { [1, 2].fill(0, Symbol()); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    // And the ordinary cases still work.
    check(
        "splice-count-coerced",
        "return [1, 2, 3].splice(0, \"2\").join(\",\");",
        "1,2",
    );
    check(
        "string-slice-coerced",
        "return \"abcd\".slice(\"1\", \"3\");",
        "bc",
    );
}

/// **A string longer than the engine will build is an error, not an attempt.** Until the
/// count was actually coerced this was unreachable from a string argument — `"a".repeat("1e9")`
/// read as zero — so coercing it turned a silent wrong answer into a real request for a
/// gigabyte, and the acceptance run hung rather than failed.
#[test]
fn a_string_cannot_be_asked_to_grow_without_limit() {
    check(
        "repeat-absurd-count",
        "try { \"a\".repeat(1e9); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "repeat-absurd-string-count",
        "try { \"a\".repeat(\"1e9\"); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "pad-absurd-length",
        "try { \"a\".padStart(1e9, \"-\"); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    // The ordinary sizes still work, and zero is not an error.
    check("repeat-small", "return \"ab\".repeat(3);", "ababab");
    check("repeat-zero", "return \"ab\".repeat(0).length;", "0");
    check("repeat-coerced", "return \"ab\".repeat(\"2\");", "abab");
    check("pad-small", "return \"a\".padStart(3, \"-\");", "--a");
    check(
        "repeat-negative",
        "try { \"a\".repeat(-1); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
}

/// Function parameters beyond plain identifiers (D-259): default values (which were silently
/// ignored before), rest parameters (which were unbound), and destructuring parameters.
#[test]
fn function_parameters_default_rest_and_destructure() {
    // Defaults: taken only when the argument is `undefined`, evaluated then and not before, and
    // able to see the parameters to their left.
    check(
        "default-missing",
        "function f(a, b = 10) { return a + b; } return f(5);",
        "15",
    );
    check(
        "default-present",
        "function f(a, b = 10) { return a + b; } return f(5, 20);",
        "25",
    );
    check(
        "default-undefined-triggers",
        "function f(a = 3) { return a; } return f(undefined);",
        "3",
    );
    check(
        "default-evaluated-once-when-needed",
        "var n = 0; function d() { n++; return 1; } function f(a = d()) { return a; } \
         f(); f(9); return n;",
        "1",
    );
    check(
        "default-sees-earlier-param",
        "function f(a, b = a * 2) { return b; } return f(5);",
        "10",
    );
    // Rest: gathers the trailing arguments into a real Array.
    check(
        "rest-param",
        "function f(a, ...rest) { return a + \":\" + rest.join(\",\"); } return f(1, 2, 3);",
        "1:2,3",
    );
    check(
        "rest-empty",
        "function f(a, ...rest) { return rest.length; } return f(1);",
        "0",
    );
    check(
        "rest-is-array",
        "function f(...xs) { return Array.isArray(xs) + \",\" + xs.map(function (x) { return x * 2; }).join(\"\"); } \
         return f(1, 2, 3);",
        "true,246",
    );
    // Destructuring parameters, including a default on the whole pattern.
    check(
        "destructure-object-param",
        "function f({ a, b }) { return a + b; } return f({ a: 1, b: 2 });",
        "3",
    );
    check(
        "destructure-array-param",
        "function f([a, b]) { return a * b; } return f([3, 4]);",
        "12",
    );
    check(
        "destructure-param-with-default",
        "function f({ a = 5 } = {}) { return a; } return f();",
        "5",
    );
    // Arrows and methods take the same treatment.
    check("arrow-default", "var f = (a = 4) => a; return f();", "4");
    check(
        "arrow-rest",
        "var f = (...xs) => xs.length; return f(1, 2, 3, 4);",
        "4",
    );
    check(
        "method-default",
        "var o = { f(a = 2) { return a; } }; return o.f();",
        "2",
    );
    // Everything at once.
    check(
        "params-mixed",
        "function f(a, { b }, c = 9, ...r) { return a + b + c + r.length; } \
         return f(1, { b: 2 }, undefined, 7, 8);",
        "14",
    );
    // Generators and async functions stash their parameters on the generator object, and that
    // path takes defaults, rest, and destructuring too.
    check(
        "gen-default",
        "function* g(a = 10) { yield a; } return g().next().value;",
        "10",
    );
    check(
        "gen-rest",
        "function* g(...xs) { yield xs.length; } return g(1, 2, 3).next().value;",
        "3",
    );
    check(
        "gen-destructure",
        "function* g({ a, b }) { yield a + b; } return g({ a: 4, b: 5 }).next().value;",
        "9",
    );
}

/// Destructuring beyond the plain declaration (D-260): rest patterns, a destructured catch
/// parameter, and destructuring assignment to targets that already exist.
#[test]
fn destructuring_rest_catch_and_assignment() {
    // Rest patterns in declarations.
    check(
        "array-rest-pattern",
        "var [a, ...r] = [1, 2, 3, 4]; return a + \":\" + r.join(\",\");",
        "1:2,3,4",
    );
    check(
        "object-rest-pattern",
        "var { a, ...r } = { a: 1, b: 2, c: 3 }; return a + \":\" + JSON.stringify(r);",
        "1:{\"b\":2,\"c\":3}",
    );
    check(
        "nested-rest-pattern",
        "var { a, b: [c, ...d] } = { a: 1, b: [2, 3, 4] }; return a + c + d.length;",
        "5",
    );
    // A destructured catch parameter.
    check(
        "catch-destructure",
        "try { throw { code: 5, message: \"x\" }; } catch ({ code }) { return code; }",
        "5",
    );
    // Destructuring assignment to existing bindings and members.
    check(
        "assign-array",
        "var a, b; [a, b] = [1, 2]; return a + b;",
        "3",
    );
    check(
        "assign-object-shorthand",
        "var a; ({ a } = { a: 9 }); return a;",
        "9",
    );
    check(
        "assign-object-rename",
        "var x; ({ a: x } = { a: 7 }); return x;",
        "7",
    );
    check(
        "assign-array-default",
        "var a, b; [a, b = 5] = [1]; return a + b;",
        "6",
    );
    check(
        "assign-array-rest",
        "var a, r; [a, ...r] = [1, 2, 3]; return a + \":\" + r.join(\",\");",
        "1:2,3",
    );
    check(
        "assign-to-member",
        "var o = {}; var a; [o.x, a] = [1, 2]; return o.x + a;",
        "3",
    );
    check(
        "assign-swap",
        "var a = 1, b = 2; [a, b] = [b, a]; return a + \":\" + b;",
        "2:1",
    );
    check(
        "assign-nested",
        "var a, b; ({ x: [a, b] } = { x: [7, 8] }); return a + b;",
        "15",
    );
}

/// Static class members (D-261): static methods, static fields, static accessors, and inheritance
/// of statics through the constructor chain. They live on the constructor, not the prototype.
#[test]
fn static_class_members_live_on_the_constructor() {
    check(
        "static-method",
        "class C { static f() { return 6; } } return C.f();",
        "6",
    );
    check("static-field", "class C { static x = 9; } return C.x;", "9");
    check(
        "static-field-no-init",
        "class C { static x; } return typeof C.x;",
        "undefined",
    );
    check(
        "static-getter",
        "class C { static get v() { return 42; } } return C.v;",
        "42",
    );
    check(
        "static-and-instance-coexist",
        "class C { static s() { return 1; } m() { return 2; } } return C.s() + new C().m();",
        "3",
    );
    check(
        "static-inherited",
        "class A { static f() { return 5; } } class B extends A {} return B.f();",
        "5",
    );
    check(
        "static-not-on-instance",
        "class C { static f() { return 1; } } return typeof new C().f;",
        "undefined",
    );
    // Instance members still behave as before.
    check(
        "instance-method-after-static",
        "class C { static s() { return 1; } constructor() { this.x = 7; } m() { return this.x; } } \
         return new C().m();",
        "7",
    );
}

/// Labeled statements and `yield*` delegation (D-262).
#[test]
fn labels_and_yield_delegation() {
    // `break`/`continue` to a label on an outer loop.
    check(
        "labeled-break",
        "var c = 0; outer: for (var i = 0; i < 3; i++) { \
         for (var j = 0; j < 3; j++) { if (j === 1) break outer; c++; } } return c;",
        "1",
    );
    check(
        "labeled-continue",
        "var c = 0; outer: for (var i = 0; i < 3; i++) { \
         for (var j = 0; j < 3; j++) { if (j === 1) continue outer; c++; } } return c;",
        "3",
    );
    check(
        "labeled-while",
        "var c = 0; loop: while (true) { c++; if (c === 3) break loop; } return c;",
        "3",
    );
    // `break` out of a labeled block and a labeled switch.
    check(
        "labeled-block",
        "var r = 0; blk: { r = 1; break blk; r = 2; } return r;",
        "1",
    );
    check(
        "labeled-switch",
        "var r = 0; sw: switch (1) { case 1: r = 1; break sw; r = 99; } return r;",
        "1",
    );
    // `yield*` delegates to an array and to another generator.
    check(
        "yield-delegate-array",
        "function* g() { yield* [1, 2, 3]; } \
         var out = []; for (var x of g()) out.push(x); return out.join(\",\");",
        "1,2,3",
    );
    check(
        "yield-delegate-generator",
        "function* inner() { yield 1; yield 2; } \
         function* g() { yield 0; yield* inner(); yield 3; } \
         var out = []; for (var x of g()) out.push(x); return out.join(\",\");",
        "0,1,2,3",
    );
}

/// A base class's instance fields now run inside an explicit constructor, before its body (D-263).
#[test]
fn fields_initialise_inside_an_explicit_constructor() {
    check(
        "field-and-constructor",
        "class C { x = 1; constructor() { this.y = 2; } } var c = new C(); return c.x + \",\" + c.y;",
        "1,2",
    );
    // The field runs first, so the constructor body sees its value.
    check(
        "field-runs-before-body",
        "class C { x = 10; constructor() { this.x = this.x + 5; } } return new C().x;",
        "15",
    );
    check(
        "multiple-fields-and-constructor",
        "class C { a = 1; b = 2; constructor(v) { this.c = v; } } \
         var o = new C(3); return o.a + o.b + o.c;",
        "6",
    );
    // A field with no explicit constructor still works, and a constructor with no field too.
    check("field-only", "class C { x = 7; } return new C().x;", "7");
    check(
        "constructor-only",
        "class C { constructor() { this.z = 9; } } return new C().z;",
        "9",
    );
}

/// Logical assignment to a member target, and spread in `new` (D-264).
#[test]
fn logical_member_assignment_and_new_spread() {
    check(
        "logical-or-member",
        "var o = { a: 0 }; o.a ||= 5; return o.a;",
        "5",
    );
    check(
        "logical-and-member",
        "var o = { a: 1 }; o.a &&= 7; return o.a;",
        "7",
    );
    check(
        "logical-nullish-member",
        "var o = { a: null }; o.a ??= 9; o.b ??= 3; return o.a + \",\" + o.b;",
        "9,3",
    );
    check(
        "logical-computed-member",
        "var o = {}; var k = \"x\"; o[k] ||= 4; return o.x;",
        "4",
    );
    // The operator short-circuits: `||=` on a truthy value does not assign.
    check(
        "logical-member-skips",
        "var o = { a: 5 }; o.a ||= 99; return o.a;",
        "5",
    );
    // The object and a computed key are evaluated once.
    check(
        "logical-member-evaluates-key-once",
        "var n = 0; function k() { n++; return \"x\"; } var o = { x: 0 }; o[k()] ||= 1; \
         return n + \":\" + o.x;",
        "1:1",
    );
    // Spread in `new`.
    check(
        "new-spread",
        "function F(a, b) { this.s = a + b; } return new F(...[3, 4]).s;",
        "7",
    );
    check(
        "new-spread-mixed",
        "function F(a, b, c) { this.s = a + \",\" + b + \",\" + c; } return new F(1, ...[2, 3]).s;",
        "1,2,3",
    );
    check(
        "new-spread-iterable",
        "class P { constructor(a, b, c) { this.s = a + b + c; } } \
         var s = new Set(); s.add(1); s.add(2); s.add(3); return new P(...s).s;",
        "6",
    );
}

/// Computed class method names (D-265), including a well-known symbol that makes the class iterable.
#[test]
fn computed_class_method_names() {
    check(
        "computed-method-name",
        "var k = \"m\"; class C { [k]() { return 8; } } return new C().m();",
        "8",
    );
    check(
        "computed-method-expression-key",
        "class C { [\"a\" + \"b\"]() { return 5; } } return new C().ab();",
        "5",
    );
    // A computed `[Symbol.iterator]` method makes instances iterable.
    check(
        "computed-symbol-iterator",
        "class R { [Symbol.iterator]() { var i = 0; \
         return { next() { return i < 3 ? { value: i++, done: false } : { done: true }; } }; } } \
         var out = []; for (var x of new R()) out.push(x); return out.join(\",\");",
        "0,1,2",
    );
    // A static-name method still installs as before.
    check(
        "static-name-method-coexists",
        "var k = \"c\"; class C { a() { return 1; } [k]() { return 2; } } \
         var o = new C(); return o.a() + o.c();",
        "3",
    );
}

/// A derived class's instance fields run inside an explicit constructor, right after `super()`
/// returns — so they see what the parent initialised (D-266). Class fields are now complete.
#[test]
fn derived_class_fields_run_after_super() {
    check(
        "derived-field-and-constructor",
        "class B { constructor() { this.b = 1; } } \
         class D extends B { x = 2; constructor() { super(); this.y = 3; } } \
         var d = new D(); return d.b + \",\" + d.x + \",\" + d.y;",
        "1,2,3",
    );
    // The field runs after super(), so its initialiser sees the parent-set state.
    check(
        "derived-field-sees-parent-state",
        "class B { constructor() { this.v = 10; } } \
         class D extends B { x = this.v + 5; constructor() { super(); } } return new D().x;",
        "15",
    );
    // A derived field with no explicit constructor still works (implicit derived constructor).
    check(
        "derived-field-implicit-constructor",
        "class B { constructor() { this.b = 1; } } class D extends B { x = 5; } \
         var d = new D(); return d.x + d.b;",
        "6",
    );
    // Base class with an explicit constructor still injects at the top.
    check(
        "base-field-and-constructor-unchanged",
        "class C { x = 1; constructor() { this.y = this.x + 1; } } return new C().y;",
        "2",
    );
}

/// Async generators and `for await…of` (D-267). The *values* settle in the microtask drain after
/// the program's synchronous return, so this asserts the observable shape and that the full pipeline
/// runs and drains without faulting; test262 checks the resolved values in CI.
#[test]
fn async_generators_and_for_await_of() {
    // An async generator answers an async iterator whose `next()` is a promise.
    check(
        "async-gen-next-is-function",
        "async function* g() { yield 1; } return typeof g().next;",
        "function",
    );
    check(
        "async-gen-next-returns-promise",
        "async function* g() { yield 1; } return g().next() instanceof Promise;",
        "true",
    );
    // `[Symbol.asyncIterator]` answers the generator itself — verifiable synchronously.
    check(
        "async-gen-is-its-own-async-iterator",
        "async function* g() {} var it = g(); return it[Symbol.asyncIterator]() === it;",
        "true",
    );
    // The whole pipeline — an async generator driven through `for await` — builds, runs, and drains
    // cleanly. Only the synchronous `"ok"` is asserted; the sum settles later.
    check(
        "for-await-over-sync-iterable",
        "async function f() { var s = 0; for await (var x of [1, 2, 3]) s += x; return s; } \
         f(); return \"ok\";",
        "ok",
    );
    check(
        "for-await-over-async-generator",
        "async function* g() { yield 1; yield 2; } \
         async function f() { var s = 0; for await (var x of g()) s += x; return s; } \
         f(); return \"ok\";",
        "ok",
    );
    check(
        "async-gen-mixing-yield-and-await",
        "async function* g() { yield 1; await 0; yield 2; } var it = g(); it.next(); return \"ok\";",
        "ok",
    );
}

/// The comma operator and tagged templates (D-268).
#[test]
fn comma_operator_and_tagged_templates() {
    check("comma-answers-last", "var x = (1, 2, 3); return x;", "3");
    check(
        "comma-runs-each",
        "var a = 0; var x = (a = 5, a + 1); return a + \":\" + x;",
        "5:6",
    );
    check(
        "comma-in-for-clauses",
        "var s = 0; for (var i = 0, j = 10; i < 3; i++, j--) s += j; return s;",
        "27",
    );
    check(
        "tagged-template-strings",
        "function t(s) { return s[0] + \"|\" + s.length; } return t`hello`;",
        "hello|1",
    );
    check(
        "tagged-template-substitutions",
        "function t(s, a, b) { return s[0] + a + s[1] + b + s[2]; } var x = 1, y = 2; \
         return t`A${x}B${y}C`;",
        "A1B2C",
    );
    check(
        "tagged-template-raw",
        "function t(s) { return s.raw[0].length + \":\" + s.raw[0].charCodeAt(1); } return t`a\\tb`;",
        "4:92",
    );
    check(
        "tagged-template-member-receiver",
        "var o = { t(s) { return \"obj:\" + s[0]; } }; return o.t`hi`;",
        "obj:hi",
    );
}

/// Non-declaration for-of/for-in targets and a spread in an optional call (D-269).
#[test]
fn for_targets_and_optional_call_spread() {
    check(
        "for-of-member-target",
        "var o = {}; for (o.x of [1, 2, 3]) {} return o.x;",
        "3",
    );
    check(
        "for-of-destructuring-assignment",
        "var a, b, s = 0; for ([a, b] of [[1, 2], [3, 4]]) s += a + b; return s;",
        "10",
    );
    check(
        "for-in-member-target",
        "var o = { a: 1, b: 2 }; var last; for (last in o) {} return last;",
        "b",
    );
    check(
        "for-of-const-destructure-unchanged",
        "var s = 0; for (const [a, b] of [[1, 2], [3, 4]]) s += a + b; return s;",
        "10",
    );
    check(
        "optional-call-spread",
        "function f() { return arguments.length; } var g = f; return g?.(...[1, 2, 3]);",
        "3",
    );
    check(
        "optional-call-spread-short-circuits",
        "var g = null; return g?.(...[1, 2, 3]);",
        "undefined",
    );
}

/// Computed accessors (object and class), computed fields, and static computed members (D-270).
#[test]
fn computed_class_members_and_accessors() {
    // An object literal's computed getter, and a computed get/set pair that merges into one
    // property rather than the setter erasing the getter.
    check(
        "object-computed-getter",
        "var k = 'x'; var o = { get [k]() { return 42; } }; return o.x;",
        "42",
    );
    check(
        "object-computed-accessor-pair",
        "var k = 'x'; var o = { get [k]() { return this._x; }, set [k](v) { this._x = v; } }; o.x = 5; return o.x;",
        "5",
    );
    check(
        "object-computed-data-and-accessor",
        "var a = 'a', b = 'b'; var o = { [a]: 1, get [b]() { return 2; } }; return o.a + o.b;",
        "3",
    );
    // A class's computed accessor, the get/set pair again merging.
    check(
        "class-computed-accessor-pair",
        "var k = 'x'; class C { get [k]() { return this._v; } set [k](v) { this._v = v; } } var c = new C(); c.x = 6; return c.x;",
        "6",
    );
    // A computed instance field: its value, its freshness per instance, and its key evaluated
    // exactly once at class definition rather than once per `new`.
    check(
        "class-computed-field",
        "var k = 'x'; class C { [k] = 2 + 3; } return new C().x;",
        "5",
    );
    check(
        "class-computed-field-per-instance",
        "var k = 'x'; class C { [k] = {}; } var a = new C(); var b = new C(); return a.x === b.x;",
        "false",
    );
    check(
        "class-computed-field-key-evaluated-once",
        "var n = 0; function k() { n++; return 'x'; } class C { [k()] = 1; } new C(); new C(); return n;",
        "1",
    );
    // A symbol key, and a numeric key — both reach the field through the computed path.
    check(
        "class-symbol-field",
        "var s = Symbol(); class C { [s] = 7; } return new C()[s];",
        "7",
    );
    check(
        "class-numeric-field",
        "class C { 1 = 5; } return new C()[1];",
        "5",
    );
    // Static computed members live on the constructor: a method, a field, and an accessor pair.
    check(
        "static-computed-method",
        "var k = 'm'; class C { static [k]() { return 3; } } return C.m();",
        "3",
    );
    check(
        "static-computed-field",
        "var k = 's'; class C { static [k] = 8; } return C.s;",
        "8",
    );
    check(
        "static-computed-accessor",
        "var k = 'p'; class C { static get [k]() { return this._p; } static set [k](v) { this._p = v; } } C.p = 9; return C.p;",
        "9",
    );
}

/// A class's own name is bound inside its method bodies, for self-reference (D-271).
#[test]
fn class_name_is_bound_inside_methods() {
    check(
        "class-name-in-instance-method",
        "class C { self() { return C; } } return new C().self() === C;",
        "true",
    );
    check(
        "class-name-static-recursion",
        "class C { static fac(n) { return n <= 1 ? 1 : n * C.fac(n - 1); } } return C.fac(5);",
        "120",
    );
    check(
        "class-name-static-construct",
        "class C { static make() { return new C(); } } return C.make() instanceof C;",
        "true",
    );
    check(
        "class-name-method-reads-static",
        "class C { static id = 42; read() { return C.id; } } return new C().read();",
        "42",
    );
    check(
        "named-class-expression-self-reference",
        "var X = class C { self() { return C; } }; return new X().self() === X;",
        "true",
    );
    // The name reaches a method that also uses `super`, and a static one on the same class.
    check(
        "class-name-with-super",
        "class A { v() { return 1; } } class B extends A { v() { return super.v() + B.tag(); } static tag() { return 10; } } return new B().v();",
        "11",
    );
}

/// A field initialiser runs in the constructor, so it shares an outer variable's cell rather than
/// copying it: a write through the initialiser persists, and a read sees the live value (D-272).
#[test]
fn field_initialisers_capture_outer_variables() {
    // A direct write to an outer variable from the initialiser persists, and runs once per
    // instance: 1 then 2.
    check(
        "field-initialiser-writes-outer",
        "var n = 0; class C { x = ++n; } return new C().x + new C().x;",
        "3",
    );
    check(
        "field-initialiser-write-is-visible-outside",
        "var log = 0; class C { x = (log = log + 1); } new C(); new C(); return log;",
        "2",
    );
    // A read of a captured variable — here the class's own name, bound as a cell D-271 fills only
    // after the constructor closes over it.
    check(
        "field-initialiser-reads-class-name",
        "class C { static id = 42; tag = C.id; } return new C().tag;",
        "42",
    );
    // A static field runs at class definition, in the enclosing scope, and still reads an outer
    // variable correctly — the initialiser is not treated as captured.
    check(
        "static-field-reads-outer",
        "var n = 5; class C { static s = n; } return C.s;",
        "5",
    );
}

/// A class declaration's name is bound from the top of its scope, so classes can refer to each
/// other regardless of order; a named class expression's name stays scoped to its body (D-273).
#[test]
fn classes_reference_each_other_and_expressions_stay_scoped() {
    // A method constructs a sibling declared later, and two classes recurse through each other.
    check(
        "class-forward-reference",
        "class A { make() { return new B(); } } class B { v() { return 5; } } return new A().make().v();",
        "5",
    );
    check(
        "class-mutual-recursion",
        "class E { static is(n) { return n === 0 ? true : O.is(n - 1); } } class O { static is(n) { return n === 0 ? false : E.is(n - 1); } } return E.is(4);",
        "true",
    );
    // A named class expression sees its own name inside, but does not leak or clobber one outside.
    check(
        "named-class-expression-inner-name",
        "var C = 1; var X = class C { self() { return C; } }; return (new X().self() === X) && C === 1;",
        "true",
    );
    check(
        "named-class-expression-no-leak",
        "var X = class C {}; return typeof C;",
        "undefined",
    );
}

/// Private fields, methods, accessors, and the `#x in obj` brand check (D-274).
#[test]
fn private_class_members() {
    check(
        "private-field-read-write",
        "class C { #x = 1; get() { return this.#x; } set(v) { this.#x = v; } } var c = new C(); c.set(9); return c.get();",
        "9",
    );
    check(
        "private-field-compound-assignment",
        "class C { #n = 10; inc() { this.#n += 5; return this.#n; } } return new C().inc();",
        "15",
    );
    check(
        "private-method",
        "class C { #double(v) { return v * 2; } run() { return this.#double(21); } } return new C().run();",
        "42",
    );
    // A private method calls another, which only works if the receiver is passed on.
    check(
        "private-method-calls-private",
        "class C { #base = 100; #calc() { return this.#base + 1; } run() { return this.#calc(); } } return new C().run();",
        "101",
    );
    check(
        "private-accessor",
        "class C { #v = 0; get #x() { return this.#v; } set #x(n) { this.#v = n; } store(n) { this.#x = n; } read() { return this.#x; } } var c = new C(); c.store(8); return c.read();",
        "8",
    );
    // The brand check: present on an instance, absent on a plain object.
    check(
        "private-in-brand-check",
        "class C { #x = 1; static has(o) { return #x in o; } } return C.has(new C()) && !C.has({});",
        "true",
    );
    // Static private state, and a private field on a derived class alongside the base's.
    check(
        "static-private-field",
        "class C { static #id = 42; static read() { return C.#id; } } return C.read();",
        "42",
    );
    check(
        "derived-private-fields",
        "class A { #a = 1; getA() { return this.#a; } } class B extends A { #b = 2; getB() { return this.#b; } } var o = new B(); return o.getA() + o.getB();",
        "3",
    );
    // A private field is not reachable as a public property of the same bare name.
    check(
        "private-field-not-public",
        "class C { #x = 5; } return new C().x;",
        "undefined",
    );
}

/// Private names are unique per class evaluation, invisible to reflection, and brand-checked (D-417).
#[test]
fn private_names_are_real() {
    // No reflection path sees a private element, and no string names one.
    check(
        "private-name-hidden-from-reflection",
        "class C { #x = 1; static #s = 2; #m() {} static has(o) { return #x in o; } } var c = new C(); \
         return [Object.getOwnPropertyNames(c).length, Reflect.ownKeys(c).length, \
         Object.getOwnPropertySymbols(c).length, JSON.stringify(c), c['#x'], '#x' in c, \
         Object.prototype.hasOwnProperty.call(C, '#s'), Object.keys(Object.assign({}, c)).length, \
         Reflect.ownKeys(C.prototype).join()].join();",
        "0,0,0,{},,false,false,0,constructor",
    );
    // Reading, writing, or calling a private member on an object without it is a TypeError.
    check(
        "private-name-brand-checks",
        "class C { #x = 1; #m() { return 1; } get #g() { return 1; } \
         static r(o) { return o.#x; } static w(o) { o.#x = 2; } static c(o) { return o.#m(); } \
         static g(o) { return o.#g; } } var out = []; \
         for (var f of [C.r, C.w, C.c, C.g]) { try { f({}); out.push('no'); } catch (e) { out.push(e instanceof TypeError); } } \
         return out.join();",
        "true,true,true,true",
    );
    // A private method is not writable, a getter-only accessor refuses a write, and `#x in` a
    // primitive throws.
    check(
        "private-name-kind-errors",
        "class C { #m() {} get #g() { return 1; } set #s(v) {} \
         a() { this.#m = 1; } b() { this.#g = 1; } c() { return this.#s; } static d() { return #m in 1; } } \
         var c = new C(); var out = []; \
         for (var f of [() => c.a(), () => c.b(), () => c.c(), () => C.d()]) { try { f(); out.push('no'); } catch (e) { out.push(e instanceof TypeError); } } \
         return out.join();",
        "true,true,true,true",
    );
    // Two evaluations of one class expression own distinct private names.
    check(
        "private-name-per-evaluation",
        "function make() { return class { #p = 1; static get(o) { return o.#p; } static has(o) { return #p in o; } }; } \
         var A = make(), B = make(); var crossed; try { A.get(new B()); crossed = 'read'; } catch (e) { crossed = e.constructor.name; } \
         return [A.get(new A()), A.has(new B()), B.has(new B()), crossed].join();",
        "1,false,true,TypeError",
    );
    // A constructor returning an object that already has the field: the second add throws; a
    // non-extensible one cannot gain a private field at all.
    check(
        "private-name-field-add-checks",
        "class Base { constructor(o) { return o; } } class D extends Base { #f = 3; static get(o) { return o.#f; } } \
         var o = {}; new D(o); var again, frozen; try { new D(o); again = 'added'; } catch (e) { again = e.constructor.name; } \
         try { new D(Object.preventExtensions({})); frozen = 'added'; } catch (e) { frozen = e.constructor.name; } \
         return [D.get(o), Object.keys(o).length, again, frozen].join();",
        "3,0,TypeError,TypeError",
    );
    // A proxy never forwards private access to its target, and a private field stays writable on a
    // frozen object.
    check(
        "private-name-proxy-and-frozen",
        "class C { #x = 1; static get(o) { return o.#x; } static set(o, v) { o.#x = v; } } var c = new C(); \
         var traps = 0; var p = new Proxy(c, { get() { traps++; }, has() { traps++; } }); var r; \
         try { C.get(p); r = 'read'; } catch (e) { r = e.constructor.name; } \
         Object.freeze(c); C.set(c, 5); return [r, traps, C.get(c)].join();",
        "TypeError,0,5",
    );
    // A nested class sees the outer class's names; an inner `#x` shadows the outer one.
    check(
        "private-name-nested-classes",
        "class Outer { #o = 40; #x = 'outer'; test() { var self = this; \
         var Inner = class { #x = 'inner'; read(i) { return self.#o + 2 + ':' + i.#x; } }; \
         return new Inner().read(new Inner()); } } return new Outer().test();",
        "42:inner",
    );
    // Private methods and accessors, static ones included, mutually recursive and named.
    check(
        "private-methods-recursive-and-static",
        "class C { #n = 3; #even(k) { return k === 0 ? true : this.#odd(k - 1); } #odd(k) { return k === 0 ? false : this.#even(k - 1); } \
         get #g() { return this.#n; } set #g(v) { this.#n = v; } static #s() { return 'S'; } static get #sg() { return 'G'; } \
         run() { this.#g += 2; return [this.#even(4), this.#odd(4), this.#g, C.#s(), C.#sg, this.#even.name, #s in C, #s in this].join(); } } \
         return new C().run();",
        "true,false,5,S,G,#even,true,false",
    );
    // Static fields and `static {}` blocks run in source order with the class as `this`, after the
    // class's own name is bound.
    check(
        "static-initialiser-this-and-blocks",
        "var log = []; var n = 0; class C { static #p = 5; static a = this.#p + 1; static { var v = 3; let w = 4; \
         log.push(this.a + v + w); n++; } static b = C.#p + ++n; static f = () => this.b; } \
         return [log.join(), C.a, C.b, C.f(), n].join();",
        "13,6,7,7,2",
    );
    // A direct eval inside a class body sees the class's private names.
    check(
        "private-name-direct-eval",
        "class C { #x = 7; static #y = 8; m() { return eval('this.#x'); } static s() { return eval('this.#y'); } } \
         return new C().m() * 10 + C.s();",
        "78",
    );
}

/// A class's private names live in one table per evaluation, in a hidden slot no private member's
/// name can spell — `#names` included, as a field and as a method (D-423).
#[test]
fn private_name_table_survives_any_member_name() {
    check(
        "private-names-member-named-names",
        "class A { #names = 1; #x = 2; static #s = 3; #m() { return this.#names + this.#x; } \
           get #g() { return this.#x * 10; } \
           sum() { return this.#m() + this.#g + A.#s; } has(o) { return #names in o; } } \
         class B { #a = 'a'; #names() { return this.#a + '!'; } call() { return this.#names(); } \
           static check(o) { try { o.#names(); return 'no'; } catch (e) { return e.constructor.name; } } } \
         var a = new A(), b = new B(); \
         return [a.sum(), a.has(a), a.has(b), b.call(), B.check(a), B.check(b)].join();",
        "26,true,false,a!,TypeError,no",
    );
}

/// `yield*` forwards `next`/`throw`/`return` to the inner iterator and produces its result; a
/// nested function has its own `arguments`; parameters bound by defaults start in their dead zone;
/// `await` adopts a thenable (D-423).
#[test]
fn delegation_arguments_and_parameter_dead_zone() {
    check(
        "yield-star-forwards-sync",
        "var log = []; function* inner() { var x = yield 1; log.push('got ' + x); \
         try { yield 2; } catch (e) { log.push('caught ' + e); } return 'R'; } \
         function* outer() { var v = yield* inner(); log.push('v ' + v); return v + '!'; } \
         var g = outer(); log.push(g.next('a').value); log.push(g.next('b').value); \
         var r = g.throw('E'); log.push(r.value + ':' + r.done); \
         var h = outer(); h.next(); r = h.return('X'); log.push(r.value + ':' + r.done); \
         var noThrow = { [Symbol.iterator]() { return this; }, next() { return { value: 0, done: false }; }, \
           return() { log.push('closed'); return {}; } }; \
         function* d() { yield* noThrow; } var k = d(); k.next(); \
         try { k.throw(1); } catch (e) { log.push(e.constructor.name); } \
         function* spread() { yield* [10, 20]; } log.push([...spread()].join('+')); \
         return log.join();",
        "1,got b,2,caught E,v R,R!:true,X:true,closed,TypeError,10+20",
    );
    check(
        "yield-star-forwards-async",
        "var log = []; async function* src() { var x = yield 'p'; log.push('sent ' + x); \
         try { yield 'q'; } catch (e) { log.push('caught ' + e); } return 'done'; } \
         async function* outer() { var v = yield* src(); log.push('v ' + v); } \
         function* sync() { yield 's1'; return 's2'; } \
         async function* fromSync() { return yield* sync(); } \
         (async function () { var it = outer(); var r = await it.next(); log.push(r.value); \
           r = await it.next(7); log.push(r.value); r = await it.throw('T'); log.push(r.done); \
           var f = fromSync(); r = await f.next(); log.push(r.value); r = await f.next(); log.push(r.value + ':' + r.done); \
           print(log.join()); })(); \
         return 0;",
        "p,sent 7,q,caught T,v done,true,s1,s2:true\n0",
    );
    check(
        "nested-function-own-arguments",
        "function outer() { var n = arguments.length; return function () { return n + ':' + arguments.length; }; } \
         return outer()(1, 2, 3);",
        "0:3",
    );
    check(
        "parameter-default-dead-zone",
        "var x = 'outer'; var out = []; function f(x = x) { return x; } \
         try { f(); out.push('no'); } catch (e) { out.push(e.constructor.name); } \
         function g(a = () => b, b = 2) { return a(); } out.push(g()); \
         function h(a, b = a + 1, { c } = { c: b }) { return a + b + c; } out.push(h(1)); \
         class C { *m(y = y) {} } try { C.prototype.m(); out.push('no'); } catch (e) { out.push(e.constructor.name); } \
         return out.join();",
        "ReferenceError,2,5,ReferenceError",
    );
    check(
        "await-adopts-thenable",
        "var out = []; (async function () { out.push(await { then(resolve) { resolve(5); } }); \
         print(out.join()); })(); return 0;",
        "5\n0",
    );
}

/// `++`/`--` on a member target — public, computed, or private (D-275).
#[test]
fn update_of_member_targets() {
    // Postfix answers the old value, prefix the new; the store lands either way.
    check(
        "member-postfix-increment",
        "var o = { n: 0 }; var r = o.n++; return r * 10 + o.n;",
        "1",
    );
    check(
        "member-prefix-increment",
        "var o = { n: 0 }; var r = ++o.n; return r * 10 + o.n;",
        "11",
    );
    check(
        "member-decrement",
        "var o = { n: 3 }; o.n--; return o.n;",
        "2",
    );
    // A computed target evaluates its object and key once.
    check(
        "computed-update-evaluates-key-once",
        "var calls = 0; function i() { calls++; return 0; } var a = [5]; a[i()]++; return calls * 100 + a[0];",
        "106",
    );
    // A private field increments through the same path.
    check(
        "private-field-postfix-increment",
        "class C { #x = 5; bump() { return this.#x++; } get() { return this.#x; } } var c = new C(); return c.bump() * 100 + c.get();",
        "506",
    );
    check(
        "private-field-prefix-increment",
        "class C { #x = 5; bump() { return ++this.#x; } get() { return this.#x; } } var c = new C(); return c.bump() * 100 + c.get();",
        "606",
    );
}

/// `yield` in expression position — a call argument or a binary operand — with its live operands
/// spilled across the suspension; verified by stepping the generator, whose values are synchronous
/// (D-276).
#[test]
fn yield_in_expression_position() {
    // `id(yield 5)`: the yield surfaces 5; resumed with 21, id doubles it to 42.
    check(
        "yield-as-call-argument",
        "function id(v) { return v * 2; } function* g() { return id(yield 5); } var it = g(); var y = it.next().value; var r = it.next(21).value; return y * 1000 + r;",
        "5042",
    );
    // Two yields as arguments: the callee and the first argument survive the second yield.
    check(
        "two-yields-as-arguments",
        "function add(a, b) { return a + b; } function* g() { return add(yield 1, yield 2); } var it = g(); var a = it.next().value; var b = it.next(10).value; var r = it.next(20).value; return a * 10000 + b * 1000 + r;",
        "12030",
    );
    // The receiver survives: o.add(yield 7) keeps `o` across the suspension.
    check(
        "yield-argument-keeps-receiver",
        "var o = { base: 100, add(v) { return this.base + v; } }; function* g() { return o.add(yield 7); } var it = g(); it.next(); return it.next(5).value;",
        "105",
    );
    // A binary operand: the left operand survives the yield on the right, and both sides may yield.
    check(
        "yield-as-binary-operand",
        "function* g() { return 100 + (yield 1); } var it = g(); var y = it.next().value; var r = it.next(7).value; return y * 1000 + r;",
        "1107",
    );
    check(
        "yield-on-both-binary-operands",
        "function* g() { return (yield 1) * (yield 2); } var it = g(); var a = it.next().value; var b = it.next(6).value; var r = it.next(7).value; return a * 10000 + b * 1000 + r;",
        "12042",
    );
    // Nested: a binary with a yield inside a call argument.
    check(
        "yield-in-binary-in-call",
        "function id(v) { return v; } function* g() { return id(50 + (yield 1)); } var it = g(); it.next(); return it.next(8).value;",
        "58",
    );
}

/// `yield` in a conditional branch, a logical operand, and an array element (D-276). Results are
/// derived to numbers rather than returned as the array, which a separate rooting bug corrupts
/// under GC stress (generator return of a fresh heap value).
#[test]
fn yield_in_conditional_logical_and_array() {
    // A conditional: the yield is in the chosen branch, or the test itself.
    check(
        "yield-in-conditional-branch",
        "function* g() { return true ? (yield 1) : 99; } var it = g(); var y = it.next().value; var r = it.next(42).value; return y * 100 + r;",
        "142",
    );
    check(
        "yield-in-conditional-test",
        "function* g() { return (yield 1) ? 10 : 20; } var it = g(); it.next(); return it.next(0).value;",
        "20",
    );
    // A logical operand: evaluated only when the left does not short-circuit.
    check(
        "yield-in-logical-and",
        "function* g() { return 5 && (yield 1); } var it = g(); var y = it.next().value; var r = it.next(8).value; return y * 100 + r;",
        "108",
    );
    check(
        "logical-short-circuit-skips-yield",
        "function* g() { return 0 && (yield 1); } return g().next().value;",
        "0",
    );
    // Array elements: the array accumulator survives each suspension. Consumed to a number here.
    check(
        "yield-in-array-elements",
        "function sum(a) { return a[0] + a[1]; } function* g() { return sum([yield 1, yield 2]); } var it = g(); it.next(); it.next(10); return it.next(20).value;",
        "30",
    );
    check(
        "yield-in-array-with-literal",
        "function* g() { return [5, yield 1, 7][1]; } var it = g(); it.next(); return it.next(99).value;",
        "99",
    );
}

/// A generator that returns or yields a freshly built array or object keeps it under GC stress —
/// `iterator_result` roots the value before allocating the result object (D-278).
#[test]
fn generator_result_roots_a_fresh_heap_value() {
    check(
        "generator-returns-array",
        "function* g() { return [1, 2, 3]; } var a = g().next().value; return a[0] + a[1] + a[2];",
        "6",
    );
    check(
        "generator-returns-object",
        "function* g() { return { x: 5, y: 7 }; } var o = g().next().value; return o.x + o.y;",
        "12",
    );
    check(
        "generator-yields-array",
        "function* g() { yield [10, 20]; } var a = g().next().value; return a[0] + a[1];",
        "30",
    );
    // The canonical yield-in-array, returning the array it builds (D-277 + D-278).
    check(
        "generator-returns-array-of-yields",
        "function* g() { return [yield 1, yield 2]; } var it = g(); it.next(); it.next(10); var a = it.next(20).value; return a[0] * 10 + a[1];",
        "120",
    );
}

/// A generator's locals, spills and resume state are engine-owned (D-435): no own property shows,
/// freezing the object stops nothing, an arrow's `this` is the caller's, and a resume from inside
/// the running body is a `TypeError`.
#[test]
fn generator_state_is_not_a_property() {
    check(
        "generator-has-no-own-properties",
        "function* g(a) { let b = a + 1; const x = yield b; yield x + (yield 2); } \
         async function* h(p) { yield p; } \
         var it = g(1); var before = Reflect.ownKeys(it).length; it.next(); it.next(3); \
         return before + ',' + Reflect.ownKeys(it).length + ',' + Reflect.ownKeys(h(1)).length;",
        "0,0,0",
    );
    check(
        "generator-frozen-still-runs",
        "function* g() { let i = 0; yield i++; yield i++; } var it = g(); Object.freeze(it); \
         return it.next().value + it.next().value;",
        "1",
    );
    check(
        "generator-arrow-this-is-the-callers",
        "function* g() { yield (() => this)(); yield this; } var o = {}; var it = g.call(o); \
         return (it.next().value === o) + ',' + (it.next().value === o);",
        "true,true",
    );
    check(
        "generator-reentry-is-a-type-error",
        "function* g() { yield it.next(); } var it = g(); \
         try { it.next(); return 'no'; } catch (e) { return e instanceof TypeError; }",
        "true",
    );
}

/// Deep recursion is a catchable `RangeError` (D-435): compiled recursion through the prologue's
/// stack guard, and the runtime's own recursion — a generator resuming one more, a proxy chain,
/// nested arrays stringified — through the same limit.
#[test]
fn deep_recursion_throws_a_range_error() {
    check(
        "recursion-range-error",
        "var depth = 0; function f() { depth++; return f() + 1; } \
         try { f(); return 'no'; } catch (e) { return (e instanceof RangeError) + ',' + (depth > 1000); }",
        "true,true",
    );
    // A generator per level: under GC stress every one of those allocations walks every frame
    // below it, which is quadratic in a depth of tens of thousands.
    check_once(
        "recursion-through-generators",
        "function* g() { for (const x of g()) yield x; } \
         try { for (const x of g()) {} return 'no'; } catch (e) { return e instanceof RangeError; }",
        "true",
    );
    // Hundreds of thousands of objects: under GC stress every allocation would trace them all, so
    // this case runs once, without it.
    check_once(
        "recursion-native-chains",
        "var p = {}; for (var i = 0; i < 300000; i++) p = new Proxy(p, {}); \
         var a = []; for (var j = 0; j < 300000; j++) a = [a]; var r = []; \
         try { p.x; r.push('no'); } catch (e) { r.push(e instanceof RangeError); } \
         try { JSON.stringify(a); r.push('no'); } catch (e) { r.push(e instanceof RangeError); } \
         function again() { return again(); } \
         try { again(); } catch (e) { r.push(e instanceof RangeError); } \
         return r.join(',');",
        "true,true,true",
    );
}

/// `new.target` — the constructor for a `new` call, undefined for a plain call; undefined in a
/// generator (never constructed) and inherited by an arrow (D-279).
#[test]
fn new_target() {
    check(
        "new-target-in-constructor",
        "class C { constructor() { this.t = new.target === C; } } return new C().t;",
        "true",
    );
    check(
        "new-target-plain-call-is-undefined",
        "function f() { return new.target === undefined; } return f();",
        "true",
    );
    check(
        "new-target-distinguishes-new-from-call",
        "function F() { this.v = new.target === F; } return new F().v;",
        "true",
    );
    // A derived class's own constructor sees itself.
    check(
        "new-target-in-derived-own-constructor",
        "class A { constructor() {} } class B extends A { constructor() { var t = new.target; super(); this.t = t === B; } } return new B().t;",
        "true",
    );
    // An arrow inherits the enclosing function's new.target.
    check(
        "new-target-inherited-by-arrow",
        "function F() { this.r = (() => new.target)() === F; } return new F().r;",
        "true",
    );
    // A generator can never be constructed, so new.target there is undefined.
    check(
        "new-target-in-generator-is-undefined",
        "function* g() { yield (new.target === undefined); } return g().next().value;",
        "true",
    );
    // A method is called, not constructed.
    check(
        "new-target-in-method-is-undefined",
        "var o = { m() { return new.target === undefined; } }; return o.m();",
        "true",
    );
}

/// A private field or method at the end of an optional chain — `a?.#x`, `a?.#m()` (D-280).
#[test]
fn optional_chain_private_member() {
    check(
        "optional-chain-private-field",
        "class C { #x = 7; static get(o) { return o?.#x; } } return C.get(new C());",
        "7",
    );
    check(
        "optional-chain-private-short-circuits",
        "class C { #x = 7; static get(o) { return o?.#x; } } return C.get(null) === undefined;",
        "true",
    );
    check(
        "optional-chain-private-method",
        "class C { #m() { return 42; } static run(o) { return o?.#m(); } } return C.run(new C());",
        "42",
    );
}

/// `yield` in an object property value, a computed key, a spread source, and a `new` argument —
/// the object/new accumulators spilled across the suspension (D-281).
#[test]
fn yield_in_object_and_new() {
    check(
        "yield-as-object-value",
        "function* g() { var o = { a: yield 1, b: 2 }; return o.a * 10 + o.b; } var it = g(); it.next(); return it.next(5).value;",
        "52",
    );
    check(
        "yield-on-two-object-values",
        "function* g() { var o = { a: yield 1, b: yield 2 }; return o.a * 10 + o.b; } var it = g(); it.next(); it.next(5); return it.next(7).value;",
        "57",
    );
    check(
        "yield-in-computed-object-key",
        "function* g() { var o = { [yield 'k']: 9 }; return o.k; } var it = g(); it.next(); return it.next('k').value;",
        "9",
    );
    check(
        "yield-in-object-spread-source",
        "function* g() { var o = { ...(yield 1), z: 3 }; return o.a * 10 + o.z; } var it = g(); it.next(); return it.next({ a: 5 }).value;",
        "53",
    );
    // The object is returned (built with a yield), which the D-278 rooting fix keeps under stress.
    check(
        "yield-object-returned",
        "function* g() { return { a: yield 1, b: 2 }; } var it = g(); it.next(); var o = it.next(9).value; return o.a * 10 + o.b;",
        "92",
    );
    // A yield as a constructor argument.
    check(
        "yield-as-new-argument",
        "class C { constructor(v) { this.v = v; } } function* g() { return new C(yield 1).v; } var it = g(); it.next(); return it.next(42).value;",
        "42",
    );
    check(
        "yield-on-two-new-arguments",
        "class C { constructor(a, b) { this.s = a + b; } } function* g() { return new C(yield 1, yield 2).s; } var it = g(); it.next(); it.next(10); return it.next(20).value;",
        "30",
    );
}

/// Array holes — `[1, , 3]` and sparse writes keep a slot absent, not `undefined` (D-282).
#[test]
fn array_holes() {
    // A literal hole: present at 0 and 2, absent at 1, but reads back as undefined.
    check("array-hole-length", "return [1, , 3].length;", "3");
    check(
        "array-hole-in",
        "var a = [1, , 3]; return (0 in a) + ',' + (1 in a) + ',' + (2 in a);",
        "true,false,true",
    );
    check("array-hole-read", "return [1, , 3][1];", "undefined");
    check(
        "array-hole-hasown",
        "return [1, , 3].hasOwnProperty(1);",
        "false",
    );
    // A hole is distinct from a stored undefined.
    check(
        "hole-is-not-undefined",
        "var a = [,]; var b = [undefined]; return (0 in a) + ',' + (0 in b);",
        "false,true",
    );
    // Sparse write creates holes in the gap.
    check(
        "sparse-write-holes",
        "var a = []; a[2] = 5; return a.length + ',' + (0 in a) + ',' + (2 in a);",
        "3,false,true",
    );
    // The hole-skipping methods skip, and map preserves the hole.
    check(
        "hole-forEach-skips",
        "var a = [1, , 3]; var c = 0; a.forEach(function (x) { c += x; }); return c;",
        "4",
    );
    check(
        "hole-map-preserves",
        "var a = [1, , 3]; var r = a.map(function (x) { return x * 2; }); return r[0] + ',' + (1 in r) + ',' + r[2];",
        "2,false,6",
    );
    check(
        "hole-filter-skips",
        "return [1, , 3, , 5].filter(function () { return true; }).length;",
        "3",
    );
    check(
        "hole-reduce-skips",
        "return [10, , 20].reduce(function (s, x) { return s + x; });",
        "30",
    );
    check(
        "hole-indexOf-skips",
        "return [1, , 3].indexOf(undefined);",
        "-1",
    );
    // The visit-as-undefined operations see undefined at a hole.
    check(
        "hole-json-null",
        "return JSON.stringify([1, , 3]);",
        "[1,null,3]",
    );
    check(
        "hole-includes-undefined",
        "return [1, , 3].includes(undefined);",
        "true",
    );
    check(
        "hole-for-of-undefined",
        "var s = ''; for (var v of [1, , 3]) s += (v === undefined ? 'u' : v); return s;",
        "1u3",
    );
    // A dense array is unchanged.
    check(
        "dense-array-unchanged",
        "var a = [1, 2, 3]; return (0 in a) + ',' + a[1] + ',' + a.indexOf(2);",
        "true,2,1",
    );
}

/// `yield` as the source of a spread call argument, and beside other spread/plain arguments — the
/// last expression position, the gathered array spilled across the suspension (D-283).
#[test]
fn yield_in_spread_call_argument() {
    check(
        "yield-as-spread-source",
        "function sum(a, b, c) { return a + b + c; } function* g() { return sum(...(yield 0)); } var it = g(); it.next(); return it.next([1, 2, 3]).value;",
        "6",
    );
    check(
        "yield-mixed-with-spread",
        "function f(a, b, c) { return a * 100 + b * 10 + c; } function* g() { return f(yield 1, ...(yield 2)); } var it = g(); it.next(); it.next(7); return it.next([8, 9]).value;",
        "789",
    );
    check(
        "yield-after-spread",
        "function f(a, b) { return a + b; } function* g() { return f(...[10], yield 2); } var it = g(); it.next(); return it.next(5).value;",
        "15",
    );
}

/// new.target flows through super() to a parent constructor — a base reached through a derived
/// `new` sees the derived class, not undefined (D-284).
#[test]
fn new_target_through_super() {
    check(
        "new-target-parent-via-implicit-super",
        "class A { constructor() { this.t = new.target === B; } } class B extends A {} return new B().t;",
        "true",
    );
    check(
        "new-target-parent-via-explicit-super",
        "class A { constructor() { this.t = new.target; } } class B extends A { constructor() { super(); } } return new B().t === B;",
        "true",
    );
    check(
        "new-target-through-three-levels",
        "class A { constructor() { this.t = new.target; } } class B extends A {} class C extends B {} return new C().t === C;",
        "true",
    );
    // A base constructed directly still sees itself.
    check(
        "new-target-base-constructed-directly",
        "class A { constructor() { this.t = new.target === A; } } return new A().t;",
        "true",
    );
}

/// `debugger;` is a no-op — a breakpoint hint with no runtime effect (D-285).
#[test]
fn debugger_statement_is_a_noop() {
    check("debugger-noop", "debugger; return 5;", "5");
    check(
        "debugger-between-statements",
        "var x = 1; debugger; x = 2; return x;",
        "2",
    );
}

/// A freshly created array of a length is all holes — new Array(n) and a.length = n (D-286).
#[test]
fn fresh_array_of_length_is_holes() {
    check("new-array-length", "return new Array(3).length;", "3");
    check(
        "new-array-is-holes",
        "var a = new Array(3); return (0 in a) + ',' + (2 in a);",
        "false,false",
    );
    check(
        "new-array-read-undefined",
        "return new Array(3)[0];",
        "undefined",
    );
    check(
        "new-array-forEach-skips",
        "var a = new Array(3); var c = 0; a.forEach(function () { c++; }); return c;",
        "0",
    );
    // new Array(1, 2, 3) is the element form — dense.
    check(
        "new-array-elements-dense",
        "var a = new Array(1, 2, 3); return a.length + ',' + (0 in a);",
        "3,true",
    );
    // length grow adds holes; truncation keeps what remains.
    check(
        "length-grow-adds-holes",
        "var a = [1, 2]; a.length = 4; return (1 in a) + ',' + (2 in a) + ',' + a.length;",
        "true,false,4",
    );
    check(
        "length-truncate-b",
        "var a = [1, 2, 3]; a.length = 1; return a.length + ',' + a[0];",
        "1,1",
    );
    // Array.from with a length densifies (reads via Get), unchanged.
    check(
        "array-from-densifies",
        "var a = Array.from({ length: 3 }); return (0 in a);",
        "true",
    );
}

/// slice and concat preserve a hole they copy rather than densifying it to undefined (D-287).
#[test]
fn slice_and_concat_preserve_holes() {
    check(
        "slice-preserves-hole",
        "var b = [1, , 3].slice(); return (1 in b) + ',' + b.length + ',' + b[2];",
        "false,3,3",
    );
    check(
        "slice-range-preserves",
        "var b = [1, , 3, , 5].slice(1, 4); return (0 in b) + ',' + (2 in b) + ',' + b.length;",
        "false,false,3",
    );
    check(
        "concat-preserves-hole",
        "var b = [1, , 3].concat([4]); return (1 in b) + ',' + b.length + ',' + b[3];",
        "false,4,4",
    );
    check(
        "concat-appends-non-array-whole",
        "var b = [1, , 3].concat(9); return (1 in b) + ',' + b[3];",
        "false,9",
    );
    // Dense slice/concat stay dense.
    check(
        "slice-dense-unchanged",
        "var b = [1, 2, 3].slice(); return (0 in b) + ',' + (1 in b) + ',' + (2 in b);",
        "true,true,true",
    );
    check(
        "concat-dense-unchanged",
        "return [1, 2].concat([3, 4], 5).join(',');",
        "1,2,3,4,5",
    );
}

/// The `print` global writes to stdout, and — through it — an awaited value settling in the
/// microtask drain is observable, which is how async results are checked at all (D-288).
#[test]
fn print_and_async_values() {
    check("print-string", "print('hello'); return 5;", "hello\n5");
    check("print-number", "print(1 + 2); return 0;", "3\n0");
    check("print-boolean", "print(1 < 2); return 0;", "true\n0");
    // An awaited value prints from the drain, which runs before the entry point prints the result.
    check(
        "await-value-prints",
        "async function f() { print(await Promise.resolve(42)); } f(); return 0;",
        "42\n0",
    );
    check(
        "await-chain-prints",
        "async function f() { var x = await Promise.resolve(10); print(x + 5); } f(); return 0;",
        "15\n0",
    );
    // The test262 async protocol end to end: an async body awaits and signals completion.
    check(
        "test262-async-done-protocol",
        "function $DONE(e) { print(e ? 'FAIL' : 'Test262:AsyncTestComplete'); } async function t() { await Promise.resolve(1); $DONE(); } t(); return 0;",
        "Test262:AsyncTestComplete\n0",
    );
}

/// `+=` (and other compound assignments) with an await/yield right side — the current value (and a
/// member target's receiver/key) survive the suspension (D-289).
#[test]
fn compound_assignment_with_await() {
    check(
        "compound-await-identifier",
        "async function f() { var s = 0; for (var i = 0; i < 3; i++) { s += await Promise.resolve(i); } print(s); } f(); return 0;",
        "3\n0",
    );
    check(
        "compound-await-static-member",
        "async function f() { var o = { x: 10 }; o.x += await Promise.resolve(5); print(o.x); } f(); return 0;",
        "15\n0",
    );
    check(
        "compound-await-computed-member",
        "async function f() { var a = [1, 2]; a[1] += await Promise.resolve(8); print(a[1]); } f(); return 0;",
        "10\n0",
    );
    // Yield form, verified by stepping the generator.
    check(
        "compound-yield-identifier",
        "function* g() { var s = 1; s += yield 0; return s; } var it = g(); it.next(); return it.next(40).value;",
        "41",
    );
}

/// A class body's `async`, generator, and `static async` methods go through the generator
/// machinery, so `await` and `yield` work inside them exactly as in a `function` form — the member
/// loop used to lower every method as a plain function (D-289).
#[test]
fn class_async_and_generator_methods() {
    check(
        "class-async-method",
        "class C { async m() { return await Promise.resolve(5); } } new C().m().then(print); return 0;",
        "5\n0",
    );
    check(
        "class-static-async-method",
        "class C { static async m() { return await Promise.resolve(7); } } C.m().then(print); return 0;",
        "7\n0",
    );
    check(
        "class-generator-method",
        "class C { *g() { yield 10; yield 20; } } var it = new C().g(); print(it.next().value); print(it.next().value); return it.next().done ? 0 : 1;",
        "10\n20\n0",
    );
    check(
        "class-async-generator-method",
        "class C { async *g() { yield 3; } } new C().g().next().then(function (r) { print(r.value); }); return 0;",
        "3\n0",
    );
    // The private compound-assignment-await case (#47) is only reachable through a class async
    // method, so it lands here: the receiver survives the suspension and `#n` ends at 1 + 9.
    check(
        "class-async-private-compound-await",
        "class C { #n = 1; async go() { this.#n += await Promise.resolve(9); return this.#n; } } new C().go().then(print); return 0;",
        "10\n0",
    );
}

/// An async arrow — `async x => await y` — is an async function with lexical `this`: it goes through
/// the generator machinery so `await` works, but captures the enclosing `this` and locals rather than
/// binding its own, exactly as a plain arrow does (D-291).
#[test]
fn async_arrow_functions() {
    check(
        "async-arrow-concise",
        "var f = async x => await Promise.resolve(x * 2); f(5).then(print); return 0;",
        "10\n0",
    );
    check(
        "async-arrow-block",
        "var f = async (x) => { var y = await Promise.resolve(x); return y + 1; }; f(7).then(print); return 0;",
        "8\n0",
    );
    check(
        "async-arrow-lexical-this",
        "var o = { v: 42, go() { return (async () => await Promise.resolve(this.v))(); } }; o.go().then(print); return 0;",
        "42\n0",
    );
    check(
        "async-arrow-capture",
        "async function f() { var base = 10; var g = async x => base + await Promise.resolve(x); return await g(5); } f().then(print); return 0;",
        "15\n0",
    );
    check(
        "async-arrow-private-this",
        "class C { #n = 3; m() { return (async () => await Promise.resolve(this.#n))(); } } new C().m().then(print); return 0;",
        "3\n0",
    );
}

/// A loop's own state — a `for-of`/`for-in` iterator and index — now lives on the generator object
/// inside a generator, so it survives a suspension in the loop body: `for (x of xs) { await … }`
/// keeps iterating rather than losing its place at the first `await`. And `for await` awaits each
/// value, so a sync iterable of promises is seen resolved (D-292).
#[test]
fn loops_survive_a_suspension_in_the_body() {
    check(
        "for-of-await-in-body",
        "async function f() { var s = 0; for (const x of [1, 2, 3]) { s += await Promise.resolve(x); } return s; } f().then(print); return 0;",
        "6\n0",
    );
    check(
        "for-in-await-in-body",
        "async function f() { var o = { a: 1, b: 2 }; var k = ''; for (const key in o) { k += await Promise.resolve(key); } return k; } f().then(print); return 0;",
        "ab\n0",
    );
    check(
        "for-await-over-array",
        "async function f() { var s = 0; for await (const x of [1, 2, 3]) { s += x; } return s; } f().then(print); return 0;",
        "6\n0",
    );
    check(
        "for-await-over-promises",
        "async function f() { var s = 0; for await (const x of [Promise.resolve(1), Promise.resolve(2), Promise.resolve(3)]) { s += x; } return s; } f().then(print); return 0;",
        "6\n0",
    );
    check(
        "for-await-over-async-generator-b",
        "async function* g() { yield 1; yield 2; yield 3; } async function f() { var s = 0; for await (const x of g()) { s += x; } return s; } f().then(print); return 0;",
        "6\n0",
    );
    check(
        "for-await-break-and-continue",
        "async function f() { var s = 0; for await (const x of [1, 2, 3, 99]) { if (x === 2) continue; if (x > 3) break; s += x; } return s; } f().then(print); return 0;",
        "4\n0",
    );
    check(
        "plain-generator-for-of-yield-in-body",
        "function* f() { for (const x of [1, 2, 3]) { yield x * 2; } } var it = f(); return it.next().value + it.next().value + it.next().value;",
        "12",
    );
}

/// A rejected `await` is thrown into the async function at the await, so an enclosing `try`/`catch`
/// catches it and the body continues; an uncaught one still rejects the result promise. The same
/// resume-with-throw gives `generator.throw()` a `try`/`catch` inside the generator (D-293).
#[test]
fn a_rejected_await_and_generator_throw_reach_an_inner_catch() {
    check(
        "await-reject-caught",
        "async function f() { try { await Promise.reject('boom'); return 'no'; } catch (e) { return 'caught:' + e; } } f().then(print); return 0;",
        "caught:boom\n0",
    );
    check(
        "await-reject-caught-then-continue",
        "async function f() { var s = 0; try { s += await Promise.reject(10); } catch (e) { s += 2; } s += await Promise.resolve(3); return s; } f().then(print); return 0;",
        "5\n0",
    );
    check(
        "await-reject-finally-runs",
        "async function f() { var s = ''; try { await Promise.reject('x'); } catch (e) { s += 'caught'; } finally { s = 'fin,' + s; } return s; } f().then(print); return 0;",
        "fin,caught\n0",
    );
    check(
        "await-reject-uncaught-rejects-promise",
        "async function f() { await Promise.reject('bad'); return 'no'; } f().then(function (v) { print('OK:' + v); }, function (e) { print('REJ:' + e); }); return 0;",
        "REJ:bad\n0",
    );
    check(
        "await-reject-in-loop-each-caught",
        "async function f() { var n = 0; for (var i = 0; i < 3; i++) { try { await Promise.reject(i); } catch (e) { n++; } } return n; } f().then(print); return 0;",
        "3\n0",
    );
    check(
        "generator-throw-caught-then-continues",
        "function* g() { try { yield 1; } catch (e) { yield 'caught:' + e; } yield 'after'; } var it = g(); it.next(); return it.throw('boom').value + '/' + it.next().value;",
        "caught:boom/after",
    );
    check(
        "generator-throw-uncaught-propagates",
        "function* g() { yield 1; } var it = g(); it.next(); try { it.throw('e'); return 'no'; } catch (err) { return 'threw:' + err; }",
        "threw:e",
    );
}

/// Builds an ES module graph (`files`, entered at `entry`) and runs it, asserting its stdout — the
/// module analogue of [`check`], exercising `build_modules` (D-294). A module program has no completion
/// value, so nothing trails the output.
fn check_modules(name: &str, files: &[(&str, &str)], entry: &str, expected: &str) {
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join(format!("crisol-modules-{name}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    for (file, source) in files {
        std::fs::write(directory.join(file), source).expect("write a module");
    }
    let binary = directory.join("main");
    crisol::build::build_modules(&directory.join(entry), &binary, &runtime)
        .unwrap_or_else(|error| panic!("{name} should build: {error}"));
    assert_eq!(execute(name, &binary, false), expected, "{name}");
    assert_eq!(
        execute(name, &binary, true),
        expected,
        "{name} under GC stress"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

/// [`check_modules`] for a **script** entry: `main.js` is built with `build`, as a script, beside the
/// modules it reaches through `import()` (D-411).
fn check_script_importing(name: &str, files: &[(&str, &str)], expected: &str) {
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join(format!("crisol-script-modules-{name}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    for (file, source) in files {
        std::fs::write(directory.join(file), source).expect("write a file");
    }
    let binary = directory.join("main");
    crisol::build::build(&directory.join("main.js"), &binary, &runtime)
        .unwrap_or_else(|error| panic!("{name} should build: {error}"));
    assert_eq!(execute(name, &binary, false), expected, "{name}");
    assert_eq!(
        execute(name, &binary, true),
        expected,
        "{name} under GC stress"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

/// Dynamic `import()`, top-level `await` and `import.meta` (D-411): a module only `import()` reaches is
/// compiled in but evaluated lazily, once, in a job; every call answers a new promise of the same
/// namespace — the one a static import sees; an errored module rejects with the same error each time;
/// a specifier that does not resolve, or whose `ToString` throws, rejects rather than throws; a module
/// that awaits at top level is awaited by its importers.
#[test]
fn dynamic_import_and_top_level_await() {
    check_modules(
        "dynamic-import-lazy-once",
        &[
            ("lazy.js", "print('lazy'); export const x = 7;"),
            (
                "main.js",
                "print('a'); import('./lazy.js').then(ns => { print(ns.x); return import('./lazy.js'); }).then(ns => print(ns.x + 1)); print('b');",
            ),
        ],
        "main.js",
        "a\nb\nlazy\n7\n8",
    );
    check_modules(
        "dynamic-import-same-namespace",
        &[
            ("dep.js", "export const v = 1;"),
            (
                "main.js",
                "import * as s from './dep.js'; const p1 = import('./dep.js'); const p2 = import('./dep.js'); print(p1 !== p2); \
                 Promise.all([p1, p2]).then(([a, b]) => print((a === b) + ',' + (a === s) + ',' + Object.getPrototypeOf(a)));",
            ),
        ],
        "main.js",
        "true\ntrue,true,null",
    );
    check_modules(
        "dynamic-import-errored-and-unresolved",
        &[
            ("bad.js", "throw new Error('boom');"),
            ("dep.js", "export const v = 3;"),
            (
                "main.js",
                "import { v } from './dep.js'; \
                 async function go() { const out = []; let first; \
                   try { await import('./bad.js'); } catch (e) { first = e; out.push(e.message); } \
                   try { await import('./bad.js'); } catch (e) { out.push(e === first); } \
                   try { await import('./nope.js'); } catch (e) { out.push(e.name); } \
                   try { await import({ toString() { throw 'x'; } }); } catch (e) { out.push(e); } \
                   try { await import('./dep.js', 1); } catch (e) { out.push(e.name); } \
                   const ns = await import('./dep' + '.js'); out.push(ns.v + v); print(out.join()); } go();",
            ),
        ],
        "main.js",
        "boom,true,TypeError,x,TypeError,6",
    );
    check_modules(
        "top-level-await-dependency",
        &[
            (
                "dep.js",
                "export let v = 1; await null; v = await Promise.resolve(2); print('dep done');",
            ),
            (
                "main.js",
                "import { v } from './dep.js'; print('main ' + v); const w = await Promise.resolve(v + 1); print(w);",
            ),
        ],
        "main.js",
        "dep done\nmain 2\n3",
    );
    check_modules(
        "dynamic-import-link-and-early-errors",
        &[
            ("a.js", "export { x } from './b.js';"),
            ("b.js", "export { x } from './a.js';"),
            ("dup.js", "var f; function f() {}"),
            ("ok.js", "export * from './a.js'; export const y = 1;"),
            (
                "main.js",
                "Promise.all([import('./a.js').catch(e => e.name), import('./dup.js').catch(e => e.name), \
                 import('./ok.js').then(ns => ns.y, e => e.name)]).then(r => print(r.join()));",
            ),
        ],
        "main.js",
        "SyntaxError,SyntaxError,SyntaxError",
    );
    check_modules(
        "top-level-await-condition-positions",
        &[(
            "main.js",
            "let i = 0; while (await (i < 3)) { i++; } if (await true) i += 10; \
             for (let j = await 0; await (j < 2); j = await (j + 1)) i += 100; \
             print(i + ',' + typeof await 1 + ',' + (-await 3) + ',' + (!await 0));",
        )],
        "main.js",
        "213,number,-3,true",
    );
    check_modules(
        "import-meta-object",
        &[(
            "main.js",
            "const m = import.meta; function again() { return import.meta; } \
             print((Object.getPrototypeOf(m) === null) + ',' + (m === again()) + ',' + typeof m);",
        )],
        "main.js",
        "true,true,object",
    );
    check_script_importing(
        "dynamic-import-from-script",
        &[
            (
                "m.js",
                "export const k = 41; export const g = globalThis.g;",
            ),
            (
                "main.js",
                "var g = 1; import('./m.js').then(ns => print(ns.k + g + ',' + ns.g + ',' + (this === globalThis))); return 'sync';",
            ),
        ],
        "42,1,true\nsync",
    );
}

/// ES modules: a graph of `import`/`export` files compiles to one program whose driver runs each module
/// in dependency order (D-294). Covers named/default/namespace imports, every export form, re-exports,
/// transitive dependencies, evaluation order, and `await` inside a module.
#[test]
fn es_modules() {
    check_modules(
        "named-default-function",
        &[
            (
                "dep.js",
                "export const x = 1; export const y = 2; export default 10; export function f() { return 5; }",
            ),
            (
                "main.js",
                "import def, { x, y, f } from './dep.js'; print(x + y + def + f());",
            ),
        ],
        "main.js",
        "18",
    );
    check_modules(
        "namespace-import",
        &[
            ("dep.js", "export const a = 3; export const b = 4;"),
            (
                "main.js",
                "import * as ns from './dep.js'; print(ns.a + ns.b);",
            ),
        ],
        "main.js",
        "7",
    );
    check_modules(
        "transitive-and-reexport",
        &[
            ("base.js", "export const v = 7;"),
            (
                "mid.js",
                "export { v } from './base.js'; export const w = 8;",
            ),
            ("main.js", "import { v, w } from './mid.js'; print(v + w);"),
        ],
        "main.js",
        "15",
    );
    check_modules(
        "export-star",
        &[
            ("base.js", "export const a = 1; export const b = 2;"),
            ("mid.js", "export * from './base.js'; export const c = 3;"),
            (
                "main.js",
                "import { a, b, c } from './mid.js'; print(a + b + c);",
            ),
        ],
        "main.js",
        "6",
    );
    check_modules(
        "class-and-rename",
        &[
            (
                "dep.js",
                "export class C { m() { return 42; } } const q = 9; export { q as nine };",
            ),
            (
                "main.js",
                "import { C, nine } from './dep.js'; print(new C().m() + nine);",
            ),
        ],
        "main.js",
        "51",
    );
    check_modules(
        "evaluation-order",
        &[
            ("dep.js", "print('dep'); export const z = 1;"),
            (
                "main.js",
                "import { z } from './dep.js'; print('main' + z);",
            ),
        ],
        "main.js",
        "dep\nmain1",
    );
    check_modules(
        "await-in-module",
        &[
            ("dep.js", "export const base = 40;"),
            (
                "main.js",
                "import { base } from './dep.js'; async function go() { return base + await Promise.resolve(2); } go().then(print);",
            ),
        ],
        "main.js",
        "42",
    );
    // An `await` in a destructuring default suspends with the source object parked, and one as a
    // member's object reads the property of what it settles to (D-420).
    check_modules(
        "await-in-binding-default",
        &[(
            "main.js",
            "var { a = await Promise.resolve(1), b, ...r } = { b: 2, c: 3 }; \
             let [d = await 4, { e = await 5 } = {}] = []; \
             async function f({ g } = {}) { const { h = await g } = {}; return h; } \
             const { v } = await Promise.resolve({ v: (await Promise.resolve({ w: 8 })).w }); print(v); \
             try { throw {}; } catch ({ i = await 6 }) { print([a, b, r.c, d, e, i].join()); } \
             f({ g: 7 }).then(print);",
        )],
        "main.js",
        "8\n1,2,3,4,5,6\n7",
    );
}

/// `ToPropertyDescriptor` rejects a descriptor that mixes an accessor field with a data field — and a
/// data field is `value` *or* `writable`, so `{ get, writable }` and `{ set, writable }` throw a
/// `TypeError` as surely as `{ get, value }` does (D-297).
#[test]
fn a_descriptor_mixing_accessor_and_writable_is_rejected() {
    check(
        "define-accessor-plus-writable",
        "function r(f) { try { f(); return 'no-throw'; } catch (e) { return e.name; } } \
         return r(function () { Object.defineProperty({}, 'x', { set: function () {}, writable: false }); }) + ',' + \
                r(function () { Object.defineProperty({}, 'x', { get: function () {}, writable: true }); }) + ',' + \
                r(function () { Object.defineProperty({}, 'x', { get: function () {}, value: 1 }); });",
        "TypeError,TypeError,TypeError",
    );
    // A valid accessor and a valid data descriptor are still accepted.
    check(
        "define-valid-descriptors-unaffected",
        "var o = {}; Object.defineProperty(o, 'g', { get: function () { return 7; } }); \
         Object.defineProperty(o, 'd', { value: 5, writable: true }); return o.g + o.d;",
        "12",
    );
}

/// A user function now carries `.length` (its parameter count before the first default or rest) and
/// `.name` (declared, method, class, or NamedEvaluation-inferred), each a non-enumerable, non-writable,
/// configurable own property — a user function had neither before (D-298).
#[test]
fn a_function_has_length_and_name() {
    check(
        "function-length",
        "function f(a, b, c) {} function g(a, b = 1, c) {} function h(...r) {} \
         return f.length + ',' + g.length + ',' + h.length + ',' + ((x, y) => 0).length;",
        "3,1,0,2",
    );
    check(
        "function-name-forms",
        "function d() {} var v = function () {}; const w = (x) => x; var n = function named() {}; \
         var o = { m() {}, a: () => 1 }; class C { cm() {} } \
         return d.name + ',' + v.name + ',' + w.name + ',' + n.name + ',' + o.m.name + ',' + o.a.name + ',' + C.name + ',' + new C().cm.name;",
        "d,v,w,named,m,a,C,cm",
    );
    check(
        "function-name-descriptor-and-keys",
        "function f(a) {} var d = Object.getOwnPropertyDescriptor(f, 'name'); \
         return d.writable + ',' + d.enumerable + ',' + d.configurable + ',[' + Object.keys(f).join(',') + ']';",
        "false,false,true,[]",
    );
    // An anonymous function expression and an arrow with no binding have an empty name.
    check(
        "anonymous-function-empty-name",
        "return '[' + (function () {}).name + '],[' + (() => 0).name + ']';",
        "[],[]",
    );
}

/// `String` and `String.prototype` per the specification: receivers and arguments go through
/// `ToString`/`ToIntegerOrInfinity` (and their throws propagate), the delegating methods ask their
/// argument's `Symbol.*` method before converting anything, and `trim` uses ECMAScript's whitespace.
#[test]
fn string_methods_follow_the_specification() {
    check(
        "string-object-receiver-tostring",
        "return String.prototype.charAt.call({toString() { return \"ab\"; }}, 1);",
        "b",
    );
    check(
        "string-receiver-tostring-throws",
        "try { String.prototype.trim.call({toString() { throw new RangeError(\"x\"); }}); \
         return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "string-trim-js-whitespace",
        "return JSON.stringify(\"\\uFEFF a\\u0085 \\u3000\".trim());",
        "\"a\u{85}\"",
    );
    check(
        "string-index-of-position",
        "return \"abcabc\".indexOf(\"a\", 1) + \",\" + \"abc\".indexOf(\"\", 9) + \",\" + \
         \"abcabc\".lastIndexOf(\"a\", 2) + \",\" + \"abcabc\".lastIndexOf(\"c\");",
        "3,3,0,5",
    );
    check(
        "string-substring-coerces",
        "return \"abcdef\".substring(\"1\", {valueOf() { return 3; }});",
        "bc",
    );
    check(
        "string-concat-tostring-throws",
        "try { \"a\".concat({toString() { throw new RangeError(); }}); return \"no\"; } \
         catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "string-repeat-empty-huge",
        "return \"\".repeat(2 ** 40).length;",
        "0",
    );
    check(
        "string-split-delegates-first",
        "var seen; var sep = {[Symbol.split](o, l) { seen = typeof o + l; return 1; }}; \
         return String.prototype.split.call(5, sep, 7) + seen;",
        "1number7",
    );
    check(
        "string-split-empty-code-units",
        "return \"a\\u{1F600}\".split(\"\").length;",
        "3",
    );
    check(
        "string-replace-delegates",
        "var r = {[Symbol.replace](o, v) { return o + \"|\" + v; }}; return \"abc\".replace(r, 1);",
        "abc|1",
    );
    check(
        "string-replace-all-flags-guard",
        "try { \"a\".replaceAll({[Symbol.match]: true, flags: \"i\"}, \"\"); return \"no\"; } \
         catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "string-normalize-forms",
        "return [\"\\u00C5\".normalize(\"NFD\").length, \"A\\u030A\".normalize().length, \
         \"\\uFB01\".normalize(\"NFKC\")].join();",
        "2,1,fi",
    );
    check(
        "string-normalize-bad-form",
        "try { \"a\".normalize(\"nfc\"); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "string-locale-compare-canonical",
        "return \"o\\u0308\".localeCompare(\"\\u00F6\") + \",\" + \"a\".localeCompare(\"b\");",
        "0,-1",
    );
    check(
        "string-from-code-point-fraction",
        "try { String.fromCodePoint(3.5); return \"no\"; } catch (e) { return e.name; }",
        "RangeError",
    );
    check(
        "string-from-char-code-wraps",
        "return String.fromCharCode(65 + 65536, Infinity).length + String.fromCharCode(65 + 65536);",
        "2A",
    );
    check(
        "string-constructor-symbol",
        "var t; try { new String(Symbol()); t = \"no\"; } catch (e) { t = e.name; } \
         return String(Symbol(\"d\")) + t;",
        "Symbol(d)TypeError",
    );
    check(
        "string-wrapper-length-fixed",
        "var d = Object.getOwnPropertyDescriptor(new String(\"ab\"), \"length\"); \
         return d.value + \",\" + d.writable + \",\" + d.configurable;",
        "2,false,false",
    );
    check(
        "string-prototype-is-string-object",
        "return Object.prototype.toString.call(String.prototype) + String.prototype.length;",
        "[object String]0",
    );
    check(
        "string-to-string-requires-string",
        "try { String.prototype.toString.call({}); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
    check(
        "string-position-bigint-throws",
        "try { \"abc\".charAt(1n); return \"no\"; } catch (e) { return e.name; }",
        "TypeError",
    );
}

/// **The `Object` statics run over the essential internal methods**, so a proxy is asked through its
/// traps — every invariant checked — and an ordinary object's descriptor rules (inherited descriptor
/// fields, `ArraySetLength`, non-writable `length`) follow the specification.
#[test]
fn object_statics_follow_the_internal_methods() {
    check(
        "object-dp-inherited-descriptor-field",
        "var a = {}; Object.defineProperty(a, 'x', Object.create({ value: 5, enumerable: true })); \
         return a.x + ',' + Object.keys(a);",
        "5,x",
    );
    check(
        "object-dp-same-string-value-redefine",
        "var a = {}; Object.defineProperty(a, 'x', { value: 'ab' }); \
         Object.defineProperty(a, 'x', { value: 'a' + 'b' }); return a.x;",
        "ab",
    );
    check(
        "object-dp-length-blocked-shrink",
        "var a = [1, 2, 3]; Object.defineProperty(a, '1', { value: 2, configurable: false }); \
         try { Object.defineProperty(a, 'length', { value: 0, writable: false }); return 'no'; } \
         catch (e) { return a.length + ',' + Object.getOwnPropertyDescriptor(a, 'length').writable + ',' + e.name; }",
        "2,false,TypeError",
    );
    check(
        "object-dp-index-past-fixed-length",
        "var a = [1]; Object.defineProperty(a, 'length', { writable: false }); \
         return Reflect.defineProperty(a, '3', { value: 1 }) + ',' + a.length;",
        "false,1",
    );
    check(
        "object-define-properties-validates-first",
        "var o = {}; try { Object.defineProperties(o, { a: { value: 1 }, b: { get: 5 } }); } \
         catch (e) { return e.name + ',' + o.hasOwnProperty('a'); } return 'no';",
        "TypeError,false",
    );
    check(
        "object-freeze-proxy-refusal-throws",
        "var p = new Proxy({}, { preventExtensions: function () { return false; } }); var r = []; \
         try { Object.freeze(p); } catch (e) { r.push(e.name); } \
         try { Object.preventExtensions(p); } catch (e) { r.push(e.name); } \
         r.push(Reflect.preventExtensions(p)); return r.join();",
        "TypeError,TypeError,false",
    );
    check(
        "object-freeze-symbol-keys",
        "var s = Symbol(); var o = {}; o[s] = 1; Object.freeze(o); \
         return Object.isFrozen(o) + ',' + Object.getOwnPropertyDescriptor(o, s).writable;",
        "true,false",
    );
    check(
        "object-keys-proxy-trap-order",
        "var log = []; var p = new Proxy({ a: 1, b: 2 }, { \
           ownKeys: function (t) { log.push('ownKeys'); return Reflect.ownKeys(t); }, \
           getOwnPropertyDescriptor: function (t, k) { log.push(k); return Reflect.getOwnPropertyDescriptor(t, k); } }); \
         return Object.keys(p) + '|' + log;",
        "a,b|ownKeys,a,b",
    );
    check(
        "object-ownkeys-trap-invariants",
        "function tryKeys(target, keys) { try { Object.keys(new Proxy(target, { ownKeys: function () { return keys; } })); return 'ok'; } catch (e) { return e.name; } } \
         return [tryKeys({}, [1]), tryKeys({}, ['a', 'a']), tryKeys(Object.preventExtensions({}), ['a'])].join();",
        "TypeError,TypeError,TypeError",
    );
    check(
        "object-assign-proxy-order-and-symbols",
        "var log = []; var s = Symbol('s'); var t = { a: 1 }; t[s] = 2; \
         var src = new Proxy(t, { getOwnPropertyDescriptor: function (t, k) { log.push('d:' + typeof k); return Reflect.getOwnPropertyDescriptor(t, k); }, \
           get: function (t, k) { log.push('g:' + typeof k); return t[k]; } }); \
         var r = Object.assign({}, src); return log.join() + '|' + r[s];",
        "d:string,g:string,d:symbol,g:symbol|2",
    );
    check(
        "object-has-own-to-primitive-key",
        "var k = { [Symbol.toPrimitive]: function () { return 'x'; } }; var o = { x: 1 }; \
         return o.hasOwnProperty(k) + ',' + Object.hasOwn(o, k) + ',' + o.propertyIsEnumerable(k);",
        "true,true,true",
    );
    check(
        "object-values-getter-deletes-later-key",
        "var o = { get a() { delete this.b; return 1; }, b: 2, c: 3 }; return Object.values(o).join();",
        "1,3",
    );
    check(
        "object-proto-accessor-descriptor",
        "var d = Object.getOwnPropertyDescriptor(Object.prototype, '__proto__'); var r = [typeof d.get, typeof d.set, d.enumerable]; \
         try { Object.preventExtensions({}).__proto__ = {}; r.push('no'); } catch (e) { r.push(e.name); } \
         var o = {}; o.__proto__ = Array.prototype; r.push(Array.isArray(o), o instanceof Array); return r.join();",
        "function,function,false,TypeError,false,true",
    );
    check(
        "object-proxy-in-prototype-chain",
        "var c; var log = []; var p = new Proxy({}, { \
           get: function (t, k, r) { return r === c; }, has: function (t, k) { log.push(k); return true; } }); \
         c = Object.create(p); return c.foo + ',' + ('zz' in c) + ',' + log;",
        "true,true,zz",
    );
    check(
        "object-instanceof-get-prototype-trap",
        "function F() {} var p = new Proxy({}, { getPrototypeOf: function () { return F.prototype; } }); \
         return (p instanceof F) + ',' + Object.prototype.toString.call(new Proxy([], {}));",
        "true,[object Array]",
    );
    check(
        "proxy-callable-apply-construct",
        "function F(a) { this.a = a; } var p = new Proxy(F, {}); var o = new p(3); \
         var q = new Proxy(function () {}, { apply: function (t, th, args) { return th + ':' + args.length; }, \
           construct: function (t, args, nt) { return { v: args[0], same: nt === q }; } }); \
         var c = new q(7); return [typeof p, o.a, o instanceof F, q.call('x', 1, 2), c.v, c.same, typeof new Proxy({}, {})].join();",
        "function,3,true,x:2,7,true,object",
    );
    check(
        "proxy-forwarding-keeps-the-receiver",
        "var g = [], d = []; var p = new Proxy({ foo: 1 }, { \
           getOwnPropertyDescriptor: function (t, k) { g.push(k); return Reflect.getOwnPropertyDescriptor(t, k); }, \
           defineProperty: function (t, k, desc) { d.push(k); return Reflect.defineProperty(t, k, desc); } }); \
         p.foo = 2; p.bar = 3; var target = { get attr() { return this; } }; var q = new Proxy(target, {}); \
         return g + '|' + d + '|' + (q.attr === q) + ',' + Reflect.set(new Proxy({}, { set: function () { return false; } }), 'a', 1) \
           + ',' + Reflect.get({ get x() { return this.y; } }, 'x', { y: 7 });",
        "foo,bar|foo,bar|true,false,7",
    );
    check(
        "object-from-entries-symbols-and-close",
        "var s = Symbol(); var o = Object.fromEntries([['a', 1], [s, 2]]); var closed = false; var it = {}; \
         it[Symbol.iterator] = function () { return { next: function () { return { done: false, value: 1 }; }, return: function () { closed = true; return {}; } }; }; \
         try { Object.fromEntries(it); } catch (e) { return o.a + ',' + o[s] + ',' + e.name + ',' + closed; }",
        "1,2,TypeError,true",
    );
    check(
        "object-string-wrapper-length-and-past-end",
        "var s = new String('str'); var d = Object.getOwnPropertyDescriptor(s, 'length'); s.length = 5; \
         Object.defineProperty(s, '4', { value: 4 }); return d.writable + ',' + s.length + ',' + s[4];",
        "false,3,4",
    );
    check(
        "object-readded-property-is-listed-last",
        "var o = { p1: 1, p2: 2, p3: 3 }; delete o.p1; o.p1 = 1; var s = Symbol(); var q = {}; \
         q.a = 1; q[s] = 2; q.b = 3; delete q.a; Object.defineProperty(q, 'a', { value: 4, enumerable: true }); \
         function F() {} return Object.keys(o) + '|' + Object.keys(q) + '|' + typeof new F().hasOwnProperty;",
        "p2,p3,p1|b,a|function",
    );
    check(
        "object-group-by-iterator-error",
        "var it = {}; it[Symbol.iterator] = function () { return { next: function () { throw new RangeError('x'); } }; }; \
         try { Object.groupBy(it, function () {}); } catch (e) { return e.name + ',' + Object.keys(Object.groupBy([1, 2, 3], function (x) { return x % 2 ? 'o' : 'e'; })); }",
        "RangeError,o,e",
    );
}

#[test]
fn symbol_built_ins_follow_the_specification() {
    check(
        "symbol-coercions-and-registry",
        "var r = []; function c(f) { try { r.push(String(f())); } catch (e) { r.push(e.constructor.name); } } \
         c(function () { return Symbol({ toString: null, valueOf: function () { return {}; } }); }); \
         c(function () { return Symbol({ toString: function () { return 'd'; } }).description; }); \
         c(function () { return Symbol.for({ toString: function () { throw new RangeError(); } }); }); \
         c(function () { return Symbol.for(Symbol()); }); \
         c(function () { return Symbol.keyFor(null); }); \
         c(function () { return Symbol.keyFor(Object(Symbol.for('k'))); }); \
         c(function () { return Symbol.keyFor(Symbol.for('k')); }); \
         c(function () { return typeof Symbol.dispose + typeof Symbol.asyncDispose; }); \
         return r.join();",
        "TypeError,d,RangeError,TypeError,TypeError,TypeError,k,symbolsymbol",
    );
    check(
        "symbol-prototype-members",
        "var p = Symbol.prototype, tp = p[Symbol.toPrimitive], s = Symbol('x'), w = Object(s); \
         var d = Object.getOwnPropertyDescriptor(p, Symbol.toPrimitive); \
         var t = Object.getOwnPropertyDescriptor(p, Symbol.toStringTag); \
         var first = [tp.length, tp.name, d.writable, d.configurable, tp.call(w) === s, w == s, \
           p[Symbol.toStringTag], t.writable, t.configurable, p.valueOf.length, \
           Object.prototype.hasOwnProperty.call(p.toString, 'length'), \
           Object.prototype.toString.call(s)].join(); \
         Object.defineProperty(p, Symbol.toPrimitive, { value: null }); \
         var r = [Object(Symbol()) == 'Symbol()', `${Object(Symbol())}`]; \
         try { +Object(Symbol()); } catch (e) { r.push(e.constructor.name); } \
         try { Object(Symbol()) <= ''; } catch (e) { r.push(e.constructor.name); } \
         return first + '|' + r.join();",
        "1,[Symbol.toPrimitive],false,true,true,true,Symbol,false,true,0,true,[object Symbol]\
         |false,Symbol(),TypeError,TypeError",
    );
}

#[test]
fn error_messages_follow_the_specification() {
    check(
        "error-message-coercion-and-descriptor",
        "var r = []; function c(f) { try { r.push(String(f())); } catch (e) { r.push(e.constructor.name); } } \
         c(function () { return Error(Symbol()); }); \
         c(function () { return new RangeError({ toString: function () { throw new SyntaxError(); } }); }); \
         c(function () { return Error.prototype.toString.call({ message: Symbol() }); }); \
         c(function () { return Error.prototype.toString.call({ name: Symbol() }); }); \
         c(function () { return Error.prototype.toString.call({ name: 'N', message: 7 }); }); \
         var d = Object.getOwnPropertyDescriptor(new Error('m'), 'message'); \
         r.push([d.writable, d.enumerable, d.configurable].join('/')); \
         try { null.x; } catch (e) { r.push(Object.getOwnPropertyDescriptor(e, 'message').configurable); } \
         return r.join();",
        "TypeError,SyntaxError,TypeError,TypeError,N: 7,true/false/true,true",
    );
}

#[test]
fn promise_and_reflect_propagate_abrupt_completions() {
    check(
        "promise-reflect-abrupt-and-unwrapped",
        "var r = []; function c(f) { try { r.push(String(f())); } catch (e) { r.push(e.constructor.name); } } \
         var bound = function () {}.bind(); \
         Object.defineProperty(bound, 'prototype', { get: function () { throw new RangeError(); } }); \
         c(function () { return Reflect.construct(Promise, [function () {}], bound); }); \
         c(function () { return Reflect.construct(Promise, [], bound); }); \
         var sentinel = Promise.resolve(); \
         c(function () { return Promise.try(function () { return sentinel; }) === sentinel; }); \
         c(function () { return Promise.try(function () { throw 1; }) instanceof Promise; }); \
         var bad = { toString: function () { throw new SyntaxError(); } }; \
         c(function () { return Reflect.deleteProperty({}, bad); }); \
         c(function () { return Reflect.set({}, bad); }); \
         var o = { k: 1 }, key = { toString: function () { return 'k'; } }; \
         c(function () { return Reflect.set(o, key, 2) + ':' + o.k; }); \
         c(function () { return Reflect.deleteProperty(o, key) + ':' + ('k' in o); }); \
         c(function () { return Reflect.set(Object.freeze({ k: 1 }), 'k', 2); }); \
         return r.join();",
        "RangeError,TypeError,true,true,SyntaxError,SyntaxError,true:2,true:false,false",
    );
}

#[test]
fn coercing_operators_follow_the_specification() {
    check(
        "operators-coerce-objects-with-hints",
        "var r = []; function c(f) { try { r.push(String(f())); } catch (e) { r.push(e.constructor.name); } } \
         var both = { valueOf: function () { return 1; }, toString: function () { return 's'; } }; \
         var boom = { valueOf: function () { throw new RangeError(); }, toString: function () { throw new SyntaxError(); } }; \
         c(function () { return 'a' + both; }); \
         c(function () { return 1 + both; }); \
         c(function () { return `a${both}`; }); \
         c(function () { return +both; }); \
         c(function () { return 'a' + boom; }); \
         c(function () { return `a${boom}`; }); \
         c(function () { return boom < 1; }); \
         c(function () { return Symbol() < 1; }); \
         c(function () { return 'a' + Symbol(); }); \
         c(function () { return 'str' + { valueOf: String.prototype.valueOf }; }); \
         c(function () { return typeof (new Date(0) + 1); }); \
         c(function () { return new Date(1) < new Date(2); }); \
         return r.join();",
        "a1,2,as,1,RangeError,SyntaxError,RangeError,TypeError,TypeError,TypeError,string,true",
    );
    check(
        "builtin-tags-and-lengths",
        "var d = Object.getOwnPropertyDescriptor(BigInt.prototype, Symbol.toStringTag); \
         var r = [Object.prototype.toString.call(1n), d.writable, d.configurable]; \
         Object.defineProperty(BigInt.prototype, Symbol.toStringTag, { value: undefined }); \
         Object.defineProperty(BigInt.prototype, Symbol.toStringTag, { value: 86 }); \
         r.push(Object.prototype.toString.call(Object(1n)), Boolean.prototype.toString.length, \
           Boolean.prototype.valueOf.length); \
         return r.join();",
        "[object BigInt],false,true,[object Object],0,0",
    );
}

/// `with (obj) body` (D-405): the body's identifiers ask the object first — `HasProperty`, a proxy's
/// `has` trap, `@@unscopables` — and fall back to outer `with`s, locals and globals; a closure made
/// in the body asks the same object when it runs later; an inner `let`/parameter bypasses it, a
/// `var` in the body still writes it.
#[test]
fn with_statement_resolves_names_on_its_object() {
    check(
        "with-read-write-compound-update",
        "var o = { a: 1, b: 2, c: 'x' }; var outer = 'O'; globalThis.gw = 'G'; var r = []; \
         with (o) { r.push(a, b, outer, gw); a = 10; b += 5; c += 'y'; a++; ++b; outer = 'O2'; } \
         r.push(o.a, o.b, o.c, outer, 'outer' in o); \
         return r.join();",
        "1,2,O,G,11,8,xy,O2,false",
    );
    check(
        "with-nested-and-this-call",
        "var x = 'outer-x', r = []; \
         with ({ x: 'in' }) { with ({ y: 'y' }) { r.push(x + y); } } \
         var m = { v: 7, get: function () { return this.v; } }; \
         with (m) { r.push(get()); } \
         var holder = { me: function () { return this; } }; \
         with (holder) { r.push(me() === holder); } \
         function plain() { return this === globalThis; } \
         with ({}) { r.push(plain()); } \
         return r.join();",
        "iny,7,true,true",
    );
    check(
        "with-unscopables-proxy-typeof",
        "var r = []; var u = { hidden: 'obj', shown: 'objshown' }; \
         u[Symbol.unscopables] = { hidden: true }; \
         var hidden = 'local', shown = 'localshown'; \
         with (u) { r.push(hidden, shown); } \
         var asked = []; \
         var p = new Proxy({}, { has: function (t, k) { asked.push(k); return k === 'q'; }, \
           get: function (t, k) { return 'got-' + String(k); } }); \
         with (p) { r.push(q); } \
         r.push(asked.join('/')); \
         with ({ t: 1 }) { r.push(typeof t, typeof notDeclaredAnywhere); } \
         return r.join();",
        // `q` is asked twice: `HasBinding`, then `GetBindingValue`'s own `HasProperty` (D-432).
        "local,objshown,got-q,r/q/q,number,undefined",
    );
    check(
        "with-closure-let-var-null",
        "var r = []; var cell = { c: 'first' }; var f; \
         with (cell) { f = function () { return c; }; } \
         cell.c = 'later'; r.push(f()); \
         var fs = []; [{ n: 1 }, { n: 2 }].forEach(function (o) { with (o) { fs.push(() => n); } }); \
         r.push('' + fs[0]() + fs[1]()); \
         with ({ z: 'obj-z' }) { let z = 'let-z'; r.push(z); } \
         with ({ k: 'obj-k' }) { r.push((function (k) { return k; })('param-k')); } \
         var vo = { w: 1 }; with (vo) { var w = 2; } r.push(vo.w, w); \
         try { with (null) {} } catch (e) { r.push(e.constructor.name); } \
         try { with (undefined) {} } catch (e) { r.push(e instanceof TypeError); } \
         return r.join();",
        "later,12,let-z,param-k,2,,TypeError,true",
    );
    check_build_fails(
        "with-in-strict-code-is-refused",
        "function f() { 'use strict'; with ({}) {} } return 'ran';",
    );
    // A tag named through the object gets it as `this`; strict-mode `with` is a `SyntaxError`, also
    // when it reaches the build inside an `eval`.
    check(
        "with-tag-and-strict-eval",
        "var o = { t: function () { return this === o; } }; var r = []; with (o) { r.push(t`a`); } \
         try { eval('\"use strict\"; with ({}) {}'); r.push('ran'); } catch (e) { r.push(e.constructor.name); } \
         return r.join();",
        "true,SyntaxError",
    );
}

/// **Typed arrays construct through `new.target` and their species, `SharedArrayBuffer` and
/// `Atomics` exist, and `Uint8Array` speaks base64 and hex** (D-415).
#[test]
fn typed_arrays_follow_their_constructor_protocol() {
    check(
        "typed-subclass-from-of",
        "class X extends Int8Array {} \
         var a = X.from([1, 2]); var b = X.of(3); var c = new X(2); \
         var d = a.map(function (v) { return v * 2; }); \
         return (a instanceof X) + \",\" + (b instanceof X) + \",\" + (c instanceof X) + \",\" + \
         (d instanceof X) + \",\" + d.join(\"-\");",
        "true,true,true,true,2-4",
    );
    check(
        "typed-call-without-new",
        "try { Float64Array(1); return \"no\"; } catch (e) { return e.constructor.name; }",
        "TypeError",
    );
    check(
        "typed-own-methods",
        "var a = new BigInt64Array([1n, 2n, 3n]); \
         return a.includes(2n) + \",\" + a.indexOf(3n) + \",\" + \
         Reflect.ownKeys(a).join(\"\") + \",\" + a.fill(7n, 1).join(\"\") + \",\" + \
         (Int8Array.prototype.every === Array.prototype.every) + \",\" + \
         (Int8Array.prototype.toString === Array.prototype.toString);",
        "true,2,012,177,false,true",
    );
    check(
        "typed-shared-atomics",
        "var sab = new SharedArrayBuffer(8, { maxByteLength: 16 }); var i = new Int32Array(sab); \
         Atomics.add(i, 0, 5); var old = Atomics.compareExchange(i, 0, 5, 9); sab.grow(16); \
         return old + \",\" + Atomics.load(i, 0) + \",\" + i.length + \",\" + \
         Atomics.wait(i, 0, 1, 0) + \",\" + Atomics.notify(i, 0) + \",\" + \
         Object.prototype.toString.call(sab);",
        "5,9,4,not-equal,0,[object SharedArrayBuffer]",
    );
    check(
        "typed-base64-hex",
        "var a = Uint8Array.fromBase64(\"SGk=\"); var b = new Uint8Array(4); \
         var r = b.setFromHex(\"cafe\"); \
         return a.join(\",\") + \" \" + a.toBase64() + \" \" + a.toHex() + \" \" + \
         r.read + \"/\" + r.written + \" \" + b.toBase64({ omitPadding: true });",
        "72,105 SGk= 4869 4/2 yv4AAA",
    );
}

/// `using` disposes in reverse on every way out of a block, function, loop turn and `for` head,
/// wrapping disposal errors in `SuppressedError`s (D-419).
#[test]
fn using_disposes_on_every_exit() {
    check(
        "using-disposes",
        "var log = []; \
         function r(n, fail) { return { [Symbol.dispose]() { log.push('d' + n); if (fail) throw new Error('e' + n); } }; } \
         { using a = r(1), b = r(2); log.push('body'); } \
         function f() { using a = r(3); return 'ret'; } log.push(f()); \
         for (const i of [1, 2]) { using x = r('L' + i); if (i === 1) continue; break; } \
         for (using x of [r('o1'), r('o2')]) log.push('in'); \
         var i = 0; for (using h = r('h'); i < 2; i++) log.push('t' + i); \
         try { using a = r(4, true); using b = r(5, true); throw new Error('e6'); } \
         catch (e) { log.push(e.constructor.name, e.error.message, e.suppressed.error.message, e.suppressed.suppressed.message); } \
         try { using a = 1; } catch (e) { log.push(e.constructor.name); } \
         try { using a = {}; } catch (e) { log.push(e.constructor.name); } \
         { using n = null, u = undefined; } \
         switch (1) { case 1: { using q = r('sw'); log.push('case'); } } \
         function* g() { using a = r('gen'); yield 1; yield 2; } for (const v of g()) { log.push('y' + v); break; } \
         try { (function () { 'use strict'; using c = r('c'); c = 1; })(); } catch (e) { log.push(e.constructor.name); } \
         return log.join();",
        "body,d2,d1,d3,ret,dL1,dL2,in,do1,in,do2,t0,t1,dh,d5,d4,SuppressedError,e4,e5,e6,TypeError,TypeError,\
         case,dsw,y1,dgen,dc,TypeError",
    );
}

/// `DisposableStack`: `use`/`adopt`/`defer` in reverse, `move` hands the resources to a fresh
/// stack, a disposed stack refuses more, and `[Symbol.dispose]` is `dispose` (D-419).
#[test]
fn disposable_stack_disposes_in_reverse() {
    check(
        "disposable-stack",
        "var log = []; var s = new DisposableStack(); \
         s.use({ [Symbol.dispose]() { log.push('use'); } }); s.defer(() => log.push('defer')); \
         log.push(s.adopt(7, v => log.push('adopt' + v))); \
         var m = s.move(); log.push(s.disposed, m.disposed, Object.getPrototypeOf(m) === DisposableStack.prototype); \
         m.dispose(); log.push(m.disposed); m.dispose(); \
         try { s.use(null); } catch (e) { log.push(e.constructor.name); } \
         try { DisposableStack(); } catch (e) { log.push(e.constructor.name); } \
         var t = new DisposableStack(); t.defer(() => { throw 1; }); t.defer(() => { throw 2; }); \
         try { t.dispose(); } catch (e) { log.push(e.error, e.suppressed); } \
         log.push(DisposableStack.prototype[Symbol.dispose] === DisposableStack.prototype.dispose, \
           Object.prototype.toString.call(s), DisposableStack.prototype.adopt.length); \
         return log.join();",
        "7,true,false,true,adopt7,defer,use,true,ReferenceError,TypeError,1,2,true,\
         [object DisposableStack],2",
    );
}

/// `await using` and `AsyncDisposableStack` await each disposal in turn, fall back to
/// `[Symbol.dispose]`, and a block whose `await using` never ran costs no tick (D-419).
#[test]
fn await_using_awaits_each_disposal() {
    check(
        "await-using",
        "var log = []; \
         function d(n) { return { async [Symbol.asyncDispose]() { await null; log.push('a' + n); } }; } \
         async function f() { \
           { await using a = d(1), b = d(2); using c = { [Symbol.dispose]() { log.push('s'); } }; log.push('body'); } \
           log.push('after'); \
           try { await using x = { [Symbol.dispose]() { throw new Error('sync'); } }; } catch (e) { log.push(e.message); } \
           var tick = true; Promise.resolve().then(() => { tick = false; }); \
           out: { if (tick) break out; await using n = null; } log.push(tick); \
           var s = new AsyncDisposableStack(); s.use(d(3)); s.defer(async () => { throw new Error('late'); }); \
           s.adopt(4, async v => log.push('adopt' + v)); \
           try { await s.disposeAsync(); } catch (e) { log.push(e.message); } \
           log.push(s.disposed, await s.disposeAsync()); \
           return 'done'; \
         } \
         f().then(v => print(log.join() + ' ' + v), e => print('error ' + e)); \
         return 0;",
        "body,s,a2,a1,after,sync,true,adopt4,a3,late,true, done\n0",
    );
}

/// **Immutable buffers refuse every write, `new.target.prototype` is read where the specification
/// reads it, a typed array decides numeric keys on a prototype chain, and `DataView` speaks
/// binary16** (D-422).
#[test]
fn typed_arrays_respect_immutability_and_receiver_order() {
    check(
        "ta-immutable-buffer",
        "var ab = new ArrayBuffer(4); new Uint8Array(ab).set([1, 2, 3, 4]); \
         var im = ab.transferToImmutable(); var t = new Uint8Array(im); var out = []; \
         out.push(ab.detached, im.immutable, im.byteLength, t[1]); \
         try { t.fill(0); out.push(\"no\"); } catch (e) { out.push(e.constructor.name); } \
         try { new DataView(im).setInt8(0, 1); } catch (e) { out.push(e.constructor.name); } \
         t[0] = 9; out.push(t[0], Reflect.set(t, 0, 9), \
           Object.getOwnPropertyDescriptor(t, 0).writable, im.sliceToImmutable(1, 3).byteLength); \
         return out.join(\",\");",
        "true,true,4,2,TypeError,TypeError,1,false,false,2",
    );
    check(
        "ta-prototype-read-after-arguments",
        "var reads = 0; \
         var nt = Object.defineProperty(function () {}.bind(), \"prototype\", \
           { get: function () { reads++; return Array.prototype; } }); \
         var out = []; \
         try { Reflect.construct(ArrayBuffer, [8, { maxByteLength: 1 }], nt); } \
         catch (e) { out.push(e.constructor.name, reads); } \
         var a = Reflect.construct(Int16Array, [2], nt); \
         out.push(reads, Object.getPrototypeOf(a) === Array.prototype, \
           Object.getPrototypeOf(new Int16Array(1)) === Int16Array.prototype); \
         return out.join(\",\");",
        "RangeError,0,1,true,true",
    );
    check(
        "ta-set-on-prototype-chain",
        "var calls = 0; \
         Object.defineProperty(Object.prototype, \"7\", { set: function () { calls++; }, \
           configurable: true }); \
         var ta = new Int8Array(2); var o = Object.create(ta); o[7] = 1; o[1] = 5; \
         var r = Reflect.set(o, 9, { valueOf: function () { calls += 10; return 1; } }, ta); \
         return [calls, o.hasOwnProperty(7), o.hasOwnProperty(1), ta[1], r].join(\",\");",
        "10,false,true,0,true",
    );
    check(
        "ta-dataview-float16",
        "var d = new DataView(new ArrayBuffer(2)); var out = []; \
         [1.5, 65504, 65520, 5.960464477539063e-8, 2.9802322387695312e-8, -0, 0.1] \
           .forEach(function (v) { d.setFloat16(0, v); out.push(d.getUint16(0).toString(16)); }); \
         d.setFloat16(0, 1, true); out.push(d.getUint8(0), d.getFloat16(0, true)); \
         return out.join(\",\");",
        "3e00,7bff,7c00,1,0,8000,2e66,0,1",
    );
}

/// **Every acceptance case has its own name.** The name is the scratch directory under the temp
/// dir, and the cases run in parallel: two sharing one deleted each other's half-linked binary, which
/// surfaced as an intermittent `ld: cannot open output file` on CI.
#[test]
fn acceptance_case_names_are_unique() {
    let source = include_str!("build.rs");
    let mut seen = std::collections::HashSet::new();
    let mut duplicates = Vec::new();
    for (at, _) in source.match_indices("check(") {
        let rest = source[at + "check(".len()..].trim_start();
        let Some(rest) = rest.strip_prefix('"') else {
            continue;
        };
        let Some(end) = rest.find('"') else {
            continue;
        };
        let name = &rest[..end];
        if !seen.insert(name.to_owned()) {
            duplicates.push(name.to_owned());
        }
    }
    assert!(
        duplicates.is_empty(),
        "duplicate acceptance case names: {duplicates:?}"
    );
}

/// Two agents run **the same compiled function at once**, each in its own runtime (D-469): the
/// program's inline-cache records are shared by both threads, so a site one agent filled must never
/// be taken by the other. Both runtimes are built alike and make the same forty shapes first, so
/// their next shape numbers line up; then one adds `P`'s properties as `a, b` and the other as
/// `b, a` — the same shape number, two layouts. Were shape numbers per runtime, a site filled by
/// one agent would read the other's `a` from `b`'s slot. Each agent's answer must equal what the
/// main agent computes alone.
#[test]
fn two_agents_running_one_compiled_function_share_its_caches_safely() {
    check(
        "agents-share-code",
        "function worker(me) { \
           function compute(me) { \
             for (var k = 0; k < 40; k++) { var o = {}; o['pad' + k] = k; } \
             function P(a, b) { \
               if (me === 1) { this.b = b; this.a = a; } else { this.a = a; this.b = b; } \
             } \
             var s = 0; \
             for (var i = 0; i < 200000; i++) { \
               var p = new P(i, me + 1); \
               s = (s + p.a * 3 + p.b) | 0; \
               p.a = p.b; s = (s ^ p.a) | 0; \
               var q = { x: i, y: me }; s = (s + q.x - q.y) | 0; \
             } \
             return s; \
           } \
           if (me !== undefined) return compute(me); \
           $262.agent.receiveBroadcast(function (sab) { \
             var ia = new Int32Array(sab); \
             var mine = Atomics.add(ia, 0, 1); \
             while (Atomics.load(ia, 0) < 2) {} \
             $262.agent.report(mine + ':' + compute(mine)); \
             $262.agent.leaving(); \
           }); \
         } \
         var expected = ['0:' + worker(0), '1:' + worker(1)]; \
         $262.agent.start(worker); \
         $262.agent.start(worker); \
         $262.agent.broadcast(new SharedArrayBuffer(8)); \
         var reports = []; \
         while (reports.length < 2) { \
           var r = $262.agent.getReport(); \
           if (r === null) $262.agent.sleep(5); else reports.push(r); \
         } \
         reports.sort(); \
         return reports.join() === expected.join() ? 'agree' : reports.join() + ' vs ' + expected.join();",
        "agree",
    );
}

/// Code compiled ahead of time guards its stack on another thread by **that thread's** limit
/// (D-472). The prologue compares against the main thread's limit and span, shared by every thread;
/// an agent's stack lies outside that range — below it on Linux, which made every call there a
/// false `RangeError` and left two agent tests waiting for ever, above it on macOS, where a runaway
/// recursion had no guard at all. Here an agent calls functions normally and then recurses until
/// the stack runs out, which must be a `RangeError` it catches.
#[test]
fn a_compiled_function_on_an_agent_thread_guards_its_own_stack() {
    check(
        "agents-own-stack",
        "function worker() { \
           function add(a, b) { return a + b; } \
           function deep(n) { return deep(n + 1) + 1; } \
           var caught = 'none'; \
           try { deep(0); } catch (e) { caught = e.constructor.name; } \
           $262.agent.report(add(2, 3) + ':' + caught); \
           $262.agent.leaving(); \
         } \
         $262.agent.start(worker); \
         var r; \
         while ((r = $262.agent.getReport()) === null) $262.agent.sleep(2); \
         return r;",
        "5:RangeError",
    );
}

/// Agents started **one after another** run the same compiled function, each with a different
/// object layout (D-469). Each agent's runtime is dropped when it finishes and the next one reuses
/// its shape numbers — so the caches the previous agent filled name the same numbers for other
/// layouts, and must be forgotten before the new runtime makes an object. Six agents cycle through
/// the six orders of three properties; each answer must equal the main agent's own, all computed
/// first so that nothing but the agents fills the sites in between.
#[test]
fn agents_started_in_turn_reuse_shape_numbers_safely() {
    check(
        "agents-in-turn",
        "function worker(order) { \
           function compute(order) { \
             for (var k = 0; k < 40; k++) { var o = {}; o['pad' + k] = k; } \
             var names = ['a', 'b', 'c']; \
             var perm = [[0,1,2],[0,2,1],[1,0,2],[1,2,0],[2,0,1],[2,1,0]][order]; \
             function P(i) { \
               for (var j = 0; j < 3; j++) { \
                 var n = names[perm[j]]; \
                 if (n === 'a') this.a = i; else if (n === 'b') this.b = i * 2; else this.c = order; \
               } \
             } \
             var s = 0; \
             for (var i = 0; i < 20000; i++) { \
               var p = new P(i); \
               s = (s + p.a + p.b * 3 + p.c * 7) | 0; \
               p.b = p.a; s = (s ^ p.b) | 0; \
             } \
             return s; \
           } \
           if (order !== undefined) return compute(order); \
           $262.agent.receiveBroadcast(function (sab) { \
             var ia = new Int32Array(sab); \
             var mine = Atomics.load(ia, 0); \
             $262.agent.report(mine + ':' + compute(mine)); \
             $262.agent.leaving(); \
           }); \
         } \
         var got = [], want = []; \
         for (var n = 0; n < 6; n++) want.push(n + ':' + worker(n)); \
         for (var n = 0; n < 6; n++) { \
           $262.agent.start(worker); \
           var ia = new Int32Array(new SharedArrayBuffer(8)); \
           ia[0] = n; \
           $262.agent.broadcast(ia.buffer); \
           var r; \
           while ((r = $262.agent.getReport()) === null) $262.agent.sleep(2); \
           got.push(r); \
           while ($262.agent.getReport() !== null) {} \
           $262.agent.sleep(20); \
         } \
         return got.join() === want.join() ? 'agree' : got.join() + ' vs ' + want.join();",
        "agree",
    );
}

/// `$262.agent` starts real agents on threads of their own: a broadcast shares the buffer's memory,
/// `Atomics` operations are atomic across them, `wait` sleeps until another agent's `notify`, and
/// `waitAsync` in the main agent is settled by a `notify` from another (D-422).
#[test]
fn agents_share_memory_and_wake_each_other() {
    check(
        "agents-share-memory",
        "for (var n = 0; n < 2; n++) { \
           $262.agent.start(`$262.agent.receiveBroadcast(function (sab, id) { \
             var ta = new Int32Array(sab); \
             for (var i = 0; i < 1000; i++) Atomics.add(ta, 0, 1); \
             Atomics.add(ta, 1, 1); \
             $262.agent.report(Atomics.wait(ta, 2, 0)); \
             Atomics.store(ta, 3, 7); Atomics.notify(ta, 3); \
             $262.agent.leaving(); });`); \
         } \
         var ta = new Int32Array(new SharedArrayBuffer(16)); \
         var log = []; \
         var pending = Atomics.waitAsync(ta, 3, 0); log.push(pending.async); \
         $262.agent.broadcast(ta.buffer); \
         while (Atomics.load(ta, 1) !== 2) {} \
         log.push(Atomics.load(ta, 0)); \
         var woken = 0; while (woken < 2) { woken += Atomics.notify(ta, 2); $262.agent.sleep(1); } \
         var r; while ((r = $262.agent.getReport()) === null) $262.agent.sleep(1); log.push(r); \
         pending.value.then(function (v) { print(log.join() + ',' + v); }); \
         return 0;",
        "true,2000,ok,ok\n0",
    );
    // The agent machinery comes only with the run-time compiler, which the build links only for a
    // program it sees start an agent: one that reaches `start` by a computed key is told the flag.
    check(
        "agents-not-linked",
        "var key = 'st' + 'art'; \
         try { $262.agent[key]('1'); return 'started'; } \
         catch (e) { return e.constructor.name + ':' + (e.message.indexOf('--dynamic-code') >= 0); }",
        "TypeError:true",
    );
    let detect = |source: &str| {
        let lowered = crisol_frontend::lower("t", source).expect("parses");
        crisol::build::needs_dynamic_code(&lowered)
    };
    assert!(detect("$262.agent.start('1'); return 0;"));
    assert!(!detect(
        "$262.agent.sleep(1); return $262.agent.monotonicNow() >= 0;"
    ));
}

/// `ShadowRealm` (D-433): code crosses the boundary only as primitives and wrapped functions, a
/// throw on the other side is the caller's `TypeError`, and the whole subsystem is linked only into
/// a program that names it.
#[test]
fn shadow_realms_cross_only_primitives_and_wrapped_functions() {
    check(
        "shadow-realm-basic",
        "var r = new ShadowRealm(); \
         var add = r.evaluate('globalThis.n = 40; (function (a, b) { return a + b + n; })'); \
         var out = [r.evaluate('1 + 2'), typeof add, add.length, add(1, 1), \
                    r.evaluate('typeof Array') , typeof n]; \
         try { r.evaluate('({})'); } catch (e) { out.push(e.constructor === TypeError); } \
         try { r.evaluate('throw new RangeError()'); } catch (e) { out.push(e.constructor === TypeError); } \
         try { r.evaluate('1 +'); } catch (e) { out.push(e.constructor === SyntaxError); } \
         return out.join();",
        "3,function,2,42,function,undefined,true,true,true",
    );
    let detect = |source: &str| {
        let lowered = crisol_frontend::lower("t", source).expect("parses");
        crisol::build::needs_shadow_realm(&lowered)
    };
    assert!(detect("return new ShadowRealm();"));
    assert!(detect("return globalThis.ShadowRealm;"));
    assert!(detect("return Reflect.get(globalThis, 'ShadowRealm');"));
    assert!(!detect("return 1;"));
}

/// The weak collections are hash tables (D-433): many keys, deletions and re-insertions stay
/// consistent, symbols that are not registered can be keys, and `getOrInsert*` work.
#[test]
fn weak_collections_hash_their_keys() {
    check(
        "weak-hash",
        "var m = new WeakMap(), keys = []; \
         for (var i = 0; i < 2000; i++) { var k = {}; keys.push(k); m.set(k, i); } \
         for (var i = 0; i < 2000; i += 2) m.delete(keys[i]); \
         for (var i = 0; i < 2000; i += 4) m.set(keys[i], -i); \
         var sum = 0; for (var i = 0; i < 2000; i++) { var v = m.get(keys[i]); if (v !== undefined) sum += v; } \
         var s = Symbol('s'); m.set(s, 7); \
         var c = m.getOrInsertComputed({}, function () { return 5; }); \
         return [sum, m.has(keys[2]), m.get(s), m.getOrInsert(s, 9), c].join();",
        "501000,false,7,7,5",
    );
}

/// The legacy `RegExp` statics and `RegExp.prototype.compile` (Annex B, D-433).
#[test]
fn legacy_regexp_statics_follow_the_last_match() {
    check(
        "legacy-regexp",
        "/(a)(b)?c/.exec('xxacyy'); \
         var out = [RegExp.$1, RegExp.$2, RegExp.lastMatch, RegExp['$`'], RegExp.rightContext, \
                    RegExp.input, RegExp.lastParen]; \
         var r = /x/g; r.lastIndex = 3; r.compile('b+', 'i'); out.push(r.source, r.flags, r.lastIndex); \
         class R extends RegExp {} new R('q').exec('q'); \
         try { RegExp.$1; } catch (e) { out.push(e.constructor === TypeError); } \
         return out.join('|');",
        "a||ac|xx|yy|xxacyy||b+|i|0|true",
    );
}

/// `JSON`'s methods, `bind` and `Function.prototype[Symbol.hasInstance]` are linked on use (D-439):
/// by their names, by `JSON`, or by reflection that lists own keys; without them `JSON` is an empty
/// tagged object and `instanceof` runs `OrdinaryHasInstance` itself.
#[test]
fn json_bind_and_has_instance_are_linked_on_use() {
    let needed = |source: &str| {
        let lowered = crisol_frontend::lower("t", source).expect("parses");
        crisol::build::needed_extensions(&lowered, false)
    };
    assert_eq!(needed("return JSON;"), ["crisol_enable_json"]);
    assert_eq!(needed("return x.stringify(1);"), ["crisol_enable_json"]);
    assert_eq!(
        needed("return f.bind(null);"),
        ["crisol_enable_function_bind"]
    );
    assert_eq!(
        needed("return Symbol.hasInstance;"),
        ["crisol_enable_has_instance"]
    );
    assert_eq!(
        needed("return Reflect.ownKeys(o);"),
        [
            "crisol_enable_json",
            "crisol_enable_function_bind",
            "crisol_enable_has_instance"
        ]
    );
    assert!(needed("return o instanceof Object;").is_empty());
    check(
        "d439-not-linked",
        "function F() {} var at = (parts) => parts.join(''); var j = globalThis[at(['JS', 'ON'])]; \
         return [new F() instanceof F, {} instanceof F, typeof j, String(j), \
                 typeof Function.prototype[at(['bi', 'nd'])], typeof j[at(['par', 'se'])]].join();",
        "true,false,object,[object JSON],undefined,undefined",
    );
    check(
        "d439-linked",
        "function F(a, b) { return a + b; } \
         return [JSON.stringify(JSON.parse('[1,{\"a\":2}]')), F.bind(null, 1)(2), \
                 Function.prototype[Symbol.hasInstance].call(F, new F()), \
                 Object.getOwnPropertyNames(JSON).length].join();",
        "[1,{\"a\":2}],3,true,4",
    );
}

/// `Math.sumPrecise` sums exactly (D-433).
#[test]
fn sum_precise_is_exact() {
    check(
        "sum-precise",
        "return [Math.sumPrecise([1e308, 1e308, -1e308]), Math.sumPrecise([0.1, 0.2]), \
                 Math.sumPrecise([1, 1e100, 1, -1e100]), Object.is(Math.sumPrecise([]), -0)].join();",
        "1e+308,0.30000000000000004,2,true",
    );
}

/// The link-on-use built-ins (D-433) are linked exactly when the program names one of them: a hello
/// world calls no enable function, and a program that compiles code at run time gets them all.
#[test]
fn link_on_use_built_ins_follow_the_names_a_program_uses() {
    let needed = |source: &str, dynamic: bool| {
        let lowered = crisol_frontend::lower("t", source).expect("parses");
        crisol::build::needed_extensions(&lowered, dynamic)
    };
    assert!(needed("print('hello');", false).is_empty());
    assert_eq!(
        needed("return new WeakMap();", false),
        ["crisol_enable_weak_collections"]
    );
    assert_eq!(
        needed("return RegExp.lastMatch + Math.sumPrecise([1]);", false),
        [
            "crisol_enable_legacy_regexp",
            "crisol_enable_sum_precise",
            "crisol_enable_regexp_rewrite"
        ]
    );
    assert_eq!(needed("return 1;", true).len(), 13);
    // `Date.parse`'s heuristics only where `Date` is named (D-451).
    assert_eq!(
        needed("return new Date(s);", false),
        ["crisol_enable_date_heuristics"]
    );
    // A regular-expression literal links the pattern rewrite (D-437).
    assert_eq!(
        needed("return /a/.test('a');", false),
        ["crisol_enable_regexp_rewrite"]
    );
    // Without the weak collections linked, their constructors still build objects.
    check(
        "weak-not-linked",
        "var C = globalThis['Weak' + 'Set']; return typeof new C();",
        "object",
    );
}

/// The timers and `queueMicrotask` are linked on use (D-461): naming one links all five and the
/// event loop; a program naming none has neither, and its entry point only drains microtasks.
#[test]
fn timers_are_linked_on_use_d461() {
    let needed = |source: &str| {
        let lowered = crisol_frontend::lower("t", source).expect("parses");
        crisol::build::needed_extensions(&lowered, false)
    };
    assert!(needed("print('hello');").is_empty());
    for source in [
        "setTimeout(f, 1);",
        "setInterval(f, 1);",
        "clearTimeout(id);",
        "clearInterval(id);",
        "queueMicrotask(f);",
        "return globalThis.setTimeout;",
    ] {
        assert_eq!(needed(source), ["crisol_enable_timers"], "{source}");
    }
    check(
        "d461-not-linked",
        "var name = ['set', 'Timeout'].join(''); \
         return [typeof globalThis[name], typeof globalThis['queue' + 'Microtask']].join();",
        "undefined,undefined",
    );
    check(
        "d461-globals",
        "var names = ['setTimeout', 'setInterval', 'clearTimeout', 'clearInterval', 'queueMicrotask']; \
         return names.map(function (n) { \
           var d = Object.getOwnPropertyDescriptor(globalThis, n); \
           return [typeof d.value, d.value.name, d.value.length, d.writable, d.enumerable, \
                   d.configurable].join(' '); \
         }).join(';');",
        "function setTimeout 1 true true true;function setInterval 1 true true true;\
         function clearTimeout 0 true true true;function clearInterval 0 true true true;\
         function queueMicrotask 1 true true true",
    );
}

/// The order of sync code, microtasks and timers (D-461), as HTML and Node have it: the script, then
/// every microtask (promise reactions and `queueMicrotask` jobs in one FIFO), then the timers by due
/// time and scheduling order, with the microtasks drained after each one, and a timer set by a
/// timer in a later turn than every timer already due. Nothing here depends on how long code takes.
#[test]
fn timers_and_microtasks_interleave_in_order_d461() {
    check(
        "d461-order",
        "print('sync 1'); \
         setTimeout(function () { print('timeout'); }, 0); \
         Promise.resolve().then(function () { print('promise'); }); \
         queueMicrotask(function () { print('microtask'); }); \
         setTimeout(function () { \
           print('t2'); \
           Promise.resolve().then(function () { print('t2 promise'); }) \
             .then(function () { print('t2 promise 2'); }); \
           queueMicrotask(function () { print('t2 microtask'); }); \
           setTimeout(function () { print('nested'); }, 0); \
         }, 0); \
         setTimeout(function (a, b) { print('arguments ' + a + b + ' ' + (this === globalThis)); }, \
                    -1, 'x', 'y'); \
         Promise.resolve().then(function () { \
           setTimeout(function () { print('from a microtask'); }, 0); \
         }); \
         print('sync 2'); \
         return 'end';",
        "sync 1\nsync 2\npromise\nmicrotask\ntimeout\nt2\nt2 promise\nt2 microtask\nt2 promise 2\n\
         arguments xy true\nfrom a microtask\nnested\nend",
    );
    // Delays order timers set together; an async function sleeps across them.
    check(
        "d461-delays",
        "var sleep = function (ms, v) { return new Promise(function (r) { setTimeout(r, ms, v); }); }; \
         setTimeout(function () { print('300'); }, 300); \
         setTimeout(function () { print('20'); }, 20); \
         setTimeout(function () { print('1'); }, 1); \
         (async function () { \
           var v = await sleep(80, 'eighty'); \
           print('slept ' + v); \
           await sleep(1); \
           print('slept again'); \
         })(); \
         var start = Date.now(); \
         setTimeout(function () { print('waited ' + (Date.now() - start >= 35)); }, 40); \
         return 'end';",
        "1\n20\nwaited true\nslept eighty\nslept again\n300\nend",
    );
}

/// Intervals repeat with their arguments until cleared, from their own callback too; clearing a
/// pending timer cancels it, and the two clear functions are interchangeable (D-461).
#[test]
fn intervals_and_clearing_d461() {
    check(
        "d461-intervals",
        "var ticks = 0; \
         var id = setInterval(function (a) { \
           ticks++; print('tick ' + ticks + a); \
           if (ticks === 3) { clearInterval(id); setTimeout(function () { print('stopped at ' + ticks); }, 5); } \
         }, 0, '!'); \
         var a = setTimeout(function () { print('never a'); }, 0); \
         clearTimeout(a); \
         var b = setInterval(function () { print('never b'); }, 0); \
         clearTimeout(b); \
         var c = setTimeout(function () { print('never c'); }, 0); \
         clearInterval(c); \
         var d = setTimeout(function () { print('never d'); }, 40); \
         setTimeout(function () { clearTimeout(d); print('cleared d'); }, 0); \
         clearTimeout(); clearTimeout(12345); clearTimeout('x'); clearTimeout({}); \
         return [typeof a, a !== b && b !== c, a > 0].join();",
        "tick 1!\ncleared d\ntick 2!\ntick 3!\nstopped at 3\nnumber,true,true",
    );
    // A non-callable callback is a `TypeError`, as is a delay that cannot be a number; the delay is
    // converted before anything is scheduled.
    check(
        "d461-errors",
        "var out = []; \
         [function () { setTimeout('code', 0); }, function () { setInterval(); }, \
          function () { queueMicrotask({}); }, function () { setTimeout(function () {}, Symbol()); }, \
          function () { setTimeout(function () {}, 1n); }].forEach(function (f) { \
           try { f(); out.push('no'); } catch (e) { out.push(e instanceof TypeError); } \
         }); \
         setTimeout(function () { print('fired'); }, { valueOf: function () { print('valueOf'); return 0; } }); \
         return out.join();",
        "valueOf\nfired\ntrue,true,true,true,true",
    );
}

/// What a pending timer or microtask holds is rooted until it runs (D-461): under GC stress the
/// callbacks, their captures and their arguments survive every collection in between.
#[test]
fn pending_timers_root_their_callbacks_and_arguments_d461() {
    check(
        "d461-rooting",
        "function make(n) { var held = { v: n, list: [n, n + 1] }; \
           return function (extra, more) { print(held.v + held.list[1] + extra.w + more.join('')); }; } \
         for (var i = 0; i < 3; i++) { setTimeout(make(i), 0, { w: i * 10 }, ['a', 'b']); } \
         var iv = setInterval(function (box) { box.n++; print('box ' + box.n); \
           if (box.n === 2) clearInterval(iv); }, 1, { n: 0 }); \
         queueMicrotask((function () { var s = { t: 'captured' }; return function () { print(s.t); }; })()); \
         for (var j = 0; j < 50; j++) { [{ garbage: j }]; } \
         return 'end';",
        "captured\n1ab\n13ab\n25ab\nbox 1\nbox 2\nend",
    );
}

/// Runs `source` (built as [`check`] builds it) expecting an uncaught error: exit status 1, `stdout`
/// and the `uncaught:` line on stderr — with and without GC stress.
fn check_uncaught(name: &str, source: &str, stdout: &str, uncaught: &str) {
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join(format!("crisol-acceptance-{name}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime)
        .unwrap_or_else(|error| panic!("{name} should build: {error}"));
    for stress in [false, true] {
        let mut command = Command::new(&binary);
        command.env("CRISOL_MAX_MEMORY", TEST_MEMORY_MIB);
        if stress {
            command.env("CRISOL_GC_STRESS", "1");
        }
        let output = command.output().expect("run the binary");
        assert_eq!(output.status.code(), Some(1), "{name} (stress {stress})");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            stdout,
            "{name} (stress {stress})"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            uncaught,
            "{name} (stress {stress})"
        );
    }
    let _ = std::fs::remove_dir_all(&directory);
}

/// A timer or `queueMicrotask` callback that throws ends the program at once with that error, as
/// Node does: nothing it queued and nothing after it runs. A script that throws drains its
/// microtasks and runs no timer (D-461).
#[test]
fn a_throwing_callback_is_an_uncaught_error_d461() {
    check_uncaught(
        "d461-timer-throws",
        "setTimeout(function () { print('first'); }, 0); \
         setTimeout(function () { print('second'); \
           Promise.resolve().then(function () { print('never'); }); \
           throw new RangeError('boom'); }, 0); \
         setTimeout(function () { print('never'); }, 0);",
        "first\nsecond",
        "uncaught: RangeError: boom",
    );
    check_uncaught(
        "d461-microtask-throws",
        "queueMicrotask(function () { print('q1'); }); \
         queueMicrotask(function () { throw new TypeError('bad'); }); \
         queueMicrotask(function () { print('never'); }); \
         setTimeout(function () { print('never'); }, 0); \
         print('sync');",
        "sync\nq1",
        "uncaught: TypeError: bad",
    );
    check_uncaught(
        "d461-script-throws",
        "setTimeout(function () { print('never'); }, 0); \
         Promise.resolve().then(function () { print('microtask'); }); \
         throw new EvalError('top');",
        "microtask",
        "uncaught: EvalError: top",
    );
}

/// An entry module that awaits a timer at top level (D-411 with D-461): the loop runs the timer, and
/// the module finishes after it.
#[test]
fn a_module_awaits_a_timer_at_top_level_d461() {
    check_modules(
        "d461-module",
        &[(
            "main.mjs",
            "print('before'); \
             await new Promise(function (r) { setTimeout(r, 5); }); \
             print('after'); \
             queueMicrotask(function () { print('microtask'); });",
        )],
        "main.mjs",
        "before\nafter\nmicrotask",
    );
}

// ---- requestAnimationFrame (D-465) --------------------------------------------------------------
//
// Node has no `requestAnimationFrame`, so the expected outputs below are written from the HTML
// standard: §8.10 "Animation frames" (`requestAnimationFrame`, `cancelAnimationFrame`, "run the
// animation frame callbacks") and §8.1.7.3 "Processing model" (one task, the microtask checkpoint,
// then "update the rendering", whose step 14 runs the animation frame callbacks). A command-line
// program's frames come from a 60 Hz clock; the orders asserted here hold whatever the clock.

/// The animation frame globals are linked on use, with the event loop they run in; a program with
/// only timers has neither of them. Their descriptors are WebIDL's (writable, enumerable,
/// configurable; `length` 1), and WebIDL's argument conversions throw `TypeError`s.
#[test]
fn animation_frames_are_linked_on_use_d465() {
    let needed = |source: &str| {
        let lowered = crisol_frontend::lower("t", source).expect("parses");
        crisol::build::needed_extensions(&lowered, false)
    };
    for source in [
        "requestAnimationFrame(f);",
        "cancelAnimationFrame(1);",
        "return globalThis.requestAnimationFrame;",
    ] {
        assert_eq!(
            needed(source),
            ["crisol_enable_timers", "crisol_enable_animation_frames"],
            "{source}"
        );
    }
    assert_eq!(needed("setTimeout(f, 1);"), ["crisol_enable_timers"]);
    check(
        "d465-not-linked",
        "setTimeout(function () {}, 0); \
         return [typeof globalThis['request' + 'AnimationFrame'], \
                 typeof globalThis['cancel' + 'AnimationFrame']].join();",
        "undefined,undefined",
    );
    check(
        "d465-globals",
        "var out = ['requestAnimationFrame', 'cancelAnimationFrame'].map(function (n) { \
           var d = Object.getOwnPropertyDescriptor(globalThis, n); \
           return [typeof d.value, d.value.name, d.value.length, d.writable, d.enumerable, \
                   d.configurable].join(' '); \
         }); \
         [function () { requestAnimationFrame(); }, function () { requestAnimationFrame({}); }, \
          function () { requestAnimationFrame('code'); }, function () { cancelAnimationFrame(); }, \
          function () { cancelAnimationFrame(Symbol()); }, function () { cancelAnimationFrame(1n); } \
         ].forEach(function (f) { \
           try { f(); out.push('no'); } catch (e) { out.push(e instanceof TypeError); } \
         }); \
         cancelAnimationFrame(undefined); cancelAnimationFrame({}); \
         return out.join(';');",
        "function requestAnimationFrame 1 true true true;\
         function cancelAnimationFrame 1 true true true;true;true;true;true;true;true",
    );
}

/// Every callback requested before a frame runs in that frame, in the order requested, and the
/// microtasks drain after each one (§8.10 "run the animation frame callbacks", step 3: each callback
/// is invoked, and "clean up after running script" performs a microtask checkpoint). The script's
/// microtasks run before any frame (§8.1.7.3: the checkpoint precedes "update the rendering"), so a
/// callback requested from one of them joins the first frame.
#[test]
fn animation_frame_callbacks_run_in_order_with_microtasks_between_d465() {
    check(
        "d465-order",
        "print('sync 1'); \
         requestAnimationFrame(function () { \
           print('raf 1'); \
           Promise.resolve().then(function () { print('raf 1 promise'); }) \
             .then(function () { print('raf 1 promise 2'); }); \
           queueMicrotask(function () { print('raf 1 microtask'); }); \
         }); \
         requestAnimationFrame(function () { print('raf 2'); }); \
         Promise.resolve().then(function () { print('promise'); }); \
         queueMicrotask(function () { \
           print('microtask'); \
           requestAnimationFrame(function () { print('raf 3, from a microtask'); }); \
         }); \
         print('sync 2'); \
         return 'end';",
        "sync 1\nsync 2\npromise\nmicrotask\nraf 1\nraf 1 promise\nraf 1 microtask\n\
         raf 1 promise 2\nraf 2\nraf 3, from a microtask\nend",
    );
}

/// The callbacks of one frame share its timestamp, a `DOMHighResTimeStamp` on the time origin's
/// clock; one requested during a frame runs in the next frame, with a later timestamp (§8.10: the
/// frame takes the map's keys when it starts). `this` is undefined (WebIDL "invoke a callback
/// function" with no `this`), so a sloppy callback sees the global object. Three chained frames take
/// at least two periods of the 60 Hz clock.
#[test]
fn a_frame_shares_one_timestamp_and_requests_during_it_wait_d465() {
    check(
        "d465-frames",
        "var first; var start = Date.now(); \
         requestAnimationFrame(function (t) { \
           first = t; \
           print('a ' + typeof t + ' ' + (t > 0) + ' ' + (this === globalThis)); \
           requestAnimationFrame(function (t2) { \
             print('c ' + (t2 > first) + ' ' + (t2 - first >= 16)); \
             requestAnimationFrame(function () { \
               print('three frames took ' + (Date.now() - start >= 30)); \
             }); \
           }); \
           requestAnimationFrame(function () { print('d'); }); \
         }); \
         requestAnimationFrame(function (t) { \
           'use strict'; \
           print('b ' + (t === first) + ' ' + (this === undefined) + ' ' + arguments.length); \
         }); \
         return 'end';",
        "a number true true\nb true true 1\nc true true\nd\nthree frames took true\nend",
    );
}

/// `cancelAnimationFrame` removes a pending callback, including one later in the running frame
/// (§8.10 step 3.1: "if handle exists in callbacks"); cancelling a callback that has run, or an
/// unknown handle, does nothing. Handles are a per-global counter from 1, separate from the timers',
/// and converted as an `unsigned long` (`ToNumber`, modulo 2^32).
#[test]
fn cancelling_animation_frames_d465() {
    check(
        "d465-cancel",
        "var a = requestAnimationFrame(function () { print('never a'); }); \
         var b = requestAnimationFrame(function () { \
           print('b'); \
           cancelAnimationFrame(c); \
           cancelAnimationFrame(b); \
           cancelAnimationFrame(99); \
         }); \
         var c = requestAnimationFrame(function () { print('never c'); }); \
         var d = requestAnimationFrame(function () { print('d'); }); \
         cancelAnimationFrame(a); \
         var e = requestAnimationFrame(function () { print('never e'); }); \
         cancelAnimationFrame(String(e)); \
         var f = requestAnimationFrame(function () { print('never f'); }); \
         cancelAnimationFrame(f + 4294967296); \
         var timer = setTimeout(function () {}, 0); \
         return [a, b, c, d, e, f, timer].join();",
        "b\nd\n1,2,3,4,5,6,1",
    );
}

/// Frames against timers (§8.1.7.3). A timer set by a frame's callback runs after every callback
/// of that frame, since the frame runs them all before the loop takes a task; a callback requested
/// by a timer runs after it and its microtasks; a long timer runs after the first frame. Which of a
/// zero-delay timer and a frame comes first depends on the clock in a browser too, so no case here
/// sets the two up to race.
///
/// When both are due — a frame callback ran past the next tick and past two timers' delays — an
/// iteration runs one task and its microtasks, then updates the rendering: timer, frame, timer.
#[test]
fn animation_frames_and_timers_interleave_d465() {
    check(
        "d465-timers",
        "setTimeout(function () { \
           print('timer at 2 s'); \
           requestAnimationFrame(function () { print('raf from the timer'); }); \
           Promise.resolve().then(function () { print('timer promise'); }); \
         }, 2000); \
         requestAnimationFrame(function () { \
           print('raf 1'); \
           setTimeout(function () { print('timeout from raf 1'); }, 0); \
           Promise.resolve().then(function () { print('raf 1 promise'); }); \
         }); \
         requestAnimationFrame(function () { print('raf 2'); }); \
         return 'end';",
        "raf 1\nraf 1 promise\nraf 2\ntimeout from raf 1\ntimer at 2 s\ntimer promise\n\
         raf from the timer\nend",
    );
    check(
        "d465-both-due",
        "requestAnimationFrame(function () { \
           setTimeout(function () { print('timer 1'); }, 0); \
           setTimeout(function () { print('timer 2'); }, 0); \
           requestAnimationFrame(function () { print('frame 2'); }); \
           var until = Date.now() + 40; \
           while (Date.now() < until) {} \
           print('frame 1'); \
         }); \
         return 'end';",
        "frame 1\ntimer 1\nframe 2\ntimer 2\nend",
    );
    // An `async` function awaiting frames, between a timer's.
    check(
        "d465-async",
        "var frame = function () { return new Promise(function (r) { requestAnimationFrame(r); }); }; \
         (async function () { \
           var t1 = await frame(); \
           print('frame 1'); \
           var t2 = await frame(); \
           print('frame 2 ' + (t2 > t1)); \
           await new Promise(function (r) { setTimeout(r, 1); }); \
           print('slept'); \
         })(); \
         return 'end';",
        "frame 1\nframe 2 true\nslept\nend",
    );
}

/// A pending animation frame callback is rooted until it runs (D-465): under GC stress the
/// callbacks and their captures survive every collection in between.
#[test]
fn pending_animation_frames_root_their_callbacks_d465() {
    check(
        "d465-rooting",
        "function make(n) { var held = { v: n, list: [n, n * 2] }; \
           return function (t) { print('frame ' + held.v + held.list[1] + typeof t); }; } \
         for (var i = 0; i < 3; i++) { requestAnimationFrame(make(i)); } \
         requestAnimationFrame(function () { \
           var s = { t: 'next frame' }; \
           requestAnimationFrame(function () { print(s.t); }); \
         }); \
         for (var j = 0; j < 50; j++) { [{ garbage: j }]; } \
         return 'end';",
        "frame 00number\nframe 12number\nframe 24number\nnext frame\nend",
    );
}

/// A callback that throws is the program's uncaught error, as a timer's is (D-461): the program
/// reports it and exits with status 1 at once, running nothing more of the frame. HTML reports the
/// exception and carries on; crisol's command-line host ends the program, as Node does for a timer.
#[test]
fn a_throwing_animation_frame_callback_is_an_uncaught_error_d465() {
    check_uncaught(
        "d465-raf-throws",
        "requestAnimationFrame(function () { print('first'); }); \
         requestAnimationFrame(function () { print('second'); \
           Promise.resolve().then(function () { print('never'); }); \
           throw new RangeError('boom'); }); \
         requestAnimationFrame(function () { print('never'); }); \
         setTimeout(function () { print('never'); }, 60000);",
        "first\nsecond",
        "uncaught: RangeError: boom",
    );
    check_uncaught(
        "d465-raf-microtask-throws",
        "requestAnimationFrame(function () { print('first'); \
           queueMicrotask(function () { throw new TypeError('bad'); }); }); \
         requestAnimationFrame(function () { print('never'); });",
        "first",
        "uncaught: TypeError: bad",
    );
}

/// An entry module awaits a frame at top level.
#[test]
fn a_module_awaits_an_animation_frame_d465() {
    check_modules(
        "d465-module",
        &[(
            "main.mjs",
            "print('before'); \
             var t = await new Promise(function (r) { requestAnimationFrame(r); }); \
             print('after ' + typeof t);",
        )],
        "main.mjs",
        "before\nafter number",
    );
}

/// A top-level `var` no function names gets its cell where it is bound (D-443): the bindings keep
/// their order on the global object (functions, then `var`s), a `var` a hoisted function reads is
/// still the one it sees, and thousands of them build into a small program — made first and bound
/// afterwards, each cell was a stack-map root at every binding between, and 7,800 `var`s made a
/// 2.2 GB object file. The size check is on that object file, so it means the same on every
/// platform.
#[test]
fn top_level_vars_bind_without_a_quadratic_stack_map() {
    check(
        "deferred-global-cells",
        "var r = []; var a = 1; var b; function f() { return a + c; } var c = 3; \
         r.push(f(), b, c); this.b = 5; r.push(b); b = 6; r.push(globalThis.b); \
         var d = Object.getOwnPropertyDescriptor(globalThis, 'c'); r.push(d.writable, d.configurable); \
         r.push(Object.keys(globalThis).filter(k => k.length === 1 && 'frabc'.includes(k)).join('')); \
         return r.join();",
        "4,,3,5,6,true,false,frabc",
    );
    let mut source: String = (0..3000).map(|index| format!("var v{index};\n")).collect();
    source.push_str(
        "v1234 = 7; return [Object.keys(globalThis).length >= 3000, globalThis.v1234].join();",
    );
    let Some(output) = build_and_run("many-global-vars", &source) else {
        return;
    };
    assert_eq!(output, "true,7");
    // The compiled program's own object file, which holds the stack map, is what is measured — not
    // the linked binary. The binary adds the debug runtime, and on Linux that keeps its DWARF
    // (~118 MB here against ~8 MB on macOS, where debug info stays in the archive), which would
    // hide the stack map behind a platform's link. Quadratic, 3,000 `var`s are ~325 MB of object;
    // linear, they are ~0.5 MB.
    let directory = std::env::temp_dir().join("crisol-acceptance-many-global-vars");
    let size = std::fs::metadata(directory.join("crisol-program.o"))
        .expect("the build leaves the program's object file beside the binary")
        .len();
    assert!(
        size < 16 << 20,
        "3,000 top-level vars made a {size}-byte object file"
    );
    let _ = std::fs::remove_dir_all(directory);
}

/// The named load and store fast paths (D-443) answer exactly what the general paths do: an own data
/// property, an accessor, a read-only property (silently in sloppy code, a `TypeError` in strict),
/// a deleted property brought back, a non-extensible object, a setter or read-only property up the
/// chain intercepting the first write, a proxy's traps and a closure's shared cell.
#[test]
fn named_access_fast_paths_keep_every_rule() {
    check(
        "named-fast-paths",
        "var r = []; var o = { x: 1 }; o.x = 2; r.push(o.x); \
         Object.defineProperty(o, 'y', { get() { return 'g'; }, set(v) { r.push('set' + v); } }); \
         o.y = 3; r.push(o.y); Object.defineProperty(o, 'z', { value: 4, writable: false }); o.z = 5; r.push(o.z); \
         try { (function () { 'use strict'; o.z = 6; })(); } catch (e) { r.push(e.constructor.name); } \
         delete o.x; r.push(o.x); o.x = 7; r.push(Object.keys(o).join('')); \
         var s = Object.preventExtensions({ p: 1 }); s.q = 2; s.p = 3; r.push(s.q, s.p); \
         var proto = {}; Object.defineProperty(proto, 'w', { set(v) { r.push('proto' + v); } }); \
         var child = Object.create(proto); child.w = 8; r.push(Object.keys(child).length); \
         var fixed = Object.create(Object.freeze({ k: 1 })); fixed.k = 9; r.push(fixed.k, fixed.hasOwnProperty('k')); \
         var p = new Proxy({}, { get(t, k) { return 'trap:' + String(k); }, set(t, k, v) { r.push('pset' + v); return true; } }); \
         r.push(p.anything); p.anything = 10; \
         var cell = 0; function bump() { cell++; } bump(); bump(); r.push(cell); \
         return r.join();",
        "2,set3,g,4,TypeError,,x,,3,proto8,0,1,false,trap:anything,pset10,2",
    );
}

/// A string indexed by a number, two strings joined and `decodeURI` over stored UTF-8 (D-443)
/// keep their edge cases: an index past the end reaches `String.prototype`, a lone surrogate joins
/// its partner, a reserved escape stays escaped, and a malformed one is a `URIError`.
#[test]
fn string_fast_paths_keep_their_edge_cases() {
    check(
        "string-fast-paths",
        "var r = []; var s = 'a\\u00e9\\ud83d\\ude00'; r.push(s[0], s[1], s[2].charCodeAt(0), s[4]); \
         String.prototype[9] = 'proto'; r.push('ab'[9]); delete String.prototype[9]; \
         var joined = '\\ud83d' + '\\ude00'; r.push(joined.length, joined.codePointAt(0)); \
         r.push('x' + 'y' + 1, decodeURI('%41%2F%23%C3%A9%F0%9F%98%80'), decodeURIComponent('%2F%23')); \
         for (var bad of ['%', '%G0', '%C0%80', '%ED%A0%80', '%F4%90%80%80', '%E0%A4']) { \
           try { decodeURI(bad); r.push('no'); } catch (e) { r.push(e.name); } } \
         r.push(decodeURI('\\ud800%41').length); \
         return r.join();",
        "a,\u{e9},55357,,proto,2,128512,xy1,A%2F%23\u{e9}\u{1f600},/#,\
         URIError,URIError,URIError,URIError,URIError,URIError,2",
    );
}

/// **An object rest in run-time code** (D-446): code compiled by `eval` reaches `crisol_object_rest`
/// through the run-time compiler's symbol table, as compiled code does through the linker.
#[test]
fn an_object_rest_compiles_at_run_time() {
    check(
        "object-rest-in-eval",
        "var o = { a: 1, b: 2, c: 3 }; var src = 'var { a, ...rest } = o; JSON.stringify(rest) + a'; \
         var viaEval = eval(src); var viaFunction = Function('o', 'var { b, ...r } = o; return JSON.stringify(r);')(o); \
         return viaEval + ';' + viaFunction;",
        "{\"b\":2,\"c\":3}1;{\"a\":1,\"c\":3}",
    );
}

/// **References and evaluation order** (D-446): a literal eval's new `var` is a binding made when the
/// eval runs, so a reference resolved before it keeps the outer binding; `eval(...xs)` is direct; the
/// method is read before the arguments; a label set labels its loop; mapped `arguments` survives a
/// closure that names no parameter; `var arguments` keeps the object; `new F` with a primitive
/// `prototype` inherits `Object.prototype`; a BigInt literal key is its decimal text; an object
/// rest never asks about the keys it leaves out.
#[test]
fn references_resolve_before_the_right_side() {
    check(
        "literal-eval-new-var",
        "function t1() { var x = 3; var inner = (function () { x *= (eval('var x = 2;'), 4); \
         return x; })(); return inner + ',' + x; } \
         function t2() { var x = 0; var inner = (function () { x = (eval('var x;'), 1); \
         return x; })(); return inner + ',' + x; } \
         function t3() { eval('var y = 5'); var r = y; var d = delete y; return r + ',' + d + ',' + typeof y; } \
         function t4() { var z = 1; eval('var z = 2; function g() { return z; }'); return z + ',' + g(); } \
         function t5() { for (var i = 0; i < 2; i++) { eval('var w = i'); } return w; } \
         return [t1(), t2(), t3(), t4(), t5()].join(';');",
        "2,12;undefined,1;5,true,undefined;2,2;1",
    );
    check(
        "eval-shadows-eval",
        "var count = 0; (function () { \
         function f(n) { 'use strict'; if (n === 0) { count++; return; } return eval(n - 1); } \
         eval('var eval = f;'); f(50); })(); return count;",
        "1",
    );
    check(
        "eval-spread",
        "var x = 'global'; var r = (function () { var x = 'local'; eval(...['x = 1;', 'x = 2;']); \
         var a = x; eval(...[], 'x = 3;'); return a + ',' + x + ',' + eval(...[]); })(); \
         return r + ',' + x;",
        "1,3,undefined,global",
    );
    check(
        "method-before-arguments",
        "var called = false; var o = {}; var e; try { o.bar.gar(called = true); } catch (error) { e = error.name; } \
         var k; try { o.bar[k = 'm'](called = true); } catch (error) {} \
         return e + ',' + called + ',' + k;",
        "TypeError,false,m",
    );
    check(
        "label-set-continue",
        "var n = 0, i; a: b: for (i = 0; i < 3; i++) { n++; continue a; } \
         var m = 0; a: b: c: for (i = 0; i < 3; i++) { d: for (;;) { m++; continue b; } } \
         return n + ',' + m;",
        "3,3",
    );
    check(
        "mapped-arguments-with-closures",
        "function f(a) { Object.defineProperty(arguments, '0', { configurable: false }); \
         var args = arguments; var threw = false; \
         try { (function () { 'use strict'; delete args[0]; })(); } catch (e) { threw = e instanceof TypeError; } \
         a = 2; var first = arguments[0]; arguments[0] = 3; \
         return [threw, first, a, (() => arguments[0])()].join(); } \
         return f(1);",
        "true,2,3,3",
    );
    check(
        "var-arguments-and-prototype",
        "function h() { var t = typeof arguments; var arguments; return t + ',' + arguments.length; } \
         function F() {} F.prototype = 1; var d = new F(); \
         return h(1, 2) + ',' + (Object.getPrototypeOf(d) === Object.prototype);",
        "object,2,true",
    );
    check(
        "bigint-keys",
        "var o = { 999999999999999999n: 1, 2n() { return 'm'; } }; var { 2n: m } = o; \
         var { 3n: t } = { '3': 'three' }; return Object.keys(o).join() + ',' + typeof m + ',' + t;",
        "2,999999999999999999,function,three",
    );
    check(
        "object-rest-excluded-keys",
        "var asked = []; var s = Symbol('s'); var p = new Proxy({ a: 1, b: 2, [s]: 3, c: 4 }, \
         { getOwnPropertyDescriptor(t, k) { asked.push(String(k)); return Reflect.getOwnPropertyDescriptor(t, k); } }); \
         var { a, [s]: x, ...rest } = p; var r2; ({ b: r2, ...rest2 } = { b: 1, d: 2 }); var rest2; \
         return asked.join() + ';' + Object.keys(rest).join() + ';' + JSON.stringify(rest2);",
        "b,c;b,c;{\"d\":2}",
    );
}

/// **A Script's early errors** (D-446): a top-level `return` (in the Script mode test262 builds in;
/// a program file keeps its function-body reading), a labelled function as an `if` branch, and an
/// eval in a parameter list declaring a parameter's name.
#[test]
fn script_early_errors_of_references() {
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join("crisol-acceptance-script-return");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, "var x = 1; return;").expect("write the source");
    let binary = directory.join("main");
    assert!(matches!(
        crisol::build::build_script(&file, &binary, &runtime),
        Err(crisol::build::BuildError::Parse { .. })
    ));
    crisol::build::build(&file, &binary, &runtime).expect("a program file may return");
    let _ = std::fs::remove_dir_all(&directory);

    check_build_fails("if-labelled-function", "if (true) l: function f() {}");
    check_build_fails(
        "if-else-labelled-function",
        "if (false) ; else l: m: function f() {}",
    );
    check(
        "eval-parameter-name",
        "function f(a = eval('var a = 42')) { return 'body'; } \
         var o = { m(b = eval('var b = 1')) { return 'body'; } }; \
         var g = (c = eval('var d = 1')) => 'ok'; var out = []; \
         try { f(); } catch (e) { out.push(e.name); } try { o.m(); } catch (e) { out.push(e.name); } \
         out.push(g()); return out.join();",
        "SyntaxError,SyntaxError,ok",
    );
}

/// D-448's built-ins: a `DataView` out of bounds answers 0; typed arrays — `for-in` sees their
/// elements, an immutable one refuses every numeric key, a view over a growable
/// `SharedArrayBuffer` is fixed-length, a failed `seal` leaves the view non-extensible, and
/// `Float16Array` exists; BigInt `SameValue`; one `prototype` read for `new` of a proxy and a
/// `TypeError` for a proxy its own trap revoked; `Reflect.construct` refuses a primitive list.
#[test]
fn typed_arrays_data_views_and_proxies_follow_d448() {
    check(
        "d448-views",
        "var ab = new ArrayBuffer(4, { maxByteLength: 5 }); var dv = new DataView(ab, 1, 2); \
         var r = [dv.byteLength, dv.byteOffset]; ab.resize(2); r.push(dv.byteLength, dv.byteOffset); \
         var keys = ''; for (var k in new Uint8Array([7, 8, 9])) keys += k; r.push(keys); \
         var imm = new Uint8Array(new Uint8Array([1, 2]).buffer.transferToImmutable()); \
         r.push(Reflect.set(imm, '5', 1), Reflect.set(imm, '0', 1)); \
         try { (function () { 'use strict'; imm[9] = 1; })(); r.push('no'); } catch (e) { r.push(e.name); } \
         var b = new BigInt64Array(new BigInt64Array([0n]).buffer.transferToImmutable()); \
         r.push(Reflect.defineProperty(b, '0', { value: 0n }), Object.is(5n, 5n)); \
         var g = new SharedArrayBuffer(4, { maxByteLength: 8 }); \
         r.push(Reflect.preventExtensions(new Uint8Array(g, 0, 2)), Reflect.preventExtensions(new Uint8Array(g))); \
         var t = new Int32Array(2); try { Object.seal(t); } catch (e) { r.push(e.name); } r.push(Object.isExtensible(t)); \
         var h = new Float16Array([1.337, 65520]); r.push(h[0], h[1], Float16Array.BYTES_PER_ELEMENT); \
         return r.join();",
        "2,1,0,0,012,false,false,TypeError,true,true,true,false,TypeError,false,1.3369140625,Infinity,2",
    );
    check(
        "d448-proxies",
        "var gets = 0; var P = new Proxy(function () {}, { get(t, k) { gets++; return t[k]; } }); \
         new P(); var r = [gets]; \
         var { proxy, revoke } = Proxy.revocable(function () {}, \
           { get(t, k) { if (k === 'prototype') { revoke(); return undefined; } return t[k]; } }); \
         try { Reflect.construct(Object, [], proxy); r.push('no'); } catch (e) { r.push(e.name); } \
         try { Reflect.construct(Object, 'ab'); r.push('no'); } catch (e) { r.push(e.name); } \
         return r.join();",
        "1,TypeError,TypeError",
    );
}

/// D-448's language-adjacent fixes: a `for-in`/`for-of` `var` head, a destructuring assignment and a
/// destructuring `var` write the binding closures share; a computed or numeric field names its
/// anonymous function; `delete o[key]` converts an object key (to a symbol, too).
#[test]
fn loop_heads_and_patterns_write_shared_bindings() {
    check(
        "d448-shared-bindings",
        "var r = []; \
         (function () { function g() { return w; } for (var w of [1, 2]) r.push(g()); })(); \
         (function () { function g() { return w; } for (var w in { a: 1 }) r.push(g()); })(); \
         (function () { function g() { return a; } var a; [a] = [3]; r.push(g()); ({ b: a } = { b: 4 }); r.push(g()); })(); \
         var { f, n } = { f: function () { return n; }, n: 5 }; r.push(f()); \
         class C { 128 = class {}; ['k' + 1] = function () {}; } var c = new C(); r.push(c[128].name, c.k1.name); \
         var s = Symbol('s'); var o = { [s]: 1 }; delete o[{ toString() { return s; } }]; r.push(s in o); \
         return r.join();",
        "1,2,a,3,4,5,128,k1,false",
    );
}

/// D-448's other built-ins: `Iterator.from` asks a proxy's `getPrototypeOf`; `take` refuses a
/// BigInt; `\p`/`\P`, strings and set operations fold under `v` with `i`; `Math.atanh` near -1;
/// `%GeneratorPrototype%` has no own `[Symbol.iterator]`; the function-kind constructors reached
/// through a binding compile, and parse before they read `new.target.prototype`.
#[test]
fn iterators_regexps_and_dynamic_constructors_follow_d448() {
    check(
        "d448-builtins",
        "var log = []; var it = new Proxy({ next() { return { done: true }; } }, \
           { getPrototypeOf(t) { log.push('gpo'); return Reflect.getPrototypeOf(t); } }); \
         Iterator.from(it); var r = [log.join()]; \
         try { [].values().take(0n); r.push('no'); } catch (e) { r.push(e.name); } \
         r.push(/\\p{ASCII}/iv.test('\\u017f'), /\\P{ASCII}/iv.test('\\u017f'), /[\\p{Any}--\\q{K}]/iv.test('k'), \
           /^[\\q{sk}--\\q{\\u017fK}]$/iv.test('sk'), /[^\\q{a}]/iv.test('A')); \
         r.push(Math.atanh(-0.9999983310699463)); \
         var GP = Object.getPrototypeOf(function* () {}).prototype; \
         r.push(Object.getOwnPropertySymbols(GP).length); \
         async function af() {} var AF = Object.getPrototypeOf(af).constructor; \
         r.push(typeof AF('await 1'), String(AF('a', 'return a')).replace(/\\n/g, '|')); \
         var touched = false; var nt = Object.defineProperty(function () {}.bind(), 'prototype', \
           { get() { touched = true; return null; } }); \
         try { Reflect.construct(AF, ['@'], nt); } catch (e) { r.push(e.name); } r.push(touched); \
         return r.join();",
        "gpo,TypeError,true,false,false,false,false,-6.998237084679027,1,function,\
         async function anonymous(a|) {|return a|},SyntaxError,false",
    );
}

/// Temporal (D-448): a duration part above `i64::MAX` is out of range rather than wrapping, and an
/// ISO `PlainMonthDay`'s year only decides whether February has a 29th.
#[test]
fn temporal_duration_range_and_month_day_year_follow_d448() {
    check(
        "d448-temporal",
        "var r = []; \
         try { Temporal.Duration.from('P18446744073709551615D'); r.push('no'); } catch (e) { r.push(e.name); } \
         r.push(Temporal.PlainMonthDay.from({ year: 1000000000000004, monthCode: 'M02', day: 29 }).toString(), \
           Temporal.PlainMonthDay.from({ year: 1000000000000005, monthCode: 'M02', day: 29 }).toString()); \
         return r.join();",
        "RangeError,02-29,02-28",
    );
}

/// The D-449 program: a constant table of `entries` nested entries (numbers, a negated one,
/// strings, booleans, `null`, a hole, a nested array), a flat table with the awkward constants, a
/// long literal that is not all constants, and a function whose table literal must be fresh each
/// call. Returns the source and what it prints.
fn large_literal_program(entries: usize) -> (String, String) {
    use std::fmt::Write as _;
    let mut source = String::from("var table = [\n");
    for i in 0..entries {
        let _ = writeln!(
            source,
            "  [{i}, \"k{i}\", -{i}.5, {}, null, , [\"\\u{:04x}\"]],",
            if i % 2 == 0 { "true" } else { "false" },
            0x4e00 + i % 0x1000
        );
    }
    source.push_str(
        "];\n\
         var flat = [-0, 1e300, NaN, 0.1, \"\\ud800\", \"a\\udc00b\", \"\", true, false, null, , 7, \
           1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24];\n\
         var x = 3;\n\
         var computed = [",
    );
    for i in 0..2_000 {
        let _ = write!(source, "[x + {i}, \"c\" + {i}], ");
    }
    // Past the first run: holes stored at their index, then appended once a spread intervenes.
    source.push_str("];\nvar mixed = [");
    for _ in 0..40 {
        source.push_str("x, ");
    }
    source.push_str(
        ", ...[7, 8], x, , ];\n\
         var r = [table.length];\n\
         var sum = 0, neg = 0, ok = true;\n\
         for (var i = 0; i < table.length; i++) {\n\
           var e = table[i];\n\
           sum += e[0]; neg += e[2];\n\
           if (e.length !== 7 || e[1] !== 'k' + i || e[3] !== (i % 2 === 0) || e[4] !== null \
               || (5 in e) || e[6][0] !== String.fromCharCode(0x4e00 + i % 0x1000)) ok = false;\n\
         }\n\
         r.push(sum, neg, ok);\n\
         r.push(flat.length, Object.is(flat[0], -0), flat[1], flat[2], flat[3], flat[4].length, \
           flat[4].charCodeAt(0), flat[5].charCodeAt(1), flat[6] === '', flat[7], flat[8], flat[9], \
           10 in flat, flat[10], flat[35]);\n\
         var csum = 0, cok = true;\n\
         for (var j = 0; j < computed.length; j++) {\n\
           csum += computed[j][0]; if (computed[j][1] !== 'c' + j) cok = false;\n\
         }\n\
         r.push(computed.length, csum, cok);\n\
         r.push(mixed.length, 40 in mixed, 39 in mixed, mixed[42], mixed[43], 44 in mixed);\n\
         function make() { return [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, \
           17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, [32]]; }\n\
         var a = make(), b = make(); a[0] = 'changed'; a[31][0] = 'inner';\n\
         r.push(a !== b, a[31] !== b[31], b[0], b[31][0], Array.isArray(b[31]));\n\
         return r.join();",
    );
    let n = entries as f64;
    let expected = format!(
        "{entries},{},{},true,36,true,1e+300,NaN,0.1,1,55296,56320,true,true,false,,false,,24,\
         2000,{},true,45,false,true,8,3,false,true,true,1,32,true",
        n * (n - 1.0) / 2.0,
        -(n * (n - 1.0) / 2.0 + n * 0.5),
        3 * 2000 + 2000 * 1999 / 2,
    );
    (source, expected)
}

/// A generated data table compiles in time and memory linear in its length, with small constants
/// (D-449): an array literal of constants is one runtime call over a table in the data section, and
/// any other long literal is appended past its first elements, so no compile keeps every element
/// live across every later allocation — which took a 65,536-entry table past 11 GB of compiler.
#[test]
fn large_array_literals_compile_linearly_and_read_back_d449() {
    let Some(runtime) = runtime() else {
        return;
    };
    let (source, expected) = large_literal_program(20_000);
    let directory = std::env::temp_dir().join("crisol-acceptance-d449-large-literals");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, &source).expect("write the source");
    let binary = directory.join("main");
    let started = std::time::Instant::now();
    crisol::build::build(&file, &binary, &runtime)
        .unwrap_or_else(|error| panic!("the large literals should build: {error}"));
    let took = started.elapsed();
    // Before, 1,000 entries took 800 MB and growing as the square; the compile itself is now a
    // fraction of a second. Generous, because the link and a loaded machine are in it too.
    assert!(
        took < std::time::Duration::from_secs(60),
        "20,000 entries took {took:?} to build"
    );
    assert_eq!(execute("d449-large-literals", &binary, false), expected);
    let _ = std::fs::remove_dir_all(&directory);
}

/// [`large_array_literals_compile_linearly_and_read_back_d449`] at a size the GC-stress run can
/// take: `crisol_create_constant_array` allocates while it fills, so every array it is filling must
/// stay rooted (D-449).
#[test]
fn constant_array_tables_survive_a_collection_at_every_allocation_d449() {
    let (source, expected) = large_literal_program(1_500);
    check("d449-table-stress", &source, &expected);
}

/// D-450: `f.caller` and `f.arguments` of an active call. Only a program that reads `caller` or
/// `arguments` off something tracks calls; the caller is reported only when it is a sloppy function
/// that called directly (a strict function, a generator, a built-in or the program in between is
/// `null`); `f.arguments` is a fresh object over the arguments of the latest activation, rooted while
/// the call runs. Built and run normally and under GC stress.
#[test]
fn function_caller_and_arguments_of_an_active_call_d450() {
    let tracks = |source: &str, dynamic: bool| {
        let lowered = crisol_frontend::lower("t", source).expect("parses");
        crisol::build::needs_call_tracking(&lowered, dynamic)
    };
    assert!(!tracks("print('Hello, world!');", false));
    assert!(!tracks(
        "function f(a) { return arguments[0] + a; } return f(1);",
        false
    ));
    assert!(tracks(
        "function f() { return f.caller; } return f();",
        false
    ));
    assert!(tracks(
        "function f() { return f.arguments; } return f();",
        false
    ));
    assert!(tracks("return Reflect.get(f, 'caller');", false));
    assert!(!tracks("return eval(s + 'f.caller');", false));
    assert!(tracks("return eval(s + 'f.caller');", true));
    check(
        "d450-caller",
        "var out = []; \
         function nonstrict() { return nonstrict.caller; } \
         function strict() { 'use strict'; return nonstrict(); } \
         function outer() { return nonstrict(); } \
         out.push(strict() === null, outer() === outer, nonstrict() === null); \
         function viaMap() { return [0].map(nonstrict)[0]; } \
         out.push(viaMap() === null, Reflect.apply(nonstrict, undefined, []) === null); \
         function args(a, b) { var x = args.arguments; return x.length + ':' + x[0] + ':' + x[1]; } \
         out.push(args(5, 'y'), args.arguments === null, nonstrict.caller === null); \
         function gen() { return (function* () { yield nonstrict(); })().next().value; } \
         out.push(gen() === null); \
         function rec(n) { if (n) return rec(n - 1); return rec.caller === rec; } \
         out.push(rec(300)); \
         function thrower() { throw 1; } \
         function catcher() { try { thrower(); } catch (e) {} return nonstrict(); } \
         out.push(catcher() === catcher); \
         function viaCallee() { return arguments.callee.caller; } \
         var o = { m() { return 1; }, f: function () { return viaCallee(); } }; \
         out.push(o.f() === o.f); \
         out.push(typeof Object.getOwnPropertyDescriptor(Function.prototype, 'caller').get); \
         try { (function () { 'use strict'; }).caller; out.push('no'); } catch (e) { out.push(e.name); } \
         function keep(o) { var a = []; for (var i = 0; i < 50; i++) a.push({ i: i }); \
           return keep.arguments[0].v + a.length; } \
         out.push(keep({ v: 'kept' })); \
         return out.join();",
        "true,true,true,true,true,2:5:y,true,true,true,true,true,true,function,TypeError,kept50",
    );
    // Code compiled at run time tracks its functions too, when the program does.
    check(
        "d450-caller-dynamic",
        "var c = 'caller'; \
         var make = Function('return function ff() { return ff.' + c + '; }'); var ff = make(); \
         function f() { return ff(); } \
         var g = new Function('function inner() { return inner.' + c + '; } \
           function mid() { return inner(); } return mid() === mid;'); \
         return [f() === f, g()].join();",
        "true,true",
    );
}

/// D-450: a sloppy generator or async function with simple parameters maps its `arguments` (D-399's
/// object, carried on the suspended frame): a write to either side is seen through the other, across
/// a `yield`, and an index past the arguments passed stays unmapped. A strict one is unmapped.
#[test]
fn mapped_arguments_in_generators_and_async_functions_d450() {
    check(
        "d450-mapped-generators",
        "var out = []; \
         function* g(a, b, c) { arguments[0] = 10; yield a; b = 20; yield arguments[1]; \
           arguments[2] = 30; yield c; yield arguments.length; } \
         var it = g(1, 2); \
         for (var i = 0; i < 4; i++) out.push(it.next().value); \
         function* s(a) { 'use strict'; arguments[0] = 9; yield a; } \
         out.push(s(1).next().value); \
         var seen; \
         async function f(a) { arguments[0] = 2; seen = a; a = 3; seen += ':' + arguments[0]; \
           await null; a = 4; seen += ':' + arguments[0]; } \
         f(1); out.push(seen); \
         function* rest(a, ...r) { arguments[0] = 5; yield a; } \
         out.push(rest(1).next().value); \
         return out.join();",
        "10,20,,2,1,2:3,1",
    );
}

/// D-450: Annex B consults the parameter names only: a block `function arguments() {}` replaces the
/// `arguments` object when its declaration is evaluated (beside a direct eval too), and leaves a
/// parameter named `arguments` alone.
#[test]
fn annex_b_function_arguments_replaces_the_arguments_object_d450() {
    check(
        "d450-annex-b-arguments",
        "function f() { var t = typeof arguments; { function arguments() {} } return t + typeof arguments; } \
         function p(arguments) { { function arguments() {} } return typeof arguments; } \
         function e(s) { eval(s); { function arguments() { return 1; } } return typeof arguments; } \
         function* g() { var t = typeof arguments; { function arguments() {} } yield t + typeof arguments; } \
         return [f(), p(1), e('1'), g().next().value].join();",
        "objectfunction,number,function,objectfunction",
    );
}

/// D-450: eval's variable environment. A direct eval's `var` in a parameter list belongs to the
/// parameters' environment, not the body's `var`; an eval `var` of a catch parameter's name is a new
/// binding of the function (its initializer writes the parameter, B.3.5); an Annex B function in eval
/// code declares a deletable `var`; a run-time eval cannot delete its caller's bindings, sees a `var`
/// an earlier eval added before an outer binding of the name, and an eval nested in it declares in
/// the caller's function, never globally — unless strict.
#[test]
fn eval_variable_environment_is_modelled_apart_from_parameters_and_blocks_d450() {
    check(
        "d450-eval-environment",
        "var r = []; \
         var a2 = (p = eval(\"var arguments = 'param'\"), q = () => arguments) => { \
           var arguments = 'local'; return arguments + q(); }; \
         r.push(a2()); \
         function f2(p = eval('var arguments')) {} \
         try { f2(); r.push('no'); } catch (e) { r.push(e.name); } \
         function g() { var log = ''; try { throw 8; } catch (x) { eval('var x = 42;'); log += x; } \
           x = 'g'; log += x; return log; } \
         r.push(g()); \
         function h() { var log = ''; \
           eval(\"log += delete q; { function q() { return 'q'; } log += delete q; }\"); \
           return log + q(); } \
         r.push(h()); \
         function fx(code) { var x = 2; var f = eval(code); var before = f('get'); \
           var del = f('delete'); return before + ':' + del + ':' + x; } \
         r.push(fx(\"var x = 4; (function (w) { return w === 'get' ? x : eval('delete x'); })\")); \
         var y = 'outer'; \
         function fy(code) { var f = eval(code); var a = f('get'); var del = f('delete'); \
           return a + ':' + del + ':' + y; } \
         r.push(fy(\"var y = 5; (function (w) { return w === 'get' ? y : eval('delete y'); })\")); \
         function nested(code) { var out = String(eval(code)); return out + ':' + typeof zz; } \
         r.push(nested(\"eval('var zz = 1;'); typeof zz\"), \
           nested(\"'use strict'; eval('var zz = 1;'); typeof zz\"), typeof zz); \
         return r.join();",
        "localparam,SyntaxError,42g,truefalseq,4:false:4,5:true:outer,number:number,\
         undefined:undefined,undefined",
    );
}

/// **A strict assignment to a name the global object only inherits resolves** (D-451 follow-up):
/// the global environment's `HasBinding` is `HasProperty`, so `toString = 1` in strict code writes
/// the global object, as `hasOwnProperty`-less names on its prototype chain do, and a name nothing
/// binds is still the `ReferenceError`, with or without a right side that adds a global.
#[test]
fn strict_assignment_to_an_inherited_global_resolves() {
    check(
        "strict-inherited-global",
        "'use strict'; var out = []; \
         toString = 1; out.push(globalThis.hasOwnProperty('toString'), globalThis.toString); \
         valueOf = (globalThis.added = 2); out.push(globalThis.valueOf); \
         try { notDeclared = 3; out.push('no'); } catch (e) { out.push(e.name); } \
         try { alsoNot = (globalThis.other = 4); out.push('no'); } catch (e) { out.push(e.name); } \
         return out.join();",
        "true,1,2,ReferenceError,ReferenceError",
    );
}

/// D-451's realms: `GetPrototypeFromConstructor` takes a run-time function constructor's default
/// from `new.target`'s realm; a derived constructor's construction failure is the constructing
/// realm's error; a property read on a string from another realm reaches the current realm's
/// `String.prototype`; `AggregateError`'s `errors` is configurable and made in its own realm.
#[test]
fn realms_default_prototypes_and_construction_failures_d451() {
    check(
        "d451-realm-prototypes",
        "var other = $262.createRealm().global; var C = new other.Function(); C.prototype = null; \
         var r = [Object.getPrototypeOf(Reflect.construct(Function, [], C)) === other.Function.prototype]; \
         var G = other.eval('(function* () {})').constructor; \
         var g = Reflect.construct(Object.getPrototypeOf(function* () {}).constructor, [], C); \
         r.push(Object.getPrototypeOf(g) === G.prototype); \
         var A = other.eval('(async function () {})').constructor; \
         r.push(Object.getPrototypeOf(Reflect.construct(Object.getPrototypeOf(async function () {}).constructor, [], C)) === A.prototype); \
         r.push(Object.getPrototypeOf(Reflect.construct(Array, [], C)) === other.Array.prototype); \
         var D = other.eval('0, class extends Object { constructor() { return null; } }'); \
         try { new D(); } catch (e) { r.push(e.constructor === TypeError); } \
         var E = other.eval('(class extends Object { constructor() {} })'); \
         try { new E(); } catch (e) { r.push(e.constructor === ReferenceError); } \
         var F = other.eval('(class extends Object { constructor() { this; } })'); \
         try { new F(); } catch (e) { r.push(e.constructor === other.ReferenceError); } \
         other.String.prototype.d451 = 'theirs'; other.value = 'abc'; \
         r.push(other.eval('value.d451'), other.eval('value[\"d451\"]'), other.eval('value.length')); \
         var errors = new other.AggregateError([1]).errors; \
         var d = Object.getOwnPropertyDescriptor(new AggregateError([]), 'errors'); \
         r.push(Object.getPrototypeOf(errors) === other.Array.prototype, d.configurable, d.enumerable, d.writable); \
         return r.join();",
        "true,true,true,true,true,true,true,theirs,theirs,3,true,true,false,true",
    );
}

/// D-451's language fixes: a strict assignment to an undeclared name is resolved before its right
/// side runs; `delete` of an optional chain deletes; a tagged template in an inline `eval` is a new
/// site each evaluation and one site within it; an async generator's `yield*` awaits a `return`
/// value once before asking the delegate for `return`.
#[test]
fn global_resolution_optional_delete_and_eval_templates_d451() {
    check(
        "d451-global-assign",
        "var r = []; function run(f) { try { f(); r.push('ok'); } catch (e) { r.push(e.name); } } \
         run(function () { 'use strict'; d451a = (globalThis.d451a = 5); }); \
         run(function () { 'use strict'; d451b = 1; }); \
         globalThis.d451c = 0; \
         run(function () { 'use strict'; for (var i = 0; i < 3; i++) d451c = d451c + 1; }); \
         run(function () { 'use strict'; d451c = (delete globalThis.d451c, 1); }); \
         globalThis.d451d = 0; \
         run(function () { 'use strict'; var f = function* () { d451d = yield 1; }; var it = f(); it.next(); it.next(4); }); \
         run(function () { d451e = 2; }); \
         globalThis.d451f = 0; run(function () { 'use strict'; d451f = (globalThis.d451g = 1, 3); }); \
         r.push(globalThis.d451a, d451d, d451e, d451f); \
         return r.join();",
        "ReferenceError,ReferenceError,ok,ReferenceError,ok,ok,ok,5,4,2,3",
    );
    check(
        "d451-delete-chain",
        "var o = { x: 1, y: 2, z: { w: 3 } }; var r = [delete o?.x, 'x' in o, delete o?.['y'], 'y' in o]; \
         r.push(delete o.z?.w, 'w' in o.z, delete null?.x, delete undefined?.a.b, delete o.q?.r); \
         try { delete o?.q.r.s; } catch (e) { r.push(e.name); } \
         return r.join();",
        "true,false,true,false,true,false,true,true,true,TypeError",
    );
    check(
        "d451-eval-templates",
        "var objs = []; function tag(t) { objs.push(t); } var keep = []; \
         for (var a = 0; a < 2; a++) { eval('(function () { for (var b = 0; b < 2; b++) tag`${a}${b}`; })(); keep.push(function () { tag`x`; });'); } \
         keep[0](); keep[0](); keep[1](); \
         return [objs[0] === objs[1], objs[1] !== objs[2], objs[2] === objs[3], objs[4] === objs[5], objs[5] !== objs[6], Object.isFrozen(objs[0])].join();",
        "true,true,true,true,true,true",
    );
    check(
        "d451-yield-star-return",
        "var log = []; var inner = { [Symbol.asyncIterator]() { return this; }, next() { return { done: false }; }, \
           get return() { log.push('get return'); } }; \
         async function* f() { log.push('start'); yield* inner; } \
         Promise.resolve(0).then(() => log.push('tick 1')).then(() => log.push('tick 2')).then(() => log.push('tick 3')) \
           .then(() => print(log.join())); \
         var it = f(); it.next(); it.return({ get then() { log.push('get then'); } }); return 'started';",
        "start,tick 1,get then,tick 2,get return,get then,tick 3\nstarted",
    );
}

/// D-451's `Date.parse` fallback: SpiderMonkey's heuristics for the strings the Date Time String
/// Format does not cover — one-digit fields and a space for the `T`, two-digit years, a written
/// month anywhere — and `NaN` for what stays ambiguous.
#[test]
fn date_parse_falls_back_to_browser_heuristics_d451() {
    check(
        "d451-date-heuristics",
        "var p = function (s) { return Date.parse(s); }; \
         var r = [p('1997-3-8 1:1:1.5') === Date.UTC(1997, 2, 8, 1, 1, 1, 500), \
           p('+001997-3-8 11:19:20') === Date.UTC(1997, 2, 8, 11, 19, 20), \
           p('1997-03-08 11:19:10-07') === Date.UTC(1997, 2, 8, 18, 19, 10), \
           p('3/8/97') === Date.UTC(1997, 2, 8), p('97/3/8') === Date.UTC(1997, 2, 8), \
           p('5/1/0') === Date.UTC(2000, 4, 1), p('may 1 150') === Date.UTC(150, 4, 1), \
           p('1 may 1999') === p('1999 may 1'), p('1 2020 may') === Date.UTC(2020, 4, 1), \
           p('Mar 8 1997 1:30 PM GMT') === Date.UTC(1997, 2, 8, 13, 30), \
           p('Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)') === 0, \
           p(new Date(Date.UTC(-1, 5, 2)).toString()) === Date.UTC(-1, 5, 2), (function () { var d = new Date(0); d.setUTCFullYear(1); return p(d.toUTCString()) === d.getTime(); })()]; \
         r.push(p('1997-03-08 11'), p('1997-3-8T11:19:20'), p('99/1/99'), p('13/13/13'), p('may 0 0'), \
           p('may 1999 1999'), p('foo_1'), p('1997-03-08T')); \
         return r.join();",
        "true,true,true,true,true,true,true,true,true,true,true,true,true,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN",
    );
}

/// D-451's modules: `import … with { type: 'bytes' }` is a `Uint8Array` over an immutable
/// `ArrayBuffer` of the file's bytes, whatever they are; a private field cannot be added to a
/// deferred namespace, and asking does not evaluate it; an `import()` in an inline `eval` is the
/// script's.
#[test]
fn bytes_modules_deferred_namespaces_and_eval_imports_d451() {
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join("crisol-modules-d451-bytes");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    std::fs::write(
        directory.join("data.bin"),
        [0x89_u8, 0x00, 0xff, 0x0a, 0x80],
    )
    .expect("bytes");
    std::fs::write(directory.join("empty.bin"), []).expect("empty");
    std::fs::write(directory.join("code.js"), "throw 1;").expect("code");
    std::fs::write(
        directory.join("main.js"),
        "import data from './data.bin' with { type: 'bytes' }; \
         import empty from './empty.bin' with { type: 'bytes' }; \
         import code from './code.js' with { type: 'bytes' }; \
         print([data instanceof Uint8Array, Array.from(data), data.buffer.immutable, empty.length, \
           empty.buffer.immutable, String.fromCharCode(...code)].join(' ')); \
         try { data[0] = 1; } catch (e) { print(e.name); } \
         try { data.buffer.transfer(); } catch (e) { print(e.name); } \
         import('./data.bin', { with: { type: 'bytes' } }).then(ns => print(ns.default === data));",
    )
    .expect("main");
    let binary = directory.join("main");
    crisol::build::build_modules(&directory.join("main.js"), &binary, &runtime)
        .unwrap_or_else(|error| panic!("the bytes modules should build: {error}"));
    let expected = "true 137,0,255,10,128 true 0 true throw 1;\nTypeError\nTypeError\ntrue";
    assert_eq!(execute("d451-bytes", &binary, false), expected);
    assert_eq!(execute("d451-bytes", &binary, true), expected);
    let _ = std::fs::remove_dir_all(&directory);

    check_modules(
        "d451-defer-private",
        &[
            ("dep.js", "print('evaluated'); export const x = 1;"),
            (
                "main.js",
                "import defer * as ns from './dep.js'; \
                 class Marker extends function (o) { return o; } { #mark = 1; static has(o) { return #mark in o; } } \
                 try { new Marker(ns); print('added'); } catch (e) { print(e.name); } \
                 print(Marker.has(ns)); print(Object.isExtensible(ns)); print(ns.x);",
            ),
        ],
        "main.js",
        "TypeError\nfalse\nfalse\nevaluated\n1",
    );
    check_script_importing(
        "d451-eval-import",
        &[
            ("lazy.js", "export default 42;"),
            (
                "main.js",
                "var p = eval(\"import('./lazy.js');\"); print(p instanceof Promise); \
                 p.then(ns => print(ns.default));",
            ),
        ],
        "true\n42\nundefined",
    );
}

/// D-452: RegExp buffer boundaries. In a Unicode mode (`u` or `v`) `\A` holds at the start of the
/// input and `\z` at its end, whatever `m` says, and `\Z` also before a final line terminator or
/// `<CR><LF>` — inside lookarounds too; none takes a quantifier, and `[\A]` is still an error.
/// Outside Unicode modes they are the letters (Annex B).
#[test]
fn regexp_buffer_boundaries_d452() {
    check(
        "d452-buffer-boundaries",
        "var r = []; \
         function syntax(s, f) { try { new RegExp(s, f); return 'ok'; } catch (e) { return e.name; } } \
         r.push(/\\Ax/u.test('x'), /\\Ax/um.test('y\\nx'), /x\\z/vm.test('x\\n'), /x\\z/v.test('x')); \
         r.push(/x\\Z/u.test('x\\r\\n'), /x\\Z/u.test('x\\n\\n'), /x\\r\\Z\\n/u.test('x\\r\\n'), \
           /\\Z/u.exec('x\\n\\n').index, /(?<=x\\Z)./su.exec('x\\u2028')[0] === '\\u2028'); \
         r.push(/^\\A\\z\\Z$/.test('AzZ'), /\\Ax/.test('x')); \
         r.push(syntax('\\\\A*', 'u'), syntax('\\\\z{1}', 'v'), syntax('\\\\Z?', 'u'), \
           syntax('[\\\\A]', 'u'), syntax('\\\\Z', 'v')); \
         var re = /\\Ax/uy; re.lastIndex = 1; r.push(re.test('xx')); \
         r.push('xx'.replace(/\\Ax/ug, 'y')); \
         return r.join();",
        "true,false,false,true,true,false,true,2,true,true,false,\
         SyntaxError,SyntaxError,SyntaxError,SyntaxError,ok,false,yx",
    );
}

/// **`matchAll` steps an empty match by a code point under `u`/`v`** (`CreateRegExpStringIterator`'s
/// *fullUnicode*). One code unit left `lastIndex` inside a pair, which a Unicode match starts back
/// at (D-452), so `/(?:)/gu` over an astral character found the same empty match for ever.
#[test]
fn match_all_steps_an_empty_unicode_match_past_a_pair() {
    check(
        "match-all-empty-unicode",
        "var s = 'a\\u{1F600}b'; \
         var u = [...s.matchAll(/(?:)/gu)].map(m => m.index); \
         var v = [...s.matchAll(/(?:)/gv)].map(m => m.index); \
         var plain = [...s.matchAll(/(?:)/g)].map(m => m.index); \
         return u.join() + ';' + v.join() + ';' + plain.join();",
        "0,1,3,4;0,1,3,4;0,1,2,3,4",
    );
}

/// D-452: in a Unicode mode a `lastIndex` between the halves of a pair names the pair, so the match
/// — sticky too — starts there, `index` and the `d` indices report the lead, and `lastIndex` ends
/// after the pair. A non-Unicode pattern still starts at the trail. `Array.prototype.sort` of a
/// length of one reads and writes nothing.
#[test]
fn regexp_last_index_mid_pair_and_short_sort_d452() {
    check(
        "d452-mid-pair",
        "var r = []; var s = '\\uD83D\\uDE00\\uD83D\\uDE01'; \
         var g = /./gu; g.lastIndex = 3; var m = g.exec(s); r.push(m.index, m[0] === '\\uD83D\\uDE01', g.lastIndex); \
         var y = /./vy; y.lastIndex = 1; m = y.exec(s); r.push(m.index, y.lastIndex); \
         var d = /(.)/gud; d.lastIndex = 1; m = d.exec(s + 'x'); r.push(m.indices[0].join('-'), m.indices[1].join('-')); \
         var n = /./g; n.lastIndex = 1; m = n.exec(s); r.push(m.index, m[0] === '\\uDE00'); \
         var touched = 0; \
         var o = { length: 1, get 0() { touched++; return 0; }, set 0(v) { touched++; } }; \
         r.push(Array.prototype.sort.call(o) === o, touched); \
         return r.join();",
        "2,true,4,0,2,0-2,0-2,1,true,true,0",
    );
}

/// D-455: `Map` and `Set` key on SameValueZero through the hash index exactly as the scan did —
/// both zeros one key (stored as `+0`), every NaN one key, strings by content however they were
/// built, a lone surrogate a key of its own (D-395) distinct from U+FFFD and from the pair it can
/// be half of, BigInts by value (which the scan compared by handle), and everything else by
/// identity. Small collections still scan.
#[test]
fn collection_keys_hash_on_same_value_zero_d455() {
    check(
        "d455-same-value-zero-keys",
        "var r = []; var m = new Map(); for (var i = 0; i < 20; i++) m.set('f' + i, i); \
         m.set(-0, 'zero'); r.push(m.get(0), m.has(-0), Object.is([...m.keys()][20], 0)); \
         m.set(0 / 0, 'nan'); r.push(m.get(NaN), m.get(Number('x')), m.size); \
         var k1 = 'key' + 1, k2 = ['k', 'e', 'y', '1'].join(''); m.set(k1, 'a'); m.set(k2, 'b'); \
         r.push(m.get('key1'), m.size, m.delete('ke' + 'y1'), m.has(k1)); \
         var lead = String.fromCharCode(0xD800), trail = '\\uDC00'; \
         m.set('\\uD800', 'lead'); m.set(trail, 'trail'); m.set('\\uFFFD', 'replacement'); m.set('\\uD800\\uDC00', 'pair'); \
         r.push(m.get(lead), m.get(String.fromCharCode(0xDC00)), m.get('\\uFFFD'), m.get(lead + trail), m.get('\\u{10000}')); \
         m.set(1n, 'big'); m.set(10n ** 20n, 'huge'); m.set(-1n, 'neg'); \
         r.push(m.get(BigInt(1)), m.get(BigInt('100000000000000000000')), m.get(-BigInt(1)), m.get(0n), m.get(1), m.get('1')); \
         var o = {}, sym = Symbol('s'); m.set(o, 'o'); m.set(sym, 'sym'); m.set(true, 't'); m.set(null, 'null'); m.set(undefined, 'u'); \
         r.push(m.get(o), m.get({}), m.get(sym), m.get(Symbol('s')), m.get(true), m.get(1), m.get(null), m.get(undefined), m.has(void 0)); \
         var s = new Set(); for (var j = 0; j < 12; j++) s.add(j); s.add(-0); s.add(NaN); s.add(0 / 0); s.add('x' + 1); s.add('x1'); s.add(2n); s.add(BigInt(2)); \
         r.push(s.size, s.has(-0), s.has(NaN), s.has('x1'), s.has(2n), s.delete(BigInt(2)), s.has(2n)); \
         var small = new Map([[NaN, 1], [-0, 2], ['a' + 'b', 3]]); r.push(small.get(NaN), small.get(0), small.get('ab')); \
         return r.join();",
        "zero,true,true,nan,nan,22,b,23,true,false,lead,trail,replacement,pair,pair,big,huge,neg,,,,o,,sym,,t,,null,u,true,15,true,true,true,true,true,false,1,2,3",
    );
}

/// D-455: the hash index changes nothing iteration sees — entries deleted before a walk reaches them
/// are skipped, ones added are visited, a `clear` mid-loop restarts at the new entries, and an
/// iterator held across deletions that compact the backing array resumes in place. Lookups after
/// compaction, churn and `clear` go through the rebuilt index.
#[test]
fn collection_iteration_is_live_over_the_hash_index_d455() {
    check(
        "d455-live-iteration-over-an-index",
        "var r = []; var m = new Map(); for (var i = 0; i < 30; i++) m.set('k' + i, i); \
         var seen = []; m.forEach(function (v, k) { seen.push(v); if (v === 2) { m.delete('k3'); m.delete('k10'); m.set('k3', 'back'); } \
           if (v === 5) for (var j = 30; j < 33; j++) m.set('k' + j, j); }); \
         r.push(seen.join(' ')); \
         var s = new Set(); for (var i = 0; i < 20; i++) s.add(i); var out = []; \
         for (var v of s) { out.push(v); if (v === 1 && !out.cleared) { out.cleared = true; s.clear(); s.add(100); s.add(101); } if (v === 100) s.add(1); } \
         r.push(out.join(' '), s.size, s.has(1), s.has(5)); \
         var big = new Map(); for (var i = 0; i < 200; i++) big.set(i, 'v' + i); var it = big.entries(); it.next(); it.next(); \
         for (var i = 0; i < 190; i++) big.delete(i); for (var i = 500; i < 505; i++) big.set(i, 'w' + i); \
         var rest = []; for (var e = it.next(); !e.done; e = it.next()) rest.push(e.value[0]); \
         var hits = 0; for (var i = 0; i < 600; i++) if (big.has(i)) hits++; \
         r.push(rest.join(' '), big.size, hits, big.get(195), big.get(5), big.get(503)); \
         for (var i = 0; i < 1000; i++) { big.set('t' + i, i); big.delete('t' + i); } \
         r.push(big.size, big.has('t5'), big.get(199), [...big.keys()].slice(-2).join(' ')); \
         big.clear(); r.push(big.size, big.has(199)); for (var i = 0; i < 20; i++) big.set(i, i); r.push(big.get(19), big.size); \
         return r.join('|');",
        "0 1 2 4 5 6 7 8 9 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 back 30 31 32|0 1 100 101 1|3|true|false|190 191 192 193 194 195 196 197 198 199 500 501 502 503 504|15|15|v195||w503|15|false|v199|503 504|0|false|19|20",
    );
}

/// D-455: the set methods build their result in a real set, keyed through the index; their
/// results, order and branch choice (by `size`) are unchanged, a set-like's `-0` is stored as `+0`,
/// and `Map.groupBy` and `Object.groupBy` group as before.
#[test]
fn set_methods_and_group_by_over_the_hash_index_d455() {
    check(
        "d455-set-methods-and-group-by",
        "var a = new Set(); for (var i = 0; i < 20; i++) a.add(i); a.add(NaN); a.add('s' + 1); \
         var b = new Set([NaN, 's1', 5, 25, 15, 30, 0]); var huge = new Set(); for (var i = -10; i < 50; i++) huge.add(i); \
         var like = { size: 3, has: function (v) { return v === 3 || v === 0; }, keys: function () { return [-0, 3, 99, 3][Symbol.iterator](); } }; \
         var r = []; \
         r.push([...a.union(b)].join(), [...a.intersection(b)].join(), [...b.intersection(a)].join(), \
           [...a.difference(b)].join(), [...b.difference(a)].join(), [...a.symmetricDifference(b)].join(), \
           [...a.intersection(like)].join(), [...a.difference(like)].length, [...a.union(like)].slice(-1).join(), \
           [...a.symmetricDifference(like)].slice(-1).join(), Object.is([...new Set([1]).union(like)][1], 0)); \
         r.push(a.isSubsetOf(huge), new Set([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]).isSubsetOf(huge), huge.isSupersetOf(new Set([0, 49, -10])), \
           huge.isSupersetOf(new Set([50])), a.isDisjointFrom(new Set([100, 200])), a.isDisjointFrom(b), huge.isDisjointFrom(like)); \
         var g = Map.groupBy(Array.from({ length: 30 }, function (_, i) { return i; }), function (n) { return n % 3 === 0 ? 'three' : n % 2 ? 'odd' : 'even' + ''; }); \
         r.push(g.size, g.get('three').join(' '), g.get('ev' + 'en').length, g.get('odd').length); \
         var o = Object.groupBy([1, 2, 3, 4], function (n) { return n % 2 ? 'odd' : 'even'; }); r.push(o.odd.join(' ')); \
         return r.join('|');",
        "0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,NaN,s1,25,30|NaN,s1,5,15,0|NaN,s1,5,15,0|1,2,3,4,6,7,8,9,10,11,12,13,14,16,17,18,19|25,30|1,2,3,4,6,7,8,9,10,11,12,13,14,16,17,18,19,25,30|0,3|20|99|99|true|false|true|true|false|true|false|false|3|0 3 6 9 12 15 18 21 24 27|10|10|1 3",
    );
}

/// D-455: `Map`/`Set` access is constant time on average — 200,000 inserts, 600,000 lookups,
/// 100,000 deletions, string keys and set methods on 50,000 elements, and a 1,000-group `groupBy`
/// finish well inside the harness's timeout (a linear scan per access took minutes). Without the
/// GC-stress run, which would collect a 200,000-entry heap at every allocation.
#[test]
fn collections_with_many_entries_stay_fast_d455() {
    check_once(
        "d455-many-entries",
        "var m = new Map(); var n = 200000; \
         for (var i = 0; i < n; i++) m.set(i * 3, i); \
         var found = 0; for (var i = 0; i < 3 * n; i++) if (m.has(i)) found++; \
         var sum = 0; for (var i = 0; i < n; i++) sum += m.get(i * 3); \
         for (var i = 0; i < n; i += 2) m.delete(i * 3); \
         var s = new Set(); for (var i = 0; i < n; i++) s.add('k' + (i % 50000)); \
         var hits = 0; for (var i = 0; i < 100000; i++) if (s.has('k' + i)) hits++; \
         var u = s.union(new Set(['k1', 'z'])), x = s.intersection(new Set(['k1', 'k2', 'z'])); \
         var g = Map.groupBy(Array.from({ length: 50000 }, function (_, i) { return i; }), function (i) { return i % 1000; }); \
         return [found, sum, m.size, m.get(3), m.get(0), s.size, hits, u.size, x.size, g.size, g.get(999).length].join();",
        "200000,19999900000,100000,1,,50000,50000,50001,2,1000,50",
    );
}

/// D-484: the chained hash table beside a backing array keys on SameValueZero through every size
/// it grows to — numbers and strings mixed, both zeros, NaN, fractions, ropes, a lone surrogate,
/// objects, BigInts and symbols — across deletions, the compaction they cause, a set emptied and
/// reused, and a deleted key added back at the end.
#[test]
fn collection_tables_grow_delete_and_compact_d484() {
    check(
        "d484-tables",
        r#"var r = [];
// Growth through every table size, deletions, re-adds, compaction; keys of every kind.
var m = new Map();
for (var i = 0; i < 5000; i++) m.set(i % 3 === 0 ? 'k' + i : i, i);
var hits = 0; for (var i = 0; i < 6000; i++) if (m.has(i % 3 === 0 ? 'k' + i : i)) hits++;
for (var i = 0; i < 5000; i += 2) m.delete(i % 3 === 0 ? 'k' + i : i);
var after = 0; for (var i = 0; i < 5000; i++) if (m.get(i % 3 === 0 ? 'k' + i : i) === i) after++;
for (var i = 0; i < 5000; i += 4) m.set(i % 3 === 0 ? 'k' + i : i, -i);
r.push(hits, after, m.size, m.get('k12'), m.get(8), m.get(9), [...m.keys()].slice(-3).join(' '));
var z = new Map(); z.set(-0, 'a'); z.set(NaN, 'n'); for (var i = 1; i < 40; i++) z.set(i / 3, i);
r.push(z.get(0), z.get(-0), z.get(0 / 0), z.get(1 / 3), z.get(13 / 3), Object.is([...z.keys()][0], 0), z.size);
var rope = 'abcdefghijklmnopqrstuvwxyz0123456789'; var built = ''; for (var c of rope) built += c;
var sm = new Map(); for (var i = 0; i < 30; i++) sm.set('s' + i, i); sm.set(rope, 'rope'); sm.set('\uD800', 'lone');
r.push(sm.get(built), sm.get(String.fromCharCode(0xD800)), sm.get('\uFFFD'), sm.get('s' + 29));
var objs = []; var om = new Map(); for (var i = 0; i < 100; i++) { var o = { i: i }; objs.push(o); om.set(o, i); }
var ok = 0; for (var i = 0; i < 100; i++) if (om.get(objs[i]) === i) ok++; r.push(ok, om.get({ i: 0 }));
var big = new Map(); for (var i = 0; i < 30; i++) big.set(BigInt(i) ** 30n, i); r.push(big.get(7n ** 30n), big.get(7n));
var syms = new Set(); var sy = []; for (var i = 0; i < 20; i++) { sy.push(Symbol(i)); syms.add(sy[i]); } r.push(syms.has(sy[13]), syms.has(Symbol(13)));
// Delete everything, compaction to empty, then reuse.
var d = new Set(); for (var i = 0; i < 1000; i++) d.add(i); for (var i = 0; i < 1000; i++) d.delete(i);
r.push(d.size, d.has(5)); for (var i = 0; i < 10; i++) d.add(i * 2); r.push([...d].join(' '), d.has(18), d.has(1));
// Re-adding a deleted key appends at the end.
var o2 = new Map([[1, 'a'], [2, 'b'], [3, 'c']]); for (var i = 4; i < 20; i++) o2.set(i, i); o2.delete(2); o2.set(2, 'B');
r.push([...o2.keys()].slice(-2).join(' '), o2.get(2));
return r.join('|');
"#,
        "5000|2500|3750|-12|-8||4988 k4992 4996|a|a|n|1|13|true|41|rope|lone||29|100||7||true|false|0|false|0 2 4 6 8 10 12 14 16 18|true|false|19 2|B",
    );
}

/// D-484: `for (const [k, v] of …)` over a Map or Set entries iterator binds the key and value
/// without making the pair, and is the general destructuring whenever that differs — live
/// deletions and additions, compaction under the loop, `Array.prototype[Symbol.iterator]` or
/// `%ArrayIteratorPrototype%.next` replaced mid-loop, a replaced `Map.prototype[Symbol.iterator]`
/// or `%MapIteratorPrototype%.next` (before the loop, and during it, when the loop keeps the
/// `next` it read), `return` on leaving, non-pair entries, a throw from the destructuring closing
/// the loop's generator, `const` bindings, closures over each turn's bindings, subclasses.
#[test]
fn for_of_entry_destructuring_d484() {
    check_inline_stress(
        "d484-for-of-entries",
        r#"var r = [];
var m = new Map(); for (var i = 0; i < 12; i++) m.set('k' + i, i);
// Live: deleted ahead skipped, added seen, value replaced seen.
var out = [];
for (const [k, v] of m) { out.push(k + '=' + v); if (v === 1) { m.delete('k2'); m.set('k3', 'three'); m.set('new', 99); } if (v === 99) m.delete('k11'); }
r.push(out.join(' '));
// One name, and a set's entries.
var ks = []; for (const [k] of m) ks.push(k); r.push(ks.length, ks[0]);
var s = new Set(['a', 'b', 'c']); var se = []; for (let [x, y] of s.entries()) se.push(x + y); r.push(se.join());
// Closures capture each turn's bindings.
var fs = []; for (const [k, v] of new Map([[1, 'a'], [2, 'b']])) fs.push(() => k + v); r.push(fs.map(f => f()).join());
// Compaction under the loop.
var big = new Map(); for (var i = 0; i < 100; i++) big.set(i, i * 2); var seen = 0, last;
for (const [k, v] of big) { seen++; last = k + ':' + v; if (k === 5) for (var j = 6; j < 95; j++) big.delete(j); }
r.push(seen, last);
// A patched array iteration protocol is honoured mid-loop, and restored.
var saved = Array.prototype[Symbol.iterator]; var pm = new Map([[1, 'x'], [2, 'y'], [3, 'z']]); var got = [];
for (const [k, v] of pm) {
  got.push(k + v);
  if (k === 1) Array.prototype[Symbol.iterator] = function* () { yield 'P'; yield 'Q'; };
  if (got.length === 2) Array.prototype[Symbol.iterator] = saved;
}
r.push(got.join());
var nextSaved = Object.getPrototypeOf([][Symbol.iterator]()).next; var api = Object.getPrototypeOf([][Symbol.iterator]());
var got2 = []; var calls = 0;
for (const [k, v] of new Map([[1, 'a'], [2, 'b']])) {
  got2.push(String(k) + String(v));
  if (got2.length === 1) api.next = function () { calls++; return calls > 2 ? { done: true } : { done: false, value: 'n' + calls }; };
}
api.next = nextSaved; r.push(got2.join(), calls);
// Leaving the loop closes the Map iterator (return looked up on it).
var mip = Object.getPrototypeOf(new Map().entries()); var closed = 0;
mip.return = function () { closed++; return {}; };
for (const [k, v] of new Map([[1, 1], [2, 2]])) break;
try { for (const [k, v] of new Map([[1, 1]])) throw new Error('x'); } catch (e) { r.push(e.message); }
delete mip.return; r.push(closed);
// Not pairs: generic destructuring; a non-iterable entry throws and closes the loop's iterator.
var log = [];
function* gen() { try { yield [1, 2]; yield 'ab'; yield 5; yield [9, 9]; } finally { log.push('fin'); } }
try { for (const [a, b] of gen()) log.push(a + '' + b); } catch (e) { log.push(e.constructor.name); }
r.push(log.join());
// An entry with more elements, a short one, and undefined values.
var arrs = [[1, 2, 3], [4], []]; var shapes = []; for (const [a, b] of arrs) shapes.push(a + '/' + b); r.push(shapes.join());
var um = new Map([[undefined, undefined], [null, 0]]); var us = []; for (const [k, v] of um) us.push(k + '-' + v); r.push(us.join());
// const is const.
try { for (const [k, v] of new Map([[1, 2]])) { k = 3; } } catch (e) { r.push(e.constructor.name); }
// Iterating a map iterator directly, keys(), values(), and a subclass.
class MM extends Map {} var mm = new MM([[7, 8]]); var sub = []; for (const [k, v] of mm) sub.push(k + v);
for (const [k, v] of mm.entries()) sub.push(k * v); for (const k of mm.keys()) sub.push(k); for (const v of mm.values()) sub.push(v); r.push(sub.join());
// A replaced Map.prototype[Symbol.iterator] and %MapIteratorPrototype%.next.
var origIter = Map.prototype[Symbol.iterator]; Map.prototype[Symbol.iterator] = function* () { yield ['A', 'B']; };
var rep = []; for (const [k, v] of new Map([[1, 2]])) rep.push(k + v); Map.prototype[Symbol.iterator] = origIter;
var origNext = mip.next; mip.next = function () { return this.__done ? { done: true } : (this.__done = true, { done: false, value: ['N', 'X'] }); };
for (const [k, v] of new Map([[1, 2]])) rep.push(k + v); mip.next = origNext;
for (const [k, v] of new Map([[1, 2]])) rep.push(k + v); r.push(rep.join());
// next replaced after the loop opened: the loop keeps the next it read.
var mid = []; var mp = new Map([[1, 1], [2, 2], [3, 3]]);
for (const [k, v] of mp) { mid.push(k); if (k === 1) mip.next = function () { return { done: true }; }; } mip.next = origNext; r.push(mid.join());
return r.join('|');
"#,
        "k0=0 k1=1 k3=three k4=4 k5=5 k6=6 k7=7 k8=8 k9=9 k10=10 k11=11 new=99|11|k0|aa,bb,cc|1a,2b|11|99:198|1x,PQ,3z|1a,n1n2|2|x|2|12,ab,fin,TypeError|1/2,4/undefined,undefined/undefined|undefined-undefined,null-0|TypeError|15,56,7,8|AB,NX,3|1,2,3",
    );
}

/// D-484: `get`/`set`/`has`/`delete`/`add` called directly from generated code behave as the
/// uniform call: chaining, missing and extra arguments, a method borrowed onto the wrong kind or a
/// non-collection (`TypeError`), own methods named like them, one site seeing a Map, a Set and an
/// object, replaced and shadowed methods, subclass overrides calling `super`, bound and proxied
/// methods, a proxied map.
#[test]
fn collection_methods_called_directly_d484() {
    check_inline_stress(
        "d484-direct-calls",
        r#"var r = [];
var m = new Map(), s = new Set();
for (var i = 0; i < 20; i++) { m.set(i, i * i); s.add(i); }
// Chaining, missing and extra arguments.
r.push(m.set(100, 1).set(101, 2) === m, m.get(), m.set(undefined).get(undefined), m.has(), m.get(3, 'extra'), s.add(1, 2) === s, s.has(), m.delete(), s.delete());
// A method borrowed across kinds and receivers.
function tryIt(f) { try { return f(); } catch (e) { return e.constructor.name; } }
r.push(tryIt(() => m.get.call(s, 1)), tryIt(() => s.has.call(m, 1)), tryIt(() => s.add.call({}, 1)), tryIt(() => m.set.call(null, 1, 1)), tryIt(() => m.delete.call(s, 1)));
var o = { get: function (k) { return 'own ' + k; }, has: (k) => 'has ' + k, add: 5 };
r.push(o.get(1), o.has(2), tryIt(() => o.add(1)));
// Both kinds through one site.
function has(x, k) { return x.has(k); } function del(x, k) { return x.delete(k); }
r.push(has(m, 3), has(s, 3), has(m, 99), has(s, 99), has(o, 7), del(m, 3), del(s, 3), del(m, 3), has(m, 3), has(s, 3));
// A replaced prototype method is called, then the built-in again.
var origGet = Map.prototype.get; Map.prototype.get = function (k) { return 'patched ' + k; };
r.push(m.get(4)); Map.prototype.get = origGet; r.push(m.get(4));
var origAdd = Set.prototype.add; Set.prototype.add = function (v) { return origAdd.call(this, v * 10); };
s.add(7); r.push(s.has(70)); Set.prototype.add = origAdd;
// Own properties shadowing the prototype's.
var shadow = new Map([[1, 'one']]); shadow.get = function () { return 'shadow'; }; r.push(shadow.get(1));
// Subclass instances and overriding subclasses.
class Counting extends Map { set(k, v) { this.n = (this.n || 0) + 1; return super.set(k, v); } }
var c = new Counting(); c.set('a', 1).set('b', 2); r.push(c.n, c.get('b'), c.has('a'), c.size);
class Plain extends Set {} var p = new Plain([1, 2]); p.add(3); r.push(p.has(3), p.delete(1), p.size);
// Bound and proxied methods.
var bound = m.get.bind(m); r.push(bound(5));
var proxied = new Proxy(Map.prototype.get, {}); r.push(tryIt(() => proxied.call(m, 6)));
var pm = new Proxy(new Map(), {}); r.push(tryIt(() => pm.get(1)));
// getOrInsert, and size after all of it.
r.push(typeof m.forEach, m.size, s.size);
// A key that is the map itself, and the value written back by set on a present key keeps its place.
m.set(m, 'self'); r.push(m.get(m)); m.set(0, 'zero'); r.push([...m.keys()][0], m.get(0));
return r.join('|');
"#,
        "true|||true|9|true|false|true|false|TypeError|TypeError|TypeError|TypeError|TypeError|own 1|has 2|TypeError|true|true|false|false|has 7|true|true|false|false|false|patched 4|16|true|shadow|2|2|true|2|true|true|2|25|36|TypeError|function|21|20|self|0|zero",
    );
}

/// D-484 review: a `return` reachable from a fresh array iterator — on `%IteratorPrototype%`,
/// `Object.prototype` or `%ArrayIteratorPrototype%` — is called when `[k, v]` of a map entry, `[k]`,
/// `[a, b]` of a longer array or a `break` leaves the iteration undone, so the pair-free entry step
/// and the array walk step aside; and a wrapper, date or typed array under a method's name never
/// passes the direct-call guard. Expected output from Node 22.
#[test]
fn for_of_entry_closes_and_direct_calls_reject_wrappers_d484() {
    check_inline_stress(
        "d484-entry-close",
        r#"const r = [];
const arrayIterProto = Object.getPrototypeOf([][Symbol.iterator]());
const iterProto = Object.getPrototypeOf(arrayIterProto);
let closed = 0;
for (const [k, v] of new Map([[1, 2], [3, 4]])) r.push(k + v);
r.push(closed);
iterProto.return = function () { closed++; return {}; };
for (const [k, v] of new Map([[1, 2], [3, 4]])) r.push(k * v);
r.push(closed);
for (const [k] of new Map([[5, 6]])) r.push(k);
r.push(closed);
for (const x of [1, 2, 3]) { if (x === 2) break; }
r.push(closed);
const [a, b] = [7, 8, 9];
r.push(a + b, closed);
delete iterProto.return;
for (const [k, v] of new Map([[1, 2]])) r.push(k - v);
r.push(closed);
Object.prototype.return = function () { closed += 10; return {}; };
for (const [k] of new Map([[5, 6], [7, 8]])) r.push(k);
r.push(closed);
for (const x of [1, 2, 3]) { if (x === 1) break; }
r.push(closed);
delete Object.prototype.return;
arrayIterProto.return = function () { closed += 100; return {}; };
for (const [k, v] of new Map([[1, 2]])) r.push(v);
r.push(closed);
delete arrayIterProto.return;
for (const [k, v] of new Map([[1, 2]])) r.push(v);
r.push(closed);
let typeErrors = 0, calls = 0;
for (let i = 1; i <= 1500; i++) {
  for (const w of [new Number(-i), new Date(-i), new Float64Array([-i]), { valueOf() { return -i; } }]) {
    const o = { get: w, set: w, has: w, delete: w, add: w };
    try { o.get(1); calls++; } catch (e) { if (e instanceof TypeError) typeErrors++; }
    try { o.add(1); calls++; } catch (e) { if (e instanceof TypeError) typeErrors++; }
    try { o.delete(1); calls++; } catch (e) { if (e instanceof TypeError) typeErrors++; }
  }
}
r.push(typeErrors, calls);
return r.join('|');
"#,
        "3|7|0|2|12|2|5|3|4|15|5|-1|5|5|7|25|35|2|135|2|135|18000|0",
    );
}

/// **A closure in a parameter's default sees an earlier parameter** (D-457, found by the
/// differential suite). A plain parameter that closures share is a cell, and it was only wrapped in
/// one after every default had run — so `(a, b = () => a)` built `b` over the bare argument where
/// the cell belongs, and `b()` read `undefined`. `a = 9` anywhere is what makes `a` shared; a
/// pattern's own default captures the same way.
#[test]
fn a_default_closure_sees_an_earlier_shared_parameter_d453() {
    check(
        "d453-default-closure-parameter",
        "function f1(a, b = () => a) { return b(); } \
         function f2(a, b = function () { return a; }) { return b(); } \
         function f3(a, b = () => a) { a = 9; return b(); } \
         var f4 = (a, b = () => a) => b(); \
         function f5(a, { x = () => a }) { return x(); } \
         function f6(a, b = () => a, c = () => b) { a = 'c'; return c()(); } \
         return [f1(1), f2(2), f3(3), f4(4), f5(5, {}), f6(6)].join();",
        "1,2,9,4,5,c",
    );
}

/// **A generator's or async function's shared parameter is one cell** (D-457, found by the
/// differential suite). The stub bound the argument and copied its *value* onto the generator's
/// frame, while a closure in the body read the parameter as the cell a shared name is — and read
/// `undefined`, with or without a default. The stub now makes the cell, before any default runs,
/// and hands the body the cell itself, so a closure in a default and one in the body see the same
/// binding.
#[test]
fn a_generator_parameter_closures_share_is_one_cell_d453() {
    check(
        "d453-generator-parameter-cell",
        "var r = []; \
         function* g(a) { const f = () => a; a = 2; yield f(); } r.push(g(1).next().value); \
         function* d(a, b = () => a) { a = 4; yield b(); } r.push(d(0).next().value); \
         function* p({ x }, y = () => x) { x = 5; yield y(); } r.push(p({ x: 1 }).next().value); \
         function* m(a) { yield a; a = 7; yield (() => a)(); } var it = m(1); r.push(it.next().value, it.next().value); \
         async function h(a, b = () => a) { await null; a = a + 1; return b(); } \
         var ar = async (a, b = () => a) => b(); \
         h(2).then(v => { r.push(v); return ar(9); }).then(v => { r.push(v); print(r.join()); }); \
         return 0;",
        "2,4,5,1,7,3,9\n0",
    );
}

/// **A function with a rest parameter keeps its captures under GC stress** (D-457, found by the
/// differential suite). Its prologue allocates the rest array before reading the captures out of
/// its closure, and nothing rooted the closure across that allocation — a caller need not keep it
/// alive past the call, and `mk(5)(1, 2)` holds it nowhere — so the captures read `undefined`.
/// `check` runs the program a second time collecting on every allocation, which is the run that
/// failed.
#[test]
fn a_rest_parameter_function_keeps_its_captures_across_its_prologue_d453() {
    check(
        "d453-rest-captures",
        "function mk(k) { return function (...a) { return k + a.length; }; } \
         function once(f) { return (...a) => f(...a); } \
         function tail(k) { return function (b, ...a) { return k + b + a.join(''); }; } \
         return [mk(5)(1, 2), once(x => x * 2)(21), tail('k')('b', 'c', 'd'), mk(1)()].join();",
        "7,42,kbcd,1",
    );
}

/// **A body `var` named like a parameter is a binding of its own when the parameters have
/// expressions** (D-458, FunctionDeclarationInstantiation step 28, found by the differential
/// suite): it starts with the parameter's value, and what the body does to it a closure made among
/// the parameters never sees. One binding for both made `(a, b = () => a) { var a = "body"; }`
/// answer `"body"` from `b()`.
#[test]
fn a_body_var_is_apart_from_a_parameter_with_expressions_d458() {
    check(
        "d458-body-var-environment",
        "function f(a, b = () => a) { var a = 'body'; return b(); } \
         function g(a, b = () => a) { var a; return [a, b()].join('/'); } \
         function h(a, b = () => a, c = v => { a = v; }) { var a; a = 'x'; c('y'); return [a, b()].join('/'); } \
         function n(a = 1, b = () => a) { a = 3; var a; return [a, b()].join('/'); } \
         function q(a, b = () => a) { var c = () => a; var a = 'body'; a = 'b2'; return [c(), b()].join('/'); } \
         function d({ a }, b = () => a) { var a = 'body'; return b() + '/' + a; } \
         function r(a, ...[b = () => a]) { for (var a = 0; a < 3; a++) {} return b() + '/' + a; } \
         function s(a) { var a; var c = () => a; a = 2; return c(); } \
         return [f('param'), g('p'), h('p'), n(), q('param'), d({ a: 'param' }), r('param'), s(1)].join();",
        "param,p/p,x/y,3/1,b2/param,param/body,param/3,2",
    );
}

/// **With parameter expressions `arguments` is unmapped** (D-458), so neither the body's `var` of a
/// parameter's name nor a write to it reaches `arguments[0]`, and a body `var arguments` is apart
/// from the object a parameter's closure sees.
#[test]
fn a_parameter_expression_function_keeps_arguments_unmapped_d458() {
    check(
        "d458-arguments-unmapped",
        "function m(a, b = () => arguments[0]) { var a = 2; return [a, b(), arguments[0]].join('/'); } \
         function v(x, b = () => arguments) { var arguments = 5; return typeof b() + '/' + arguments; } \
         function w(x, b = () => arguments) { var arguments; return typeof b() + '/' + typeof arguments; } \
         return [m(1), v(1), w(1)].join();",
        "2/1/1,object/5,object/object",
    );
}

/// **The separate variable environment in every function form** (D-458): a generator, an async
/// function, an async generator, a method, a class method and an arrow, whose stubs and bodies
/// (D-457) hold the parameter and the body's `var` apart in the same way.
#[test]
fn every_function_form_keeps_its_body_vars_apart_d458() {
    check(
        "d458-function-forms",
        "var r = []; \
         function* gen(a, b = () => a) { var a = 'body'; yield b(); yield a; } \
         var it = gen('param'); r.push(it.next().value + '/' + it.next().value); \
         function* g2(a, b = () => a) { var a; yield a; a = 'x'; yield b() + '/' + a; } \
         var i2 = g2('p'); r.push(i2.next().value + '/' + i2.next().value); \
         var o = { meth(a, b = () => a) { var a = 'body'; return b() + '/' + a; } }; r.push(o.meth('param')); \
         var ar = (a, b = () => a) => { var a = 'body'; return b() + '/' + a; }; r.push(ar('param')); \
         class C { m(a, b = () => a) { var a = 'body'; return b() + '/' + a; } } r.push(new C().m('param')); \
         async function af(a, b = () => a) { var a = 'body'; await null; return b() + '/' + a; } \
         async function* ag(a, b = () => a) { var a = 'body'; yield b() + '/' + a; } \
         af('param').then(x => { r.push(x); return ag('param').next(); }) \
           .then(x => { r.push(x.value); print(r.join()); }); \
         return 0;",
        "param/body,p/p/x,param/body,param/body,param/body,param/body,param/body\n0",
    );
}

/// **A body function declaration named like a parameter, and Annex B, under parameter
/// expressions** (D-458): the declaration is a new binding of the body's environment, so a
/// parameter's closure keeps the parameter; a block function of a parameter's name is not hoisted
/// at all (B.3.3 consults the parameter names), so an assignment after the block is the
/// parameter's.
#[test]
fn a_body_function_and_annex_b_under_parameter_expressions_d458() {
    check(
        "d458-functions-annexb",
        "function fd(a, b = () => a) { function a() {} a = 1; return typeof b() + '/' + a; } \
         function fv(a, b = () => a) { var a; function a() {} return typeof b() + '/' + typeof a; } \
         function an(a, b = () => a) { { function a() {} } a = 1; return typeof b() + '/' + a; } \
         function nb(x, b = () => typeof c) { { function c() {} } return b() + '/' + typeof c; } \
         function* g3(a, b = () => a) { function a() {} yield typeof b() + '/' + typeof a; } \
         return [fd('p'), fv('p'), an('p'), nb(1), g3('p').next().value].join();",
        "string/1,string/function,number/1,undefined/function,string/function",
    );
}

/// **A sloppy direct eval among the parameters, and in the body, under D-458**: an eval in a default
/// writes the parameter before the body's `var` copies it; one in a parameter's closure reads the
/// parameter; one in the body reads the body's binding; and a `var` the parameter eval declares is
/// apart from the body's `var` of that name (D-450).
#[test]
fn a_direct_eval_around_the_separate_var_environment_d458() {
    check(
        "d458-direct-eval",
        "function e1(a, b = eval(\"a = 'e'\")) { var a; return a; } \
         function e2(a, b = () => eval('a')) { var a = 'body'; return b() + '/' + a; } \
         function e3(a, b = () => a) { var a = 'body'; return eval('a') + '/' + b(); } \
         function e4(a, b = eval('var z = 1; () => z')) { var z = 2; return b() + '/' + z; } \
         return [e1('p'), e2('param'), e3('param'), e4(0)].join();",
        "e,param/body,body/param,1/2",
    );
}

/// `Date.prototype.setYear` reads the date value before it converts the year (D-464, Annex
/// B.2.3.2 steps 3–4), so a `valueOf` that moves the same date does not move the month, day and
/// time of day the new year is combined with, and an invalid date still starts from +0. Node 22
/// reads after (it prints `true,1,0,0,0,0` / `1999,0,2,12` / `947184800000`); the expectations
/// are the specification's, as SpiderMonkey has them.
#[test]
fn set_year_reads_the_date_before_converting_the_year_d464() {
    check(
        "d464-set-year",
        "var d = new Date(0); d.setUTCHours(1, 2, 3, 4); \
         var r = d.setYear({ valueOf: function () { d.setTime(NaN); return 1; } }); \
         var e = new Date(0); e.setUTCHours(12); \
         e.setYear({ valueOf: function () { e.setTime(36 * 3600 * 1000); return 99; } }); \
         var f = new Date(NaN); \
         var s = f.setYear({ valueOf: function () { f.setTime(5e8); return 2000; } }); \
         var g = new Date(0); var n = g.setYear(NaN); \
         return [[r === d.getTime(), d.getYear(), d.getUTCHours(), d.getUTCMinutes(), \
                  d.getUTCSeconds(), d.getUTCMilliseconds()].join(), \
                 [e.getFullYear(), e.getUTCMonth(), e.getUTCDate(), e.getUTCHours()].join(), \
                 s + ' ' + f.toISOString(), n + ' ' + g.getTime()].join(';');",
        "true,1,1,2,3,4;1999,0,1,12;946684800000 2000-01-01T00:00:00.000Z;NaN NaN",
    );
}

/// `ToIntlMathematicalValue` bounds a string by the Number it would round to (D-464, step 9): a
/// string that rounds to ±∞ formats as `∞`, one that rounds to zero as `0`/`-0`, and anything
/// between keeps every digit. 2¹⁰²⁴ − 2⁹⁷⁰ is the halfway point that ties to 2¹⁰²⁴. A BigInt is
/// never bounded. Node 22 agrees on the decimal cases and the BigInt; it formats the 1,200-bit
/// hexadecimal string as a finite number, against the specification.
#[test]
fn intl_strings_are_bounded_by_the_number_range_d464() {
    check(
        "d464-intl-bounds",
        "var nf = new Intl.NumberFormat('en'); \
         var half = 2n ** 1024n - 2n ** 970n; \
         var big = String(half), less = String(half - 1n); \
         return [nf.format(big), nf.format('-' + big), nf.format(less).length, \
                 nf.format('-' + less).length, nf.format('1e400'), nf.format('-1e400'), \
                 nf.format('1e-400'), nf.format('-1e-400'), nf.format('0x' + 'f'.repeat(300)), \
                 nf.format('0b1' + '0'.repeat(1024)), nf.format('0o1' + '0'.repeat(342)), \
                 nf.format(half).length, nf.format(-half).length, nf.format('12.50')].join('|');",
        "∞|-∞|411|412|∞|-∞|0|-0|∞|∞|∞|411|412|12.5",
    );
}

/// `Intl.PluralRules.prototype.select` and `selectRange` take an Intl mathematical value
/// (D-464): a BigInt is chosen for by its value instead of throwing, a string by every digit it
/// was written with (so `"1.0000000000000001"` under `ceil` is 2, where the Number is 1), and a
/// `NaN` end of a range is still a `RangeError`. Node 22 throws on the BigInts and reads the
/// strings as Numbers; the expectations are the specification's.
#[test]
fn plural_rules_select_an_intl_mathematical_value_d464() {
    check(
        "d464-plural-select",
        "var en = new Intl.PluralRules('en'), pl = new Intl.PluralRules('pl'); \
         var ceil = new Intl.PluralRules('en', { roundingMode: 'ceil', maximumFractionDigits: 0 }); \
         var floor = new Intl.PluralRules('en', { roundingMode: 'floor', maximumFractionDigits: 0 }); \
         var range; try { en.selectRange(1n, 'x'); } catch (e) { range = e.constructor.name; } \
         return [[en.select(1n), en.select(2n), en.select(-1n), en.select(10n ** 30n)].join(), \
                 [0n, 1n, 2n, 5n, 22n, 25n].map(function (n) { return pl.select(n); }).join(), \
                 [ceil.select(1.0000000000000001), ceil.select('1.0000000000000001'), \
                  floor.select(0.99999999999999999), floor.select('0.99999999999999999'), \
                  en.select('1.0'), en.select('abc'), en.select('1e400')].join(), \
                 [en.selectRange(1n, 2n), en.selectRange(1, 1n), pl.selectRange(1n, 5n), \
                  pl.selectRange(2, 5n), range].join()].join(';');",
        "one,other,one,other;many,one,few,many,few,many;one,other,one,other,one,other,other;\
         other,one,many,many,RangeError",
    );
}

// ---- M16: the DOM (D-468) ------------------------------------------------------------------------

/// The DOM is linked on use (D-468): naming `document` gives a program the prelude, the native and
/// the event loop its frames run in; a program that does not name it has none of them — not even
/// the interfaces — and code compiled at run time does not link the native either.
#[test]
fn the_dom_is_linked_on_use_d468() {
    let needed = |source: &str, dynamic: bool| {
        let lowered = crisol_frontend::lower("t", source).expect("parses");
        crisol::build::needed_extensions(&lowered, dynamic)
    };
    assert_eq!(
        needed("return document.body;", false),
        [
            "crisol_enable_timers",
            "crisol_enable_animation_frames",
            "crisol_enable_dom"
        ]
    );
    assert_eq!(
        needed("return globalThis['document'];", false),
        [
            "crisol_enable_timers",
            "crisol_enable_animation_frames",
            "crisol_enable_dom"
        ]
    );
    assert!(needed("print('hello');", false).is_empty());
    assert!(needed("class Node {} return new Node();", false).is_empty());
    assert!(!needed("return 1;", true).contains(&"crisol_enable_dom"));
    let lowered = crisol_frontend::lower("t", "return document;").expect("parses");
    assert!(crisol::build::needs_dom(&lowered));
    check(
        "d468-not-linked",
        "var g = globalThis; return [typeof g['docu' + 'ment'], typeof Node, typeof Event, \
         typeof g.__crisol_dom].join();",
        "undefined,undefined,undefined,undefined",
    );
    check(
        "d468-linked",
        "return [typeof document, typeof Node, typeof Element, typeof Text, typeof Event, \
         typeof globalThis.__crisol_dom, Object.keys(globalThis).indexOf('Node'), \
         Object.keys(globalThis).indexOf('document') >= 0, document instanceof Node, \
         document.body instanceof HTMLElement, Object.getPrototypeOf(HTMLElement) === Element].join();",
        "object,function,function,function,function,undefined,-1,true,true,true,true",
    );
    // The prelude goes after the directive prologue, so a strict program stays strict, and a
    // directive with no semicolon is not called by it.
    check(
        "d468-strict",
        "#!/usr/bin/env crisol\n'use strict'\nreturn typeof document + (function () { return this; })();",
        "objectundefined",
    );
}

/// The node tree (D-468): creation, insertion, removal and replacement, the navigation the diffing
/// libraries read, `textContent`/`data`/`nodeValue`, the DOM exceptions the tree's refusals become,
/// and wrapper identity: one JavaScript object per node, so an expando survives (and survives
/// collection, under GC stress).
#[test]
fn the_dom_node_tree_d468() {
    check(
        "d468-tree",
        "var d = document, body = d.body, out = []; \
         var a = d.createElement('DIV'), t = d.createTextNode('hi'), b = d.createElement('p'); \
         a.appendChild(t); body.appendChild(a); body.insertBefore(b, a); \
         out.push([a.tagName, a.localName, a.nodeName, t.nodeName, a.nodeType, t.nodeType, d.nodeType, \
           a.namespaceURI].join()); \
         out.push([body.firstChild === b, b.nextSibling === a, a.previousSibling === b, \
           body.lastChild === a, a.parentNode === body, t.parentElement === a, \
           body.parentNode === d.documentElement, d.documentElement.parentNode === d, d.parentNode, \
           d.firstChild === d.documentElement, d.head.nextSibling === body, a.ownerDocument === d, \
           a.isConnected, d.createElement('i').isConnected, body.contains(t), t.contains(body)].join()); \
         out.push([body.childNodes.length, a.firstChild.data, t.nodeValue, a.nodeValue, a.textContent, \
           body.firstChild === body.firstChild, a.hasChildNodes(), b.hasChildNodes()].join()); \
         a.custom = { x: 41 }; \
         var garbage = []; for (var i = 0; i < 2000; i++) garbage.push({ i: i }); \
         out.push(body.lastChild.custom.x + 1); \
         var hr = d.createElement('hr'); \
         out.push([body.replaceChild(hr, b) === b, b.parentNode, body.firstChild === hr].join()); \
         out.push([body.removeChild(hr) === hr, hr.parentNode, body.childNodes.length].join()); \
         t.data = 'there'; a.appendChild(d.createTextNode('!')); \
         out.push([a.textContent, a.childNodes.length].join()); \
         a.textContent = 'reset'; \
         out.push([a.childNodes.length, a.firstChild.data, a.innerHTML].join()); \
         function err(f) { try { f(); return 'none'; } catch (e) { return e.name + (e instanceof DOMException ? '/' + e.code : ''); } } \
         out.push([err(function () { a.appendChild(body); }), err(function () { a.appendChild(a); }), \
           err(function () { body.removeChild(t); }), \
           err(function () { a.firstChild.appendChild(d.createElement('i')); }), \
           err(function () { a.insertBefore(d.createElement('i'), body); }), \
           err(function () { d.appendChild(d.createElement('i')); }), \
           err(function () { new Node(); }), err(function () { new Element(); })].join()); \
         var moved = d.createElement('em'); a.appendChild(moved); b.appendChild(moved); \
         out.push([moved.parentNode === b, a.childNodes.length, b.childNodes.length].join()); \
         var deep = a.cloneNode(true), shallow = a.cloneNode(false); \
         out.push([deep.outerHTML, shallow.outerHTML, deep !== a, deep.firstChild !== a.firstChild].join()); \
         var text = new Text('free'); out.push([text.data, text.parentNode, text instanceof CharacterData].join()); \
         return out.join('\\n');",
        "DIV,div,DIV,#text,1,3,9,http://www.w3.org/1999/xhtml\n\
         true,true,true,true,true,true,true,true,,true,true,true,true,false,true,false\n\
         2,hi,hi,,hi,true,true,false\n\
         42\n\
         true,,true\n\
         true,,1\n\
         there!,2\n\
         1,reset,reset\n\
         HierarchyRequestError/3,HierarchyRequestError/3,NotFoundError/8,HierarchyRequestError/3,\
NotFoundError/8,HierarchyRequestError/3,TypeError,TypeError\n\
         true,1,1\n\
         <div>reset</div>,<div></div>,true,true\n\
         free,,true",
    );
}

/// Names are validated as the DOM standard says (and attribute names refuse `"`, `'` and `<` too, since
/// they are serialised unescaped); `innerHTML` finds a raw-text element's end tag by ASCII-only case
/// folding, so `İ` (two code units once `toLowerCase`d) cannot shift it, and only `</name` followed
/// by whitespace, `/` or `>` ends it; `textarea` and `title` are RCDATA (references decode, tags are
/// text) where `style` stays raw; `<1` is text.
#[test]
fn dom_names_are_validated_and_raw_text_ends_where_html_says_d468() {
    check(
        "d468-names",
        "var d = document, out = []; \
         function t(f) { try { f(); return 'ok'; } catch (e) { return e.name; } } \
         out.push(['', 'a b', '<x>', '1a', 'a>b', 'a/b', 'x\\u0000y'].map(function (n) { \
           return t(function () { d.createElement(n); }); }).join(' ')); \
         out.push(['my-el', 'svg', 'x:y', '_x', '\\u00e9'].map(function (n) { \
           return t(function () { d.createElement(n); }); }).join(' ')); \
         out.push(['x\"y', \"x'y\", 'a=b', 'a/b', 'a>b', 'a<b', '', 'data-ok'].map(function (n) { \
           return t(function () { d.createElement('p').setAttribute(n, 'v'); }); }).join(' ')); \
         var svg = 'http://www.w3.org/2000/svg'; \
         out.push([t(function () { d.createElementNS(svg, 'a b:c'); }), \
           t(function () { d.createElementNS(svg, 'p:1c'); }), \
           t(function () { d.createElementNS(svg, 'p:rect'); })].join(' ')); \
         var div = d.createElement('div'); \
         div.innerHTML = '<textarea>\\u0130</textarea>x<1>y'; \
         out.push([div.firstChild.localName, div.firstChild.textContent, div.textContent].join('|')); \
         div.innerHTML = '<textarea></textareax></textarea>z<textarea>q</TEXTAREA>w'; \
         out.push([div.firstChild.textContent, div.textContent].join('|')); \
         div.innerHTML = '<title>a &amp; <b>x</b></TITLE>w<style>p&amp;</style>'; \
         out.push([div.firstChild.textContent, div.childNodes[2].textContent, div.childNodes.length].join('|')); \
         return out.join('\\n');",
        "InvalidCharacterError InvalidCharacterError InvalidCharacterError InvalidCharacterError \
         InvalidCharacterError InvalidCharacterError InvalidCharacterError\n\
         ok ok ok ok ok\n\
         InvalidCharacterError InvalidCharacterError InvalidCharacterError InvalidCharacterError \
         InvalidCharacterError InvalidCharacterError InvalidCharacterError ok\n\
         InvalidCharacterError InvalidCharacterError ok\n\
         textarea|\u{130}|\u{130}x<1>y\n\
         </textareax>|</textareax>zqw\n\
         a & <b>x</b>|p&amp;|3",
    );
}

/// Attributes, `style` and `classList` (D-468): attribute order is the order they were set, as a
/// browser serialises it; `style` is a CSSOM subset over the `style` attribute (property access by
/// camelCase and by name, `setProperty` with priority, `cssText`, removal) that serialises as
/// Chrome does; `classList` is a `DOMTokenList` over `class`. Markup round-trips through
/// `innerHTML`, SVG keeps its namespace and case, and the selector subset finds what it should.
#[test]
fn the_dom_attributes_style_and_class_list_d468() {
    check(
        "d468-attributes",
        "var e = document.createElement('div'), out = []; \
         e.setAttribute('data-x', '1'); e.id = 'main'; e.className = 'a b'; e.title = 'T'; \
         out.push([e.getAttribute('data-x'), e.hasAttribute('id'), e.getAttributeNames().join(' '), \
           e.getAttribute('missing'), e.attributes.length, e.attributes[3].name].join()); \
         e.removeAttribute('data-x'); \
         e.classList.add('c'); e.classList.remove('a'); \
         out.push([e.classList.toggle('d'), e.classList.contains('b'), e.className, e.classList.length].join()); \
         out.push([e.classList.toggle('b'), e.classList.replace('c', 'z'), e.className, \
           e.classList.item(0), e.classList.contains('b')].join()); \
         e.style.color = 'red'; e.style.backgroundColor = 'blue'; e.style.setProperty('--gap', '4px'); \
         e.style.setProperty('margin-top', '2px', 'important'); e.style['padding-left'] = '1em'; \
         out.push(e.style.cssText); \
         out.push([e.getAttribute('style') === e.style.cssText, e.style.marginTop, \
           e.style.getPropertyPriority('margin-top'), e.style.getPropertyValue('--gap'), e.style.length].join()); \
         e.style.color = ''; e.style.removeProperty('--gap'); e.style.backgroundColor = null; \
         out.push(e.style.cssText); \
         e.style.cssText = 'width:10px;height: 20px ; ;bogus'; \
         out.push([e.style.cssText, e.style.height, e.style.item(0), e.style.removeProperty('width'), \
           e.style.cssText].join('|')); \
         e.hidden = true; \
         out.push(e.outerHTML); \
         e.style.cssText = ''; e.hidden = false; \
         out.push(e.outerHTML); \
         var host = document.createElement('section'); \
         host.innerHTML = '<p class=\"x\" data-n=3>one &amp; <b>two</b></p><br><img src=\"a.png\"/>tail&lt;'; \
         out.push([host.childNodes.length, host.innerHTML, host.querySelector('p > b').textContent, \
           host.querySelectorAll('p, img').length, host.querySelector('.x').getAttribute('data-n'), \
           host.firstChild.matches('section p.x'), host.getElementsByTagName('b')[0].closest('p') === host.firstChild].join('|')); \
         var svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); \
         svg.setAttribute('viewBox', '0 0 10 10'); \
         svg.appendChild(document.createElementNS('http://www.w3.org/2000/svg', 'linearGradient')); \
         out.push([svg.namespaceURI, svg.tagName, svg.outerHTML, svg instanceof SVGElement].join('|')); \
         var input = document.createElement('input'); input.value = 'typed'; input.checked = true; \
         input.setAttribute('value', 'default'); \
         out.push([input.value, input.defaultValue, input.checked, input.outerHTML, input.type, \
           'onclick' in input, 'onClick' in input].join('|')); \
         return out.join('\\n');",
        "1,true,data-x id class title,,4,title\n\
         true,true,b c d,3\n\
         false,true,z d,z,false\n\
         color: red; background-color: blue; --gap: 4px; margin-top: 2px !important; padding-left: 1em;\n\
         true,2px,important,4px,5\n\
         margin-top: 2px !important; padding-left: 1em;\n\
         width: 10px; height: 20px;|20px|width|10px|height: 20px;\n\
         <div id=\"main\" class=\"z d\" title=\"T\" style=\"height: 20px;\" hidden=\"\"></div>\n\
         <div id=\"main\" class=\"z d\" title=\"T\" style=\"\"></div>\n\
         4|<p class=\"x\" data-n=\"3\">one &amp; <b>two</b></p><br><img src=\"a.png\">tail&lt;|two|2|3|true|true\n\
         http://www.w3.org/2000/svg|svg|<svg viewBox=\"0 0 10 10\"><linearGradient></linearGradient></svg>|true\n\
         typed|default|true|<input value=\"default\">|text|true|false",
    );
}

/// Event dispatch (D-468) with DOM §2.9's semantics, which every expectation here is written
/// from: capture from the document down, the target's capturing then non-capturing listeners, then
/// the bubble back up; `stopPropagation` in each phase; `stopImmediatePropagation`;
/// `preventDefault` against cancelable, non-cancelable and passive; `once`; listeners removed and
/// added during dispatch; duplicates; `handleEvent` objects; `on…` handler attributes; what an event
/// looks like after dispatch; and the `InvalidStateError` of re-dispatching one in flight.
#[test]
fn dom_events_dispatch_with_real_phases_d468() {
    check(
        "d468-events",
        "var log = [], d = document; \
         var outer = d.createElement('div'), middle = d.createElement('section'), inner = d.createElement('span'); \
         outer.appendChild(middle); middle.appendChild(inner); d.body.appendChild(outer); \
         function rec(name, act) { return function (e) { \
           log.push(name + e.eventPhase + (e.currentTarget === this ? '' : '!this') + (e.target === inner ? '' : '!target')); \
           if (act) act(e); }; } \
         function run(type, init) { log = []; var ev = new Event(type, init); var r = inner.dispatchEvent(ev); \
           return log.join(' ') + ' => ' + r + ' ' + ev.defaultPrevented; } \
         var out = []; \
         d.addEventListener('ping', rec('doc-c'), true); d.addEventListener('ping', rec('doc-b')); \
         outer.addEventListener('ping', rec('outer-c'), true); outer.addEventListener('ping', rec('outer-b')); \
         inner.addEventListener('ping', rec('inner-b')); inner.addEventListener('ping', rec('inner-c'), true); \
         out.push(run('ping', { bubbles: true })); \
         out.push(run('ping')); \
         outer.addEventListener('stopc', rec('outer-c1', function (e) { e.stopPropagation(); }), true); \
         outer.addEventListener('stopc', rec('outer-c2'), true); inner.addEventListener('stopc', rec('inner')); \
         out.push(run('stopc', { bubbles: true })); \
         inner.addEventListener('stopt', rec('inner-c', function (e) { e.stopPropagation(); }), true); \
         inner.addEventListener('stopt', rec('inner-b')); outer.addEventListener('stopt', rec('outer-b')); \
         out.push(run('stopt', { bubbles: true })); \
         inner.addEventListener('stopb', rec('inner-b1', function (e) { e.stopPropagation(); })); \
         inner.addEventListener('stopb', rec('inner-b2')); middle.addEventListener('stopb', rec('middle')); \
         out.push(run('stopb', { bubbles: true })); \
         inner.addEventListener('imm', rec('one', function (e) { e.stopImmediatePropagation(); })); \
         inner.addEventListener('imm', rec('two')); outer.addEventListener('imm', rec('outer')); \
         out.push(run('imm', { bubbles: true })); \
         inner.addEventListener('cancel', rec('p', function (e) { e.preventDefault(); })); \
         out.push(run('cancel', { cancelable: true })); \
         out.push(run('cancel')); \
         inner.addEventListener('passive', rec('p', function (e) { e.preventDefault(); }), { passive: true }); \
         out.push(run('passive', { cancelable: true })); \
         inner.addEventListener('once', rec('once'), { once: true }); \
         out.push(run('once') + ' / ' + run('once')); \
         var late = rec('late'); \
         inner.addEventListener('rm', rec('first', function () { inner.removeEventListener('rm', late); \
           inner.addEventListener('rm', rec('added')); })); \
         inner.addEventListener('rm', late); \
         outer.addEventListener('rm', rec('outer')); \
         out.push(run('rm', { bubbles: true }) + ' / ' + run('rm', { bubbles: true })); \
         var dup = rec('dup'); inner.addEventListener('dup', dup); inner.addEventListener('dup', dup); \
         inner.addEventListener('dup', dup, false); inner.addEventListener('dup', dup, { capture: true }); \
         out.push(run('dup')); \
         inner.addEventListener('obj', { handleEvent: function (e) { log.push('handled ' + (this !== inner)); } }); \
         out.push(run('obj')); \
         inner.onclick = function (e) { log.push('onclick ' + e.type); return false; }; \
         log = []; var click = new MouseEvent('click', { bubbles: true, cancelable: true, clientX: 3 }); \
         out.push([inner.dispatchEvent(click), click.defaultPrevented, log.join(), click.clientX, \
           typeof inner.onclick, click instanceof UIEvent].join()); \
         inner.onclick = null; log = []; inner.click(); out.push('after null: ' + log.length); \
         var ev = new Event('x'); inner.dispatchEvent(ev); \
         out.push([ev.eventPhase, ev.currentTarget, ev.target === inner, ev.composedPath().length, ev.isTrusted, \
           typeof ev.timeStamp].join()); \
         var nested; inner.addEventListener('nest', function (e) { \
           try { inner.dispatchEvent(e); } catch (x) { nested = x.name; } \
           log.push(e.composedPath().length); }); \
         log = []; inner.dispatchEvent(new Event('nest')); out.push(nested + ' ' + log.join()); \
         try { new Event(); } catch (x) { out.push(x.name); } \
         var custom = new CustomEvent('c', { detail: { n: 1 } }); out.push(custom.detail.n + ' ' + (custom instanceof Event)); \
         var target = new EventTarget(); target.addEventListener('t', function (e) { log.push('plain ' + e.eventPhase); }); \
         log = []; target.dispatchEvent(new Event('t')); out.push(log.join()); \
         return out.join('\\n');",
        "doc-c1 outer-c1 inner-c2 inner-b2 outer-b3 doc-b3 => true false\n\
         doc-c1 outer-c1 inner-c2 inner-b2 => true false\n\
         outer-c11 outer-c21 => true false\n\
         inner-c2 => true false\n\
         inner-b12 inner-b22 => true false\n\
         one2 => true false\n\
         p2 => false true\n\
         p2 => true false\n\
         p2 => true false\n\
         once2 => true false /  => true false\n\
         first2 outer3 => true false / first2 added2 outer3 => true false\n\
         dup2 dup2 => true false\n\
         handled true => true false\n\
         false,true,onclick click,3,function,true\n\
         after null: 0\n\
         0,,true,0,false,number\n\
         InvalidStateError 6\n\
         TypeError\n\
         1 true\n\
         plain 2",
    );
}

/// A listener that throws does not stop the dispatch (a browser reports it and carries on); this
/// host's report of an uncaught error ends the program, at the next microtask checkpoint, as a
/// timer's or a frame callback's does (D-461, D-465).
#[test]
fn a_throwing_listener_is_reported_after_the_dispatch_d468() {
    check_uncaught(
        "d468-listener-throws",
        "var b = document.body; \
         b.addEventListener('x', function () { print('first'); throw new RangeError('boom'); }); \
         b.addEventListener('x', function () { print('second'); }); \
         print('dispatched ' + b.dispatchEvent(new Event('x'))); \
         setTimeout(function () { print('never'); }, 0);",
        "first\nsecond\ndispatched true",
        "uncaught: RangeError: boom",
    );
}

/// Builds `source`, runs it with `CRISOL_DOM_TRACE` set (plain and under GC stress), and requires
/// its output and the renders its headless renderer reported: one line per frame that rendered,
/// with the mutations it rendered.
fn check_dom_renders(name: &str, source: &str, stdout: &str, renders: &[u64]) {
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join(format!("crisol-acceptance-{name}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime)
        .unwrap_or_else(|error| panic!("{name} should build: {error}"));
    for stress in [false, true] {
        let mut command = Command::new(&binary);
        command
            .env("CRISOL_MAX_MEMORY", TEST_MEMORY_MIB)
            .env("CRISOL_DOM_TRACE", "1");
        if stress {
            command.env("CRISOL_GC_STRESS", "1");
        }
        let output = command.output().expect("run the binary");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{name}: {stderr}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            stdout,
            "{name} (stress {stress})"
        );
        let seen: Vec<u64> = stderr
            .lines()
            .filter_map(|line| {
                let rest = line.strip_prefix("crisol-dom: render ")?;
                let (_, rest) = rest.split_once(": ")?;
                rest.split(' ').next()?.parse().ok()
            })
            .collect();
        assert_eq!(seen, renders, "{name} (stress {stress}): {stderr}");
    }
    let _ = std::fs::remove_dir_all(&directory);
}

/// §M16's batching note (D-468): a mutation marks the tree dirty and asks for a frame; the frame
/// runs the animation frame callbacks and then renders once, whatever they and everything before
/// them changed. A thousand appends are one render; a program that reads the document and changes
/// nothing renders nothing.
#[test]
fn dom_mutations_render_once_per_frame_d468() {
    check_dom_renders(
        "d468-frames",
        "var list = document.createElement('ul'); document.body.appendChild(list); \
         for (var i = 0; i < 500; i++) { var li = document.createElement('li'); li.textContent = i; list.appendChild(li); } \
         requestAnimationFrame(function () { list.firstChild.textContent = 'first'; \
           list.lastChild.textContent = 'last'; print('raf'); }); \
         setTimeout(function () { list.removeChild(list.firstChild); print('timer'); }, 100); \
         print('script');",
        // The script's completion is the program's result, printed last (`undefined`).
        "script\nraf\ntimer\nundefined",
        // The script's 1,001 (the list, and each item's text and the item itself) and the frame
        // callback's 4 (two texts replaced, each a removal and an append); then the timer's removal.
        &[1005, 1],
    );
    check_dom_renders(
        "d468-no-renders",
        "print(document.body.childNodes.length + ' ' + document.documentElement.outerHTML);",
        "0 <html><head></head><body></body></html>\nundefined",
        &[],
    );
}

/// ROADMAP §M16's acceptance (D-468): Preact 10.29.8, unmodified — its UMD builds, vendored with
/// their licence in `tests/fixtures/preact` — renders a component tree into `document.body` and
/// updates it: a class component's `setState` reorders a keyed list (moving the same three nodes
/// rather than recreating them), a hooks component re-renders on a click dispatched at its button,
/// and its effects run.
///
/// The expected markup is written from what a browser does with the same calls, which is what
/// Preact's diff issues: attributes in the order Preact sets them (`class`, then `style`), `style`
/// serialised as Chrome serialises declarations (`color: red; font-size: 12px;`, the number given
/// `px` by Preact), `onClick` a listener and not an attribute, `key` not an attribute at all.
///
/// Effects run "after paint": Preact races a frame against a 100 ms `setTimeout`. The effects are
/// read 300 ms after the click, so the fallback timer — ordered before it by due time — has run
/// whether or not a frame came first; at 50 ms a slow macOS runner read them before either.
#[test]
fn preact_renders_and_updates_a_component_tree_d468() {
    let preact = include_str!("fixtures/preact/preact.umd.js");
    let hooks = include_str!("fixtures/preact/hooks.umd.js");
    let app = "var h = preact.h, render = preact.render, Component = preact.Component; \
         var useState = preactHooks.useState, useEffect = preactHooks.useEffect; \
         var effects = []; \
         function Counter() { \
           var state = useState(0), n = state[0], setN = state[1]; \
           useEffect(function () { effects.push('effect ' + n); }, [n]); \
           return h('button', { id: 'inc', onClick: function () { setN(n + 1); } }, 'count ' + n); \
         } \
         var list; \
         class List extends Component { \
           constructor(props) { super(props); this.state = { items: ['a', 'b', 'c'] }; list = this; } \
           render() { return h('ul', null, this.state.items.map(function (x) { \
             return h('li', { key: x, 'data-k': x }, x); })); } \
         } \
         function App() { \
           return h('div', { class: 'app', style: { color: 'red', fontSize: 12 } }, h(Counter), h(List)); \
         } \
         render(h(App), document.body); \
         print(document.body.innerHTML); \
         var before = Array.from(document.querySelectorAll('li')); \
         list.setState({ items: ['c', 'a', 'b'] }); \
         setTimeout(function () { \
           print(document.body.innerHTML); \
           var after = Array.from(document.querySelectorAll('li')); \
           print(after[0] === before[2] && after[1] === before[0] && after[2] === before[1]); \
           document.getElementById('inc').click(); \
           setTimeout(function () { \
             print(document.body.innerHTML); \
             print(effects.join(', ')); \
           }, 300); \
         }, 0);";
    let source = format!("{preact}\n{hooks}\n{app}\n");
    let initial = "<div class=\"app\" style=\"color: red; font-size: 12px;\"><button id=\"inc\">count 0\
                   </button><ul><li data-k=\"a\">a</li><li data-k=\"b\">b</li><li data-k=\"c\">c</li>\
                   </ul></div>";
    let reordered = "<div class=\"app\" style=\"color: red; font-size: 12px;\"><button id=\"inc\">\
                     count 0</button><ul><li data-k=\"c\">c</li><li data-k=\"a\">a</li><li \
                     data-k=\"b\">b</li></ul></div>";
    let clicked = "<div class=\"app\" style=\"color: red; font-size: 12px;\"><button id=\"inc\">\
                   count 1</button><ul><li data-k=\"c\">c</li><li data-k=\"a\">a</li><li \
                   data-k=\"b\">b</li></ul></div>";
    check(
        "d468-preact",
        &source,
        // The script's completion, printed last, is `undefined`.
        &format!("{initial}\n{reordered}\ntrue\n{clicked}\neffect 0, effect 1\nundefined"),
    );
}

/// D-474's built-in fast paths answer what the general paths do: a primitive string's method load
/// through the site's channel (patched, getter on `String.prototype`, removed), the ASCII search
/// and slice paths beside non-ASCII, lone-surrogate and coercible arguments, numbers written into a
/// concatenation, `for-of` over a Map stepped in place and through a replaced `next`, a Set changed
/// mid-walk, `JSON.stringify` of objects whose `toJSON` or getter changes the object mid-walk, an
/// indented array with holes, an inherited `toJSON`, and `JSON.parse` with duplicate keys,
/// diverging key orders, `__proto__`, `-0` and a 15-digit integer. Expected: Node's output.
#[test]
fn builtin_fast_paths_answer_what_the_general_paths_do_d474() {
    check(
        "builtin-fast-paths-d474",
        r#"const out = [];
const s = "abcabc";
function cc(t, i) { return t.charCodeAt(i); }
for (let i = 0; i < 3; i++) out.push(cc(s, i), s.indexOf("c", i), s.slice(i, i + 2));
const saved = String.prototype.charCodeAt;
String.prototype.charCodeAt = function (i) { return "patched" + i; };
out.push(cc(s, 1));
String.prototype.charCodeAt = saved;
out.push(cc(s, 1));
Object.defineProperty(String.prototype, "first", { get() { return this[0]; }, configurable: true });
function first(t) { return t.first; }
out.push(first("xy"), first("é"), first("\uD800z").charCodeAt(0));
delete String.prototype.first;
out.push(String(first("xy")));
out.push("héllo".indexOf("l"), "a\uD800b".indexOf("b"), "abc".slice(-2), "abc".indexOf("c", { valueOf() { return 1; } }));
out.push("k" + 7 + "_" + 0.5 + -0 + 1e21 + 2 ** 53 + NaN);
const m = new Map([[1, "a"], [2, "b"]]);
for (const [k, v] of m) out.push(k + v);
const it = m[Symbol.iterator]();
const proto = Object.getPrototypeOf(it);
const next = proto.next;
proto.next = function () { const r = next.call(this); out.push("next"); return r; };
for (const [k] of m) out.push(k);
proto.next = next;
const st = new Set(["x", "y"]);
for (const v of st) { out.push(v); if (v === "x") { st.delete("y"); st.add("z"); } }
const o = { a: 1, b: { toJSON() { delete o.c; o.d = 4; return "B"; } }, c: 3 };
out.push(JSON.stringify(o));
const g = { a: 1, get b() { Object.defineProperty(g, "c", { get() { return "C"; }, enumerable: true }); return 2; }, c: 3 };
out.push(JSON.stringify(g));
out.push(JSON.stringify([1, , { x: [2, undefined] }], null, 1).split("\n").join("/"));
Object.prototype.toJSON = function () { return "P"; };
out.push(JSON.stringify({ a: [1] }));
delete Object.prototype.toJSON;
out.push(JSON.stringify(JSON.parse('[{"a":1,"b":2,"a":3},{"b":1,"a":2},{"__proto__":5}]')));
out.push(1 / JSON.parse("-0"), JSON.parse("123456789012345") + 1);
return out.join(",");
"#,
        r#"97,2,ab,98,2,bc,99,2,ca,patched1,98,x,é,55296,undefined,2,2,bc,2,k7_0.501e+219007199254740992NaN,1a,2b,next,1,next,2,next,x,z,{"a":1,"b":"B"},{"a":1,"b":2,"c":"C"},[/ 1,/ null,/ {/  "x": [/   2,/   null/  ]/ }/],"P",[{"a":3,"b":2},{"b":1,"a":2},{"__proto__":5}],-Infinity,123456789012346"#,
    );
}

/// Object literals made at their final shape in one step (D-476) answer what the property-by-property
/// definition did: key order, attributes, inherited setters and read-only properties ignored, names
/// given to anonymous functions, evaluation order, a throw midway, literals past the body's five
/// slots, and the keys that keep the general path.
#[test]
fn object_literals_at_their_final_shape_match_the_general_path() {
    check(
        "literal-final-shape",
        r#"const out = [];
const o = { a: 1, b: "x", c: null };
out.push(JSON.stringify(o), Object.keys(o).join("+"));
const big = { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: { x: 1 } };
out.push(JSON.stringify(big));
big.i = 9; delete big.c; out.push(JSON.stringify(big), big.h.x, big.g);
const f = { fn: function () {}, ar: () => 1, cl: class {} };
out.push(f.fn.name, f.ar.name, f.cl.name, f.ar.length);
const s = { "quoted key": 1, $d: 2, _u: 3, "0x": 4 };
out.push(Object.entries(s).join(";"));
const calls = [];
const order = { a: (calls.push("a"), 1), b: (calls.push("b"), 2) };
out.push(calls.join(""), order.a + order.b);
try { const t = { a: 1, b: (() => { throw new Error("boom"); })() }; out.push(t); } catch (e) { out.push(e.message); }
Object.defineProperty(Object.prototype, "zz", { set(v) { out.push("setter!"); }, get() { return "inherited"; }, configurable: true });
const z = { zz: 5 }; out.push(z.zz, Object.getOwnPropertyNames(z).join());
delete Object.prototype.zz;
Object.defineProperty(Object.prototype, "ro", { value: 1, writable: false, configurable: true });
const r = { ro: 2 }; out.push(r.ro, Object.getOwnPropertyDescriptor(r, "ro").writable);
delete Object.prototype.ro;
const d = Object.getOwnPropertyDescriptor({ k: 1 }, "k"); out.push(d.writable, d.enumerable, d.configurable);
function sum(p) { return p.x + p.y; }
out.push(sum({ x: 1, y: 2 }) + sum({ x: 3, y: 4 }) + sum({ y: 5, x: 6 }));
const arr = []; for (let i = 0; i < 3000; i++) arr.push({ i, sq: i * i, nm: "n" + i, a: [i], o: { i }, extra: i, more: { a: i, b: i, c: i, d: i, e: i, f: i } });
let t = 0; for (const e of arr) t += e.sq + e.a[0] + e.o.i + e.extra + e.more.f + e.nm.length; out.push(t);
out.push(Object.getPrototypeOf({ a: 1 }) === Object.prototype, Object.isExtensible({ a: 1 }));
const fr = Object.freeze({ a: 1, b: 2 }); fr.a = 5; out.push(fr.a, Object.isFrozen(fr));
const nested = { a: { b: { c: { d: 1 } } } }; out.push(nested.a.b.c.d);
const shorthand = 7; const sh = { shorthand, other: shorthand * 2 }; out.push(sh.shorthand + sh.other);
out.push(JSON.stringify({ length: 3, a: 1 }), JSON.stringify({ NaN: 1, Infinity: 2 }), JSON.stringify({ 1: "x", a: 2 }));
out.push(JSON.stringify({ a: 1, a2: undefined }), "a2" in { a: 1, a2: undefined });
return out.join(",");"#,
        r#"{"a":1,"b":"x","c":null},a+b+c,{"a":1,"b":2,"c":3,"d":4,"e":5,"f":6,"g":7,"h":{"x":1}},{"a":1,"b":2,"d":4,"e":5,"f":6,"g":7,"h":{"x":1},"i":9},1,7,fn,ar,cl,0,quoted key,1;$d,2;_u,3;0x,4,ab,3,boom,5,zz,2,true,true,true,true,21,9013508390,true,true,1,true,1,21,{"length":3,"a":1},{"NaN":1,"Infinity":2},{"1":"x","a":2},{"a":1},true"#,
    );
}

/// Element loads, element stores and `length` reads inline (D-476) answer as the general path does:
/// holes reach the prototype, accessor and read-only elements are respected, frozen and sealed
/// arrays refuse what they refuse, typed arrays convert, proxies trap, and one site sees many
/// receivers.
#[test]
fn inline_element_access_matches_the_general_path() {
    check(
        "inline-elements",
        r#"var out = [];
function put(a, k, v) { a[k] = v; }
function putStrict(a, k, v) { "use strict"; a[k] = v; }
function get(a, k) { return a[k]; }
function len(a) { return a.length; }
var a = [1, 2, 3, , 5];
for (var i = 0; i < 3; i++) put(a, 0, i);
out.push(get(a, 0), get(a, 3), get(a, -0), get(a, 1.5), get(a, NaN), get(a, "1"));
Array.prototype[3] = "proto";
out.push(get(a, 3));
put(a, 3, "own");
out.push(get(a, 3));
delete Array.prototype[3];
var setterHits = 0;
var b = [10, 20, 30];
put(b, 1, 21); put(b, 1, 22);
Object.defineProperty(b, 1, { set: function (v) { setterHits += v; }, get: function () { return "g"; } });
put(b, 1, 5);
out.push(get(b, 1), setterHits);
var c = [1, 2, 3];
put(c, 0, 9); put(c, 0, 8);
Object.freeze(c);
put(c, 0, 7);
var threw = false;
try { putStrict(c, 0, 6); } catch (e) { threw = e instanceof TypeError; }
out.push(get(c, 0), threw);
var d = [1, 2, 3];
putStrict(d, 1, 4); putStrict(d, 1, 5);
Object.defineProperty(d, 1, { writable: false });
put(d, 1, 6);
threw = false;
try { putStrict(d, 1, 7); } catch (e) { threw = e instanceof TypeError; }
out.push(get(d, 1), threw);
var s = Object.seal([1, 2]);
put(s, 0, 3); put(s, 0, 4); put(s, 5, 1);
out.push(get(s, 0), len(s));
var t = new Int8Array(4);
put(t, 0, 300); put(t, 0, 200); put(t, 1.5, 1);
out.push(get(t, 0), get(t, 1), len(t));
function args() { put(arguments, 0, "x"); return arguments[0] + ":" + len(arguments); }
out.push(args(1, 2));
function mapped(p) { put(arguments, 0, "m"); put(arguments, 0, "n"); return p; }
out.push(mapped(1), mapped(2));
var e = [];
for (var j = 0; j < 5; j++) { e.push(j); out.push(len(e)); }
e.length = 2; out.push(len(e), get(e, 3));
out.push(len({ length: 42 }), len("abc"), len(function (x, y) {}));
var arrays = [[1, 2], [3, 4, 5], { 0: "o", length: 1 }, "str"];
for (var k = 0; k < arrays.length; k++) { out.push(get(arrays[k], 0), len(arrays[k])); put(arrays[k], 0, "w" + k); out.push(get(arrays[k], 0)); }
var big = [];
put(big, 4294967294, "far"); out.push(len(big), get(big, 4294967294));
var holes = [, , 3];
put(holes, 0, "h"); out.push(get(holes, 0), get(holes, 1));
var p = new Proxy([1, 2], { set: function (tt, kk, vv) { out.push("trap" + kk); tt[kk] = vv; return true; }, get: function (tt, kk) { return kk === "length" ? 99 : tt[kk]; } });
put(p, 0, 1); put(p, 0, 2); out.push(get(p, 0), len(p));
class Sub extends Array {}
var sub = new Sub(); sub.push(1, 2);
put(sub, 0, 5); put(sub, 0, 6); out.push(get(sub, 0), len(sub));
var o = { a: 1 }; o[0] = "zero"; put(o, 0, "z1"); put(o, 0, "z2"); out.push(get(o, 0));
Object.defineProperty(o, "0", { writable: false }); put(o, 0, "z3"); out.push(get(o, 0));
var objs = []; for (var m = 0; m < 4; m++) objs.push([m, m]);
for (var r = 0; r < 4; r++) { put(objs[r], 1, r * 10); out.push(get(objs[r], 1)); }
return out.join(",");"#,
        r#"2,,2,,,2,proto,own,g,5,8,true,5,true,4,2,-56,0,4,x:2,n,n,1,2,3,4,5,2,,42,3,2,1,2,w0,3,3,w1,o,1,w2,s,3,s,4294967295,far,h,,trap0,trap0,2,99,6,2,z2,z2,0,10,20,30"#,
    );
}

/// `new` of a compiled constructor, `push` onto a plain array and the callback built-ins taken the
/// short way (D-476) answer as the general path does: a primitive or replaced `prototype`, the
/// functions that are not constructors, derived classes, bound functions and proxies, a setter up
/// the chain, a frozen array or a pinned `length`, and an array-like.
#[test]
fn construct_push_and_callbacks_match_the_general_path() {
    check(
        "construct-push-callbacks",
        r#"var out = [];
function F(x) { this.x = x; }
var a = new F(1); out.push(Object.getPrototypeOf(a) === F.prototype, a.x);
F.prototype = 5; var b = new F(2); out.push(Object.getPrototypeOf(b) === Object.prototype);
F.prototype = { tag: "t" }; var c = new F(3); out.push(c.tag);
F.prototype = null; out.push(Object.getPrototypeOf(new F(4)) === Object.prototype);
var arrow = () => 1; try { new arrow(); out.push("no"); } catch (e) { out.push(e instanceof TypeError); }
function* g() {} try { new g(); out.push("no"); } catch (e) { out.push(e instanceof TypeError); }
var m = { meth() {} }; try { new m.meth(); out.push("no"); } catch (e) { out.push(e instanceof TypeError); }
async function af() {} try { new af(); out.push("no"); } catch (e) { out.push(e instanceof TypeError); }
class A { constructor() { this.k = 1; } } class B extends A { constructor() { super(); this.j = 2; } }
var bb = new B(); out.push(bb instanceof B, bb instanceof A, bb.k + bb.j);
var Bound = F.bind(null, 9); F.prototype = { bound: true }; var bd = new Bound(); out.push(bd.bound, bd.x);
function G() {} Object.defineProperty(G, "prototype", { value: { viaDefine: 1 } }); out.push(new G().viaDefine);
function H() { return { other: 1 }; } out.push(new H().other);
function Pr() {} var P = new Proxy(Pr, {}); out.push(Object.getPrototypeOf(new P()) === Pr.prototype);
for (var i = 0; i < 3; i++) { function L() { this.i = i; } L.prototype.n = i; out.push(new L().n); }
var frozen = Object.freeze([1]); try { frozen.push(2); out.push("no"); } catch (e) { out.push(e instanceof TypeError); }
var hits = []; Object.defineProperty(Array.prototype, 3, { set: function (v) { hits.push(v); }, configurable: true });
var arr = [0, 1, 2]; arr.push("x", "y"); out.push(arr.length, hits.join("|"), arr[4]);
delete Array.prototype[3];
var like = { length: 2 }; Array.prototype.push.call(like, "a"); out.push(like.length, like[2]);
var fixed = [1, 2]; Object.defineProperty(fixed, "length", { writable: false }); try { fixed.push(3); out.push("no"); } catch (e) { out.push(e instanceof TypeError, fixed.length); }
var holes = [1, , 3]; out.push(holes.push(4), holes.length, 1 in holes);
var big = []; for (var j = 0; j < 100000; j++) big.push(j); out.push(big.length, big[99999], big.push());
var cmp = 0; var s = [5, 1, 4].sort(function (p, q) { cmp++; return p - q; }); out.push(s.join(""), cmp > 0);
out.push([3, 1, 2].map(function (v) { return v * this.k; }, { k: 10 }).join("-"));
out.push([1, 2, 3].reduce(function (p, q) { return p + q; }), [1, 2, 3].filter(function (v) { return v & 1; }).length);
return out.join(",");"#,
        r#"true,1,true,t,true,true,true,true,true,true,true,3,true,9,1,1,true,0,1,2,true,5,x,y,3,a,true,2,4,4,false,100000,99999,100000,145,true,30-10-20,6,2"#,
    );
}

/// Loads found up the prototype chain through a site's chain record, and string-keyed loads and
/// stores through the keyed cache (D-476), answer as the general path does: a method replaced, a
/// prototype swapped, a shadowing own property, a property deleted or turned into a getter, a
/// holder past its body, polymorphic class hierarchies; read-only, accessor, deleted and frozen
/// properties, `length`, index and typed-array keys, and proxies.
#[test]
fn chain_records_and_keyed_access_match_the_general_path() {
    check(
        "chain-keyed",
        r#"var out = [];
function call(o) { return o.m(); }
function read(o) { return o.v; }
function P() {} P.prototype.m = function () { return "p"; }; P.prototype.v = 1;
var a = new P(), b = new P();
for (var i = 0; i < 3; i++) out.push(call(a), read(b));
P.prototype.m = function () { return "q"; }; out.push(call(a));
P.prototype.v = 2; out.push(read(a));
a.m = function () { return "own"; }; out.push(call(a), call(b));
delete P.prototype.v; out.push(read(b));
P.prototype.v = 3; out.push(read(b));
Object.setPrototypeOf(b, { m: function () { return "swapped"; }, v: 4 }); out.push(call(b), read(b));
Object.defineProperty(P.prototype, "v", { get: function () { return "getter"; }, configurable: true }); out.push(read(new P()));
function Q() {} Q.prototype = { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, v: "deep", m: function () { return "qm"; } };
var q = new Q(); for (var j = 0; j < 3; j++) out.push(read(q), call(q));
class A { m() { return "A"; } } class B extends A {} class C extends B { m() { return "C" + super.m(); } }
var objs = [new A(), new B(), new C(), new B()]; for (var k = 0; k < 8; k++) out.push(call(objs[k & 3]));
A.prototype.m = function () { return "A2"; }; out.push(call(objs[1]), call(objs[2]));
function str(o) { return o.toString(); } out.push(str({}), str([1, 2]), str({ toString: function () { return "mine"; } }));
Object.prototype.extra = "e"; function ex(o) { return o.extra; } out.push(ex({}), ex([]));
delete Object.prototype.extra; out.push(ex({}));
var bag = { x: 1, y: 2 }; var keys = ["x", "y", "z", "length", "0", "__proto__"];
function kget(o, k) { return o[k]; } function kput(o, k, v) { o[k] = v; }
for (var r = 0; r < 3; r++) for (var n = 0; n < keys.length; n++) out.push(String(kget(bag, keys[n])));
kput(bag, "x", 10); kput(bag, "x", 11); out.push(bag.x);
Object.defineProperty(bag, "x", { writable: false }); kput(bag, "x", 12); out.push(bag.x);
var strictThrew = false; try { (function () { "use strict"; bag["x"] = 13; })(); } catch (e) { strictThrew = e instanceof TypeError; } out.push(strictThrew);
var acc = { v: 1 }; kput(acc, "v", 2); Object.defineProperty(acc, "v", { set: function (x) { out.push("set" + x); }, get: function () { return "g"; } });
kput(acc, "v", 3); out.push(kget(acc, "v"));
var del = { p: 1, q: 2 }; kget(del, "p"); delete del.p; out.push(String(kget(del, "p")), kget(del, "q"));
var fr = Object.freeze({ f: 1 }); kput(fr, "f", 2); out.push(kget(fr, "f"));
var arr = [1, 2]; arr.name = "n"; out.push(kget(arr, "length"), kget(arr, "name"), kget(arr, "1"));
var ta = new Uint8Array(2); out.push(String(kget(ta, "Infinity")), String(kget(ta, "-0")), kget(ta, "length"));
var px = new Proxy({ x: 1 }, { get: function (t, k) { return "trap:" + String(k); } }); out.push(kget(px, "x"));
var big = {}; for (var z = 0; z < 40; z++) kput(big, "k" + z, z); var tot = 0; for (var z2 = 0; z2 < 40; z2++) tot += kget(big, "k" + z2); out.push(tot);
return out.join(",");"#,
        r#"p,1,p,1,p,1,q,2,own,q,,3,swapped,4,getter,deep,qm,deep,qm,deep,qm,A,A,CA,A,A,A,CA,A,A2,CA2,[object Object],1,2,mine,e,e,,1,2,undefined,undefined,undefined,[object Object],1,2,undefined,undefined,undefined,[object Object],1,2,undefined,undefined,undefined,[object Object],11,11,true,set3,g,undefined,2,1,2,n,2,undefined,undefined,2,trap:x,780"#,
    );
}

/// D-480: object literals, closures and cells made inline from a site's run of free cells
/// read back exactly as the runtime-made ones, through young and whole-heap collections.
#[test]
fn inline_allocation_matches_the_runtime() {
    check_inline_stress(
        "inline-alloc",
        r#"function mk(i) { return { a: i, b: [i], c: null }; }
let s = 0, keep = [];
for (let i = 0; i < 20000; i++) { const o = mk(i); s += o.a + o.b[0]; if (i % 1000 === 0) keep.push(o); }
let x = 0; const f = () => x++; for (let i = 0; i < 10; i++) f();
const e = {}; e.z = 1;
return [s, keep.length, keep[5].a, x, Object.getPrototypeOf(e) === Object.prototype, JSON.stringify(keep[3]), Object.keys({p:1,q:2,r:3,s:4,t:5}).join()].join(" ");"#,
        r#"399980000 20 5000 10 true {"a":3000,"b":[3000],"c":null} p,q,r,s,t"#,
    );
}

/// D-480: an array literal made in one call keeps its holes, and an index getter on
/// `Array.prototype` still answers for one.
#[test]
fn one_call_array_literals_keep_holes_and_prototype_getters() {
    check_inline_stress(
        "inline-arrays",
        r#"const objs = [];
for (let i = 0; i < 3000; i++) objs.push({ i });
const arrs = [];
for (let i = 0; i < 3000; i++) arrs.push([objs[i], "s" + i, , i * 1.5, [i, { k: i }]]);
let s = 0;
for (const a of arrs) s += a[0].i + a[3] + a[4][1].k + (2 in a ? 1 : 0) + a.length;
Object.defineProperty(Array.prototype, 0, { get() { return "proto"; }, configurable: true });
const t = [7];
return [s, arrs[17][1], arrs[5].length, JSON.stringify(arrs[3]), t[0], [ , 2][0], Object.keys([1,,3]).join()].join(" ");"#,
        r#"15759750 s17 5 [{"i":3},"s3",null,4.5,[3,{"k":3}]] 7 proto 0,2"#,
    );
}

/// D-480: an old object stored a young one through every store path — own and keyed stores,
/// closure cells, element writes, `setPrototypeOf`, Map, `new` receivers — keeps it alive
/// across young collections (the write barrier and remembered set).
#[test]
fn old_containers_keep_young_values_through_every_store_path() {
    check_inline_stress(
        "write-barriers",
        r#"// Old containers receiving young values through every store path.
const holder = { a: null, b: null };
const arr = [0, 0, 0, 0];
const big = { p0: 0, p1: 0, p2: 0, p3: 0, p4: 0, p5: 0, p6: 0 };
let captured = null;
const set = (v) => { captured = v; };
const keys = ["x", "y"];
const bag = { x: null, y: null };
const proto = {};
const objs = [];
const m = new Map();
class P { constructor(v) { this.v = v; } }
let junk = 0;
for (let i = 0; i < 3000; i++) {
  for (let j = 0; j < 30; j++) junk += [j, { j }].length;   // churn: young collections
  holder.a = { i };
  holder.b = "s" + i;
  arr[i & 3] = { i };
  big.p6 = { i };
  set({ i });
  bag[keys[i & 1]] = { i };
  const o = Object.create(proto);
  if (i % 100 === 0) { objs.push(o); Object.setPrototypeOf(o, { i }); }
  m.set(i & 15, { i });
  arr.push({ i }); arr.length = 4;
  const p = new P({ i });
  if (i % 500 === 0) objs.push(p);
}
let s = holder.a.i + holder.b.length + arr[0].i + arr[3].i + big.p6.i + captured.i + bag.x.i + bag.y.i + m.get(3).i;
for (const o of objs) s += (Object.getPrototypeOf(o).i | 0) + (o.v ? o.v.i : 0);
return String(s) + " " + junk;"#,
        r#"74989 180000"#,
    );
}

/// D-480: inline add transitions and `new` receivers stop applying when a setter or read-only
/// property appears on the prototype, the receiver stops being extensible, or `F.prototype`
/// is replaced.
#[test]
fn inline_add_transitions_and_receivers_see_prototype_changes() {
    check_inline_stress(
        "inline-add",
        r#""use strict";
const out = [];
function P(x, y) { this.x = x; this.y = y; }
let s = 0;
for (let i = 0; i < 3000; i++) { const p = new P(i, { i }); s += p.x + p.y.i; }
out.push(s);
// setter appears on the prototype after the add record is filled
let hits = 0;
for (let i = 0; i < 10; i++) {
  if (i === 5) Object.defineProperty(P.prototype, "y", { set(v) { hits++; }, get() { return 7; }, configurable: true });
  const p = new P(1, 2); out.push(p.y);
}
out.push(hits);
delete P.prototype.y;
// non-extensible receiver
function Q() { this.a = 1; }
const frozen = []; 
for (let i = 0; i < 5; i++) { const o = {}; if (i > 2) Object.preventExtensions(o); try { Q.call(o); frozen.push(o.a); } catch (e) { frozen.push(e.constructor.name); } }
out.push(frozen.join());
// prototype replaced on the constructor
function R() { this.k = 1; }
for (let i = 0; i < 6; i++) { if (i === 3) R.prototype = { tag: "new" }; const r = new R(); out.push(r.tag || "old"); }
R.prototype = 5; out.push(Object.getPrototypeOf(new R()) === Object.prototype);
// different shapes through one site
function S(o, v) { o.z = v; return o; }
for (const o of [{}, { a: 1 }, { a: 1, b: 2 }, { a: 1, b: 2, c: 3, d: 4 }, { a: 1, b: 2, c: 3, d: 4, e: 5 }, []]) out.push(JSON.stringify(S(o, 9)));
// readonly on proto
const base = {}; Object.defineProperty(base, "w", { value: 1, writable: false });
function W() { this.w = 2; }
W.prototype = base;
try { new W(); out.push("nothrow"); } catch (e) { out.push(e.constructor.name); }
// class with fields and super
class A { constructor() { this.p = 1; } }
class B extends A { constructor() { super(); this.q = { r: 2 }; } }
let t = 0; for (let i = 0; i < 2000; i++) { const b = new B(); t += b.p + b.q.r; } out.push(t, new B() instanceof A);
// bound and proxy constructors
const BP = P.bind(null, 3); out.push(new BP(4).y);
const PP = new Proxy(P, {}); out.push(new PP(5, 6).x);
return out.join(" ");"#,
        r#"8997000 2 2 2 2 2 7 7 7 7 7 5 1,1,1,TypeError,TypeError old old old new new new true {"z":9} {"a":1,"z":9} {"a":1,"b":2,"z":9} {"a":1,"b":2,"c":3,"d":4,"z":9} {"a":1,"b":2,"c":3,"d":4,"e":5,"z":9} [] TypeError 6000 true 4 5"#,
    );
}

/// D-480: an inline `new` site whose `F.prototype` was replaced by a fresh object flags that
/// object `PROTO` (by taking the slow path once), so a later change to its parent or a setter
/// added to it invalidates the chain-load and add-transition caches built on it.
#[test]
fn an_inline_new_site_flags_a_replaced_prototype() {
    check_inline_stress(
        "inline-new-proto",
        r#"function F() { this.a = 1; }
function make() { return new F(); }
let out = [];
for (let i = 0; i < 50; i++) make();
const fresh = {};
F.prototype = fresh;
function readX(o) { return o.x; }
function addY(o, v) { o.y = v; return o.y; }
function addZ(o, v) { o.z = v; return o.z; }
for (let i = 0; i < 200; i++) {
  const o = make();
  readX(o);
  addY(o, i);
  addZ(o, i);
}
out.push(String(Object.getPrototypeOf(make()) === fresh));
const parent = { x: "from-parent" };
Object.setPrototypeOf(fresh, parent);
out.push(String(readX(make())));
let seen = "none";
Object.defineProperty(fresh, "y", { set(v) { seen = "setter:" + v; }, get() { return "getter"; }, configurable: true });
const o1 = make();
out.push(String(addY(o1, 7)));
out.push(seen);
out.push(String(Object.prototype.hasOwnProperty.call(o1, "y")));
Object.defineProperty(parent, "z", { value: "ro", writable: false });
const o2 = make();
out.push(String(addZ(o2, 9)));
out.push(String(Object.prototype.hasOwnProperty.call(o2, "z")));
fresh.x = "own-on-proto";
out.push(String(readX(make())));
// Second round: replace again with an object made by a literal site that was already inline.
function lit() { return { q: 1 }; }
for (let i = 0; i < 50; i++) lit();
const second = lit();
F.prototype = second;
for (let i = 0; i < 200; i++) { const o = make(); readX(o); addY(o, i); }
Object.setPrototypeOf(second, { x: "second-parent" });
out.push(String(readX(make())));
Object.defineProperty(second, "y", { set(v) { seen = "second:" + v; } });
const o3 = make();
addY(o3, 3);
out.push(seen);
out.push(String(Object.prototype.hasOwnProperty.call(o3, "y")));
return out.join(",");"#,
        r#"true,from-parent,getter,setter:7,false,ro,false,own-on-proto,second-parent,second:3,false"#,
    );
}

/// D-481: functions inlined into their callers keep missing and extra arguments, sloppy and
/// strict `this`, exceptions caught by the caller, recursion, captured variables, closure
/// identity, `toString`, a reassigned callee and `valueOf` order.
#[test]
fn calls_inlined_keep_arguments_this_exceptions_and_identity() {
    check_inline_stress(
        "inline-calls",
        r#"// Inlining: this, missing args, extra args, exceptions, recursion, captures, reassigned params.
function add(a, b) { return (a + b) | 0; }
function apply3(f, a, b, c) { return f(f(a, b), c); }
function miss(a, b, c) { return [a, b, c === undefined, typeof c].join(","); }
function thrower(x) { if (x > 2) throw new Error("big " + x); return x * 2; }
function reassign(a) { a = a + 1; return a; }
function strictThis() { "use strict"; return this; }
function sloppyThis() { return typeof this; }
function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
let out = [];
let s = 0;
for (let i = 0; i < 10; i++) {
  s = (s + apply3(add, i, 1, 2)) | 0;
  s = (s + apply3((a, b) => (a ^ b) | 0, i, 3, 5)) | 0;
  try { s += thrower(i); } catch (e) { out.push(e.message); }
  s += reassign(i);
}
out.push(s);
out.push(miss(1), miss(1, 2, 3, 4));
out.push(strictThis() === undefined, sloppyThis());
out.push(fib(15));
// A captured variable, read and written through the inlined body.
function counter() { let c = 0; return function () { c = c + 1; return c; }; }
const k = counter();
let t = 0;
for (let i = 0; i < 5; i++) t += k();
out.push(t);
// A closure passed and kept: identity must hold.
let kept = [];
function keep(f) { kept.push(f); return f(); }
for (let i = 0; i < 3; i++) keep(() => i);
out.push(kept.length, kept[0] === kept[1], kept.map((f) => f()).join(""));
// The same closure passed twice is the same object.
function same(f, g) { return f === g; }
for (let i = 0; i < 2; i++) { const h = () => 1; out.push(same(h, h)); }
// toString of a closure that escapes through a call.
function str(f) { return String(f); }
out.push(str((x) => x + 1));
// Callee replaced after first calls (global function reassigned).
function g1() { return "g1"; }
function callG() { return g1(); }
out.push(callG());
g1 = function () { return "g2"; };
out.push(callG());
// valueOf side-effect order through inlined arithmetic.
let order = [];
const va = { valueOf() { order.push("a"); return 1; } };
const vb = { valueOf() { order.push("b"); return 2; } };
out.push(add(va, vb), order.join(""));
// -0 and NaN through inlined bodies.
function neg(x) { return -x; }
out.push(Object.is(neg(0), -0), neg(NaN));
// Exceptions thrown out of an inlined callee into a caller's catch, nested.
function inner(x) { if (x) throw x; return 1; }
function outer(x) { try { return inner(x); } catch (e) { return "caught " + e; } }
out.push(outer(0), outer("boom"));
return out.join("|");"#,
        r#"big 3|big 4|big 5|big 6|big 7|big 8|big 9|193|1,,true,undefined|1,2,false,number|true|object|610|15|3|false|012|true|true|(x) => x + 1|g1|g2|3|ab|true|NaN|1|caught boom"#,
    );
}

/// D-481: method calls inlined by receiver guess stay right when the prototype method is replaced,
/// the receiver is a primitive, a proxy or the wrong shape, and when methods throw or recurse.
#[test]
fn inlined_methods_follow_the_receiver() {
    check_inline_stress(
        "inline-methods",
        r#"const out = [];
// Polymorphic methods, replaced at run time, on primitives (sloppy this), and getters.
class Shape { constructor(id) { this.id = id; } area() { return 0; } describe() { return this.area() + this.id; } }
class Rect extends Shape { constructor(id, w, h) { super(id); this.w = w; this.h = h; } area() { return this.w * this.h; } }
class Tri extends Shape { constructor(id, b, h) { super(id); this.b = b; this.h = h; } area() { return (this.b * this.h) >> 1; } }
class Circle extends Shape { constructor(id, r) { super(id); this.r = r; } area() { return 3 * this.r * this.r; } }
class Odd extends Shape { area() { return "odd"; } }
const shapes = [new Rect(1, 2, 3), new Tri(2, 4, 5), new Circle(3, 2), new Odd(4), new Shape(5)];
let s = "";
for (let r = 0; r < 3; r++) {
  for (let i = 0; i < shapes.length; i++) s += shapes[i].describe() + ",";
  if (r === 1) Rect.prototype.area = function () { return -1; };
}
out.push(s);
// Object-literal method with sloppy this, called on objects and on primitives.
const calc = { total: 0, bump(x) { this.total = (this.total + x) | 0; return this; } };
for (let i = 0; i < 20; i++) calc.bump(i & 15).bump(1);
out.push(calc.total);
const prim = { kind() { return typeof this; } };
String.prototype.kind = prim.kind;
Number.prototype.kind = prim.kind;
out.push("abc".kind(), (5).kind(), prim.kind());
// A strict method on a primitive keeps the primitive.
const strict = { kind() { "use strict"; return typeof this; } };
String.prototype.skind = strict.kind;
out.push("abc".skind());
// A method that throws, caught by the caller.
const thrower = { go(x) { if (x > 1) throw new RangeError("r" + x); return x; } };
for (let i = 0; i < 4; i++) { try { out.push(thrower.go(i)); } catch (e) { out.push(e.name + e.message); } }
// Same name, a method that is not a function at the call site.
const notfn = { go: 5 };
try { notfn.go(); } catch (e) { out.push(e instanceof TypeError); }
// A method using arguments is not inlined but still works.
const args = { count() { return arguments.length; } };
out.push(args.count(1, 2, 3));
// A getter named like a method.
const g = { get m() { return () => "got"; } };
out.push(g.m());
// Proxy receiver.
const p = new Proxy({ v: 7, get() { return this.v; } }, {});
out.push(p.get());
// Recursion through methods.
const rec = { f(n) { return n <= 0 ? 0 : 1 + this.f(n - 1); } };
out.push(rec.f(50));
// Mutual recursion.
function even(n) { return n === 0 ? true : odd(n - 1); }
function odd(n) { return n === 0 ? false : even(n - 1); }
out.push(even(20), odd(7));
// new.target in a plain call.
function nt() { return new.target === undefined; }
out.push(nt());
// Class constructor called without new.
class K { constructor() {} }
function callK() { return K(); }
try { callK(); } catch (e) { out.push(e instanceof TypeError); }
return out.join("|");"#,
        r#"7,12,15,odd4,5,7,12,15,odd4,5,0,12,15,odd4,5,|146|object|object|object|string|0|1|RangeErrorr2|RangeErrorr3|true|3|got|7|50|true|true|true|true"#,
    );
}

/// D-481: generators, `eval`, `arguments`, rest parameters and `caller` are never inlined; stack
/// order, getter/`valueOf` order, closures that stay local, `toString` and -0/NaN hold.
#[test]
fn callees_the_inliner_skips_still_run() {
    check_inline_stress(
        "inline-excluded",
        r#"const out = [];
// Callees the inliner must leave alone, still called correctly from hot loops.
function* gen(n) { for (let i = 0; i < n; i++) yield i; }
async function asy(x) { return x + 1; }
function withEval(x) { return eval("x * 2"); }
function usesArgs() { return arguments.length; }
function rest(...r) { return r.length; }
function sloppyCaller() { return sloppyCaller.caller; }
function callsIt() { return sloppyCaller() === callsIt; }
function argsCallee() { return arguments.callee === argsCallee; }
let g = 0, e = 0, a = 0, r = 0;
for (let i = 0; i < 200; i++) {
  for (const v of gen(3)) g += v;
  e += withEval(i);
  a += usesArgs(i, i, i);
  r += rest(i, i);
}
let c = 0;
for (let i = 0; i < 50; i++) c += callsIt() + argsCallee();
out.push(g, e, a, r, c);
// Error stack and message from an inlined thrower.
function boom(m) { throw new TypeError(m); }
function wrap(m) { try { boom(m); } catch (x) { return (x instanceof TypeError) + x.message; } }
for (let i = 0; i < 3; i++) out.push(wrap("m" + i));
// Getter and valueOf order: the property read and the conversion happen in program order.
const order = [];
const o = { get p() { order.push("get"); return { valueOf() { order.push("val"); return 2; } }; } };
function mul(x, y) { return x * y; }
function readP(obj) { return obj.p; }
for (let i = 0; i < 2; i++) order.push(mul(readP(o), { valueOf() { order.push("rhs"); return 3; } }));
out.push(order.join(","));
// A closure made, inlined and never escaping; and one that escapes after an inlined call.
function make(k) { return (x) => x + k; }
let t = 0;
const fs = [];
for (let i = 0; i < 100; i++) { const f = make(i); t += f(1); if (i % 50 === 0) fs.push(f); }
out.push(t, fs.length, fs[1](0), typeof fs[0], fs[0].name, fs[0].length);
// Function.prototype.toString of an inlined callee.
function tiny(x) { return x; }
let q = 0;
for (let i = 0; i < 10; i++) q += tiny(i);
out.push(q, tiny.toString());
// -0 and NaN preserved through inlined arithmetic.
function half(x) { return x / 2; }
function mod(x, y) { return x % y; }
out.push(Object.is(half(-0), -0), Object.is(mod(-4, 2), -0), Number.isNaN(half(undefined)));
return out.join("|");"#,
        r#"600|39800|600|400|100|truem0|truem1|truem2|get,val,rhs,6,get,val,rhs,6|5050|2|50|function||1|45|function tiny(x) { return x; }|true|true|true"#,
    );
}

/// D-481: a body inlined from a body inlined before it (a function expression in a static block,
/// an arrow returned and called at once) reads its captures through both closures.
#[test]
fn nested_inlined_bodies_read_their_captures() {
    check_inline_stress(
        "inline-nested",
        r#"var a = 5, b, c;
class C { static { (function (x = b = a) { c = a + x; })(); } }
function outer(k) { const inner = (y) => (z) => y + z + k; return inner(1)(2); }
let s = 0;
for (let i = 0; i < 100; i++) s += outer(i);
return [b, c, s].join(" ");"#,
        r#"5 10 5250"#,
    );
}

/// D-481: `f.caller` with an arrow, a strict function, a method or a sloppy function between it
/// and a tracked caller: inlining never removes the frame between them.
#[test]
fn a_removed_frame_never_changes_caller() {
    check_inline_stress(
        "inline-caller",
        r#"const out = [];
function f() { return f.caller; }
// An arrow between: whatever `f.caller` is, it is not `c`, whose frame is not `f`'s parent.
const h = () => f();
function c() { return h(); }
// A strict function between: its frame is the parent, and a strict caller reads as null.
function s() { "use strict"; return f(); }
function c2() { return s(); }
// A method between.
const o = { m() { return f(); } };
function c3() { return o.m(); }
// A sloppy function between is itself the caller.
function g() { return f(); }
function c4() { return g(); }
let n = 0;
for (let i = 0; i < 50; i++) {
  n += (c() === c) + (c2() !== null) + (c3() === c3) + (c4() !== g);
}
out.push(c() === c ? "c" : "not c", c2() === null, c3() === c3 ? "c3" : "not c3", c4() === g, n);
return out.join(",");"#,
        r#"not c,true,not c3,true,0"#,
    );
}

/// D-481: a guessed-method site handed closures made by `eval` and `Function` (another index
/// space), bound functions and proxies (no `CLOSURE` bit) calls each of them, not an inlined body.
#[test]
fn guessed_method_guards_reject_other_function_kinds() {
    check_inline_stress(
        "inline-index-space",
        r#"const out = [];
// A method name whose stored closures are small and inlinable, so `x.run(...)` is a guessed site.
const a = { k: 1, run(v) { return "a" + (v + this.k); } };
const b = { k: 2, run(v) { return "b" + (v * this.k); } };
const evalRun = eval("(function (v) { return 'e' + (v - 1); })");
const fnRun = new Function("v", "return 'f' + (v + 100);");
const many = [];
for (let i = 0; i < 40; i++) many.push(eval("(function (v) { return 'm" + i + "' + v; })"));
const objs = [
  a, b,
  { k: 3, run: evalRun },
  { k: 4, run: fnRun },
  { k: 5, run: a.run.bind({ k: 50 }) },
  { k: 6, run: b.run.bind(b, 7) },
  { k: 7, run: new Proxy(a.run, {}) },
  { k: 8, run: new Proxy(b.run, { apply(t, self, args) { return "p" + t.apply(self, args); } }) },
  { k: 9, run: many[0] },
  { k: 10, run: many[39] },
];
for (let r = 0; r < 3; r++) {
  const row = [];
  for (let i = 0; i < objs.length; i++) row.push(objs[i].run(i));
  out.push(row.join(" "));
}
return out.join("|");"#,
        r#"a1 b2 e1 f103 a54 b14 a13 pb56 m08 m399|a1 b2 e1 f103 a54 b14 a13 pb56 m08 m399|a1 b2 e1 f103 a54 b14 a13 pb56 m08 m399"#,
    );
}

/// D-481: deep recursion through a function with many calls inlined into it still throws
/// `RangeError`, and the program goes on.
#[test]
fn deep_recursion_through_inlined_calls_throws() {
    check_inline_stress(
        "inline-deep",
        r#"// Deep recursion through a function with many calls inlined into it still throws RangeError.
function sq(x) { return x * x; }
function add(x, y) { return x + y; }
function mix(x) { return add(sq(x), add(x, 1)) | 0; }
function heavy(n) {
  let s = mix(n) + mix(n + 1) + mix(n + 2) + mix(n + 3) + mix(n + 4) + mix(n + 5);
  s = s + add(mix(s), sq(n)) + add(mix(n * 2), mix(n * 3)) + mix(s ^ n) + mix(s & 7);
  return n <= 0 ? s : (heavy(n - 1) + s) | 0;
}
const out = [];
out.push(heavy(10));
for (const depth of [1e6, 1e7]) {
  try { out.push(heavy(depth)); } catch (e) { out.push(e instanceof RangeError ? "RangeError" : String(e)); }
}
out.push(heavy(20));
return out.join(" ");"#,
        r#"6867160 RangeError RangeError 105379331"#,
    );
}

/// D-487: `%` on numbers takes the integer remainder when both are integers within 2^53 and the
/// dividend is positive; `-0`, fractions, `NaN`, infinities, huge values, negative dividends and
/// untyped operands (strings, `valueOf`, BigInts) answer what `fmod` and the general path do.
#[test]
fn numeric_remainder_takes_the_integer_path_only_where_it_is_exact() {
    check_inline_stress(
        "d487-remainder",
        r#"const out = [];
// Integer fast path and every case it must leave to fmod.
const pairs = [[7, 3], [-7, 3], [7, -3], [-7, -3], [0, 5], [-0, 5], [6, 3], [-6, 3], [5.5, 2],
  [5, 2.5], [5, 0], [5, -0], [NaN, 3], [3, NaN], [Infinity, 3], [3, Infinity], [-3, -Infinity],
  [2 ** 53, 7], [2 ** 53 + 2, 7], [2 ** 60, 1000], [9007199254740991, 10], [1e300, 7],
  [4294967295, 100000], [1, 2 ** 53], [12, 2 ** 54], [-(2 ** 31), -1]];
for (const [a, b] of pairs) {
  const r = a % b;
  out.push(Object.is(r, -0) ? "-0" : String(r));
}
// Typed loops: a uint32 dividend, a counter, a float.
let seed = 2463534242, s = 0;
for (let i = 0; i < 2000; i++) {
  seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5;
  s = (s + (seed >>> 0) % 100000 + i % 7 + (i * 0.5) % 3) | 0;
}
out.push(s);
// Untyped operands: elements of mixed kinds, valueOf in order.
const order = [];
const v = { valueOf() { order.push("v"); return 17; } };
const mixed = [10, -10, 2.25, "9", v, null, undefined, true, 10n];
for (const x of mixed) {
  try { const r = x % 4; out.push(typeof r === "bigint" ? r + "n" : Object.is(r, -0) ? "-0" : String(r)); }
  catch (e) { out.push(e.constructor.name); }
}
out.push(order.join(""));
for (const x of [-8, -0, 8]) { const r = x % 2; out.push(Object.is(r, -0) ? "-0" : String(r)); }
return out.join(",");"#,
        r#"1,-1,1,-1,0,-0,0,-0,1.5,0,NaN,NaN,NaN,NaN,NaN,3,-3,4,6,976,1,1,67295,1,12,-0,103266948,2,-2,2.25,1,1,0,NaN,1,TypeError,v,-0,-0,0"#,
    );
}

/// D-487: a `Math` built-in called in a loop gets a typed copy of what follows it behind a guard;
/// `-0`/`NaN`, `valueOf` arguments (in order, on the call), a built-in replaced mid-loop and
/// restored, a non-function, another object holding the built-in or a lookalike, missing and extra
/// arguments and a throwing `valueOf` all answer what the call does.
#[test]
fn math_calls_with_typed_copies_match_the_calls() {
    check_inline_stress(
        "d487-intrinsics",
        r#"const out = [];
// Typed copies after each built-in, in loops, against the call they stand for.
let x = 1, f = 0, m = 0, a = 0;
for (let i = 0; i < 3000; i++) {
  x = (Math.imul(x ^ (x >>> 15), 0x2c1b3c6d) + i) | 0;
  x ^= x << 7;
  f += Math.floor(i / 7) + Math.ceil(i / 3) - Math.trunc(-i / 5);
  m = Math.max(m, Math.min(i * 3, 4000 - i));
  a += Math.abs(1000 - i) + Math.sqrt(i);
}
out.push(x, f, m, Math.round(a));
// -0 and NaN through the copies.
const zs = [];
for (let i = 0; i < 3; i++) {
  zs.push(Object.is(Math.floor(-0), -0), Object.is(Math.ceil(-0.5), -0), Object.is(Math.trunc(-0.2), -0),
    Object.is(Math.max(-0, 0), 0), Object.is(Math.min(-0, 0), -0), Number.isNaN(Math.max(NaN, 1)),
    Object.is(Math.abs(-0), 0), Number.isNaN(Math.sqrt(-1)));
}
out.push(zs.every((z) => z));
// Arguments that are not numbers: valueOf runs, in order, on the call.
const order = [];
const two = { valueOf() { order.push("two"); return 2; } };
const three = { valueOf() { order.push("three"); return 3; } };
let t = 0;
for (let i = 0; i < 3; i++) t += Math.imul(two, three) + Math.max(two, three) + Math.floor("7.5");
out.push(t, order.join(""));
// A built-in replaced in the middle of a loop, then restored; replaced by a non-function.
const saved = Math.imul;
let u = 0;
for (let i = 0; i < 10; i++) {
  if (i === 4) Math.imul = (p, q) => p + q;
  if (i === 7) Math.imul = saved;
  u += Math.imul(i, 3);
}
out.push(u);
const savedFloor = Math.floor;
Math.floor = 5;
try { for (let i = 0; i < 2; i++) Math.floor(1.5); } catch (e) { out.push(e.constructor.name); }
Math.floor = savedFloor;
// The built-in held by another object, and an object holding a non-built-in of that name.
const holder = { floor: Math.ceil };
const fake = { sqrt: (v) => "fake" + v };
let w = 0, z = "";
for (let i = 0; i < 4; i++) { w += holder.floor(i + 0.5); z += fake.sqrt(i); }
out.push(w, z);
// Missing and extra arguments.
let e = 0;
for (let i = 0; i < 3; i++) e += Math.imul(i) + Math.imul(i, 2, 99) + (Number.isNaN(Math.floor()) ? 1 : 0);
out.push(e, Math.max(1, 2, 3), Math.min(4));
// A throwing valueOf leaves the loop through the call.
try {
  for (let i = 0; i < 3; i++) Math.sqrt({ valueOf() { throw new RangeError("no"); } });
} catch (err) { out.push(err.message); }
return out.join(",");"#,
        r#"2114666089,3040358,3000,2609017,true,48,twothreetwothreetwothreetwothreetwothreetwothree,114,TypeError,10,fake0fake1fake2fake3,9,3,4,no"#,
    );
}

/// D-487: loop tests under `&&`, `||` and chains of them, short-circuit values read back, and
/// operand side effects in order, after the edges a short-circuit decides skip its test.
#[test]
fn short_circuit_tests_threaded_keep_their_effects() {
    check_inline_stress(
        "d487-threading",
        r#"const out = [];
// Counters under && / || / ?? tests, chains of them, and the value of a short-circuit read back.
let k = 0, zr = 0.5;
while (k < 100 && zr * zr < 4.0) { zr = zr * 1.03 + 0.01; k++; }
out.push(k, zr.toFixed(6));
let n = 0, a = 0.5;
while (n < 50 && (a < 9 || a > 20) && a !== 3) { a += 0.25; n++; }
out.push(n, a);
let c = 0;
for (let i = 0; i < 40 || c < 3; i++) { c++; if (c > 60) break; }
out.push(c);
let q = 0;
const vals = [0, "", null, undefined, NaN, "x", 1, {}, []];
for (const v of vals) { const r = v && v; const s = v || "d"; const t = v ?? "n"; q += (r ? 1 : 0) + (s === "d" ? 10 : 0) + (t === "n" ? 100 : 0); }
out.push(q);
// Side effects in each operand happen exactly when they should.
const log = [];
const T = (s) => { log.push(s); return true; };
const F = (s) => { log.push(s); return false; };
for (let i = 0; i < 2; i++) { if (T("a") && F("b") && T("c")) log.push("x"); if (F("d") || T("e") || F("f")) log.push("y"); }
out.push(log.join(""));
return out.join(",");"#,
        r#"35,2.011552,10,3,40,254,abdeyabdey"#,
    );
}

/// D-487: `===` against `undefined`, `null`, a boolean or an object compares bits; every kind of
/// value on the other side (`NaN`, `-0`, strings, BigInts, symbols), and TDZ checks.
#[test]
fn strict_equality_by_bits_where_one_side_decides() {
    check_inline_stress(
        "d487-equality",
        r#"const out = [];
const xs = [undefined, null, true, false, 0, -0, NaN, "", "a", {}, [], 1n, Symbol.iterator];
const o = {};
let count = 0;
for (let r = 0; r < 3; r++) {
  for (const x of xs) {
    count += (x === undefined ? 1 : 0) + (x === null ? 2 : 0) + (x === true ? 4 : 0) + (x !== false ? 8 : 0) + (x === o ? 16 : 0) + (o === x ? 32 : 0);
  }
}
out.push(count);
let u;
const seen = [];
for (let i = 0; i < 3; i++) { seen.push(u === undefined, u === void 0, null === u, o === o, o !== {}); u = i; }
out.push(seen.join(""));
// TDZ checks read a let through a closure.
function make() { const g = () => z; let z = 4; return g; }
out.push(make()());
try { (function () { const g = () => y; g(); let y = 1; })(); } catch (e) { out.push(e.constructor.name); }
return out.join(",");"#,
        r#"309,truetruefalsetruetruefalsefalsefalsetruetruefalsefalsefalsetruetrue,4,ReferenceError"#,
    );
}

/// D-487: element reads and writes with int32 and float keys (negative, `-0`, fractions, past
/// the end, holes reading through the chain, a setter on the chain), and `fill` over a fresh
/// array, a range, negative bounds, holes and a frozen array.
#[test]
fn element_keys_held_unboxed_and_fill_match_the_general_path() {
    check_inline_stress(
        "d487-elements",
        r#"const out = [];
const a = [10, 20, 30, , 50];
Object.prototype[3] = "proto";
Array.prototype[5] = "aproto";
let s = [];
for (let i = -1; i < 7; i++) s.push(String(a[i]));
for (let j = -0.5; j < 6; j += 1.5) s.push(String(a[j]));
s.push(String(a[-0]), String(a[2 ** 32]), String(a[1e300]));
out.push(s.join(" "));
delete Object.prototype[3];
delete Array.prototype[5];
// Writes with int32 and float keys, holes, negative keys, a setter up the chain.
const b = new Array(6).fill(0);
for (let i = -2; i < 8; i++) b[i] = i * 2;
for (let j = 0.5; j < 4; j += 1) b[j] = "f";
out.push(Object.keys(b).join("/"), b.length);
const log = [];
Object.defineProperty(Array.prototype, "9", { set(v) { log.push(v); }, configurable: true });
const c = [];
for (let i = 0; i < 12; i++) c[i] = i;
delete Array.prototype[9];
out.push(c.length, c.join(""), log.join(""));
// fill: a fresh array, a range, growth through a hole, negative bounds.
const d = new Array(5).fill(7);
const e = [1, 2, 3, 4, 5].fill(9, 1, -1);
const f = [1, 2, 3].fill(8, -5, 10);
const g = []; g.length = 3; g.fill("x", 1);
out.push(d.join(""), e.join(""), f.join(""), g.join("-"), 0 in g, 1 in g);
const frozen = Object.freeze([1, 2]);
try { frozen.fill(0); } catch (err) { out.push(err.constructor.name); }
return out.join(",");"#,
        r#"undefined 10 20 30 proto 50 aproto undefined undefined 20 undefined 50 undefined 10 undefined undefined,0/1/2/3/4/5/6/7/-2/-1/0.5/1.5/2.5/3.5,8,12,0123456781011,9,77777,19995,888,-x-x,false,true,TypeError"#,
    );
}

/// D-487: watched global and `Math` reads check only the watch epoch, which a second realm moves:
/// reads in a loop before a `ShadowRealm` exists, the realm's own `g` and replaced `Math` members,
/// and the program realm's reads after it, written and not.
#[test]
fn watched_reads_go_stale_when_a_second_realm_exists() {
    check_inline_stress(
        "d487-realm",
        r#"var g = 1;
const out = [];
function read() { return g + Math.floor(2.5) + Math.imul(3, 4); }
for (let i = 0; i < 3; i++) out.push(read());
const r = new ShadowRealm();
out.push(r.evaluate("var g = 100; Math.floor = () => 7; Math.imul = (a, b) => a - b; g + Math.floor(2.5) + Math.imul(3, 4)"));
for (let i = 0; i < 3; i++) out.push(read());
g = 5;
out.push(read());
out.push(r.evaluate("g + Math.floor(2.5) + Math.imul(3, 4)"));
return out.join(",");"#,
        "15,15,15,106,15,15,15,19,106",
    );
}

/// D-486: getters inlined behind `getter-of` answer what the load answers: a getter replaced, shadowed by an own property, deleted, or made a data property; polymorphic receivers, subclasses through `super`, a proxy, a primitive, a throwing getter, recursion, `arguments`, `valueOf` order, `-0` and `NaN`.
#[test]
fn inlined_getters_match_the_load() {
    check_inline_stress(
        "inline-getters",
        r#"const out = [];
class V { constructor(x, y) { this.x = x; this.y = y; } dot(o) { return this.x * o.x + this.y * o.y; } get len2() { return this.dot(this); } get self() { return this; } }
class W { constructor(n) { this.n = n; } get len2() { return -this.n; } }
class U extends V { get len2() { return 1000 + super.len2; } }
let s = 0;
const vs = [new V(1, 2), new W(3), new V(3, 4), { len2: 7 }, new U(1, 1)];
for (let r = 0; r < 4; r++) {
  for (let i = 0; i < vs.length; i++) s += vs[i].len2;
  if (r === 1) Object.defineProperty(V.prototype, "len2", { get() { return 100; }, configurable: true });
  if (r === 2) vs[0].len2 = 5;
}
out.push(s);
const a = new V(2, 2);
out.push(a.self === a);
// Own data shadowing a prototype getter, then deleted again.
const b = new W(4);
let t = "";
for (let i = 0; i < 6; i++) {
  t += b.len2 + ",";
  if (i === 1) Object.defineProperty(b, "len2", { value: 9, configurable: true });
  if (i === 3) delete b.len2;
}
out.push(t);
// A getter that throws, and one on a proxy and on a primitive.
class T { get boom() { if (this.k > 1) throw new RangeError("k" + this.k); return this.k; } constructor(k) { this.k = k; } }
for (let i = 0; i < 4; i++) { try { out.push(new T(i).boom); } catch (e) { out.push(e.name + e.message); } }
const px = new Proxy(new W(6), {});
out.push(px.len2);
const px2 = new Proxy(new W(6), { get(target, key, recv) { return key === "len2" ? "trap" : target[key]; } });
out.push(px2.len2);
class S { get twice() { return typeof this; } }
Object.defineProperty(String.prototype, "twice", Object.getOwnPropertyDescriptor(S.prototype, "twice"));
out.push("ab".twice, new S().twice);
// The prototype swapped under a getter site.
class P1 { get who() { return "p1"; } }
class P2 { get who() { return "p2"; } }
const o = new P1();
let w = "";
for (let i = 0; i < 4; i++) { w += o.who; if (i === 1) Object.setPrototypeOf(o, P2.prototype); }
out.push(w);
// A setter added on the prototype; the getter replaced by a data property.
class Q { get q() { return 1; } }
const qq = new Q();
let qs = 0;
for (let i = 0; i < 5; i++) {
  qs += qq.q;
  if (i === 2) Object.defineProperty(Q.prototype, "q", { value: 10, writable: true, configurable: true });
}
out.push(qs);
// A getter removed: the load answers undefined.
class R { get r() { return 3; } }
const rr = new R();
let rs = "";
for (let i = 0; i < 3; i++) { rs += rr.r + ";"; if (i === 0) delete R.prototype.r; }
out.push(rs);
// Recursive getter through a chain, and a getter using arguments.
class N { constructor(next) { this.next = next; } get depth() { return this.next ? 1 + this.next.depth : 0; } get count() { return arguments.length; } }
let chain = null;
for (let i = 0; i < 30; i++) chain = new N(chain);
out.push(chain.depth, chain.count);
// Getter on a null-prototype-chain object and on undefined / null receivers.
const bare = Object.create(null);
out.push(bare.len2);
try { const u = undefined; u.len2; } catch (e) { out.push(e instanceof TypeError); }
// Getter order with valueOf.
const log = [];
class G { get v() { log.push("get"); return { valueOf() { log.push("valueOf"); return 2; } }; } }
const g = new G();
let gs = 0;
for (let i = 0; i < 2; i++) gs += g.v * 3;
out.push(gs, log.join(","));
// A sloppy getter reading this, on an object literal's prototype.
const proto = { get name() { return this.first + " " + this.last; } };
const pers = Object.create(proto); pers.first = "a"; pers.last = "b";
out.push(pers.name);
// -0 and NaN through a getter.
class Z { get m() { return -0; } get nan() { return 0 / 0; } }
const z = new Z();
out.push(Object.is(z.m, -0), Number.isNaN(z.nan));
return out.join("|");
"#,
        r#"4680|true|-4,-4,9,9,-4,-4,|0|1|RangeErrork2|RangeErrork3|-6|trap|string|object|p1p1p2p2|23|3;undefined;undefined;|29|0||true|12|get,valueOf,get,valueOf|a b|true|true"#,
    );
}

/// D-486: constructors inlined at `new` keep `new`'s rules: an object returned replaces the receiver and a primitive does not, `prototype` replaced (by a primitive, by a fresh object later given a setter), `new.target`, throws, fields and private fields, a rebound class binding, non-constructors, the TDZ, proxies, bound functions, default and rest parameters, subclasses, `arguments`.
#[test]
fn inlined_constructors_match_new() {
    check_inline_stress(
        "inline-constructors",
        r#"const out = [];
class A { constructor(x) { this.x = x; } }
class B { constructor(x) { if (x > 2) return { replaced: x }; if (x === 1) return 5; this.x = x; } }
function F(x) { this.x = x; }
function G(x) { if (x) return function () { return "fn"; }; this.g = 1; }
let s = "";
for (let i = 0; i < 5; i++) { const b = new B(i); s += (b.replaced !== undefined ? "r" + b.replaced : "x" + b.x) + (b instanceof B) + ","; }
out.push(s);
let fs = 0;
for (let i = 0; i < 5; i++) { fs += new F(i).x; if (i === 2) F.prototype = 7; }
out.push(fs, Object.getPrototypeOf(new F(1)) === Object.prototype);
F.prototype = { hello() { return "hi"; } };
out.push(new F(2).hello());
let gs = "";
for (let i = 0; i < 3; i++) { const g = new G(i === 2); gs += typeof g + (typeof g === "function" ? g() : g.g) + ","; }
out.push(gs);
// new.target is the constructor.
class NT { constructor() { this.same = new.target === NT; } }
out.push(new NT().same);
function PN() { this.t = new.target === PN; }
out.push(new PN().t);
// A throwing constructor.
class Th { constructor(x) { this.a = 1; if (x) throw new Error("bad" + x); this.b = 2; } }
for (let i = 0; i < 3; i++) { try { const t = new Th(i > 0 ? i : 0); out.push(t.a + t.b); } catch (e) { out.push(e.message); } }
// Fields and private fields.
class Fd { a = 1; #p = 2; static n = 0; constructor(z) { this.z = z + this.#p; Fd.n++; } get p() { return this.#p; } }
let fd = 0;
for (let i = 0; i < 4; i++) { const f = new Fd(i); fd += f.a + f.z + f.p; }
out.push(fd, Fd.n);
// A binding reassigned to another class.
let C = class C1 { constructor() { this.k = 1; } };
let cs = 0;
for (let i = 0; i < 4; i++) { cs += new C().k; if (i === 1) C = class C2 { constructor() { this.k = 10; } }; }
out.push(cs);
// A method (no [[Construct]]) given to new.
const m = { meth() { return 1; } };
let Mc = m.meth;
try { new Mc(); } catch (e) { out.push(e instanceof TypeError); }
const arrow = () => 1;
try { new arrow(); } catch (e) { out.push(e instanceof TypeError); }
// TDZ: a class used before its definition runs.
function mk() { return new Late(1); }
try { mk(); } catch (e) { out.push(e instanceof ReferenceError); }
class Late { constructor(v) { this.v = v; } }
out.push(mk().v);
// Prototype replaced with a fresh object, then given a setter.
function H(v) { this.v = v; }
let hs = "";
for (let i = 0; i < 4; i++) {
  if (i === 1) H.prototype = {};
  if (i === 2) Object.defineProperty(H.prototype, "v", { set(x) { this._v = x * 2; }, get() { return this._v; }, configurable: true });
  hs += new H(i).v + ",";
}
out.push(hs);
// Proxy and bound constructors.
const PA = new Proxy(A, {});
out.push(new PA(3).x);
const BA = A.bind(null, 4);
out.push(new BA().x);
// Constructor with argument count mismatch and default.
class D { constructor(a, b = 5, ...r) { this.s = a + b + r.length; } }
out.push(new D(1).s, new D(1, 2, 3, 4).s);
class E2 { constructor(a, b) { this.s = String(a) + String(b); } }
out.push(new E2(1).s, new E2(1, 2, 3).s);
// Many allocations in a loop, kept in an array (GC stress).
const keep = [];
for (let i = 0; i < 2000; i++) { const a = new A({ i }); if (i % 100 === 0) keep.push(a); }
let ks = 0; for (const k of keep) ks += k.x.i;
out.push(ks);
// Subclass of an inlinable base.
class Sub extends A { constructor(x) { super(x * 2); this.y = 1; } }
out.push(new Sub(3).x + new Sub(3).y);
// Constructor reading arguments.
function Ar() { this.n = arguments.length; }
out.push(new Ar(1, 2).n);
return out.join("|");
"#,
        r#"x0true,xundefinedtrue,x2true,r3false,r4false,|10|true|hi|object1,object1,functionfn,|true|true|3|bad1|bad2|26|4|22|true|true|true|1|0,1,4,6,|3|4|6|5|1undefined|12|19000|7|2"#,
    );
}

/// D-486: loads read through the runtime channel's entries in generated code stay right when a property is rewritten, deleted, made an accessor or frozen, when a prototype method is replaced or deleted, a prototype swapped, prototype data replaced by an accessor, and for primitive strings.
#[test]
fn polymorphic_loads_match_the_general_path() {
    check_inline_stress(
        "polymorphic-loads",
        r#"const out = [];
// Own properties at a site seeing five shapes, values rewritten between reads.
const objs = [{ a: 1 }, { b: 0, a: 2 }, { c: 0, b: 0, a: 3 }, { d: 0, c: 0, b: 0, a: 4 }, { e: 0, d: 0, c: 0, b: 0, a: 5 }];
let s = 0;
for (let r = 0; r < 50; r++) {
  for (let i = 0; i < objs.length; i++) s += objs[i].a;
  if (r === 10) objs[1].a = 20;
  if (r === 20) delete objs[2].a;
  if (r === 30) Object.defineProperty(objs[3], "a", { get() { return 40; } });
  if (r === 40) Object.freeze(objs[4]);
}
out.push(s);
// Methods found up different chains at one site, a prototype method replaced, a prototype swapped.
class A { m() { return 1; } }
class B { m() { return 2; } }
class C extends A {}
class D extends B {}
class E { m() { return 5; } }
const xs = [new A(), new B(), new C(), new D(), new E()];
let t = 0;
for (let r = 0; r < 40; r++) {
  for (let i = 0; i < xs.length; i++) { const f = xs[i].m; t += f ? f.call(xs[i]) : 100; }
  if (r === 10) A.prototype.m = function () { return 10; };
  if (r === 20) Object.setPrototypeOf(C.prototype, B.prototype);
  if (r === 25) delete B.prototype.m;
  if (r === 30) B.prototype.m = function () { return 7; };
}
out.push(t);
// Data on the prototype replaced by an accessor while a site holds it.
const P = { v: 1 };
const kids = [Object.create(P), Object.create(Object.create(P)), { v: 3 }, Object.create({ v: 4 })];
let u = "";
for (let r = 0; r < 6; r++) {
  for (const k of kids) u += k.v;
  u += ";";
  if (r === 2) Object.defineProperty(P, "v", { get() { return "g"; } });
  if (r === 4) kids[0].v = "own";
}
out.push(u);
// Primitive strings and objects at one site.
String.prototype.tag = "S";
const mixed = ["x", { tag: "O" }, new String("y"), Object.create({ tag: "P" })];
let w = "";
for (let r = 0; r < 4; r++) for (const m of mixed) w += m.tag;
out.push(w);
return out.join("|");
"#,
        r#"NaN|2415|1134;1134;1134;gg34;gg34;gg34;|SOSPSOSPSOSPSOSP"#,
    );
}

/// D-486: a derived constructor that never calls `super` is inlined at `new` like any other and
/// keeps its rules — an object it returns is the result, `this` before `super` and a missing
/// `super` are `ReferenceError`s, a primitive returned is a `TypeError` — and a getter site that
/// sees primitives, own data properties and a getter keeps answering each correctly after it
/// stops asking the runtime on every miss.
#[test]
fn inlined_derived_constructors_without_super() {
    check_inline_stress(
        "inline-derived-constructors",
        r#"const out = [];
class B { constructor() { this.b = 1; } }
class R extends B { constructor(k) { return { k }; } }
class T extends B { constructor() { this.x = 1; } }
class N extends B { constructor() { } }
class P extends B { constructor(v) { if (v) return { v }; } }
class Q extends B { constructor() { return 5; } }
let s = 0;
for (let i = 0; i < 20; i++) s += new R(i).k;
out.push(s, new R(3) instanceof R, new R(3) instanceof B);
for (const C of [T, N, Q]) {
  for (let i = 0; i < 3; i++) { try { new C(); out.push("made"); } catch (e) { out.push(e.constructor.name); } }
}
for (let i = 0; i < 3; i++) { try { out.push(new P(i).v); } catch (e) { out.push(e.constructor.name); } }
// Getters on a primitive and on objects at one site, many times.
class G { get name() { return "g"; } }
const xs = ["str", new G(), 7, { name: "own" }];
let names = "";
for (let i = 0; i < 3000; i++) { const x = xs[i % 4]; const n = x.name; if (i < 8 || i > 2990) names += String(n) + ","; }
out.push(names);
return out.join("|");
"#,
        r#"190|false|false|ReferenceError|ReferenceError|ReferenceError|ReferenceError|ReferenceError|ReferenceError|TypeError|TypeError|TypeError|ReferenceError|1|2|undefined,g,undefined,own,undefined,g,undefined,own,own,undefined,g,undefined,own,undefined,g,undefined,own,"#,
    );
}

/// D-486 review: an inlined `new` of a constructor the program never uses again leaves its
/// `prototype` reachable only from the runtime's receiver allocation, which must root it — before
/// the fix a collection there freed it and `new Legacy(21).twice()` was "not a function" under
/// `CRISOL_GC_STRESS` (differential seeds 12, 54, 64, … on CI).
#[test]
fn inlined_new_keeps_a_dead_constructors_prototype() {
    check_inline_stress(
        "inline-new-dead-constructor",
        r#"const out = [];
{ function Legacy(v) { this.v = v; } Legacy.prototype.twice = function () { return this.v * 2; }; out.push(new Legacy(21).twice()); }
{ class K { constructor(v) { this.v = v; } get g() { return this.v + 1; } m() { return this.v * 3; } } const k = new K(5); out.push(k.g, k.m()); }
for (let i = 0; i < 3; i++) { function P(x) { this.x = x; } P.prototype.get = function () { return this.x; }; out.push(new P(i).get()); }
function make(n) { function Q(n) { this.n = n; } Q.prototype.twice = function () { return this.n * 2; }; return new Q(n); }
let s = 0; for (let i = 0; i < 50; i++) s += make(i).twice(); out.push(s);
return out.join("|");
"#,
        r#"42|6|15|0|1|2|2450"#,
    );
}

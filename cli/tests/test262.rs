//! Running test262, rather than only counting it.
//!
//! §M12's acceptance is *"the relevant `test262` subset passes at >80% for implemented
//! builtins"*. Until M13 there was no way to attempt a single case, so the companion harness in
//! `crisol-builtins` reports a census instead — what running *would* involve. Compiled programs
//! now run, so this attempts them and reports what actually happens.
//!
//! # What "passing" means here
//!
//! A test262 case is a program that throws on failure and returns normally on success. crisol
//! has no throw path yet, so **a case that runs to completion has not necessarily passed** — it
//! may have reached an assertion it could not signal. This runner therefore reports three
//! numbers and does not collapse them:
//!
//! - **refused** — the compiler said what it could not handle. The honest majority today.
//! - **crashed** — it built and then died, which is a bug here rather than a missing feature.
//! - **ran** — it built and exited cleanly.
//!
//! `ran` is an *upper bound* on the pass rate, not the pass rate. Reporting it as a pass rate
//! would be the same overclaim the census harness exists to avoid, one stage later.
//!
//! Point `CRISOL_TEST262_ROOT` at a checkout. Absent, this skips; `CRISOL_REQUIRE_TEST262=1`
//! turns the absence into a failure so CI cannot pass by finding nothing.

#[path = "../../tests/support/test262.rs"]
mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use std::io::Write as _;

use support::{Metadata, discover, discover_under, parse, skip_or_root};

/// How many cases to attempt unless told otherwise.
///
/// Every case that compiles also links and runs, which costs a `cc` invocation — so the whole
/// corpus is minutes rather than seconds. The default is a sample large enough for the
/// proportions to mean something; `CRISOL_TEST262_ALL=1` runs all of them.
///
/// **The cost grows as the engine improves**, which is not obvious: a refused case costs
/// milliseconds and a compiled one costs a `cc` invocation, so the run gets slower every time
/// something stops being refused. `CRISOL_TEST262_SAMPLE` exists for that — a smaller sample
/// while iterating, with the default kept for any number that gets reported, because two
/// sample sizes are two different measurements and comparing them says nothing.
const SAMPLE: usize = 400;

/// The sample size to use, honouring `CRISOL_TEST262_SAMPLE`.
fn sample_size() -> usize {
    std::env::var("CRISOL_TEST262_SAMPLE")
        .ok()
        // An empty or unparseable value falls back rather than failing: this is a dial on a
        // measurement, and a typo in it should not stop the measurement happening.
        .and_then(|value| value.parse().ok())
        .unwrap_or(SAMPLE)
}

/// What happened to one case.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Outcome {
    /// The compiler named something it does not handle.
    Refused(String),
    /// It built and then threw — which is how a test262 case reports failure. Carries what
    /// was thrown, because the *reason* is the list worth reading once cases start running.
    Failed(String),
    /// It built and then died on a signal, which is a bug here rather than a wrong answer.
    Crashed,
    /// It built, ran and returned normally. **This is a pass.**
    Ran,
}

/// Where a case ended and why, in full — the results file's last three columns.
///
/// An [`Outcome`]'s reason is a *shape*, cut short so failures group into a ranking. A nightly
/// regression report needs the opposite: one case's whole story, enough to know which step broke
/// without re-running it — whether the build stopped at parse, compile or link; whether the program
/// threw (and the whole message), timed out, ran out of memory or died on a signal (and its last
/// words on stderr).
#[derive(Default)]
struct Trace {
    /// The last step the case reached: `harness`, `parse`, `compile`, `link`, `run`, `throw`,
    /// `async`, `timeout`, `oom`, `signal`, `exit` or `spawn`.
    step: &'static str,
    /// The whole message for that step, on one line.
    detail: String,
}

impl Trace {
    fn at(&mut self, step: &'static str, detail: impl Into<String>) {
        self.step = step;
        self.detail = detail.into();
    }
}

/// How long a detail may be in the results file — whole messages, but not whole stack dumps.
const DETAIL_LIMIT: usize = 600;

/// The last few non-empty lines of a stream, joined — a crash's last words.
fn tail_of(stream: &[u8]) -> String {
    let text = String::from_utf8_lossy(stream);
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(4)..].join(" | ")
}

/// Classifies a finished (or killed) run into a [`Trace`] step and detail.
fn trace_exit(result: &std::io::Result<std::process::Output>, trace: &mut Trace) {
    let output = match result {
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            return trace.at(
                "timeout",
                format!("killed after {}s", case_timeout().as_secs()),
            );
        }
        Err(error) => return trace.at("spawn", error.to_string()),
        Ok(output) => output,
    };
    match output.status.code() {
        Some(0) => trace.at("run", ""),
        Some(1) => trace.at(
            "throw",
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .find_map(|line| line.strip_prefix("uncaught: "))
                .map_or_else(|| tail_of(&output.stderr), str::to_owned),
        ),
        Some(75) => trace.at(
            "oom",
            format!("out of memory (exit 75): {}", tail_of(&output.stderr)),
        ),
        Some(code) => trace.at("exit", format!("exit {code}: {}", tail_of(&output.stderr))),
        None => trace.at("signal", signal_text(&output.status, &output.stderr)),
    }
}

#[cfg(unix)]
fn signal_text(status: &std::process::ExitStatus, stderr: &[u8]) -> String {
    use std::os::unix::process::ExitStatusExt as _;
    let signal = status.signal().unwrap_or_default();
    let name = match signal {
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        7 | 10 => "SIGBUS",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        _ => "signal",
    };
    format!("signal {signal} ({name}): {}", tail_of(stderr))
}

#[cfg(not(unix))]
fn signal_text(_: &std::process::ExitStatus, stderr: &[u8]) -> String {
    format!("no exit code: {}", tail_of(stderr))
}

/// The build step a [`crisol::build::BuildError`] stopped at.
fn build_step(error: &crisol::build::BuildError) -> &'static str {
    match error {
        crisol::build::BuildError::Parse { .. } => "parse",
        crisol::build::BuildError::Link { .. } => "link",
        crisol::build::BuildError::Unreadable { .. } => "harness",
        _ => "compile",
    }
}

/// The per-case time limit, honouring `CRISOL_TEST262_TIMEOUT` (seconds).
fn case_timeout() -> Duration {
    std::env::var("CRISOL_TEST262_TIMEOUT")
        .ok()
        .and_then(|s| s.parse().ok())
        .map_or(CASE_TIMEOUT, Duration::from_secs)
}

fn runtime_archive() -> Option<PathBuf> {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    for profile in ["debug", "release"] {
        let candidate = target.join(profile).join("libcrisol_abi.a");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// The source a case runs as: the always-included harness, its own includes, then the test.
fn assemble(root: &Path, case: &Path, metadata: &Metadata) -> Option<String> {
    let body = std::fs::read_to_string(case).ok()?;
    if metadata.flags.iter().any(|flag| flag == "raw") {
        return Some(body);
    }
    let mut source = String::new();
    // **An `onlyStrict` case runs as strict code**, as every test262 runner does it: the directive
    // goes first, ahead of the harness, so it is the program's directive prologue. Without it such a
    // case ran sloppy — now that sloppy functions coerce `this`, a case asserting `this === undefined`
    // would fail for the wrong reason.
    if metadata.flags.iter().any(|flag| flag == "onlyStrict") {
        source.push_str("\"use strict\";\n");
    }
    // An `async`-flagged case calls `$DONE` to report completion but does not list the harness file
    // that defines it — a test262 runner always adds `doneprintHandle.js` for such a case. Without it
    // `$DONE` is an undefined global and every async case throws a `ReferenceError` instead of running
    // (D-296).
    let done_handle = metadata
        .flags
        .iter()
        .any(|flag| flag == "async")
        .then(|| "doneprintHandle.js".to_owned());
    for include in ["assert.js", "sta.js"]
        .iter()
        .map(|name| (*name).to_owned())
        .chain(done_handle)
        .chain(metadata.includes.iter().cloned())
    {
        let path = root.join("harness").join(&include);
        source.push_str(&std::fs::read_to_string(path).ok()?);
        source.push('\n');
    }
    // In a module the harness's functions are module bindings, not globals; `asyncTest` checks
    // for a global `$DONE`, as it is in the script the harness normally runs as (D-420).
    if metadata.flags.iter().any(|flag| flag == "module")
        && metadata.flags.iter().any(|flag| flag == "async")
    {
        source.push_str("globalThis.$DONE = $DONE;\n");
    }
    source.push_str(&body);
    Some(source)
}

/// How long one case may run before it is killed.
///
/// A compiled case is milliseconds of work; anything past this is not slow but stuck.
const CASE_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs `binary`, killing it if it will not stop.
///
/// **A harness must not hang.** `Command::output` waits for ever, so one case that loops
/// takes the whole run with it — and a hung job reports nothing, holds a runner for its full
/// hour, and looks like broken infrastructure rather than a bug in the engine. Forty-five
/// minutes of a ninety-second step went into finding that out the other way.
///
/// A killed case reports as a *crash*, which is the honest category: it built, it ran, and it
/// did not come back.
fn run_with_timeout(binary: &Path, can_block: bool) -> std::io::Result<std::process::Output> {
    let mut command = Command::new(binary);
    // A memory limit per case (D-439): a runaway case exits with the out-of-memory code — a crash
    // here — instead of filling the machine's memory and swap.
    command.env("CRISOL_MAX_MEMORY", "1536");
    // A `CanBlockIsFalse` case runs in an agent whose `[[CanBlock]]` is false — host
    // configuration, which a compiled program reads from its environment (D-422).
    if !can_block {
        command.env("CRISOL_CAN_BLOCK", "0");
    }
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + case_timeout();
    loop {
        if child.try_wait()?.is_some() {
            return child.wait_with_output();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the case did not finish",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn attempt(
    root: &Path,
    case: &Path,
    work: &Path,
    index: usize,
    trace: &mut Trace,
) -> Option<Outcome> {
    trace.at(
        "harness",
        "unreadable, or its metadata or includes could not be assembled",
    );
    let metadata = parse(&std::fs::read_to_string(case).ok()?)?;
    // Both **async** and **module** cases run now (D-288, D-295). An async case's `doneprintHandle.js`
    // include defines `$DONE`, which calls the `print` global, and the entry point drains the microtask
    // queue before exiting — so the awaited work finishes and `$DONE` prints a completion or failure
    // marker that `judge` reads. The protocol is "passed iff `Test262:AsyncTestComplete` was printed".
    let is_async = metadata.flags.iter().any(|flag| flag == "async");
    let is_module = metadata.flags.iter().any(|flag| flag == "module");
    let can_block = !metadata.flags.iter().any(|flag| flag == "CanBlockIsFalse");
    let source = assemble(root, case, &metadata)?;

    // A `negative: { phase: runtime }` case passes by throwing the named error, uncaught.
    let runtime_negative = metadata
        .negative
        .as_ref()
        .filter(|(phase, _)| phase == "runtime")
        .map(|(_, kind)| kind.as_str());
    if is_module {
        // A module case can also fail at `resolution` — an import that names nothing — which is
        // as much a refusal to load as a parse error is.
        let load_negative = metadata.negative.as_ref().is_some_and(|(phase, _)| {
            phase == "parse" || phase == "early" || phase == "resolution"
        });
        return Some(attempt_module(
            root,
            case,
            &source,
            is_async,
            (work, index),
            (load_negative, runtime_negative, can_block),
            trace,
        ));
    }

    let directory = work.join(format!("case{index}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).ok()?;
    // **A script that may call `import()` gets copies of the siblings it names** (D-411, D-420), as a
    // module case does, so its relative specifiers resolve to the `_FIXTURE.js` modules; everything
    // stays under the work directory.
    if source.contains("import")
        && let (Some(parent), Some(own)) = (case.parent(), case.file_name())
    {
        copy_referenced(root, parent, &source, &directory, own);
    }
    // Under its own name, so an `import()` of itself reaches it.
    let file = directory.join(case.file_name().unwrap_or(std::ffi::OsStr::new("main.js")));
    std::fs::write(&file, &source).ok()?;
    let binary = directory.join("main");
    trace.at("compile", "");

    // A `negative: { phase: parse }` (or `early`) case is **supposed** not to compile, so the
    // compiler refusing it is the pass — not a gap to count as refused. The error at parse is a
    // `SyntaxError`, which is what these cases ask for; a standard test262 harness credits the
    // refusal without re-deriving the exact message. Conversely, one that compiles when it should
    // not have is the failure.
    let parse_negative = metadata
        .negative
        .as_ref()
        .is_some_and(|(phase, _)| phase == "parse" || phase == "early");
    // A case is a Script, where a top-level `return` is a `SyntaxError` (D-446).
    let outcome = match crisol::build::build_script(&file, &binary, &runtime_archive()?) {
        // **Only a parse error is the pass.** A construct the compiler does not handle yet is a gap,
        // not the `SyntaxError` the case asks for — crediting it counted every refusal of an
        // unimplemented feature as a conformance pass.
        Err(crisol::build::BuildError::Parse { .. }) if parse_negative => {
            trace.at("parse", "refused at parse, as the negative case asks");
            Outcome::Ran
        }
        Err(error) => {
            trace.at(build_step(&error), error.to_string());
            Outcome::Refused(stage_of(&error))
        }
        Ok(()) if parse_negative => {
            trace.at("parse", "built, but the case expects a parse/early error");
            Outcome::Failed("compiled, but the case is a negative parse test".to_owned())
        }
        Ok(()) => judge(&binary, is_async, runtime_negative, can_block, trace),
    };
    let _ = std::fs::remove_dir_all(&directory);
    Some(outcome)
}

/// Runs a built case and turns its exit and output into an [`Outcome`] — shared by the script and
/// module paths. An async case passes only if `$DONE` printed the completion marker (exiting cleanly is
/// not enough: a case that scheduled nothing, or reported `$DONE(error)`, also exits 0); a sync case
/// passes on a clean exit; exit 1 is the entry reporting an uncaught throw, which is how a failed
/// assertion signals; anything else — a signal, a panic — is ours.
fn judge(
    binary: &Path,
    is_async: bool,
    runtime_negative: Option<&str>,
    can_block: bool,
    trace: &mut Trace,
) -> Outcome {
    let result = run_with_timeout(binary, can_block);
    trace_exit(&result, trace);
    if let Some(kind) = runtime_negative {
        if trace.step == "throw" {
            trace.detail = format!("expected {kind}, threw: {}", trace.detail);
        } else if trace.step == "run" {
            trace.at("run", format!("expected {kind}, but nothing was thrown"));
        }
        return match result {
            Ok(output) if output.status.code() == Some(1) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let thrown = stderr
                    .lines()
                    .find_map(|line| line.strip_prefix("uncaught: "))
                    .unwrap_or_default();
                if thrown == kind || thrown.starts_with(&format!("{kind}:")) {
                    Outcome::Ran
                } else {
                    Outcome::Failed(format!(
                        "expected a {kind}, threw {}",
                        thrown_reason(&stderr)
                    ))
                }
            }
            Ok(output) if output.status.success() => {
                Outcome::Failed(format!("expected a {kind}, but nothing was thrown"))
            }
            _ => Outcome::Crashed,
        };
    }
    match result {
        Ok(output) if is_async => {
            let out = String::from_utf8_lossy(&output.stdout);
            if out.contains("Test262:AsyncTestComplete") {
                Outcome::Ran
            } else {
                trace.at(
                    "async",
                    out.lines()
                        .find(|line| line.contains("Test262:AsyncTestFailure"))
                        .map_or_else(
                            || {
                                format!(
                                    "no AsyncTestComplete; {}; stdout: {}",
                                    if trace.detail.is_empty() {
                                        trace.step.to_owned()
                                    } else {
                                        format!("{}: {}", trace.step, trace.detail)
                                    },
                                    tail_of(&output.stdout)
                                )
                            },
                            str::to_owned,
                        ),
                );
                Outcome::Failed(async_reason(&out))
            }
        }
        Ok(output) if output.status.success() => Outcome::Ran,
        Ok(output) if output.status.code() == Some(1) => {
            Outcome::Failed(thrown_reason(&String::from_utf8_lossy(&output.stderr)))
        }
        _ => Outcome::Crashed,
    }
}

/// Runs a `module`-flagged case (D-295, D-420). The assembled harness-plus-test is written, under the
/// case's own file name, into a private directory beside copies of every sibling it reaches by a
/// `./…` string — so its relative `import`s resolve to the fixtures, and a fixture that imports the
/// case back (`instn-iee-bndng-*`) reaches the harnessed entry rather than the bare file, which ran
/// as a second module with no `assert` in scope. The checkout is never written to.
fn attempt_module(
    root: &Path,
    case: &Path,
    source: &str,
    is_async: bool,
    (work, index): (&Path, usize),
    (load_negative, runtime_negative, can_block): (bool, Option<&str>, bool),
    trace: &mut Trace,
) -> Outcome {
    let (Some(directory), Some(own)) = (case.parent(), case.file_name()) else {
        trace.at("harness", "the case path has no parent or file name");
        return Outcome::Crashed;
    };
    trace.at("harness", "its module fixtures could not be copied");
    let build_dir = work.join(format!("module{index}"));
    let _ = std::fs::remove_dir_all(&build_dir);
    let outcome = (|| {
        let sources = build_dir.join("src");
        std::fs::create_dir_all(&sources).ok()?;
        copy_referenced(root, directory, source, &sources, own);
        let entry = sources.join(own);
        std::fs::write(&entry, source).ok()?;
        let binary = build_dir.join("main");
        let runtime = runtime_archive()?;
        trace.at("compile", "");
        Some(
            match crisol::build::build_modules(&entry, &binary, &runtime) {
                Err(
                    error @ (crisol::build::BuildError::Parse { .. }
                    | crisol::build::BuildError::Module { .. }),
                ) if load_negative => {
                    trace.at(
                        build_step(&error),
                        "refused to load, as the negative case asks",
                    );
                    Outcome::Ran
                }
                Err(error) => {
                    trace.at(build_step(&error), error.to_string());
                    Outcome::Refused(stage_of(&error))
                }
                Ok(()) if load_negative => {
                    trace.at(
                        "parse",
                        "built, but the case expects a parse/resolution error",
                    );
                    Outcome::Failed(
                        "compiled, but the case is a negative parse or resolution test".to_owned(),
                    )
                }
                Ok(()) => judge(&binary, is_async, runtime_negative, can_block, trace),
            },
        )
    })()
    .unwrap_or(Outcome::Crashed);
    let _ = std::fs::remove_dir_all(&build_dir);
    outcome
}

/// Copies into `into` every file of `directory` that `source` names as a quoted `./name` — and,
/// transitively, every file those name — except `own`, the case itself, which the caller writes. A
/// sibling *test* is written assembled with its harness (`root`'s), a fixture as it is.
fn copy_referenced(
    root: &Path,
    directory: &Path,
    source: &str,
    into: &Path,
    own: &std::ffi::OsStr,
) {
    let mut pending = vec![source.to_owned()];
    let mut seen: Vec<String> = Vec::new();
    while let Some(text) = pending.pop() {
        for quote in ['\'', '"'] {
            let marker = format!("{quote}./");
            for (at, _) in text.match_indices(&marker) {
                let rest = &text[at + marker.len()..];
                let Some(end) = rest.find(quote) else {
                    continue;
                };
                let name = &rest[..end];
                if name.is_empty()
                    || name.contains('/')
                    || std::ffi::OsStr::new(name) == own
                    || seen.iter().any(|known| known == name)
                {
                    continue;
                }
                seen.push(name.to_owned());
                let from = directory.join(name);
                if let Ok(contents) = std::fs::read_to_string(&from) {
                    // **Another test file** (not a `_FIXTURE`) that the case imports runs with its
                    // own harness, as it would were the harness the global script a test262 runner
                    // makes of it; bare, its `assert` is an unbound name.
                    let written = if name.contains("_FIXTURE") {
                        contents.clone()
                    } else {
                        parse(&contents)
                            .and_then(|metadata| assemble(root, &from, &metadata))
                            .unwrap_or_else(|| contents.clone())
                    };
                    if std::fs::write(into.join(name), &written).is_ok() {
                        pending.push(contents);
                    }
                } else {
                    let _ = std::fs::copy(&from, into.join(name));
                }
            }
        }
    }
}

/// Which built-in a case is testing, from its path.
///
/// The thrown message says `is not a function` without naming what was called — the callee is a
/// value, and by the time the call fails nothing holds the name it was read from. The path does
/// know, and it is what turns 90 identical failures into a list of what to write.
fn area_of(case: &Path) -> String {
    let parts: Vec<&str> = case
        .iter()
        .filter_map(|part| part.to_str())
        .skip_while(|part| *part != "built-ins")
        .skip(1)
        .collect();
    match parts.as_slice() {
        [] => "unknown".to_owned(),
        [one] => (*one).to_owned(),
        [one, two, ..] if *two == "prototype" => format!("{one}.prototype"),
        [one, ..] => (*one).to_owned(),
    }
}

/// What a failing case threw, reduced to something worth counting.
///
/// The entry point prints `uncaught: …`. A test262 assertion message names the value it saw, so
/// the messages are nearly all distinct — grouping needs the *shape* of the complaint rather
/// than its text, or every case is its own row and the list says nothing.
fn thrown_reason(stderr: &str) -> String {
    let line = stderr
        .lines()
        .find(|line| line.starts_with("uncaught: "))
        .map_or("nothing", |line| &line["uncaught: ".len()..])
        .trim();
    // Grouped by the *shape* of the complaint, not its text. test262's messages name the value
    // they saw — "Expected SameValue(«undefined», «1») to be true" — so keeping them whole puts
    // every case in its own row and the ranking says nothing.
    let trimmed = line.trim_start_matches("Test262Error: ");
    let shape: String = trimmed
        .split_whitespace()
        .take_while(|word| !word.starts_with('\u{ab}'))
        .take(8)
        .collect::<Vec<_>>()
        .join(" ");
    if shape.is_empty() {
        trimmed.chars().take(60).collect()
    } else {
        shape
    }
}

/// Why an async case failed, reduced to something worth counting. `$DONE(error)` prints
/// `Test262:AsyncTestFailure:<error>`; no marker at all means it never completed — a scheduled
/// continuation that threw, an `await` that never settled, or a `$DONE` never reached.
fn async_reason(stdout: &str) -> String {
    let Some(line) = stdout
        .lines()
        .find(|line| line.contains("Test262:AsyncTestFailure"))
    else {
        return "async did not complete".to_owned();
    };
    let after = line
        .split("AsyncTestFailure:")
        .nth(1)
        .unwrap_or(line)
        .trim()
        .trim_start_matches("Test262Error: ");
    let shape: String = after
        .split_whitespace()
        .take(8)
        .collect::<Vec<_>>()
        .join(" ");
    if shape.is_empty() {
        "async failure".to_owned()
    } else {
        shape
    }
}

/// Which stage refused, and the first construct it named.
///
/// Grouped by construct rather than by message, because the useful output is a ranked list of
/// what to implement next — not a histogram of error strings.
fn stage_of(error: &crisol::build::BuildError) -> String {
    match error {
        crisol::build::BuildError::Unsupported { constructs } => constructs.first().map_or_else(
            || "unsupported".to_owned(),
            |first| first.split(" (byte").next().unwrap_or(first).to_owned(),
        ),
        crisol::build::BuildError::Parse { .. } => "parse".to_owned(),
        // **The message, not just the word.** A link failure recorded as `"link"` grouped
        // twelve thousand cases under one row that said nothing about why — and the cause was
        // a missing `-lpthread` that the message names outright. The last line is the one
        // that carries it; the rest is the command echo.
        crisol::build::BuildError::Link { message } => {
            let detail = message
                .lines()
                .rfind(|line| !line.trim().is_empty())
                .unwrap_or("link");
            format!("link: {}", detail.chars().take(80).collect::<String>())
        }
        crisol::build::BuildError::Malformed { .. } => "malformed IR".to_owned(),
        // The backend's own message, not just "codegen": it names the construct it could not
        // lower, and that is the list worth reading. The function name prefix is stripped so
        // the same refusal from different functions groups together.
        crisol::build::BuildError::Codegen { message } => {
            let reason = message.rsplit(": ").next().unwrap_or(message);
            // Every distinct string literal would otherwise be its own row, which buries the
            // one fact worth reading: string constants are unsupported, once.
            if reason.starts_with("cannot compile Const(String(") {
                return "codegen: string constant".to_owned();
            }
            format!("codegen: {reason}")
        }
        crisol::build::BuildError::Unreadable { .. } => "unreadable".to_owned(),
        crisol::build::BuildError::Module { .. } => "module graph".to_owned(),
    }
}

#[test]
fn the_suite_is_attempted_and_the_result_reported() {
    let Some(root) = skip_or_root() else {
        return;
    };
    assert!(
        runtime_archive().is_some() || std::env::var("CRISOL_REQUIRE_TEST262").is_err(),
        "CRISOL_REQUIRE_TEST262 is set and libcrisol_abi.a was not found. \
         Build it first: cargo build -p crisol-abi"
    );
    if runtime_archive().is_none() {
        return;
    }

    // `CRISOL_TEST262_SCOPE=all` walks the whole of `test/` — `language`, `annexB`, `intl402` and
    // `staging` as well as `built-ins` — which is the corpus a conformance number means.
    let whole = std::env::var("CRISOL_TEST262_SCOPE").is_ok_and(|scope| scope == "all");
    let mut cases = if whole {
        discover_under(&root.join("test"))
    } else {
        discover(&root)
    };
    assert!(!cases.is_empty(), "the suite root has no cases");
    // `CRISOL_TEST262_SHARD=i/n` keeps every n-th case starting at i, so n CI jobs split the corpus
    // between them with no case run twice and none skipped.
    if let Some((index, count)) = std::env::var("CRISOL_TEST262_SHARD")
        .ok()
        .and_then(|shard| {
            let (index, count) = shard.split_once('/')?;
            Some((index.parse::<usize>().ok()?, count.parse::<usize>().ok()?))
        })
        .filter(|(index, count)| *count > 0 && index < count)
    {
        cases = cases
            .into_iter()
            .enumerate()
            .filter(|(position, _)| position % count == index)
            .map(|(_, case)| case)
            .collect();
    }
    // **A path filter narrows the run to one area.** Driving a single feature to zero — say the
    // RegExp property escapes — means running every case under that directory and nothing else, so
    // the signal is not diluted by a sample of the whole corpus. A substring match on the case path
    // (`CRISOL_TEST262_FILTER=RegExp/property-escapes`), and when it is set every matching case runs:
    // the sample exists for the undifferentiated whole, not for a deliberately chosen slice.
    let filter = std::env::var("CRISOL_TEST262_FILTER").unwrap_or_default();
    if !filter.is_empty() {
        // Comma-separated alternatives, so one run can cover several unrelated cases.
        cases.retain(|case| {
            let path = case.to_string_lossy();
            filter.split(',').any(|part| path.contains(part))
        });
        assert!(!cases.is_empty(), "no case path contains {filter:?}");
    }
    // **Empty counts as unset.** `std::env::var` answers `Ok("")` for a variable set to
    // nothing, and a workflow that computes this value writes an empty string when it means
    // "no" — so `is_ok()` alone would read that as a request for all twelve thousand cases,
    // which is the one outcome the sample size exists to avoid.
    let all = !filter.is_empty()
        || std::env::var("CRISOL_TEST262_ALL").is_ok_and(|value| !value.is_empty());
    let limit = if all {
        cases.len()
    } else {
        sample_size().min(cases.len())
    };
    // Evenly spaced rather than the first N: the corpus is ordered by directory, so a prefix
    // is entirely `Array` and says nothing about the rest.
    let step = cases.len().div_ceil(limit);
    let work = std::env::temp_dir().join("crisol-test262");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a working directory");

    let mut attempted = 0usize;
    let mut ran = 0usize;
    let mut failed = 0usize;
    let mut crashed = Vec::new();
    let mut refusals: BTreeMap<String, usize> = BTreeMap::new();
    let mut passing = Vec::new();
    let mut failures: BTreeMap<String, usize> = BTreeMap::new();
    let mut areas: BTreeMap<String, usize> = BTreeMap::new();
    let mut examples: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut by_case: Vec<(PathBuf, String)> = Vec::new();

    // `CRISOL_TEST262_RESULTS=<file>`: one tab-separated line per case — outcome, path, reason, then
    // the [`Trace`]: step, milliseconds and the whole detail — so sharded runs can be added up and
    // every case's fate read, and a failing case says which step broke without being re-run.
    let mut results = std::env::var("CRISOL_TEST262_RESULTS")
        .ok()
        .filter(|path| !path.is_empty())
        .and_then(|path| std::fs::File::create(path).ok())
        .map(std::io::BufWriter::new);
    let relative = |case: &Path| {
        case.strip_prefix(root.join("test"))
            .unwrap_or(case)
            .display()
            .to_string()
    };
    let one_line = |text: &str, limit: usize| -> String {
        text.replace(['\t', '\n', '\r'], " ")
            .chars()
            .take(limit)
            .collect()
    };
    for (index, case) in cases.iter().step_by(step).enumerate() {
        let mut trace = Trace::default();
        let started = Instant::now();
        let attempted_case = attempt(&root, case, &work, index, &mut trace);
        let millis = started.elapsed().as_millis();
        let Some(outcome) = attempted_case else {
            if let Some(results) = results.as_mut() {
                let _ = writeln!(
                    results,
                    "UNREADABLE\t{}\t\t{}\t{millis}\t{}",
                    relative(case),
                    trace.step,
                    one_line(&trace.detail, DETAIL_LIMIT)
                );
            }
            continue;
        };
        if let Some(results) = results.as_mut() {
            let (kind, reason) = match &outcome {
                Outcome::Ran => ("PASS", String::new()),
                Outcome::Failed(reason) => ("FAIL", reason.clone()),
                Outcome::Crashed => ("CRASH", trace.step.to_owned()),
                Outcome::Refused(reason) => ("REFUSED", reason.clone()),
            };
            // A pass's detail is dropped: the file stays small and every detail left means trouble.
            let detail = if outcome == Outcome::Ran {
                String::new()
            } else {
                one_line(&trace.detail, DETAIL_LIMIT)
            };
            let _ = writeln!(
                results,
                "{kind}\t{}\t{}\t{}\t{millis}\t{detail}",
                relative(case),
                one_line(&reason, usize::MAX),
                trace.step
            );
            // Flushed per case, so a shard whose runner is reclaimed mid-run still shows on disk
            // the last case that finished, and the next one in shard order is the suspect.
            let _ = results.flush();
        }
        attempted += 1;
        match outcome {
            Outcome::Ran => {
                ran += 1;
                passing.push(case.clone());
            }
            Outcome::Failed(reason) => {
                failed += 1;
                let reason_key = reason.clone();
                *failures.entry(reason).or_default() += 1;
                *areas.entry(area_of(case)).or_default() += 1;
                examples
                    .entry(reason_key.clone())
                    .or_default()
                    .push(case.clone());
                by_case.push((case.clone(), reason_key));
            }
            Outcome::Crashed => crashed.push(case.clone()),
            Outcome::Refused(reason) => *refusals.entry(reason).or_default() += 1,
        }
    }
    let _ = std::fs::remove_dir_all(&work);

    let mut ranked: Vec<(&String, &usize)> = refusals.iter().collect();
    ranked.sort_by(|left, right| right.1.cmp(left.1).then(left.0.cmp(right.0)));

    println!(
        "test262: {attempted} attempted of {} discovered",
        cases.len()
    );
    println!("  passed:   {ran}");
    println!("  failed:   {failed}");
    println!("  crashed:  {}", crashed.len());
    println!("  refused:  {}", attempted - ran - failed - crashed.len());
    println!("what the compiler refused, most common first:");
    for (reason, count) in ranked.iter().take(20) {
        println!("  {count:>5}  {reason}");
    }
    let mut by_reason: Vec<(&String, &usize)> = failures.iter().collect();
    by_reason.sort_by(|left, right| right.1.cmp(left.1).then(left.0.cmp(right.0)));
    println!("what ran and then threw, most common first:");
    for (reason, count) in by_reason.iter().take(20) {
        println!("  {count:>5}  {reason}");
    }
    let mut by_area: Vec<(&String, &usize)> = areas.iter().collect();
    by_area.sort_by(|left, right| right.1.cmp(left.1).then(left.0.cmp(right.0)));
    // A count says how much and a path says what. The thrown message cannot name the method
    // that was missing — the callee is a value by then — so the cases themselves have to.
    //
    // **Several reasons rather than only the first.** One reason's examples answer one
    // question and the run costs an hour, so the next question waits an hour for its own
    // answer. Printing the top handful is free and removes that round trip.
    println!("examples, by failure:");
    for (reason, _) in by_reason.iter().take(8) {
        let Some(cases) = examples.get(*reason) else {
            continue;
        };
        println!("  {reason}");
        for case in cases.iter().take(6) {
            println!("    {}", case.display());
        }
    }
    println!("which built-ins those failures are testing:");
    for (area, count) in by_area.iter().take(20) {
        println!("  {count:>5}  {area}");
    }
    // The same cases again, cut the other way. An area is what gets worked on — "Object" is a
    // morning's work and "cannot read a property of undefined" is a symptom of six unrelated
    // things — so the areas need their own examples, each with what it threw.
    println!("examples, by area:");
    for (area, _) in by_area.iter().take(6) {
        println!("  {area}");
        for (case, reason) in by_case
            .iter()
            .filter(|(case, _)| area_of(case) == **area)
            .take(10)
        {
            println!("    {}: {reason}", case.display());
        }
    }
    // Named rather than counted, so a fall in the number can be read as "these stopped
    // passing" rather than taken on trust. A fix that makes a case *correctly* fail looks
    // exactly like a regression in the total.
    //
    // **Every failure, not a capped sample**, when asked — the capped examples answer "what
    // kind" but driving a whole area to zero needs the full list. Behind a variable so the
    // ordinary report stays readable.
    if std::env::var("CRISOL_TEST262_DUMP_FAILURES").is_ok_and(|value| !value.is_empty()) {
        println!("every failure:");
        for (case, reason) in &by_case {
            println!("  {}: {reason}", case.display());
        }
    }
    println!("what passed:");
    for case in &passing {
        println!("  {}", case.display());
    }
    for case in crashed.iter().take(10) {
        println!("crashed: {}", case.display());
    }

    if let Some(results) = results.as_mut() {
        let _ = results.flush();
    }
    // **A case that built and then died is a bug here**, not a missing feature, and is the one
    // outcome that must not be allowed to accumulate quietly. A whole-corpus shard reports its
    // crashes through the results file instead, so one crash does not hide the shard's numbers.
    assert!(
        whole || crashed.is_empty(),
        "{} case(s) compiled and then crashed",
        crashed.len()
    );
}

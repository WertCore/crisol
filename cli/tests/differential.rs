//! §M14's differential suite: the same programs through crisol's AOT path, the dev-mode engine
//! and Node.js, with their output compared (D-457).
//!
//! # The legs
//!
//! - **aot** — `crisol::build::build_script`, then the native binary. A Script, as test262 runs
//!   its cases, so top-level declarations are global bindings in every leg.
//! - **node** — the reference: `tests/differential/runners/node.js`, which runs the program as a
//!   Script in Node's main realm.
//! - **interp** — the dev-mode engine. crisol's own (`crisol dev`, through `rquickjs`) is M17 and
//!   does not exist yet, so until it does this leg is a standalone QuickJS (`qjs`) running
//!   `tests/differential/runners/quickjs.mjs` — the same engine, so what it disagrees with Node
//!   about is what the bridge will disagree about. Its divergences are **reported, not failed
//!   on**: they are QuickJS's, not crisol's, and nothing in this repository can fix them.
//!
//! # What is compared
//!
//! Each leg's stdout, line by line, followed by how it ended — completed, or `uncaught <kind>`.
//! Every leg implements crisol's entry-point protocol (the runners reproduce it):
//!
//! - `print(value)` writes one line: primitives as `String` gives them, a BigInt with a trailing
//!   `n`, anything else as `[unprintable]` (crisol's longer wording is normalised to that).
//! - **The script's completion value is not compared.** crisol's entry prints its program's result
//!   as a final line, and for a Script that result is always `undefined`; what a host does with a
//!   script's completion value is the host's business (§16.1.6), so the line is dropped from a
//!   completed AOT run rather than imitated by the runners.
//! - An uncaught throw is `uncaught: <description>` on stderr and exit status 1. **Only the
//!   description's leading kind is compared** — the text before the first `": "`, which for an
//!   error is its `name`. Engine error messages are implementation-defined and differ between
//!   every pair of engines; a program that cares about a message catches it and prints it.
//! - Timers and `queueMicrotask` are each leg's own (D-461). A throw from one of their callbacks is
//!   uncaught at once, and a script that throws runs none of its timers; the runners make Node and
//!   QuickJS behave so.
//! - A program crisol refuses to parse counts as `uncaught SyntaxError`, which is what the other
//!   legs report for it. Any other build failure is a divergence of its own (`refused`).
//! - **A corpus program with a `<name>.expected` beside it is compared against that file**, not
//!   Node, and has no interp leg (D-465). These use `requestAnimationFrame`, which neither engine
//!   has: the file is written from the HTML standard, as the rendered lines of a run (the output,
//!   then `[end] completed` or `[end] uncaught <kind>`). A shim in Node could not be faithful: HTML
//!   drains the microtasks between two callbacks of one frame, and Node can only do that between
//!   macrotasks, where its timers could run.
//!
//! # Driving it
//!
//! Off unless asked for, like test262: `CRISOL_DIFFERENTIAL=1` runs it, skipping cleanly when Node
//! or the runtime archive is absent; `CRISOL_REQUIRE_DIFFERENTIAL=1` runs it and turns either
//! absence into a failure, so CI cannot pass by finding nothing. The rest:
//!
//! | Variable | Meaning | Default |
//! |---|---|---|
//! | `CRISOL_DIFF_GENERATED` | how many generated programs to add | 50 |
//! | `CRISOL_DIFF_SEED` | the first generated program's seed | 1 |
//! | `CRISOL_DIFF_SEEDS` | exactly these seeds (comma-separated), instead | — |
//! | `CRISOL_DIFF_FILTER` | only programs whose name contains this | — |
//! | `CRISOL_DIFF_NO_CORPUS` | skip the hand-written corpus | — |
//! | `CRISOL_DIFF_GC_STRESS` | also run each binary collecting on every allocation | — |
//! | `CRISOL_DIFF_JOBS` | programs in flight at once | min(cores, 4) |
//! | `CRISOL_DIFF_TIMEOUT` | seconds one leg may run | 30 |
//! | `CRISOL_DIFF_NODE` / `CRISOL_DIFF_QJS` | the engines' paths | `node` / `qjs` on `PATH` |
//! | `CRISOL_REQUIRE_INTERP` | fail when no `qjs` is found | — |
//! | `CRISOL_DIFF_EMIT` | write the generated programs to this directory and stop | — |
//!
//! A diverging program is written, with its diff, under `target/tmp/differential-failures/`.
//! A generated one names its seed in its first line, which is all that reproduces it.

#[path = "../../tests/support/jsgen.rs"]
mod jsgen;

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The suite's data: the hand corpus, the runners and the known-divergence list.
fn suite_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/differential")
}

fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| !value.is_empty() && value != "0")
}

fn number<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
}

fn runtime_archive() -> Option<PathBuf> {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    ["debug", "release"]
        .iter()
        .map(|profile| target.join(profile).join("libcrisol_abi.a"))
        .find(|candidate| candidate.is_file())
}

/// `name` on `PATH`, or the path an override variable gives.
fn find_tool(override_var: &str, name: &str) -> Option<PathBuf> {
    if let Ok(path) = std::env::var(override_var)
        && !path.is_empty()
    {
        return Some(PathBuf::from(path));
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).find_map(|directory| {
        [name.to_owned(), format!("{name}.exe")]
            .into_iter()
            .map(|file| directory.join(file))
            .find(|candidate| candidate.is_file())
    })
}

/// One program to run through every leg.
struct Program {
    name: String,
    source: String,
    generated: bool,
    /// The reference written from a specification, for a program no engine here can run as a
    /// reference: `corpus/<name>.expected` (D-465). With one, the Node and QuickJS legs are not run.
    expected: Option<Observation>,
}

/// Reads an `.expected` file: the reference's lines as [`Observation::rendered`] gives them, so the
/// last line is the ending (`[end] completed` or `[end] uncaught <kind>`).
fn parse_expected(text: &str) -> Observation {
    let mut lines: Vec<String> = text
        .replace("\r\n", "\n")
        .lines()
        .map(str::to_owned)
        .collect();
    let end = match lines.pop().as_deref() {
        Some("[end] completed") => End::Completed,
        Some(last) => match last.strip_prefix("[end] uncaught ") {
            Some(kind) => End::Uncaught(kind.to_owned()),
            None => {
                panic!("an .expected file ends with `[end] completed` or `[end] uncaught <kind>`")
            }
        },
        None => panic!("an empty .expected file"),
    };
    Observation { lines, end }
}

/// How a leg's run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum End {
    Completed,
    /// An uncaught throw, by its leading kind (see the module documentation).
    Uncaught(String),
    /// crisol would not build it, for a reason other than a parse error.
    Refused(String),
    /// A signal, an unexpected exit status, or a panic.
    Crashed(String),
    TimedOut,
}

impl std::fmt::Display for End {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Completed => write!(f, "[end] completed"),
            Self::Uncaught(kind) => write!(f, "[end] uncaught {kind}"),
            Self::Refused(why) => write!(f, "[end] refused: {why}"),
            Self::Crashed(how) => write!(f, "[end] crashed: {how}"),
            Self::TimedOut => write!(f, "[end] timed out"),
        }
    }
}

/// What one leg observed: its normalised stdout, then how it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Observation {
    lines: Vec<String>,
    end: End,
}

impl Observation {
    /// The lines a diff compares: the output, then the ending as a final pseudo-line.
    fn rendered(&self) -> Vec<String> {
        let mut lines = self.lines.clone();
        lines.push(self.end.to_string());
        lines
    }
}

/// The leading kind of an uncaught description: `TypeError: x is not a function` → `TypeError`.
fn kind_of(description: &str) -> String {
    description
        .split(": ")
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn normalise_stdout(stdout: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stdout)
        .replace("\r\n", "\n")
        .lines()
        .map(|line| {
            // crisol says why it cannot print an object; the reference runners just say that it
            // cannot.
            if line.starts_with("[unprintable") {
                "[unprintable]".to_owned()
            } else {
                line.to_owned()
            }
        })
        .collect()
}

/// Runs `command`, killing it past `timeout`. Output is drained on threads as it arrives, so a
/// program that prints more than a pipe holds cannot deadlock against the wait.
fn run(mut command: Command, timeout: Duration) -> Result<std::process::Output, End> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| End::Crashed(format!("could not start: {error}")))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let out_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let err_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_reader.join();
                let _ = err_reader.join();
                return Err(End::TimedOut);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => return Err(End::Crashed(format!("could not wait: {error}"))),
        }
    };
    Ok(std::process::Output {
        status,
        stdout: out_reader.join().unwrap_or_default(),
        stderr: err_reader.join().unwrap_or_default(),
    })
}

/// Turns a finished run into an [`Observation`] under the shared protocol.
fn observe(result: Result<std::process::Output, End>) -> Observation {
    let output = match result {
        Ok(output) => output,
        Err(end) => {
            return Observation {
                lines: Vec::new(),
                end,
            };
        }
    };
    let lines = normalise_stdout(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let end = match output.status.code() {
        Some(0) => End::Completed,
        Some(1) => match stderr
            .lines()
            .find_map(|line| line.strip_prefix("uncaught: "))
        {
            Some(description) => End::Uncaught(kind_of(description)),
            None => End::Crashed(format!("exit 1: {}", last_line(&stderr))),
        },
        code => End::Crashed(format!("exit {code:?}: {}", last_line(&stderr))),
    };
    Observation { lines, end }
}

/// Drops the line crisol's entry prints after a program that completes: its result, which for a
/// Script is `undefined` (see the module documentation). Only a completed run prints it.
fn without_completion(mut observation: Observation) -> Observation {
    if observation.end == End::Completed {
        observation.lines.pop();
    }
    observation
}

fn last_line(text: &str) -> String {
    text.lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("(no stderr)")
        .chars()
        .take(200)
        .collect()
}

/// The engines and settings one run uses.
struct Setup {
    runtime: PathBuf,
    node: PathBuf,
    qjs: Option<PathBuf>,
    gc_stress: bool,
    timeout: Duration,
    work: PathBuf,
}

/// Every leg's observation of one program.
struct Legs {
    node: Observation,
    aot: Observation,
    aot_stressed: Option<Observation>,
    interp: Option<Observation>,
}

fn run_program(setup: &Setup, index: usize, program: &Program) -> Legs {
    let directory = setup.work.join(format!("p{index}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, &program.source).expect("write the program");

    let runners = suite_root().join("runners");
    // A program with a written reference uses what neither engine has (`requestAnimationFrame`):
    // the reference is the file, and the interp leg has nothing to be compared on.
    let node = program.expected.clone().unwrap_or_else(|| {
        let mut node = Command::new(&setup.node);
        node.arg(runners.join("node.js")).arg(&file);
        observe(run(node, setup.timeout))
    });

    let interp = setup
        .qjs
        .as_ref()
        .filter(|_| program.expected.is_none())
        .map(|qjs| {
            let mut command = Command::new(qjs);
            command
                .arg("-m")
                .arg(runners.join("quickjs.mjs"))
                .arg(&file);
            observe(run(command, setup.timeout))
        });

    let binary = directory.join("main");
    let (aot, aot_stressed) = match crisol::build::build_script(&file, &binary, &setup.runtime) {
        Err(crisol::build::BuildError::Parse { .. }) => {
            let parse = Observation {
                lines: Vec::new(),
                end: End::Uncaught("SyntaxError".to_owned()),
            };
            (parse.clone(), setup.gc_stress.then_some(parse))
        }
        Err(error) => {
            let refused = Observation {
                lines: Vec::new(),
                end: End::Refused(
                    error
                        .to_string()
                        .lines()
                        .take(3)
                        .collect::<Vec<_>>()
                        .join(" / "),
                ),
            };
            (refused.clone(), setup.gc_stress.then_some(refused))
        }
        Ok(()) => {
            let launch = |stress: bool| {
                let mut command = Command::new(&binary);
                command.env("CRISOL_MAX_MEMORY", "1536");
                if stress {
                    command.env("CRISOL_GC_STRESS", "1");
                }
                command
            };
            let aot = without_completion(observe(run(launch(false), setup.timeout)));
            let stressed = setup
                .gc_stress
                .then(|| without_completion(observe(run(launch(true), setup.timeout * 4))));
            (aot, stressed)
        }
    };
    let _ = std::fs::remove_dir_all(&directory);
    Legs {
        node,
        aot,
        aot_stressed,
        interp,
    }
}

/// A minimal line diff of `expected` against `actual`: the longest common subsequence, with two
/// lines of context around each change and the rest elided. `-` is the reference, `+` the leg.
fn diff(expected: &[String], actual: &[String]) -> String {
    const CONTEXT: usize = 2;
    const MAX_LINES: usize = 40;
    let (n, m) = (expected.len(), actual.len());
    let mut ops: Vec<(char, &str)> = Vec::new();
    if n.saturating_mul(m) <= 4_000_000 {
        // lcs[i][j] = the LCS length of expected[i..] and actual[j..].
        let mut lcs = vec![vec![0u32; m + 1]; n + 1];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i][j] = if expected[i] == actual[j] {
                    lcs[i + 1][j + 1] + 1
                } else {
                    lcs[i + 1][j].max(lcs[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && expected[i] == actual[j] {
                ops.push((' ', &expected[i]));
                i += 1;
                j += 1;
            } else if i < n && (j == m || lcs[i + 1][j] >= lcs[i][j + 1]) {
                // The reference's line first, so a changed line reads `-` then `+`.
                ops.push(('-', &expected[i]));
                i += 1;
            } else {
                ops.push(('+', &actual[j]));
                j += 1;
            }
        }
    } else {
        ops.extend(expected.iter().map(|line| ('-', line.as_str())));
        ops.extend(actual.iter().map(|line| ('+', line.as_str())));
    }
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, (op, _))| *op != ' ')
        .map(|(at, _)| at)
        .collect();
    let near = |at: usize| changed.iter().any(|&change| change.abs_diff(at) <= CONTEXT);
    let mut text = String::new();
    let mut written = 0;
    let mut elided = false;
    for (at, (op, line)) in ops.iter().enumerate() {
        if !near(at) {
            if !elided {
                text.push_str("    ...\n");
                elided = true;
            }
            continue;
        }
        elided = false;
        if written == MAX_LINES {
            text.push_str("    ... (diff truncated)\n");
            break;
        }
        let shown: String = line.chars().take(160).collect();
        text.push_str(&format!("  {op} {shown}\n"));
        written += 1;
    }
    text
}

/// `tests/differential/known-divergences.txt`: program names expected to diverge on the AOT
/// leg, each with its reason after `#`. Expected, not ignored: one that starts agreeing fails the
/// run until it is taken off the list, so the list can only shrink honestly.
fn known_divergences() -> BTreeMap<String, String> {
    let text =
        std::fs::read_to_string(suite_root().join("known-divergences.txt")).unwrap_or_default();
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (name, reason) = line.split_once('#').unwrap_or((line, ""));
            (name.trim().to_owned(), reason.trim().to_owned())
        })
        .collect()
}

fn generated_seeds() -> Vec<u64> {
    if let Ok(list) = std::env::var("CRISOL_DIFF_SEEDS")
        && !list.trim().is_empty()
    {
        return list
            .split(',')
            .filter_map(|seed| seed.trim().parse().ok())
            .collect();
    }
    let first: u64 = number("CRISOL_DIFF_SEED").unwrap_or(1);
    let count: u64 = number("CRISOL_DIFF_GENERATED").unwrap_or(50);
    (first..first + count).collect()
}

fn corpus() -> Vec<Program> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(suite_root().join("corpus"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "js"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
        .into_iter()
        .map(|path| Program {
            name: path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default(),
            source: std::fs::read_to_string(&path).expect("read a corpus program"),
            generated: false,
            expected: std::fs::read_to_string(path.with_extension("expected"))
                .ok()
                .map(|text| parse_expected(&text)),
        })
        .collect()
}

/// A program's verdict against the reference.
enum Verdict {
    Agrees,
    Diverges(String),
}

fn compare(reference: &Observation, leg: &Observation) -> Verdict {
    if reference == leg {
        Verdict::Agrees
    } else {
        // The endings first, so a diff cut short still says how each run finished.
        Verdict::Diverges(format!(
            "    reference: {} after {} lines; this leg: {} after {} lines\n{}",
            reference.end,
            reference.lines.len(),
            leg.end,
            leg.lines.len(),
            diff(&reference.rendered(), &leg.rendered())
        ))
    }
}

#[test]
fn programs_agree_across_aot_dev_mode_and_node() {
    if let Ok(directory) = std::env::var("CRISOL_DIFF_EMIT")
        && !directory.is_empty()
    {
        let directory = PathBuf::from(directory);
        std::fs::create_dir_all(&directory).expect("the emit directory");
        let seeds = generated_seeds();
        for &seed in &seeds {
            std::fs::write(
                directory.join(format!("gen-{seed}.js")),
                jsgen::generate(seed),
            )
            .expect("write a generated program");
        }
        println!(
            "differential: wrote {} generated programs to {}",
            seeds.len(),
            directory.display()
        );
        return;
    }

    let required = flag("CRISOL_REQUIRE_DIFFERENTIAL");
    if !required && !flag("CRISOL_DIFFERENTIAL") {
        println!(
            "differential: skipped (set CRISOL_DIFFERENTIAL=1 to run, \
             CRISOL_REQUIRE_DIFFERENTIAL=1 to insist)"
        );
        return;
    }
    let Some(node) = find_tool("CRISOL_DIFF_NODE", "node") else {
        assert!(
            !required,
            "CRISOL_REQUIRE_DIFFERENTIAL is set and no `node` was found"
        );
        println!("differential: skipped, no `node` on PATH");
        return;
    };
    let Some(runtime) = runtime_archive() else {
        assert!(
            !required,
            "CRISOL_REQUIRE_DIFFERENTIAL is set and libcrisol_abi.a was not found. \
             Build it first: cargo build -p crisol-abi"
        );
        println!("differential: skipped, no runtime archive (cargo build -p crisol-abi)");
        return;
    };
    let qjs = find_tool("CRISOL_DIFF_QJS", "qjs");
    assert!(
        qjs.is_some() || !flag("CRISOL_REQUIRE_INTERP"),
        "CRISOL_REQUIRE_INTERP is set and no `qjs` was found"
    );

    let mut programs = if flag("CRISOL_DIFF_NO_CORPUS") {
        Vec::new()
    } else {
        corpus()
    };
    programs.extend(generated_seeds().into_iter().map(|seed| Program {
        name: format!("gen-{seed}"),
        source: jsgen::generate(seed),
        generated: true,
        expected: None,
    }));
    if let Ok(filter) = std::env::var("CRISOL_DIFF_FILTER")
        && !filter.is_empty()
    {
        programs.retain(|program| program.name.contains(&filter));
    }
    assert!(!programs.is_empty(), "no programs to run");
    let generated_count = programs.iter().filter(|program| program.generated).count();

    let work = std::env::temp_dir().join(format!("crisol-differential-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a working directory");
    let setup = Setup {
        runtime,
        node,
        qjs,
        gc_stress: flag("CRISOL_DIFF_GC_STRESS"),
        timeout: Duration::from_secs(number("CRISOL_DIFF_TIMEOUT").unwrap_or(30)),
        work: work.clone(),
    };
    let jobs = number("CRISOL_DIFF_JOBS")
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get().min(4))
                .unwrap_or(2)
        })
        .clamp(1, programs.len());

    let started = Instant::now();
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Legs>>> = Mutex::new((0..programs.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(program) = programs.get(index) else {
                        break;
                    };
                    let result = run_program(&setup, index, program);
                    results.lock().expect("results")[index] = Some(result);
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&work);
    let results: Vec<Legs> = results
        .into_inner()
        .expect("results")
        .into_iter()
        .map(|result| result.expect("every program ran"))
        .collect();

    let failures_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("differential-failures");
    let _ = std::fs::remove_dir_all(&failures_dir);
    let known = known_divergences();

    let mut agreed = 0usize;
    let mut diverged: Vec<String> = Vec::new();
    let mut expected: Vec<String> = Vec::new();
    let mut stale: Vec<String> = Vec::new();
    let mut interp_diverged: Vec<String> = Vec::new();
    let mut report = String::new();
    for (program, result) in programs.iter().zip(&results) {
        let mut sections = Vec::new();
        let mut aot_bad = false;
        if let Verdict::Diverges(text) = compare(&result.node, &result.aot) {
            aot_bad = true;
            sections.push(format!("  aot vs node:\n{text}"));
        }
        if let Some(stressed) = &result.aot_stressed
            && let Verdict::Diverges(text) = compare(&result.node, stressed)
        {
            aot_bad = true;
            sections.push(format!("  aot under GC stress vs node:\n{text}"));
        }
        let mut interp_bad = false;
        if let Some(interp) = &result.interp
            && let Verdict::Diverges(text) = compare(&result.node, interp)
        {
            interp_bad = true;
            sections.push(format!("  interp (qjs, advisory) vs node:\n{text}"));
        }
        let known_reason = known.get(&program.name);
        match (aot_bad, known_reason) {
            (false, None) => {}
            (false, Some(_)) => stale.push(program.name.clone()),
            (true, Some(_)) => expected.push(program.name.clone()),
            (true, None) => diverged.push(program.name.clone()),
        }
        if interp_bad {
            interp_diverged.push(program.name.clone());
        }
        if !aot_bad && !interp_bad {
            agreed += 1;
            continue;
        }
        let heading = match known_reason {
            Some(reason) => format!("{} (known: {reason})", program.name),
            None => program.name.clone(),
        };
        let body = sections.join("");
        report.push_str(&format!("\n{heading}\n{body}"));
        std::fs::create_dir_all(&failures_dir).expect("the failures directory");
        let _ = std::fs::write(
            failures_dir.join(format!("{}.js", program.name)),
            &program.source,
        );
        let _ = std::fs::write(
            failures_dir.join(format!("{}.diff", program.name)),
            format!("{heading}\n{body}"),
        );
    }

    println!(
        "differential: {} programs ({} corpus, {generated_count} generated) in {:.0?} on {jobs} jobs",
        programs.len(),
        programs.len() - generated_count,
        started.elapsed()
    );
    println!(
        "  aot: {} diverge, {} known, {} known but now agree; interp: {}; all legs agree on {agreed}",
        diverged.len(),
        expected.len(),
        stale.len(),
        match &setup.qjs {
            Some(path) => format!(
                "{} advisory divergences ({})",
                interp_diverged.len(),
                path.display()
            ),
            None => "absent (no `qjs`), not compared".to_owned(),
        },
    );
    if setup.gc_stress {
        println!("  every binary also ran under CRISOL_GC_STRESS=1");
    }
    if !report.is_empty() {
        println!("{report}");
        println!("programs and diffs written to {}", failures_dir.display());
    }
    assert!(
        diverged.is_empty(),
        "{} program(s) diverge between crisol's AOT path and Node: {}",
        diverged.len(),
        diverged.join(", ")
    );
    assert!(
        stale.is_empty(),
        "listed as known divergences but now agree — take them off \
         tests/differential/known-divergences.txt: {}",
        stale.join(", ")
    );
}

/// The generator needs no engine to check: the same seed must give the same program, different
/// seeds different ones, and every program must parse — a generator that emitted a syntax error
/// would show up as a "divergence" in every leg at once and mean nothing.
#[test]
fn the_generator_is_deterministic_and_its_programs_parse() {
    let mut seen = std::collections::HashSet::new();
    for seed in 0..300u64 {
        let program = jsgen::generate(seed);
        assert_eq!(
            program,
            jsgen::generate(seed),
            "seed {seed} is not reproducible"
        );
        assert!(
            program.starts_with(&format!("// crisol-jsgen seed {seed}\n")),
            "seed {seed}'s program does not name its seed"
        );
        assert!(
            seen.insert(program.clone()),
            "seed {seed} repeats an earlier program"
        );
        if let Err(error) = crisol_frontend::lower_program("crisol_program", &program) {
            panic!("seed {seed} does not parse: {:?}\n{program}", error.errors);
        }
    }
}

/// The normalisation and the diff are what every verdict rests on, so they are checked directly.
#[test]
fn normalisation_and_diff_behave() {
    assert_eq!(kind_of("TypeError: x is not a function"), "TypeError");
    assert_eq!(kind_of("42"), "42");
    assert_eq!(
        normalise_stdout(b"a\r\n[unprintable: the heap is not wired up yet]\nb\n"),
        ["a", "[unprintable]", "b"]
    );
    // A written reference reads back as the observation it renders from (D-465).
    let written = Observation {
        lines: vec!["a".to_owned(), "b".to_owned()],
        end: End::Uncaught("RangeError".to_owned()),
    };
    assert_eq!(parse_expected(&written.rendered().join("\n")), written);
    assert_eq!(
        parse_expected("x\r\n[end] completed\n"),
        Observation {
            lines: vec!["x".to_owned()],
            end: End::Completed,
        }
    );
    // Every one in the corpus belongs to a program, and parses (`corpus` panics otherwise).
    let directory = suite_root().join("corpus");
    for entry in std::fs::read_dir(&directory).expect("the corpus") {
        let path = entry.expect("a corpus entry").path();
        if path.extension().is_some_and(|ext| ext == "expected") {
            assert!(
                path.with_extension("js").is_file(),
                "{} has no program",
                path.display()
            );
        }
    }
    assert!(corpus().iter().any(|program| program.expected.is_some()));
    let expected: Vec<String> = ["1", "2", "3", "4", "5", "6", "7", "[end] completed"]
        .map(String::from)
        .to_vec();
    let mut actual = expected.clone();
    actual[3] = "four".to_owned();
    let text = diff(&expected, &actual);
    assert!(text.contains("  - 4\n  + four\n"), "{text}");
    assert!(text.contains("  2\n") || text.contains("    2\n"), "{text}");
    assert!(!text.contains(" 1\n"), "context is two lines: {text}");
}

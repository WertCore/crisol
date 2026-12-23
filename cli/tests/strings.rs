//! D-477: the string, collection and JSON runtime, end to end.
//!
//! Strings now live in three forms — short text inside the cell, boxed text, and ropes that the
//! collector traces as two internals until first read — and Map/Set, `JSON.parse`,
//! `JSON.stringify` and array `for-of` have cached fast paths. Each program runs plainly and then
//! collecting on every allocation, which moves every rope, short string and collection backing
//! store under the fast paths. The expected outputs are Node.js's.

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

/// Builds `source`, runs it plainly and under GC stress, and requires `expected` both times.
fn check(name: &str, source: &str, expected: &str) {
    let Some(runtime) = runtime() else {
        return;
    };
    let directory = std::env::temp_dir().join(format!("crisol-strings-{name}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime)
        .unwrap_or_else(|error| panic!("{name} should build: {error}"));
    let expected = expected.trim();
    assert_eq!(execute(name, &binary, false), expected, "{name}");
    assert_eq!(
        execute(name, &binary, true),
        expected,
        "{name} under GC stress"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

/// Short and boxed text, ropes from `+` and `+=` (flattened by every reader), lone surrogates at
/// a rope's seam, strings as Map keys and property names, and templates.
#[test]
fn short_boxed_and_rope_strings_d477() {
    check(
        "strings",
        include_str!("strings/strings.js"),
        include_str!("strings/strings.out"),
    );
}

/// `-0`/`NaN` keys, deletion and insertion during iteration, a subclass and wrong receivers,
/// `clear` under a live iterator, and enough deletions to compact, through the remembered Map/Set
/// slots.
#[test]
fn map_and_set_fast_paths_d477() {
    check(
        "collections",
        include_str!("strings/collections.js"),
        include_str!("strings/collections.out"),
    );
}

/// `JSON.parse` onto the heap (duplicate and `__proto__` keys, escapes, reviver, deep nesting,
/// errors), `JSON.stringify`'s shape caches against a `toJSON` added and deleted mid-program and
/// attributes changed, and array `for-of` against a replaced `[Symbol.iterator]`.
#[test]
fn json_and_array_iteration_d477() {
    check(
        "json",
        include_str!("strings/json.js"),
        include_str!("strings/json.out"),
    );
}

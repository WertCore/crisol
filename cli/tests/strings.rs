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
    execute_within(name, binary, stress, 1536)
}

/// Runs `binary` under a memory ceiling of `limit` MiB — past it the program exits with
/// `OUT_OF_MEMORY_EXIT` — and requires it to succeed.
fn execute_within(name: &str, binary: &Path, stress: bool, limit: u32) -> String {
    let mut command = Command::new(binary);
    command.env("CRISOL_MAX_MEMORY", limit.to_string());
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

/// Builds `source` into a fresh directory and answers the binary, or `None` when there is no
/// runtime to link.
fn build(name: &str, source: &str) -> Option<(PathBuf, PathBuf)> {
    let runtime = runtime()?;
    let directory = std::env::temp_dir().join(format!("crisol-strings-{name}"));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a working directory");
    let file = directory.join("main.js");
    std::fs::write(&file, source).expect("write the source");
    let binary = directory.join("main");
    crisol::build::build(&file, &binary, &runtime)
        .unwrap_or_else(|error| panic!("{name} should build: {error}"));
    Some((directory, binary))
}

/// Builds `source`, runs it plainly and under GC stress, and requires `expected` both times.
fn check(name: &str, source: &str, expected: &str) {
    let Some((directory, binary)) = build(name, source) else {
        return;
    };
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

/// Objects that inherit `String.prototype` and strings of every layout — short, boxed, rope,
/// lone-surrogate — through the same `.length` and method-load sites, so an inline-cache entry one
/// fills is offered to the others (D-477: a rope's or lone-surrogate string's header can equal an
/// object's; only the keys keep their entries apart).
#[test]
fn string_and_object_receivers_share_load_sites_d477() {
    check(
        "receivers",
        include_str!("strings/receivers.js"),
        include_str!("strings/receivers.out"),
    );
}

/// What the fast paths assume, changed under them: an array shrunk (`length =`, `splice`, `pop`,
/// `shift`), an index made an accessor or deleted, a prototype element seen through a hole, a
/// mapped `arguments`, `%ArrayIteratorPrototype%.next` replaced mid-loop; `toJSON` installed by a
/// replacer and by a getter mid-stringify; `valueOf`/`toString` running `+` during a join; a rope as
/// a property key and under `localeCompare`; an escaped JSON key.
#[test]
fn fast_paths_under_mutation_d477() {
    check(
        "mutation",
        include_str!("strings/mutation.js"),
        include_str!("strings/mutation.out"),
    );
}

/// `s += "ab"` five million times under a 128 MiB ceiling (D-477). The text is 10 MB; a rope kept
/// whole would hold two 64-byte cells per append — about 640 MB — and exit out of memory. `+`
/// writes a rope out once its cells outweigh its text, so the program stays near the flat size.
#[test]
fn an_appending_loop_stays_near_its_text_size_d477() {
    let source = "let s = \"\"; for (let i = 0; i < 5000000; i++) s += \"ab\"; \
                  return s.length + \",\" + s.slice(-4) + \",\" + s.charCodeAt(4999999);";
    let Some((directory, binary)) = build("append-loop", source) else {
        return;
    };
    assert_eq!(
        execute_within("append-loop", &binary, false, 128),
        "10000000,abab,98"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

/// D-482: the unmodified-RegExp guard (replacing, shadowing, deleting and redefining `exec`, a
/// read-only or object `lastIndex`, a changed prototype), `for-of` over `matchAll` with the
/// built-in and a replaced `next`, `exec` over a run of different subjects with and without the
/// legacy statics, and the single-pass matcher's classes against Node.js's answers.
#[test]
fn regexp_fast_paths_d482() {
    check(
        "regexp",
        include_str!("strings/regexp.js"),
        include_str!("strings/regexp.out"),
    );
}

/// D-485: `String.prototype` methods called directly (`charCodeAt` read inline) with every layout
/// of receiver (short, boxed, rope, non-ASCII, lone surrogate) and every kind of position, borrowed,
/// moved, replaced mid-loop, made a getter, deleted, proxied and bound; joined `+` chains with every
/// primitive part, long results, accumulation, surrogate pairs across parts and `valueOf` order;
/// literal and one-character strings reused across collections.
#[test]
fn direct_string_calls_and_joined_chains_d485() {
    check(
        "direct",
        include_str!("strings/direct.js"),
        include_str!("strings/direct.out"),
    );
}

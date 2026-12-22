//! Every internal slot is a `Slot`, never a property name (D-435).
//!
//! A slot named by a `&str` constant compiles: the `&str` helpers address ordinary properties,
//! which a program can forge — `Map.prototype.get.call({ __mapData: true })`. So the convention
//! that marks a slot's name (`__…` or `[[…]]`) is checked here over the runtime's own source,
//! which is what catches a slot added — or merged in — as a plain string.

use std::path::Path;

/// The ordinary names spelled like slots: `__proto__`, the generator frame's keys — properties
/// of an engine-owned object the program never holds, read and written by name from compiled
/// code — and the DOM's binding, a global the DOM prelude reads and deletes before the program
/// runs (D-468).
const ORDINARY: &[&str] = &[
    "PROTO_ACCESSOR",
    "BINDING",
    "GEN_STATE",
    "GEN_SENT",
    "GEN_THROW",
    "GEN_RETURNING",
    "GEN_YIELDED",
    "GEN_RETURN",
    "GEN_THIS",
    "GEN_AWAITING",
];

fn sources(directory: &Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("the source directory") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn no_internal_slot_is_named_by_a_string() {
    let mut files = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut offenders = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("a source file");
        for (number, line) in text.lines().enumerate() {
            let Some((_, rest)) = line.split_once("const ") else {
                continue;
            };
            let Some((name, value)) = rest.split_once(": &str = \"") else {
                continue;
            };
            if (value.starts_with("__") || value.starts_with("[["))
                && !ORDINARY.contains(&name.trim())
            {
                offenders.push(format!(
                    "{}:{}: {}",
                    file.display(),
                    number + 1,
                    line.trim()
                ));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "internal slots must be `Slot`s, not `&str` property names (D-435):\n{}",
        offenders.join("\n")
    );
}

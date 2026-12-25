//! Direct calls of `String.prototype` methods (D-485): `s.charCodeAt(i)` and the others listed in
//! [`DIRECT_METHODS`] call the method's entry with the receiver and arguments in registers, guarded
//! on the callee's code as D-479's intrinsics and D-484's collection methods are. Generated code
//! answers `charCodeAt` of an ASCII string inline and calls the entry for everything else.
//!
//! Each entry runs the built-in itself, with the same receiver and arguments, so it answers what
//! the uniform call would — a non-string receiver, a `valueOf` on the position, a `TypeError` for
//! `null` — and only the arguments array and `crisol_closure_code` are skipped.

use crisol_value::Value;

/// The `String.prototype` methods a call site may call directly (D-485), in the order of
/// `crisol_string_ids` and of `crisol-codegen`'s table: the name and how many arguments the
/// entry takes.
pub const DIRECT_METHODS: [(&str, usize); 8] = [
    ("charCodeAt", 1),
    ("charAt", 1),
    ("indexOf", 2),
    ("slice", 2),
    ("substring", 2),
    ("startsWith", 2),
    ("includes", 2),
    ("codePointAt", 1),
];

/// The index among every native of `String.prototype[name]`, in the order
/// [`super::flat_natives`] lays them out.
const fn string_native_index(name: &str) -> usize {
    let base = super::NATIVES.len()
        + super::GLOBAL_NATIVES.len()
        + super::NAMESPACE_NATIVES.len()
        + super::ANONYMOUS_NATIVES.len()
        + super::FUNCTION_NATIVES.len();
    let mut at = 0;
    while at < super::STRING_NATIVES.len() {
        if super::same_text(super::STRING_NATIVES[at].0, name) {
            return base + at;
        }
        at += 1;
    }
    panic!("not a String.prototype method");
}

/// The internal-0 word of each method in [`DIRECT_METHODS`] (D-485): a call whose callee carries
/// it runs that built-in — whichever object holds it — so generated code compares the callee's
/// word against this table and, on a match, calls the method's entry (or, for `charCodeAt`,
/// reads the code unit itself).
#[unsafe(export_name = "crisol_string_ids")]
pub static STRING_IDS: [u64; DIRECT_METHODS.len()] = {
    let mut ids = [0; DIRECT_METHODS.len()];
    let mut at = 0;
    while at < DIRECT_METHODS.len() {
        #[expect(clippy::cast_precision_loss, reason = "a few hundred natives")]
        let encoded = -(string_native_index(DIRECT_METHODS[at].0) as f64 + 1.0);
        ids[at] = encoded.to_bits();
        at += 1;
    }
    ids
};

/// Calls `native` the uniform way with `args`.
fn call_native(native: super::Native, this_value: u64, args: &[u64]) -> u64 {
    let undefined = Value::UNDEFINED.to_bits();
    native(
        undefined,
        this_value,
        undefined,
        args.len() as u64,
        args.as_ptr(),
    )
}

/// `String.prototype.charCodeAt`, called directly (D-485).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_string_char_code_at(this_value: u64, position: u64) -> u64 {
    call_native(super::string_char_code_at, this_value, &[position])
}

/// `String.prototype.charAt`, called directly (D-485).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_string_char_at(this_value: u64, position: u64) -> u64 {
    call_native(super::string_char_at, this_value, &[position])
}

/// `String.prototype.indexOf`, called directly (D-485).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_string_index_of(this_value: u64, search: u64, position: u64) -> u64 {
    call_native(super::string_index_of, this_value, &[search, position])
}

/// `String.prototype.slice`, called directly (D-485).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_string_slice(this_value: u64, start: u64, end: u64) -> u64 {
    call_native(super::string_slice, this_value, &[start, end])
}

/// `String.prototype.substring`, called directly (D-485).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_string_substring(this_value: u64, start: u64, end: u64) -> u64 {
    call_native(super::string_substring, this_value, &[start, end])
}

/// `String.prototype.startsWith`, called directly (D-485).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_string_starts_with(this_value: u64, search: u64, position: u64) -> u64 {
    call_native(super::string_starts_with, this_value, &[search, position])
}

/// `String.prototype.includes`, called directly (D-485).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_string_includes(this_value: u64, search: u64, position: u64) -> u64 {
    call_native(super::string_includes, this_value, &[search, position])
}

/// `String.prototype.codePointAt`, called directly (D-485).
#[unsafe(no_mangle)]
pub extern "C" fn crisol_string_code_point_at(this_value: u64, position: u64) -> u64 {
    call_native(super::string_code_point_at, this_value, &[position])
}

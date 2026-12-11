//! `Uint8Array`'s base64 and hex members (D-415): `fromBase64`, `fromHex`, `toBase64`, `toHex`,
//! `setFromBase64` and `setFromHex`, as the specification's `FromBase64`/`FromHex` algorithms
//! write them — including the partial results a decoding error leaves behind, which
//! `setFromBase64`/`setFromHex` write before they throw.

use super::*;

/// The outcome of `FromBase64`/`FromHex`: how many code units were consumed, the bytes, and
/// whether decoding stopped on an error (a `SyntaxError`).
struct Decoded {
    read: usize,
    bytes: Vec<u8>,
    error: bool,
}

/// Which base64 alphabet.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Alphabet {
    Base64,
    Base64Url,
}

/// How the final, incomplete chunk is treated.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LastChunk {
    Loose,
    Strict,
    StopBeforePartial,
}

/// The 6-bit value of a standard-alphabet base64 character.
fn sextet(unit: u16) -> Option<u8> {
    let byte = u8::try_from(unit).ok()?;
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Whether `unit` is ASCII whitespace as the base64 grammar skips it.
fn is_ascii_space(unit: u16) -> bool {
    matches!(unit, 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

/// `SkipAsciiWhitespace(string, index)`.
fn skip_space(units: &[u16], mut index: usize) -> usize {
    while index < units.len() && is_ascii_space(units[index]) {
        index += 1;
    }
    index
}

/// `DecodeBase64Chunk(chunk, throwOnExtraBits)`: two to four sextets as one to three bytes, or
/// `None` for non-zero padding bits when they must be zero.
fn decode_chunk(chunk: &[u8], strict_bits: bool) -> Option<Vec<u8>> {
    let mut padded = [0u8; 4];
    padded[..chunk.len()].copy_from_slice(chunk);
    let joined = (u32::from(padded[0]) << 18)
        | (u32::from(padded[1]) << 12)
        | (u32::from(padded[2]) << 6)
        | u32::from(padded[3]);
    let bytes = joined.to_be_bytes();
    let triple = [bytes[1], bytes[2], bytes[3]];
    match chunk.len() {
        2 => (!strict_bits || triple[1] == 0).then(|| vec![triple[0]]),
        3 => (!strict_bits || triple[2] == 0).then(|| vec![triple[0], triple[1]]),
        _ => Some(triple.to_vec()),
    }
}

/// `FromBase64(string, alphabet, lastChunkHandling, maxLength)`.
fn from_base64(units: &[u16], alphabet: Alphabet, last: LastChunk, max_length: usize) -> Decoded {
    let mut decoded = Decoded {
        read: 0,
        bytes: Vec::new(),
        error: false,
    };
    if max_length == 0 {
        return decoded;
    }
    let length = units.len();
    let mut chunk: Vec<u8> = Vec::with_capacity(4);
    let mut index = 0;
    let fail = |mut decoded: Decoded| {
        decoded.error = true;
        decoded
    };
    loop {
        index = skip_space(units, index);
        if index == length {
            if !chunk.is_empty() {
                match last {
                    LastChunk::StopBeforePartial => return decoded,
                    LastChunk::Loose => {
                        if chunk.len() == 1 {
                            return fail(decoded);
                        }
                        decoded
                            .bytes
                            .extend(decode_chunk(&chunk, false).unwrap_or_default());
                    }
                    LastChunk::Strict => return fail(decoded),
                }
            }
            decoded.read = length;
            return decoded;
        }
        let mut unit = units[index];
        index += 1;
        if unit == u16::from(b'=') {
            if chunk.len() < 2 {
                return fail(decoded);
            }
            index = skip_space(units, index);
            if chunk.len() == 2 {
                if index == length {
                    if last == LastChunk::StopBeforePartial {
                        return decoded;
                    }
                    return fail(decoded);
                }
                if units[index] == u16::from(b'=') {
                    index = skip_space(units, index + 1);
                }
            }
            if index < length {
                return fail(decoded);
            }
            match decode_chunk(&chunk, last == LastChunk::Strict) {
                Some(bytes) => decoded.bytes.extend(bytes),
                None => return fail(decoded),
            }
            decoded.read = length;
            return decoded;
        }
        if alphabet == Alphabet::Base64Url {
            if unit == u16::from(b'+') || unit == u16::from(b'/') {
                return fail(decoded);
            }
            if unit == u16::from(b'-') {
                unit = u16::from(b'+');
            } else if unit == u16::from(b'_') {
                unit = u16::from(b'/');
            }
        }
        let Some(value) = sextet(unit) else {
            return fail(decoded);
        };
        let remaining = max_length - decoded.bytes.len();
        if (remaining == 1 && chunk.len() == 2) || (remaining == 2 && chunk.len() == 3) {
            return decoded;
        }
        chunk.push(value);
        if chunk.len() == 4 {
            decoded
                .bytes
                .extend(decode_chunk(&chunk, false).unwrap_or_default());
            chunk.clear();
            decoded.read = index;
            if decoded.bytes.len() == max_length {
                return decoded;
            }
        }
    }
}

/// The value of one hex digit.
fn hexit(unit: u16) -> Option<u8> {
    let byte = u8::try_from(unit).ok()?;
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `FromHex(string, maxLength)`.
fn from_hex(units: &[u16], max_length: usize) -> Decoded {
    let mut decoded = Decoded {
        read: 0,
        bytes: Vec::new(),
        error: false,
    };
    if !units.len().is_multiple_of(2) {
        decoded.error = true;
        return decoded;
    }
    while decoded.read < units.len() && decoded.bytes.len() < max_length {
        let (Some(high), Some(low)) = (hexit(units[decoded.read]), hexit(units[decoded.read + 1]))
        else {
            decoded.error = true;
            return decoded;
        };
        decoded.read += 2;
        decoded.bytes.push((high << 4) | low);
    }
    decoded
}

/// The code units of `value` when it is a string, or the `TypeError` for anything else — these
/// methods do not coerce.
fn string_argument(value: u64) -> Result<Vec<u16>, u64> {
    if Value::from_bits(value).kind() != crisol_value::Kind::String {
        return Err(raise("the argument must be a string", "TypeError"));
    }
    Ok(string_units(value).unwrap_or_default())
}

/// `GetOptionsObject(options)`: `None` for `undefined` (no property is read), the object itself,
/// or the `TypeError` for anything else.
fn options_object(options: u64) -> Result<Option<u64>, u64> {
    let value = Value::from_bits(options);
    if value.is_undefined() {
        return Ok(None);
    }
    if value.kind() != crisol_value::Kind::Object {
        return Err(raise("options must be an object", "TypeError"));
    }
    Ok(Some(options))
}

/// One string-valued option, read with `Get`: `None` when `undefined`, the `TypeError` when it is
/// not a string.
fn string_option(options: Option<u64>, name: &str) -> Result<Option<String>, u64> {
    let Some(options) = options else {
        return Ok(None);
    };
    let value = with_rooted(&[options], || property_of(options, name));
    if Value::from_bits(value).is_exception() {
        return Err(value);
    }
    if Value::from_bits(value).is_undefined() {
        return Ok(None);
    }
    if Value::from_bits(value).kind() != crisol_value::Kind::String {
        return Err(raise(&format!("{name} must be a string"), "TypeError"));
    }
    Ok(Some(text_of(value).unwrap_or_default()))
}

/// The `alphabet` option.
fn alphabet_option(options: Option<u64>) -> Result<Alphabet, u64> {
    match string_option(options, "alphabet")?.as_deref() {
        None | Some("base64") => Ok(Alphabet::Base64),
        Some("base64url") => Ok(Alphabet::Base64Url),
        Some(_) => Err(raise(
            "alphabet must be \"base64\" or \"base64url\"",
            "TypeError",
        )),
    }
}

/// The `lastChunkHandling` option.
fn last_chunk_option(options: Option<u64>) -> Result<LastChunk, u64> {
    match string_option(options, "lastChunkHandling")?.as_deref() {
        None | Some("loose") => Ok(LastChunk::Loose),
        Some("strict") => Ok(LastChunk::Strict),
        Some("stop-before-partial") => Ok(LastChunk::StopBeforePartial),
        Some(_) => Err(raise(
            "lastChunkHandling must be \"loose\", \"strict\" or \"stop-before-partial\"",
            "TypeError",
        )),
    }
}

/// A fresh `Uint8Array` holding `bytes`.
fn uint8_array_of(bytes: &[u8]) -> Result<u64, u64> {
    let result = typed_array_over_new_buffer(ElementKind::U8, bytes.len())?;
    if let Some((buffer, offset, ..)) = typed_array_parts(result)
        && let Some(handle) = handle_of(buffer)
    {
        with_runtime(|runtime| runtime.heap.write_bytes(handle, offset, bytes));
    }
    Ok(result)
}

/// `ValidateUint8Array(this)`: the receiver must be a `Uint8Array`.
fn validate_uint8(this_value: u64) -> Result<(), u64> {
    match typed_array_parts(this_value) {
        Some((.., ElementKind::U8)) if is_typed_array(this_value) => Ok(()),
        _ => Err(raise("this is not a Uint8Array", "TypeError")),
    }
}

/// `GetUint8ArrayBytes(this)`: the viewed bytes, or the `TypeError` for a detached or
/// out-of-bounds view.
fn uint8_bytes(this_value: u64) -> Result<Vec<u8>, u64> {
    let (buffer, offset, length, _) = validate_typed_array(this_value)?;
    Ok(handle_of(buffer)
        .and_then(|handle| with_runtime(|runtime| runtime.heap.read_bytes(handle, offset, length)))
        .unwrap_or_default())
}

/// The `{ read, written }` object `setFromBase64`/`setFromHex` answer.
fn read_written(read: usize, written: usize) -> u64 {
    let result = crisol_create_object();
    if let Some(handle) = handle_of(result) {
        with_rooted(&[result], || {
            with_runtime(|runtime| {
                runtime.define(handle, "read", Value::number(index_number(read)));
                runtime.define(handle, "written", Value::number(index_number(written)));
            });
        });
    }
    result
}

/// Writes `bytes` at the start of the `Uint8Array` `into`.
fn write_into(into: u64, bytes: &[u8]) {
    if let Some((buffer, offset, ..)) = typed_array_parts(into)
        && let Some(handle) = handle_of(buffer)
    {
        with_runtime(|runtime| runtime.heap.write_bytes(handle, offset, bytes));
    }
}

/// `Uint8Array.fromBase64(string, options)`.
pub(super) extern "C" fn uint8_from_base64(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (string, options) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    settle(with_rooted(&[string, options], || {
        let units = string_argument(string)?;
        let options = options_object(options)?;
        let alphabet = alphabet_option(options)?;
        let last = last_chunk_option(options)?;
        let decoded = from_base64(&units, alphabet, last, usize::MAX);
        if decoded.error {
            return Err(raise("the string is not valid base64", "SyntaxError"));
        }
        uint8_array_of(&decoded.bytes)
    }))
}

/// `Uint8Array.fromHex(string)`.
pub(super) extern "C" fn uint8_from_hex(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let string = unsafe { argument(argc, argv, 0) };
    settle((|| {
        let units = string_argument(string)?;
        let decoded = from_hex(&units, usize::MAX);
        if decoded.error {
            return Err(raise("the string is not valid hex", "SyntaxError"));
        }
        uint8_array_of(&decoded.bytes)
    })())
}

/// `Uint8Array.prototype.toBase64(options)`.
pub(super) extern "C" fn uint8_to_base64(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let options = unsafe { argument(argc, argv, 0) };
    settle(with_rooted(&[this_value, options], || {
        validate_uint8(this_value)?;
        let options = options_object(options)?;
        let alphabet = alphabet_option(options)?;
        let omit_padding = match options {
            Some(options) => {
                let value = property_of(options, "omitPadding");
                if Value::from_bits(value).is_exception() {
                    return Err(value);
                }
                is_truthy(Value::from_bits(value))
            }
            None => false,
        };
        let bytes = uint8_bytes(this_value)?;
        let table: &[u8; 64] = match alphabet {
            Alphabet::Base64 => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
            Alphabet::Base64Url => {
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
            }
        };
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let joined = (u32::from(chunk[0]) << 16)
                | (u32::from(chunk.get(1).copied().unwrap_or(0)) << 8)
                | u32::from(chunk.get(2).copied().unwrap_or(0));
            let digits = chunk.len() + 1;
            for position in 0..4 {
                if position < digits {
                    let index = (joined >> (18 - 6 * position)) & 0x3F;
                    out.push(char::from(table[index as usize]));
                } else if !omit_padding {
                    out.push('=');
                }
            }
        }
        Ok(new_string(&out))
    }))
}

/// `Uint8Array.prototype.toHex()`.
pub(super) extern "C" fn uint8_to_hex(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    settle((|| {
        validate_uint8(this_value)?;
        let bytes = uint8_bytes(this_value)?;
        let mut out = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            out.push(char::from(b"0123456789abcdef"[usize::from(byte >> 4)]));
            out.push(char::from(b"0123456789abcdef"[usize::from(byte & 0xF)]));
        }
        Ok(new_string(&out))
    })())
}

/// The `TypeError` for a target over an immutable buffer, before any argument is read (D-422).
fn refuse_immutable_target(this_value: u64) -> Result<(), u64> {
    if typed_array_is_immutable(this_value) {
        return Err(raise("the typed array's buffer is immutable", "TypeError"));
    }
    Ok(())
}

/// `Uint8Array.prototype.setFromBase64(string, options)`.
pub(super) extern "C" fn uint8_set_from_base64(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (string, options) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    settle(with_rooted(&[this_value, string, options], || {
        validate_uint8(this_value)?;
        refuse_immutable_target(this_value)?;
        let units = string_argument(string)?;
        let options = options_object(options)?;
        let alphabet = alphabet_option(options)?;
        let last = last_chunk_option(options)?;
        let (_, _, length, _) = validate_typed_array_for_write(this_value)?;
        let decoded = from_base64(&units, alphabet, last, length);
        write_into(this_value, &decoded.bytes);
        if decoded.error {
            return Err(raise("the string is not valid base64", "SyntaxError"));
        }
        Ok(read_written(decoded.read, decoded.bytes.len()))
    }))
}

/// `Uint8Array.prototype.setFromHex(string)`.
pub(super) extern "C" fn uint8_set_from_hex(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let string = unsafe { argument(argc, argv, 0) };
    settle(with_rooted(&[this_value, string], || {
        validate_uint8(this_value)?;
        refuse_immutable_target(this_value)?;
        let units = string_argument(string)?;
        let (_, _, length, _) = validate_typed_array_for_write(this_value)?;
        let decoded = from_hex(&units, length);
        write_into(this_value, &decoded.bytes);
        if decoded.error {
            return Err(raise("the string is not valid hex", "SyntaxError"));
        }
        Ok(read_written(decoded.read, decoded.bytes.len()))
    }))
}

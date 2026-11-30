//! WTF-8: how a string holding a lone surrogate is stored (D-395).
//!
//! A JavaScript string is a sequence of UTF-16 code units and need not be well-formed —
//! `"\uD800"` is a one-unit string. The runtime keeps a well-formed string as UTF-8 (a Rust
//! `str`), which every existing path reads at no cost, and only a string that really holds a
//! lone surrogate as **WTF-8**: UTF-8 generalised so a surrogate code point U+D800–U+DFFF encodes
//! as the three bytes `ED A0..BF 80..BF` that UTF-8 forbids.
//!
//! # One representation per UTF-16 sequence
//!
//! A surrogate *pair* is never stored as two three-byte surrogates: it is the four-byte encoding
//! of the supplementary code point it names, exactly as UTF-8 would have it. Every constructor
//! here keeps that invariant — [`push_code_point`] and [`push`] merge a trailing surrogate onto a
//! leading one at the join — so two strings with the same code units have the same bytes, and
//! equality, hashing and property keys stay byte comparisons. It follows that WTF-8 with no
//! surrogate in it **is** UTF-8, and a string is stored as WTF-8 only when it has a lone one.

use std::borrow::Cow;
use std::cmp::Ordering;

/// Whether `unit` is a leading (high) surrogate.
#[must_use]
pub const fn is_leading(unit: u32) -> bool {
    unit >= 0xD800 && unit < 0xDC00
}

/// Whether `unit` is a trailing (low) surrogate.
#[must_use]
pub const fn is_trailing(unit: u32) -> bool {
    unit >= 0xDC00 && unit < 0xE000
}

/// Whether `unit` is a surrogate of either kind.
#[must_use]
pub const fn is_surrogate(unit: u32) -> bool {
    unit >= 0xD800 && unit < 0xE000
}

/// Whether WTF-8 `bytes` encode a surrogate — that is, are not valid UTF-8.
///
/// Only `ED A0..BF` starts one, so this is a scan for `0xED` with a look at the byte after.
#[must_use]
pub fn has_surrogate(bytes: &[u8]) -> bool {
    bytes
        .windows(2)
        .any(|pair| pair[0] == 0xED && pair[1] >= 0xA0)
}

/// `bytes` as `str` when they hold no surrogate, which is when they are UTF-8.
#[must_use]
pub fn as_utf8(bytes: &[u8]) -> Option<&str> {
    if has_surrogate(bytes) {
        return None;
    }
    // WTF-8 without a surrogate is UTF-8 by construction. Checked rather than assumed, because
    // the bytes may have come from outside — the check is the cost of a second scan only on the
    // rare ill-formed path.
    std::str::from_utf8(bytes).ok()
}

/// Decodes one code point starting at `bytes[at]`, surrogates included, and its byte length.
///
/// Lenient about malformed input (a stray continuation byte reads as U+FFFD of length one),
/// because the bytes it reads are produced by this module and a panic would be worse.
#[must_use]
pub fn decode_at(bytes: &[u8], at: usize) -> (u32, usize) {
    let lead = bytes[at];
    let continuation = |offset: usize| -> u32 {
        bytes
            .get(at + offset)
            .map_or(0, |byte| u32::from(byte & 0x3F))
    };
    match lead {
        0x00..=0x7F => (u32::from(lead), 1),
        0xC0..=0xDF => ((u32::from(lead & 0x1F) << 6) | continuation(1), 2),
        0xE0..=0xEF => (
            (u32::from(lead & 0x0F) << 12) | (continuation(1) << 6) | continuation(2),
            3,
        ),
        0xF0..=0xF7 => (
            (u32::from(lead & 0x07) << 18)
                | (continuation(1) << 12)
                | (continuation(2) << 6)
                | continuation(3),
            4,
        ),
        _ => (0xFFFD, 1),
    }
}

/// The code points of WTF-8 `bytes`, lone surrogates included.
pub fn code_points(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        if at >= bytes.len() {
            return None;
        }
        let (point, width) = decode_at(bytes, at);
        at += width;
        Some(point)
    })
}

/// How many UTF-16 code units WTF-8 `bytes` hold — a JavaScript string's `length`.
///
/// Every byte that is not a continuation starts a code point and so a unit, and a four-byte lead
/// adds the second unit of its pair. Branch-free per byte, so it vectorises; ASCII is `len()`.
#[must_use]
pub fn utf16_len(bytes: &[u8]) -> usize {
    if bytes.is_ascii() {
        return bytes.len();
    }
    bytes
        .iter()
        .map(|&byte| usize::from(byte & 0xC0 != 0x80) + usize::from(byte >= 0xF0))
        .sum()
}

/// Appends the UTF-16 code units of WTF-8 `bytes` to `out`.
pub fn extend_units(out: &mut Vec<u16>, bytes: &[u8]) {
    if bytes.is_ascii() {
        out.extend(bytes.iter().map(|&byte| u16::from(byte)));
        return;
    }
    for point in code_points(bytes) {
        push_unit_pair(out, point);
    }
}

/// The UTF-16 code units of WTF-8 `bytes`.
#[must_use]
pub fn utf16_units(bytes: &[u8]) -> Vec<u16> {
    let mut out = Vec::with_capacity(bytes.len());
    extend_units(&mut out, bytes);
    out
}

/// Appends `point` to `out` as one unit, or two for a supplementary code point.
fn push_unit_pair(out: &mut Vec<u16>, point: u32) {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a BMP code point, or each half of a pair, fits in 16 bits"
    )]
    if point >= 0x1_0000 {
        let offset = point - 0x1_0000;
        out.push((0xD800 + (offset >> 10)) as u16);
        out.push((0xDC00 + (offset & 0x3FF)) as u16);
    } else {
        out.push(point as u16);
    }
}

/// Appends `point` to WTF-8 `out` — **merging a trailing surrogate onto a leading one** that ends
/// `out`, so the pair becomes the supplementary code point it names rather than two halves.
pub fn push_code_point(out: &mut Vec<u8>, point: u32) {
    if is_trailing(point)
        && let Some(leading) = ending_leading_surrogate(out)
    {
        out.truncate(out.len() - 3);
        let combined = 0x1_0000 + ((leading - 0xD800) << 10) + (point - 0xDC00);
        encode(out, combined);
        return;
    }
    encode(out, point);
}

/// The leading surrogate the WTF-8 `bytes` end with, if they do.
fn ending_leading_surrogate(bytes: &[u8]) -> Option<u32> {
    let [.., 0xED, second, third] = *bytes else {
        return None;
    };
    // `ED A0..AF` is a leading surrogate; `ED B0..BF` a trailing one; below `A0` a BMP character.
    (0xA0..0xB0)
        .contains(&second)
        .then(|| 0xD000 | (u32::from(second & 0x3F) << 6) | u32::from(third & 0x3F))
}

/// The trailing surrogate the WTF-8 `bytes` begin with, if they do.
fn starting_trailing_surrogate(bytes: &[u8]) -> Option<u32> {
    let [0xED, second, third, ..] = *bytes else {
        return None;
    };
    (0xB0..0xC0)
        .contains(&second)
        .then(|| 0xD000 | (u32::from(second & 0x3F) << 6) | u32::from(third & 0x3F))
}

/// Generalised UTF-8 encoding of `point`, with no merging.
fn encode(out: &mut Vec<u8>, point: u32) {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "each byte is masked or shifted into eight bits"
    )]
    match point {
        0..0x80 => out.push(point as u8),
        0x80..0x800 => {
            out.extend_from_slice(&[0xC0 | (point >> 6) as u8, 0x80 | (point & 0x3F) as u8])
        }
        0x800..0x1_0000 => out.extend_from_slice(&[
            0xE0 | (point >> 12) as u8,
            0x80 | ((point >> 6) & 0x3F) as u8,
            0x80 | (point & 0x3F) as u8,
        ]),
        _ => out.extend_from_slice(&[
            0xF0 | (point >> 18) as u8,
            0x80 | ((point >> 12) & 0x3F) as u8,
            0x80 | ((point >> 6) & 0x3F) as u8,
            0x80 | (point & 0x3F) as u8,
        ]),
    }
}

/// Appends WTF-8 `piece` to WTF-8 `out`: concatenation, with a pair split across the join
/// merged so the result keeps the one canonical form.
pub fn push(out: &mut Vec<u8>, piece: &[u8]) {
    if let Some(trailing) = starting_trailing_surrogate(piece)
        && ending_leading_surrogate(out).is_some()
    {
        push_code_point(out, trailing);
        out.extend_from_slice(&piece[3..]);
        return;
    }
    out.extend_from_slice(piece);
}

/// Canonical WTF-8 for the code units `units`: pairs become supplementary code points, and only a
/// surrogate with no partner is left as one.
#[must_use]
pub fn from_utf16(units: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(units.len());
    for &unit in units {
        push_code_point(&mut out, u32::from(unit));
    }
    out
}

/// `bytes` with each lone surrogate replaced by U+FFFD — the closest a Rust `String` can come.
#[must_use]
pub fn to_lossy(bytes: &[u8]) -> Cow<'_, str> {
    if let Some(text) = as_utf8(bytes) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(bytes.len());
    for point in code_points(bytes) {
        out.push(char::from_u32(point).unwrap_or('\u{FFFD}'));
    }
    Cow::Owned(out)
}

/// The well-formed equivalent of `bytes`: each lone surrogate becomes U+FFFD
/// (`String.prototype.toWellFormed`). Another name for [`to_lossy`], kept for the call sites
/// where replacing is the specified answer rather than a loss.
#[must_use]
pub fn to_well_formed(bytes: &[u8]) -> Cow<'_, str> {
    to_lossy(bytes)
}

/// Orders two WTF-8 strings by their UTF-16 code units — JavaScript's `<` on strings.
///
/// Not byte order: UTF-8 orders U+E000–U+FFFF *before* the supplementary planes, where UTF-16
/// puts them after (their leading surrogate is D800–DBFF). The common prefix is compared as
/// bytes; only the first differing code point is decoded.
#[must_use]
pub fn cmp_utf16(left: &[u8], right: &[u8]) -> Ordering {
    let common = left
        .iter()
        .zip(right)
        .position(|(a, b)| a != b)
        .unwrap_or_else(|| left.len().min(right.len()));
    // Back to the start of the code point the difference is in. Every byte before `common` is
    // shared, so once off the differing byte either side's bytes say where that is.
    let continues = |byte: Option<&u8>| byte.is_some_and(|byte| byte & 0xC0 == 0x80);
    let mut start = common;
    if continues(left.get(start)) || continues(right.get(start)) {
        start -= 1;
        while start > 0 && left[start] & 0xC0 == 0x80 {
            start -= 1;
        }
    }
    match (start < left.len(), start < right.len()) {
        (false, false) => Ordering::Equal,
        (false, true) => Ordering::Less,
        (true, false) => Ordering::Greater,
        (true, true) => {
            let mut a = Vec::with_capacity(2);
            let mut b = Vec::with_capacity(2);
            push_unit_pair(&mut a, decode_at(left, start).0);
            push_unit_pair(&mut b, decode_at(right, start).0);
            a.cmp(&b)
        }
    }
}

/// Encodes WTF-8 `bytes` into the escape the parser uses for a literal with a lone surrogate:
/// U+FFFD followed by the unit in four lowercase hex digits, and U+FFFD itself as `\u{FFFD}fffd`.
/// The inverse of [`from_escaped`]; injective, so it can stand in for the string as a key.
#[must_use]
pub fn to_escaped(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() + 8);
    for point in code_points(bytes) {
        if point == 0xFFFD || is_surrogate(point) {
            let _ = write!(out, "\u{FFFD}{point:04x}");
        } else {
            out.push(char::from_u32(point).unwrap_or('\u{FFFD}'));
        }
    }
    out
}

/// Decodes the parser's lone-surrogate escape (see [`to_escaped`]) into canonical WTF-8.
///
/// A U+FFFD not followed by four hex digits is kept as itself, so a malformed escape degrades to
/// the replacement character it would have been anyway.
#[must_use]
pub fn from_escaped(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\u{FFFD}') {
        push(&mut out, &rest.as_bytes()[..at]);
        let after = &rest[at + '\u{FFFD}'.len_utf8()..];
        match after
            .get(..4)
            .and_then(|digits| u32::from_str_radix(digits, 16).ok())
        {
            Some(unit) => {
                push_code_point(&mut out, unit);
                rest = &after[4..];
            }
            None => {
                push_code_point(&mut out, 0xFFFD);
                rest = after;
            }
        }
    }
    push(&mut out, rest.as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn a_lone_surrogate_round_trips_and_a_pair_merges() {
        let lone = from_utf16(&[0xD834]);
        assert_eq!(lone, [0xED, 0xA0, 0xB4]);
        assert!(has_surrogate(&lone));
        assert_eq!(utf16_units(&lone), [0xD834]);
        assert_eq!(utf16_len(&lone), 1);
        // The two halves of 😀, pushed apart, become the one four-byte character.
        let mut joined = from_utf16(&[0xD83D]);
        push(&mut joined, &from_utf16(&[0xDE00]));
        assert_eq!(joined, "😀".as_bytes());
        assert!(as_utf8(&joined).is_some());
        assert_eq!(from_utf16(&units("a😀b")), "a😀b".as_bytes());
    }

    #[test]
    fn length_counts_code_units() {
        assert_eq!(utf16_len(b"abc"), 3);
        assert_eq!(utf16_len("é😀".as_bytes()), 3);
        assert_eq!(utf16_len(&from_utf16(&[0x61, 0xDC00, 0xD800])), 3);
    }

    #[test]
    fn order_is_by_code_unit() {
        // U+FF61 sorts after U+1F600 in UTF-16 (D83D) but before it in UTF-8.
        assert_eq!(
            cmp_utf16("\u{FF61}".as_bytes(), "😀".as_bytes()),
            Ordering::Greater
        );
        assert_eq!(
            cmp_utf16(&from_utf16(&[0xD800]), &from_utf16(&[0xDC00])),
            Ordering::Less
        );
        assert_eq!(cmp_utf16(b"ab", b"abc"), Ordering::Less);
        assert_eq!(cmp_utf16(b"abc", b"abc"), Ordering::Equal);
        assert_eq!(
            cmp_utf16("aé".as_bytes(), "aè".as_bytes()),
            Ordering::Greater
        );
    }

    #[test]
    fn the_escape_round_trips() {
        let bytes = from_utf16(&[0x61, 0xD800, 0xFFFD, 0xDFFF]);
        let escaped = to_escaped(&bytes);
        assert_eq!(escaped, "a\u{FFFD}d800\u{FFFD}fffd\u{FFFD}dfff");
        assert_eq!(from_escaped(&escaped), bytes);
        assert_eq!(from_escaped("\u{FFFD}d83d\u{FFFD}de00"), "😀".as_bytes());
        assert_eq!(to_lossy(&bytes), "a\u{FFFD}\u{FFFD}\u{FFFD}");
    }
}

//! `RegExp`, over [`regress`] for JavaScript-compatible matching.
//!
//! §M12 names `regress` specifically, and the reason is worth stating: Rust's `regex` crate
//! deliberately omits backreferences and lookaround to guarantee linear time. JavaScript has
//! both, and real code uses them, so a "close enough" engine would reject patterns that work in
//! every browser. The trade is that a pathological pattern can backtrack — which is a real
//! denial-of-service surface and belongs in the same conversation as any other untrusted input.
//!
//! # `lastIndex` is the whole difficulty
//!
//! `regress` matches. What it does not do — because it is not a JavaScript engine — is carry
//! the **mutable cursor** that `g` and `y` put on a `RegExp` object. That cursor is the single
//! most surprising thing about `RegExp`:
//!
//! ```js
//! const r = /a/g;
//! r.test("a");   // true   — lastIndex is now 1
//! r.test("a");   // false  — searching from index 1 finds nothing
//! r.test("a");   // true   — the failure reset lastIndex to 0
//! ```
//!
//! A regex literal with `g` reused across calls alternates. This is why
//! `if (/x/g.test(a) && /x/g.test(b))` behaves differently from the same regex hoisted into a
//! variable, and why linters warn about `g` on a shared literal.
//!
//! `test` is not a separate, simpler operation — **it is `exec` with the result thrown away**,
//! so it mutates exactly as much. Implementing `test` as a stateless search would make it
//! disagree with `exec` on the same object, which is worse than either behaviour alone.

use regress::{Flags as RegressFlags, Regex};

/// The flags a `RegExp` can carry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    /// `g` — search from `lastIndex` and advance it.
    pub global: bool,
    /// `i` — case-insensitive.
    pub ignore_case: bool,
    /// `m` — `^` and `$` match at line breaks.
    pub multiline: bool,
    /// `s` — `.` matches line terminators.
    pub dot_all: bool,
    /// `u` — Unicode mode.
    pub unicode: bool,
    /// `v` — Unicode-sets mode: set operations in character classes and properties of strings.
    /// Mutually exclusive with `u`.
    pub unicode_sets: bool,
    /// `y` — anchor the match **at** `lastIndex` rather than searching from it.
    pub sticky: bool,
    /// `d` — report capture group indices.
    pub has_indices: bool,
}

impl Flags {
    /// Parses a flag string, rejecting unknown or repeated letters.
    ///
    /// A repeat is a `SyntaxError` in the specification, not something to ignore: `/x/gg` is
    /// malformed, and accepting it would let a typo through silently.
    ///
    /// # Errors
    ///
    /// The offending character.
    pub fn parse(text: &str) -> Result<Self, char> {
        let mut flags = Self::default();
        for letter in text.chars() {
            let slot = match letter {
                'g' => &mut flags.global,
                'i' => &mut flags.ignore_case,
                'm' => &mut flags.multiline,
                's' => &mut flags.dot_all,
                'u' => &mut flags.unicode,
                'v' => &mut flags.unicode_sets,
                'y' => &mut flags.sticky,
                'd' => &mut flags.has_indices,
                _ => return Err(letter),
            };
            if *slot {
                return Err(letter);
            }
            *slot = true;
        }
        // **`u` and `v` are mutually exclusive**, a `SyntaxError` the specification names
        // explicitly — `v` is a different dialect of the same mode, not an addition to it.
        if flags.unicode && flags.unicode_sets {
            return Err('v');
        }
        Ok(flags)
    }

    /// The flag string, in the specification's order.
    ///
    /// `regexp.flags` is defined to report a fixed order regardless of how they were written,
    /// so `/x/yg.flags` is `"gy"`. Echoing the source order instead would make two equivalent
    /// regexes compare unequal as strings.
    #[must_use]
    pub fn to_text(self) -> String {
        let mut out = String::new();
        for (set, letter) in [
            (self.has_indices, 'd'),
            (self.global, 'g'),
            (self.ignore_case, 'i'),
            (self.multiline, 'm'),
            (self.dot_all, 's'),
            (self.unicode, 'u'),
            (self.unicode_sets, 'v'),
            (self.sticky, 'y'),
        ] {
            if set {
                out.push(letter);
            }
        }
        out
    }

    /// Whether `lastIndex` is consulted and updated at all.
    ///
    /// Only `g` and `y` do. Without either, `lastIndex` is inert — it can be assigned and it
    /// changes nothing, which is itself a source of confusion.
    #[must_use]
    pub const fn uses_last_index(self) -> bool {
        self.global || self.sticky
    }
}

/// One match: where it landed and what its groups captured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Captured {
    /// Byte offset the match starts at.
    pub start: usize,
    /// Byte offset one past its end.
    pub end: usize,
    /// One entry per capturing group. `None` is a group that did not participate — which is
    /// **not** the same as one that matched empty, and the difference is visible in `exec`'s
    /// result as `undefined` versus `""`.
    pub groups: Vec<Option<(usize, usize)>>,
    /// The named groups, `(name, range)`, in source order — empty for a pattern with none. A
    /// named group is **also** numbered, so it appears in `groups` too; this is the extra mapping
    /// `exec`'s `groups` object and a `$<name>` replacement read, which positions alone cannot
    /// give.
    pub named: Vec<(String, Option<(usize, usize)>)>,
}

/// Each distinct capture-group name with the (0-based) capture indices that carry it.
type GroupNames = Vec<(String, Vec<usize>)>;

/// A compiled `RegExp`, with its cursor.
#[derive(Debug)]
pub struct JsRegExp {
    regex: Regex,
    source: String,
    flags: Flags,
    /// Each distinct group name with every capture index (0-based into `Captured::groups`) that
    /// carries it, in source order — `Some` only when some name repeats (duplicate named groups in
    /// different alternatives). The engine reports one range per name, which for a repeated name is
    /// not necessarily the group that participated, so `groups.<name>` is computed from this.
    duplicate_names: Option<GroupNames>,
    /// `regexp.lastIndex` — mutable, and public in JavaScript, so a program may set it.
    last_index: usize,
    /// A non-Unicode pattern naming a supplementary character (`/𠮷/`, `/\uD842\uDFB7/`). The
    /// engine reads it as one code point, which a one-unit-at-a-time matcher can never meet, so such
    /// a pattern keeps code-point matching (D-395).
    astral: bool,
}

impl JsRegExp {
    /// Compiles a pattern.
    ///
    /// # Errors
    ///
    /// The message from the underlying engine, which is a `SyntaxError` in JavaScript terms.
    pub fn new(pattern: &str, flags: Flags) -> Result<Self, String> {
        let regress_flags = RegressFlags {
            icase: flags.ignore_case,
            multiline: flags.multiline,
            dot_all: flags.dot_all,
            unicode: flags.unicode,
            unicode_sets: flags.unicode_sets,
            ..RegressFlags::default()
        };
        let unicode = flags.unicode || flags.unicode_sets;
        let engine = engine_pattern(pattern, unicode);
        let rewritten = if unicode {
            separate_lead_escape(&engine)
        } else {
            braced_escape_as_u(&engine)
        };
        let engine = match rewritten {
            Some(rewritten) => std::borrow::Cow::Owned(rewritten),
            None => engine,
        };
        let (rewritten, duplicate_names) = rewrite_duplicate_backreferences(&engine, flags);
        let regex =
            Regex::with_flags(&rewritten, regress_flags).map_err(|error| error.to_string())?;
        Ok(Self {
            regex,
            source: pattern.to_owned(),
            flags,
            duplicate_names,
            last_index: 0,
            astral: !(flags.unicode || flags.unicode_sets) && names_astral(pattern),
        })
    }

    /// The `(name, range)` list for a match: the engine's own, unless a name repeats, in which case
    /// each name answers its first *participating* group (at most one can, since duplicates sit in
    /// different alternatives).
    fn named_of(&self, found: &regress::Match) -> Vec<(String, Option<(usize, usize)>)> {
        match &self.duplicate_names {
            Some(names) => names
                .iter()
                .map(|(name, indices)| {
                    let range = indices.iter().find_map(|&index| {
                        found.captures.get(index).and_then(|capture| {
                            capture.as_ref().map(|range| (range.start, range.end))
                        })
                    });
                    (name.clone(), range)
                })
                .collect(),
            None => found
                .named_groups()
                .map(|(name, range)| (name.to_owned(), range.map(|range| (range.start, range.end))))
                .collect(),
        }
    }

    /// `regexp.source`.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// `regexp.flags`.
    #[must_use]
    pub const fn flags(&self) -> Flags {
        self.flags
    }

    /// `regexp.lastIndex`.
    #[must_use]
    pub const fn last_index(&self) -> usize {
        self.last_index
    }

    /// Assigns `regexp.lastIndex`, which a program is allowed to do.
    pub const fn set_last_index(&mut self, index: usize) {
        self.last_index = index;
    }

    /// `regexp.exec(text)` — and the only search primitive here.
    ///
    /// Without `g` or `y`, `lastIndex` is ignored and left alone. With either, the search
    /// starts at `lastIndex`; **on success it advances to the end of the match, and on failure
    /// it resets to zero.** That reset is what makes a repeated `test` alternate rather than
    /// staying false forever.
    ///
    /// With `y` the match must begin exactly at `lastIndex`; a match found later in the string
    /// is not a match at all.
    pub fn exec(&mut self, text: &str) -> Option<Captured> {
        // **`last_index` is in code units** — the units JavaScript counts and the specification's
        // `lastIndex` uses — but `regress` searches by byte offset, so the cursor is converted on
        // the way in and the match end on the way out (D-358). Measuring it in bytes agreed with
        // code units only for ASCII, and fed `find_from` an offset inside a multi-byte sequence for
        // anything else — which panicked the moment `@@replace`'s empty-match advance (D-357) set a
        // code-unit `lastIndex` over an astral character.
        let start_unit = if self.flags.uses_last_index() {
            self.last_index
        } else {
            0
        };
        if start_unit > code_unit_len(text) {
            // Past the end. Only meaningful when the cursor is live, but resetting
            // unconditionally would clobber a `lastIndex` the program set on a non-global regex,
            // where the specification says it is inert.
            if self.flags.uses_last_index() {
                self.last_index = 0;
            }
            return None;
        }

        let start = byte_of_code_unit(text, start_unit);
        let found = self.regex.find_from(text, start).next();
        let Some(found) = found else {
            if self.flags.uses_last_index() {
                self.last_index = 0;
            }
            return None;
        };

        if self.flags.sticky && found.range.start != start {
            // Sticky means anchored, not "search from here". A match further along is a miss.
            self.last_index = 0;
            return None;
        }

        if self.flags.uses_last_index() {
            self.last_index = code_unit_of_byte(text, found.range.end);
        }
        Some(Captured {
            start: found.range.start,
            end: found.range.end,
            groups: found
                .captures
                .iter()
                .map(|capture| capture.as_ref().map(|range| (range.start, range.end)))
                .collect(),
            named: self.named_of(&found),
        })
    }

    /// Whether a subject must be matched in UTF-16 code units — [`JsRegExp::exec_units`] — rather
    /// than as `str` by [`JsRegExp::exec`] (D-395).
    ///
    /// Two cases: the subject holds a lone surrogate, which a `str` cannot; or the pattern is not
    /// in Unicode mode and the subject has a supplementary character, which such a pattern sees as
    /// two units (`/./.exec("𝌆")` matches only the leading surrogate). Every other subject matches
    /// the same either way, so ASCII and BMP text keep the byte path at the cost of one scan.
    #[must_use]
    pub fn wants_units(&self, bytes: &[u8], well_formed: bool) -> bool {
        !well_formed
            || (!(self.flags.unicode || self.flags.unicode_sets || self.astral)
                && bytes.iter().any(|&byte| byte >= 0xF0))
    }

    /// [`JsRegExp::exec`] over UTF-16 code units: a Unicode-mode pattern reads them as code points
    /// (a lone surrogate is one of its own), any other pattern one unit at a time, as the
    /// specification's two matchers do. **Every offset in the result is a code-unit index.**
    pub fn exec_units(&mut self, units: &[u16]) -> Option<Captured> {
        let start = if self.flags.uses_last_index() {
            self.last_index
        } else {
            0
        };
        if start > units.len() {
            if self.flags.uses_last_index() {
                self.last_index = 0;
            }
            return None;
        }
        let found = if self.flags.unicode || self.flags.unicode_sets || self.astral {
            self.regex.find_from_utf16(units, start).next()
        } else {
            self.regex.find_from_ucs2(units, start).next()
        };
        let Some(found) = found else {
            if self.flags.uses_last_index() {
                self.last_index = 0;
            }
            return None;
        };
        if self.flags.sticky && found.range.start != start {
            self.last_index = 0;
            return None;
        }
        if self.flags.uses_last_index() {
            self.last_index = found.range.end;
        }
        Some(Captured {
            start: found.range.start,
            end: found.range.end,
            groups: found
                .captures
                .iter()
                .map(|capture| capture.as_ref().map(|range| (range.start, range.end)))
                .collect(),
            named: self.named_of(&found),
        })
    }

    /// `regexp.test(text)`.
    ///
    /// **`exec` with the result discarded**, so it mutates `lastIndex` exactly as much.
    /// Implementing it as a stateless search would make it disagree with `exec` on the same
    /// object, which is worse than either behaviour on its own.
    pub fn test(&mut self, text: &str) -> bool {
        self.exec(text).is_some()
    }

    /// Every match, as `String.prototype.matchAll` produces them.
    ///
    /// **An empty match advances the cursor by one**, or this never terminates: `/(?:)/g` has
    /// an empty match at every position, and without the bump the cursor stays put forever.
    /// The bump is one *character*, not one byte, so it cannot land inside a multi-byte
    /// sequence and produce a panic.
    pub fn all_matches(&mut self, text: &str) -> Vec<Captured> {
        let mut out = Vec::new();
        let mut at = 0;
        while at <= text.len() {
            let Some(found) = self.regex.find_from(text, at).next() else {
                break;
            };
            let empty = found.range.start == found.range.end;
            at = if empty {
                next_boundary(text, found.range.end)
            } else {
                found.range.end
            };
            out.push(Captured {
                start: found.range.start,
                end: found.range.end,
                groups: found
                    .captures
                    .iter()
                    .map(|capture| capture.as_ref().map(|range| (range.start, range.end)))
                    .collect(),
                named: self.named_of(&found),
            });
            if empty && at > text.len() {
                break;
            }
        }
        if self.flags.uses_last_index() {
            self.last_index = 0;
        }
        out
    }
}

/// **Duplicate named groups** (`/(?<x>a)|(?<x>b)\k<x>/`): the engine accepts the repeated name
/// but resolves `\k<x>` to a single group, so a backreference to whichever alternative actually
/// matched could fail. Duplicates must sit in different alternatives, so at most one has
/// participated — and a group that has not participated matches the empty string — which makes
/// the concatenation `(?:\1\2)` of every group with that name exactly the backreference the
/// specification describes. Returns the rewritten pattern, and the name table when some name
/// repeats (`None` otherwise, leaving the pattern untouched).
fn rewrite_duplicate_backreferences(pattern: &str, flags: Flags) -> (String, Option<GroupNames>) {
    if !pattern.contains("(?<") {
        return (pattern.to_owned(), None);
    }
    let chars: Vec<char> = pattern.chars().collect();
    // Pass 1: number the capturing groups and collect their names.
    let mut names: GroupNames = Vec::new();
    let mut count = 0usize;
    let mut class_depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '[' if class_depth == 0 || flags.unicode_sets => class_depth += 1,
            ']' if class_depth > 0 => class_depth -= 1,
            '(' if class_depth == 0 => {
                if chars.get(i + 1) == Some(&'?') {
                    if chars.get(i + 2) == Some(&'<')
                        && !matches!(chars.get(i + 3), Some('=' | '!'))
                    {
                        let name: String =
                            chars[i + 3..].iter().take_while(|&&ch| ch != '>').collect();
                        match names.iter_mut().find(|(known, _)| *known == name) {
                            Some((_, indices)) => indices.push(count),
                            None => names.push((name, vec![count])),
                        }
                        count += 1;
                    }
                } else {
                    count += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if names.iter().all(|(_, indices)| indices.len() < 2) {
        return (pattern.to_owned(), None);
    }
    // Pass 2: rewrite each `\k<name>` for a repeated name, outside character classes.
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut class_depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' {
            if class_depth == 0 && chars.get(i + 1) == Some(&'k') && chars.get(i + 2) == Some(&'<')
            {
                let name: String = chars[i + 3..].iter().take_while(|&&ch| ch != '>').collect();
                if let Some((_, indices)) = names
                    .iter()
                    .find(|(known, indices)| *known == name && indices.len() > 1)
                {
                    out.push_str("(?:");
                    for index in indices {
                        out.push_str(&format!("\\{}", index + 1));
                    }
                    out.push(')');
                    i += 3 + name.chars().count() + 1;
                    continue;
                }
            }
            out.push(ch);
            if let Some(&next) = chars.get(i + 1) {
                out.push(next);
            }
            i += 2;
            continue;
        }
        match ch {
            '[' if class_depth == 0 || flags.unicode_sets => class_depth += 1,
            ']' if class_depth > 0 => class_depth -= 1,
            _ => {}
        }
        out.push(ch);
        i += 1;
    }
    (out, Some(names))
}

/// The pattern the engine compiles (D-437). The runtime carries a pattern holding a lone surrogate
/// (or a real U+FFFD) in the parser's escape — U+FFFD and four hex digits, `wtf8::to_escaped` — and
/// the engine takes Rust text, so each such unit is spelled `\uHHHH` (`\u{HHHH}` in Unicode mode),
/// which matches exactly that unit. A backslash in front of it (an identity escape of the character) is
/// dropped, since the escape stands for the character itself. Every other pattern is unchanged.
fn engine_pattern(pattern: &str, unicode: bool) -> std::borrow::Cow<'_, str> {
    if !pattern.contains('\u{FFFD}') {
        return std::borrow::Cow::Borrowed(pattern);
    }
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut backslashes = 0usize;
    let mut chars = pattern.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if ch == '\u{FFFD}' {
            let digits = pattern
                .get(at + ch.len_utf8()..at + ch.len_utf8() + 4)
                .filter(|digits| digits.chars().all(|digit| digit.is_ascii_hexdigit()));
            if let Some(digits) = digits {
                if backslashes % 2 == 1 {
                    out.pop();
                }
                // In Unicode mode the braced form, which never pairs with a neighbouring
                // `\uHHHH`: a lone trail after an escaped lead stays two code points.
                if unicode {
                    out.push_str("\\u{");
                    out.push_str(digits);
                    out.push('}');
                } else {
                    out.push_str("\\u");
                    out.push_str(digits);
                }
                for _ in 0..4 {
                    chars.next();
                }
                backslashes = 0;
                continue;
            }
        }
        if ch == '\\' {
            backslashes += 1;
        } else {
            backslashes = 0;
        }
        out.push(ch);
    }
    std::borrow::Cow::Owned(out)
}

/// Works around the engine's Unicode-mode parser (D-437): after a `\uHHHH` lead surrogate it
/// expects a `\uHHHH` trail to pair with, and a braced `\u{…}` there is a "quantifier" error —
/// although the specification only pairs two four-digit escapes, so `/\uD83D\u{DC38}/u` is two
/// lone surrogates. An empty group between them, outside a class, keeps them apart and changes
/// nothing else (a quantifier after the brace still applies to the brace). A pattern needing no
/// change — every one without `\u{` — answers `None`. The frontend's literal check does the same.
#[must_use]
pub fn separate_lead_escape(pattern: &str) -> Option<String> {
    if !pattern.contains("\\u{") {
        return None;
    }
    let bytes = pattern.as_bytes();
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut changed = false;
    let mut in_class = false;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\\' {
            // `\uHHHH` naming a lead surrogate, followed directly by `\u{`.
            let lead = pattern
                .get(index + 2..index + 6)
                .filter(|_| bytes.get(index + 1) == Some(&b'u'))
                .and_then(|digits| u32::from_str_radix(digits, 16).ok())
                .is_some_and(|unit| (0xD800..=0xDBFF).contains(&unit));
            if lead && !in_class && pattern.get(index + 6..index + 9) == Some("\\u{") {
                out.push_str(&pattern[index..index + 6]);
                out.push_str("(?:)");
                changed = true;
                index += 6;
                continue;
            }
            // Any other escape: copy it whole (the backslash and the character after it).
            let next = pattern[index + 1..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
            out.push_str(&pattern[index..index + 1 + next]);
            index += 1 + next;
            continue;
        }
        match byte {
            b'[' => in_class = true,
            b']' => in_class = false,
            _ => {}
        }
        let width = pattern[index..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&pattern[index..index + width]);
        index += width;
    }
    if changed { Some(out) } else { None }
}

/// Outside Unicode mode `\u{…}` is not an escape (Annex B): `\u` not followed by four hex digits
/// is the identity escape of `u`, so `/\u{41}/` is `u` repeated 41 times. The engine reads the
/// braces as a code point escape there too, so the backslash is dropped (D-437). `None` when the
/// pattern has no such escape.
fn braced_escape_as_u(pattern: &str) -> Option<String> {
    if !pattern.contains("\\u{") {
        return None;
    }
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut changed = false;
    // A group name (`(?<name>`) may spell `\u{…}` in either mode; it is left alone.
    let mut in_name = false;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch != '\\' {
            if ch == '('
                && chars.get(index + 1) == Some(&'?')
                && chars.get(index + 2) == Some(&'<')
                && !matches!(chars.get(index + 3), Some('=' | '!'))
            {
                in_name = true;
            } else if ch == '>' {
                in_name = false;
            }
            out.push(ch);
            index += 1;
            continue;
        }
        match chars.get(index + 1) {
            Some('u') if !in_name && chars.get(index + 2) == Some(&'{') => {
                out.push('u');
                changed = true;
            }
            Some(&next) => {
                out.push('\\');
                out.push(next);
            }
            None => out.push('\\'),
        }
        index += 2;
    }
    changed.then_some(out)
}

/// Whether `pattern` names a supplementary character, literally or as a `\uHHHH\uHHHH` pair.
fn names_astral(pattern: &str) -> bool {
    if pattern.chars().any(|ch| u32::from(ch) >= 0x1_0000) {
        return true;
    }
    let hex = |at: usize| {
        pattern
            .get(at..at + 6)
            .and_then(|escape| escape.strip_prefix("\\u"))
            .and_then(|digits| u32::from_str_radix(digits, 16).ok())
    };
    pattern.match_indices("\\u").any(|(at, _)| {
        hex(at).is_some_and(|unit| (0xD800..0xDC00).contains(&unit))
            && hex(at + 6).is_some_and(|unit| (0xDC00..0xE000).contains(&unit))
    })
}

/// The next character boundary at or after `from`, so advancing never splits a code point.
fn next_boundary(text: &str, from: usize) -> usize {
    let mut at = from + 1;
    while at <= text.len() && !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

/// The number of UTF-16 code units in `text` — the length JavaScript reports.
fn code_unit_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Byte offset of UTF-16 code-unit index `units`, clamped to the end. A `units` that falls inside a
/// surrogate pair resolves past the whole pair, so the byte offset is always a character boundary
/// and never splits a code point for `regress`.
fn byte_of_code_unit(text: &str, units: usize) -> usize {
    if units == 0 {
        return 0;
    }
    let mut seen = 0;
    for (byte, ch) in text.char_indices() {
        if seen >= units {
            return byte;
        }
        seen += ch.len_utf16();
    }
    text.len()
}

/// UTF-16 code-unit index of byte offset `byte`, which a match boundary always is.
fn code_unit_of_byte(text: &str, byte: usize) -> usize {
    text.get(..byte).map_or_else(
        || code_unit_len(text),
        |prefix| prefix.encode_utf16().count(),
    )
}

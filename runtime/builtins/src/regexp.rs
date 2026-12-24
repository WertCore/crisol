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
    /// The engine's buffers, kept from one search to the next (D-482): a search allocates
    /// nothing of its own once they have grown to what the pattern needs.
    scratch: regress::Scratch,
    /// A matcher that never backtracks, when the pattern is one it can run (D-482): used for
    /// ASCII subjects in place of the engine, with the same answers.
    simple: Option<crate::regexp_simple::Simple>,
    /// The capture offsets [`JsRegExp::simple`] writes, kept from one search to the next.
    spans: Vec<Option<(usize, usize)>>,
}

impl JsRegExp {
    /// Compiles a pattern.
    ///
    /// # Errors
    ///
    /// The message from the underlying engine, which is a `SyntaxError` in JavaScript terms.
    pub fn new(pattern: &str, flags: Flags) -> Result<Self, String> {
        // `v` is a Unicode mode too: code points, simple case folding (D-440).
        let unicode = flags.unicode || flags.unicode_sets;
        let regress_flags = RegressFlags {
            icase: flags.ignore_case,
            multiline: flags.multiline,
            dot_all: flags.dot_all,
            unicode,
            unicode_sets: flags.unicode_sets,
            ..RegressFlags::default()
        };
        let (rewritten, duplicate_names) = rewrite_duplicate_backreferences(pattern, flags);
        let regex = match PATTERN_REWRITE
            .get()
            .and_then(|rewrite| rewrite(&rewritten, unicode))
        {
            Some(points) => Regex::from_unicode(points.iter().copied(), regress_flags),
            None => Regex::with_flags(&rewritten, regress_flags),
        }
        .map_err(|error| error.to_string())?;
        Ok(Self {
            source: pattern.to_owned(),
            flags,
            duplicate_names,
            last_index: 0,
            scratch: regress::Scratch::default(),
            simple: crate::regexp_simple::Simple::compile(
                pattern,
                &flags.to_text(),
                regex.capture_count(),
            ),
            spans: Vec::new(),
            regex,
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
    /// the same either way, so ASCII and BMP text keep the byte path at the cost of one scan. (A
    /// non-Unicode pattern is code units too — `/𠮷/` is two — so it never needs code points, D-440.)
    #[must_use]
    pub fn wants_units(&self, bytes: &[u8], well_formed: bool) -> bool {
        !well_formed
            || (!(self.flags.unicode || self.flags.unicode_sets)
                && bytes.iter().any(|&byte| byte >= 0xF0))
    }

    /// [`JsRegExp::exec`] over UTF-16 code units: a Unicode-mode pattern reads them as code points
    /// (a lone surrogate is one of its own), any other pattern one unit at a time, as the
    /// specification's two matchers do. **Every offset in the result is a code-unit index.**
    ///
    /// **A `lastIndex` between the halves of a pair starts at the pair** in a Unicode mode (D-452):
    /// the input is the string's code points, and `lastIndex` names the one it falls in, so the
    /// match — sticky too — begins at the lead and `index` reports it.
    pub fn exec_units(&mut self, units: &[u16]) -> Option<Captured> {
        let mut start = if self.flags.uses_last_index() {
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
        let unicode = self.flags.unicode || self.flags.unicode_sets;
        if unicode && mid_pair(units, start) {
            start -= 1;
        }
        let mut found = None;
        let names = self.duplicate_names.as_ref();
        let mut first = |range: regress::Range, groups: &[Option<regress::Range>]| {
            found = Some(Self::captured_of(&self.regex, names, range, groups));
            false
        };
        if unicode {
            self.regex
                .search_from_utf16(units, start, &mut self.scratch, &mut first);
        } else {
            self.regex
                .search_from_ucs2(units, start, &mut self.scratch, &mut first);
        }
        self.settle(found, start)
    }

    /// [`JsRegExp::exec`] over text the caller knows is ASCII, where a byte offset **is** a
    /// code-unit index: `lastIndex` goes in and the match comes out with no conversion, so a call
    /// costs the search and nothing proportional to the text (D-444). [`JsRegExp::exec`] measures
    /// the prefix on both sides of every search, which made a global match loop quadratic. Every
    /// offset in the result is both a byte offset and a code-unit index. The caller checks that
    /// the text is ASCII (once per string, not per call — it is a scan); this does not.
    pub fn exec_ascii(&mut self, text: &str) -> Option<Captured> {
        let start = if self.flags.uses_last_index() {
            self.last_index
        } else {
            0
        };
        if start > text.len() {
            if self.flags.uses_last_index() {
                self.last_index = 0;
            }
            return None;
        }
        if let Some(simple) = &self.simple {
            let found = simple
                .find(text.as_bytes(), start, &mut self.spans)
                .map(|(from, to)| self.simple_captured(from, to));
            #[cfg(debug_assertions)]
            Self::cross_check(&self.regex, &mut self.scratch, text, start, found.as_ref());
            return self.settle(found, start);
        }
        let mut found = None;
        let names = self.duplicate_names.as_ref();
        self.regex
            .search_from(text, start, &mut self.scratch, &mut |range, groups| {
                found = Some(Self::captured_of(&self.regex, names, range, groups));
                false
            });
        self.settle(found, start)
    }

    /// Every match from code-unit index `start` on, in order, handed to `visit` until it answers
    /// `false` — one search that carries on where the last match ended, stepping past an empty match
    /// by one character (a code point in a Unicode mode, a code unit otherwise), which is
    /// `AdvanceStringIndex` (D-473). It ignores `lastIndex` and the sticky flag, and reads `text` —
    /// ASCII, when `units` is `None` — or `units` as [`JsRegExp::exec_units`] does. `visit` is a
    /// trait object so the engine is instantiated here, once, and not again in every caller's crate.
    pub fn for_each_match(
        &mut self,
        text: &str,
        units: Option<&[u16]>,
        start: usize,
        visit: &mut dyn FnMut(Captured) -> bool,
    ) {
        let Self {
            regex,
            duplicate_names,
            scratch,
            flags,
            simple,
            spans,
            ..
        } = self;
        let names = duplicate_names.as_ref();
        let mut each = |range: regress::Range, groups: &[Option<regress::Range>]| {
            visit(Self::captured_of(regex, names, range, groups))
        };
        match units {
            None => {
                if start > text.len() {
                    return;
                }
                if let Some(simple) = simple {
                    // Each search goes on where the last match ended, past an empty one by a
                    // character, as the engine's iteration does.
                    let mut at = start;
                    loop {
                        let found = simple
                            .find(text.as_bytes(), at, spans)
                            .map(|(from, to)| Self::spans_captured(from, to, spans));
                        #[cfg(debug_assertions)]
                        Self::cross_check(regex, scratch, text, at, found.as_ref());
                        let Some(found) = found else {
                            return;
                        };
                        let (from, to) = (found.start, found.end);
                        if !visit(found) {
                            return;
                        }
                        at = if to == from { to + 1 } else { to };
                        if at > text.len() {
                            return;
                        }
                    }
                }
                regex.search_from(text, start, scratch, &mut each);
            }
            Some(units) => {
                if start > units.len() {
                    return;
                }
                if flags.unicode || flags.unicode_sets {
                    regex.search_from_utf16(units, start, scratch, &mut each);
                } else {
                    regex.search_from_ucs2(units, start, scratch, &mut each);
                }
            }
        }
    }

    /// The [`Captured`] of a match [`JsRegExp::simple`] found from `from` to `to`.
    fn simple_captured(&self, from: usize, to: usize) -> Captured {
        Self::spans_captured(from, to, &self.spans)
    }

    /// The [`Captured`] of a match from `from` to `to` with the groups `spans`, no group named.
    fn spans_captured(from: usize, to: usize, spans: &[Option<(usize, usize)>]) -> Captured {
        Captured {
            start: from,
            end: to,
            groups: spans.to_vec(),
            named: Vec::new(),
        }
    }

    /// In a debug build, the engine's first match from `start` — which must be what the matcher
    /// that never backtracks found (D-482): every test262 and acceptance run against a debug
    /// runtime checks the two against each other.
    #[cfg(debug_assertions)]
    fn cross_check(
        regex: &Regex,
        scratch: &mut regress::Scratch,
        text: &str,
        start: usize,
        found: Option<&Captured>,
    ) {
        let mut engine = None;
        regex.search_from(text, start, scratch, &mut |range, groups| {
            engine = Some(Self::captured_of(regex, None, range, groups));
            false
        });
        assert_eq!(
            found,
            engine.as_ref(),
            "the single-pass matcher disagrees with the engine on {text:?} from {start}"
        );
    }

    /// Whether the pattern runs on the matcher that never backtracks for ASCII subjects (D-482).
    #[doc(hidden)]
    #[must_use]
    pub const fn is_simple(&self) -> bool {
        self.simple.is_some()
    }

    /// The [`Captured`] of a match the engine reported as offsets (D-482): the groups' ranges,
    /// and the named ones as [`JsRegExp::named_of`] reads them from a [`regress::Match`].
    fn captured_of(
        regex: &Regex,
        duplicate_names: Option<&GroupNames>,
        range: regress::Range,
        groups: &[Option<regress::Range>],
    ) -> Captured {
        let named = match duplicate_names {
            Some(names) => names
                .iter()
                .map(|(name, indices)| {
                    let range = indices.iter().find_map(|&index| {
                        groups.get(index).and_then(|capture| {
                            capture.as_ref().map(|range| (range.start, range.end))
                        })
                    });
                    (name.clone(), range)
                })
                .collect(),
            None if regex.has_named_groups() => regex
                .named_groups_of(groups)
                .map(|(name, range)| (name.to_owned(), range.map(|range| (range.start, range.end))))
                .collect(),
            None => Vec::new(),
        };
        Captured {
            start: range.start,
            end: range.end,
            groups: groups
                .iter()
                .map(|capture| capture.as_ref().map(|range| (range.start, range.end)))
                .collect(),
            named,
        }
    }

    /// The common tail of [`JsRegExp::exec_units`] and [`JsRegExp::exec_ascii`], whose offsets are
    /// code-unit indices: the `lastIndex` update and the [`Captured`] of a search from `start`.
    #[inline(always)]
    fn settle(&mut self, found: Option<Captured>, start: usize) -> Option<Captured> {
        let Some(found) = found else {
            if self.flags.uses_last_index() {
                self.last_index = 0;
            }
            return None;
        };
        if self.flags.sticky && found.start != start {
            self.last_index = 0;
            return None;
        }
        if self.flags.uses_last_index() {
            self.last_index = found.end;
        }
        Some(found)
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

/// The shape of [`engine_pattern`]: pattern text and Unicode mode to the engine's input, when it
/// differs from the text.
pub type PatternDecoder = fn(&str, bool) -> Option<Vec<u32>>;

/// [`engine_pattern`], once a program that makes regular expressions has installed it (D-437).
pub static PATTERN_REWRITE: std::sync::OnceLock<PatternDecoder> = std::sync::OnceLock::new();

/// The pattern the engine parses, as the sequence the specification parses it as, when the pattern
/// text cannot say it itself — `None` for every pattern without a U+FFFD (all but a few).
///
/// The runtime carries a pattern holding a lone surrogate (or a real U+FFFD) in the parser's
/// escape — U+FFFD and four hex digits, `wtf8::to_escaped` (D-437). This decodes it: in Unicode
/// mode to code points (a lone surrogate is one of its own), otherwise to code units. The engine
/// (crisol's patched `regress`, D-440) then reads `\u{…}`, `\uLEAD\uTRAIL` pairs and a
/// supplementary character outside Unicode mode as the specification does, so nothing else in the
/// text needs rewriting.
///
/// **Linked on use** (D-433's extensions): [`JsRegExp::new`] calls it through [`PATTERN_REWRITE`],
/// which the runtime fills only for a program that can make a regular expression — one with a
/// literal, or naming `RegExp` or a string method that builds one — so every other program
/// dead-strips it.
#[must_use]
pub fn engine_pattern(pattern: &str, unicode: bool) -> Option<Vec<u32>> {
    if !pattern.contains('\u{FFFD}') {
        return None;
    }
    let bytes = crate::wtf8::from_escaped(pattern);
    Some(if unicode {
        crate::wtf8::code_points(&bytes).collect()
    } else {
        crate::wtf8::utf16_units(&bytes)
            .into_iter()
            .map(u32::from)
            .collect()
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
        // An index between the halves of a pair is the pair's own character (D-452). Only a
        // Unicode-mode pattern reaches here with a supplementary character (`wants_units`).
        if seen + ch.len_utf16() > units {
            return byte;
        }
        seen += ch.len_utf16();
    }
    text.len()
}

/// Whether code-unit index `at` falls between the lead and trail of a surrogate pair.
fn mid_pair(units: &[u16], at: usize) -> bool {
    at > 0
        && units
            .get(at)
            .is_some_and(|unit| (0xDC00..0xE000).contains(unit))
        && (0xD800..0xDC00).contains(&units[at - 1])
}

/// UTF-16 code-unit index of byte offset `byte`, which a match boundary always is.
fn code_unit_of_byte(text: &str, byte: usize) -> usize {
    text.get(..byte).map_or_else(
        || code_unit_len(text),
        |prefix| prefix.encode_utf16().count(),
    )
}

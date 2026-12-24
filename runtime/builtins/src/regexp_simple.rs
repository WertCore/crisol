//! A matcher that never backtracks, for the patterns that never need to (D-482).
//!
//! Most regular expressions programs write are a run of characters, classes and greedy
//! quantifiers, with groups to capture parts: `\d+`, `\s+`, `(\d+)ms`, `([a-z0-9]+)@host\.com`,
//! `^[a-z_][a-z0-9_]*$`. A backtracking engine interprets each of them instruction by instruction
//! and saves a state at every quantifier in case the rest fails. For many of them that saved state
//! is useless: when what follows a greedy `C+` can never begin with a character of `C`, giving
//! characters back to the loop can only put a character of `C` where the rest needs something
//! else. The specification's matcher (§22.2.2, a backtracking one) then has exactly one way to
//! succeed from each start position — the greedy one — so a single left-to-right pass over the
//! subject computes the same match, the same captures, at a fraction of the cost.
//!
//! [`Simple::compile`] accepts only such patterns, and only in a form whose meaning over **ASCII**
//! subjects it can state exactly; anything else — alternation, backreferences, lookaround, lazy
//! or quantified groups, case folding, `m`, `v`, an escape it does not know — answers `None`, and
//! the pattern runs on `regress` as before. The caller uses it only for subjects that are ASCII,
//! where a byte is a code unit and a code point.

/// A set of ASCII characters, one bit each.
type Set = u128;

/// One step of a pattern.
#[derive(Clone, Copy, Debug)]
enum Atom {
    /// Between `min` and `max` characters of `set`, as many as there are (greedy).
    Run { set: Set, min: u32, max: u32 },
    /// Capture group `.0` opens here.
    Open(usize),
    /// Capture group `.0` closes here.
    Close(usize),
    /// `^` without `m`: the start of the subject.
    Start,
    /// `$` without `m`: the end of the subject.
    End,
}

/// A compiled pattern a single pass matches (see the module documentation).
#[derive(Clone, Debug)]
pub struct Simple {
    atoms: Vec<Atom>,
    groups: usize,
    /// The characters a match can begin with; `None` when it can be empty.
    first: Option<Set>,
    /// The literal text every match begins with, when it begins with one, searched for directly.
    prefix: Option<memchr::memmem::Finder<'static>>,
    /// Led by `^`: a match can only start at 0.
    anchored: bool,
    /// The index of the run that leads the pattern, when it is unbounded: a failed attempt at `p`
    /// whose leading run stopped at `q` fails at every start between them too, since each would
    /// run to the same `q` and go on from there the same way.
    skips: Option<usize>,
}

const UNBOUNDED: u32 = u32::MAX;

/// Whether `byte` is in `set`: a pick of one of its halves and a shift, not a 128-bit shift.
#[inline(always)]
fn has(set: Set, byte: u8) -> bool {
    #[expect(clippy::cast_possible_truncation, reason = "the halves of the set")]
    let half = if byte < 64 {
        set as u64
    } else {
        (set >> 64) as u64
    };
    byte < 128 && (half >> (byte & 63)) & 1 != 0
}

fn bit(byte: u8) -> Set {
    if byte < 128 { 1 << byte } else { 0 }
}

fn range(low: u32, high: u32) -> Set {
    (low..=high.min(127)).fold(0, |set, c| set | 1 << c)
}

const DIGITS: Set = ((1u128 << 10) - 1) << b'0';
const WORD: Set =
    DIGITS | ((((1u128 << 26) - 1) << b'A') | (((1u128 << 26) - 1) << b'a')) | (1 << b'_');
/// `\s` over ASCII: tab, line feed, vertical tab, form feed, carriage return, space.
const SPACE: Set = (0b11111 << 9) | (1 << b' ');
const ALL: Set = u128::MAX;
/// `.` without `s`: anything but a line terminator (the ASCII ones are `\n` and `\r`).
const DOT: Set = !((1 << b'\n') | (1 << b'\r'));

/// The characters an escape outside or inside a class stands for, when it is one this matcher
/// knows: a class escape, a control escape, or an escaped syntax character.
fn escape(c: char) -> Option<Set> {
    Some(match c {
        'd' => DIGITS,
        'D' => !DIGITS,
        'w' => WORD,
        'W' => !WORD,
        's' => SPACE,
        'S' => !SPACE,
        't' => bit(b'\t'),
        'n' => bit(b'\n'),
        'r' => bit(b'\r'),
        'f' => bit(0x0C),
        'v' => bit(0x0B),
        '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
        | '/' => bit(c as u8),
        _ => return None,
    })
}

/// A class's literal member after `\`, for a range end: an escaped syntax character or `-`.
fn class_literal_escape(c: char) -> Option<u32> {
    match c {
        't' => Some(9),
        'n' => Some(10),
        'v' => Some(11),
        'f' => Some(12),
        'r' => Some(13),
        '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
        | '/' | '-' => Some(c as u32),
        _ => None,
    }
}

/// `[…]` from just after the `[`, to just after the `]`: the set, or `None` for anything this
/// matcher does not state exactly.
fn class(chars: &[char], at: &mut usize) -> Option<Set> {
    let negated = chars.get(*at) == Some(&'^');
    if negated {
        *at += 1;
    }
    let mut set: Set = 0;
    loop {
        let c = *chars.get(*at)?;
        *at += 1;
        if c == ']' {
            break;
        }
        // One member: a literal (as a code point) or a class escape (a set, never a range end).
        let low = match c {
            '[' => return None,
            '\\' => {
                let e = *chars.get(*at)?;
                *at += 1;
                match class_literal_escape(e) {
                    Some(point) => point,
                    None => {
                        set |= escape(e).filter(|_| e.is_ascii_alphabetic())?;
                        // `\w-z`: Annex B makes the `-` a member of its own; a Unicode mode makes
                        // it a SyntaxError. Neither is a range, so leave it to the engine rather
                        // than read one (the members after a class escape must not start a range).
                        if chars.get(*at) == Some(&'-') && chars.get(*at + 1) != Some(&']') {
                            return None;
                        }
                        continue;
                    }
                }
            }
            c if c.is_ascii() => c as u32,
            _ => return None,
        };
        // A range `low-high`, unless the `-` is the last member.
        if chars.get(*at) == Some(&'-') && chars.get(*at + 1).is_some_and(|&next| next != ']') {
            *at += 1;
            let c = *chars.get(*at)?;
            *at += 1;
            let high = match c {
                '\\' => {
                    let e = *chars.get(*at)?;
                    *at += 1;
                    class_literal_escape(e)?
                }
                '[' => return None,
                c if c.is_ascii() => c as u32,
                _ => return None,
            };
            if high < low {
                return None;
            }
            set |= range(low, high);
        } else {
            set |= range(low, low);
        }
    }
    Some(if negated { !set } else { set })
}

/// A quantifier after an atom, from `at`: `(min, max)`, `(1, 1)` for none, `None` for a lazy one or
/// a brace this matcher does not read as a quantifier.
fn quantifier(chars: &[char], at: &mut usize) -> Option<(u32, u32)> {
    let bounds = match chars.get(*at) {
        Some('*') => (0, UNBOUNDED),
        Some('+') => (1, UNBOUNDED),
        Some('?') => (0, 1),
        Some('{') => {
            let mut i = *at + 1;
            let number = |i: &mut usize| -> Option<u32> {
                let start = *i;
                while chars.get(*i).is_some_and(char::is_ascii_digit) {
                    *i += 1;
                }
                let text: String = chars.get(start..*i)?.iter().collect();
                if text.is_empty() || text.len() > 6 {
                    return None;
                }
                text.parse().ok()
            };
            let min = number(&mut i)?;
            let max = if chars.get(i) == Some(&',') {
                i += 1;
                if chars.get(i) == Some(&'}') {
                    UNBOUNDED
                } else {
                    number(&mut i)?
                }
            } else {
                min
            };
            if chars.get(i) != Some(&'}') || max < min {
                return None;
            }
            *at = i;
            (min, max)
        }
        _ => return Some((1, 1)),
    };
    *at += 1;
    // Lazy: the shortest first, which a single greedy pass does not compute.
    if chars.get(*at) == Some(&'?') {
        return None;
    }
    Some(bounds)
}

impl Simple {
    /// The matcher for `pattern` under `flags` (the flag letters), when it is one of the patterns
    /// described in the module documentation and has `groups` capture groups as the engine counted
    /// them; `None` otherwise.
    #[must_use]
    pub fn compile(pattern: &str, flags: &str, groups: usize) -> Option<Self> {
        if flags.chars().any(|flag| matches!(flag, 'i' | 'm' | 'v')) {
            return None;
        }
        let dot = if flags.contains('s') { ALL } else { DOT };
        let chars: Vec<char> = pattern.chars().collect();
        let mut atoms = Vec::new();
        let mut open: Vec<Option<usize>> = Vec::new();
        let mut count = 0;
        let mut at = 0;
        while let Some(&c) = chars.get(at) {
            at += 1;
            let set = match c {
                '(' => {
                    if chars.get(at) == Some(&'?') {
                        if chars.get(at + 1) != Some(&':') {
                            return None;
                        }
                        at += 2;
                        open.push(None);
                    } else {
                        atoms.push(Atom::Open(count));
                        open.push(Some(count));
                        count += 1;
                    }
                    continue;
                }
                ')' => {
                    if let Some(group) = open.pop()? {
                        atoms.push(Atom::Close(group));
                    }
                    // A quantified group repeats its captures, which a pass does not track.
                    if matches!(chars.get(at), Some('*' | '+' | '?' | '{')) {
                        return None;
                    }
                    continue;
                }
                '^' => {
                    // Only first: anywhere else it is a test a pass would make mid-match.
                    if atoms.iter().any(|atom| !matches!(atom, Atom::Open(_))) {
                        return None;
                    }
                    atoms.push(Atom::Start);
                    continue;
                }
                '$' => {
                    atoms.push(Atom::End);
                    continue;
                }
                '.' => dot,
                '[' => class(&chars, &mut at)?,
                '\\' => {
                    let e = *chars.get(at)?;
                    at += 1;
                    escape(e)?
                }
                '|' | '*' | '+' | '?' | '{' | '}' | ']' => return None,
                c if c.is_ascii() && !c.is_ascii_control() || c == '\t' => bit(c as u8),
                _ => return None,
            };
            let (min, max) = quantifier(&chars, &mut at)?;
            atoms.push(Atom::Run { set, min, max });
        }
        if !open.is_empty() || count != groups {
            return None;
        }
        // Every run that could stop short must be followed by something that cannot begin with
        // one of its characters — or by nothing that consumes (the end of the pattern, or `$`).
        for (index, atom) in atoms.iter().enumerate() {
            if let Atom::Run { set, min, max } = *atom
                && max != min
                && set & follow(&atoms[index + 1..]) != 0
            {
                return None;
            }
        }
        let mut first = Some(0);
        for atom in &atoms {
            match *atom {
                Atom::Run { set, min, .. } => {
                    first = first.map(|first| first | set);
                    if min > 0 {
                        break;
                    }
                }
                Atom::End => {
                    first = None;
                    break;
                }
                _ => {}
            }
        }
        // Every atom nullable: the pattern matches empty, at any position.
        if !atoms.iter().any(|atom| {
            matches!(atom, Atom::Run { min, .. } if *min > 0) || matches!(atom, Atom::End)
        }) {
            first = None;
        }
        // The literal characters a match must begin with: single-character runs of exactly one,
        // with nothing but group boundaries between them.
        let mut literal = Vec::new();
        for atom in &atoms {
            match *atom {
                Atom::Run {
                    set,
                    min: 1,
                    max: 1,
                } if set.count_ones() == 1 => {
                    #[expect(clippy::cast_possible_truncation, reason = "an ASCII character")]
                    literal.push(set.trailing_zeros() as u8);
                }
                Atom::Open(_) | Atom::Close(_) => {}
                _ => break,
            }
        }
        let prefix =
            (!literal.is_empty()).then(|| memchr::memmem::Finder::new(&literal).into_owned());
        let lead = atoms.iter().position(|atom| !matches!(atom, Atom::Open(_)));
        let lead_atom = lead.and_then(|index| atoms.get(index)).copied();
        Some(Self {
            anchored: matches!(lead_atom, Some(Atom::Start)),
            skips: lead.filter(|_| matches!(lead_atom, Some(Atom::Run { max: UNBOUNDED, .. }))),
            atoms,
            groups,
            first,
            prefix,
        })
    }

    /// The first match in `text` (ASCII) starting at or after `start`: its range, with each
    /// group's written to `groups` — every group participates in a match of such a pattern.
    pub fn find(
        &self,
        text: &[u8],
        start: usize,
        groups: &mut Vec<Option<(usize, usize)>>,
    ) -> Option<(usize, usize)> {
        let mut at = start;
        while at <= text.len() {
            if self.anchored && at != 0 {
                return None;
            }
            if let Some(prefix) = &self.prefix {
                at += prefix.find(text.get(at..)?)?;
            } else if let Some(first) = self.first {
                at += text.get(at..)?.iter().position(|&byte| has(first, byte))?;
            }
            match self.at(text, at, groups) {
                Ok(end) => return Some((at, end)),
                Err(next) => at = next.max(at + 1),
            }
        }
        None
    }

    /// The match starting at `start`, its end; or where the next attempt may start.
    fn at(
        &self,
        text: &[u8],
        start: usize,
        groups: &mut Vec<Option<(usize, usize)>>,
    ) -> Result<usize, usize> {
        groups.clear();
        groups.resize(self.groups, None);
        let mut at = start;
        let mut resume = start + 1;
        for (index, atom) in self.atoms.iter().enumerate() {
            match *atom {
                Atom::Run { set, min, max } => {
                    let from = at;
                    let limit = if max == UNBOUNDED {
                        text.len()
                    } else {
                        text.len().min(at.saturating_add(max as usize))
                    };
                    while at < limit && has(set, text[at]) {
                        at += 1;
                    }
                    if self.skips == Some(index) {
                        resume = at;
                    }
                    if at - from < min as usize {
                        return Err(resume);
                    }
                }
                Atom::Open(group) => groups[group] = Some((at, at)),
                Atom::Close(group) => {
                    if let Some(range) = groups[group].as_mut() {
                        range.1 = at;
                    }
                }
                Atom::Start => {
                    if at != 0 {
                        return Err(text.len() + 1);
                    }
                }
                Atom::End => {
                    if at != text.len() {
                        return Err(resume);
                    }
                }
            }
        }
        Ok(at)
    }
}

/// The characters the rest of a pattern, `atoms`, can begin with: up to and including its first
/// run that must consume, and nothing past a `$`, which consumes nothing and ends the subject.
fn follow(atoms: &[Atom]) -> Set {
    let mut set = 0;
    for atom in atoms {
        match *atom {
            Atom::Run { set: more, min, .. } => {
                set |= more;
                if min > 0 {
                    break;
                }
            }
            Atom::End => break,
            _ => {}
        }
    }
    set
}

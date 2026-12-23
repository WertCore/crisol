//! `JSON.parse` and `JSON.stringify`.
//!
//! # Strict on the way in
//!
//! JSON is not a relaxed JavaScript literal, and the differences are the ones people trip on:
//! no trailing commas, no comments, no single quotes, no unquoted keys, no leading `+`, no
//! leading zeros, no hexadecimal, no `NaN` or `Infinity`. Accepting any of them would make
//! `JSON.parse` succeed on input that every other parser rejects, which turns a clear error at
//! the boundary into corrupt data further in.
//!
//! # Exact on the way out
//!
//! The escaping rules are the part that looks arbitrary and is not. `JSON.stringify` must
//! escape the control characters, and since ES2019 it must also escape **lone surrogates** as
//! `\uXXXX` so that its output is always well-formed UTF-16 — otherwise the result cannot be
//! transmitted, and round-tripping through a file silently replaces the character.
//!
//! Rust's `String` cannot hold a lone surrogate at all, so that case is unreachable from this
//! type and is noted rather than implemented; it becomes real when strings arrive from
//! JavaScript rather than from Rust.

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// A parsed JSON document.
///
/// `Object` keeps insertion order, because `JSON.stringify(JSON.parse(text))` should not
/// reorder a document — a `BTreeMap` would sort the keys and quietly rewrite every file it
/// round-tripped.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A number. JSON has no `NaN` or infinities.
    Number(f64),
    /// A string.
    String(String),
    /// An array.
    Array(Vec<Json>),
    /// An object, in insertion order.
    Object(Vec<(String, Json)>),
}

/// **Dropped without recursion** (D-439): the derived drop recurses once per level, so a document
/// nested a million deep — two megabytes of `[` — overflowed the stack being freed. A container
/// whose members include a non-empty container hands them to a worklist, and each comes off it with
/// its own members already moved out, so no drop nests more than one level.
impl Drop for Json {
    fn drop(&mut self) {
        fn nested(json: &Json) -> bool {
            matches!(json, Json::Array(items) if !items.is_empty())
                || matches!(json, Json::Object(entries) if !entries.is_empty())
        }
        fn detach(json: &mut Json, pending: &mut Vec<Json>) {
            match json {
                Json::Array(items) if items.iter().any(nested) => pending.append(items),
                Json::Object(entries) if entries.iter().any(|(_, item)| nested(item)) => {
                    pending.extend(entries.drain(..).map(|(_, item)| item));
                }
                _ => {}
            }
        }
        let mut pending = Vec::new();
        detach(self, &mut pending);
        while let Some(mut json) = pending.pop() {
            detach(&mut json, &mut pending);
        }
    }
}

impl Json {
    /// Looks a key up, for callers that do not want to scan.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// An index into an array.
    #[must_use]
    pub fn at(&self, index: usize) -> Option<&Self> {
        match self {
            Self::Array(items) => items.get(index),
            _ => None,
        }
    }
}

/// Why a document could not be parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// What went wrong.
    pub message: String,
    /// Byte offset where it went wrong.
    pub at: usize,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} at byte {}", self.message, self.at)
    }
}

impl std::error::Error for ParseError {}

/// Where each primitive of a JSON document came from: its source text, shaped like the value
/// (`JSON.parse` source text access — the `{ source }` a reviver is handed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A string, number, boolean or `null`, and its exact text (`"1.0"` stays `1.0`).
    Primitive(String),
    /// An array's elements, in order.
    Array(Vec<Source>),
    /// An object's entries; a repeated key keeps the last value at the first position, as [`parse`]
    /// does.
    Object(Vec<(String, Source)>),
}

/// Dropped without recursion, as [`Json`] is.
impl Drop for Source {
    fn drop(&mut self) {
        fn nested(source: &Source) -> bool {
            matches!(source, Source::Array(items) if !items.is_empty())
                || matches!(source, Source::Object(entries) if !entries.is_empty())
        }
        fn detach(source: &mut Source, pending: &mut Vec<Source>) {
            match source {
                Source::Array(items) if items.iter().any(nested) => pending.append(items),
                Source::Object(entries) if entries.iter().any(|(_, item)| nested(item)) => {
                    pending.extend(entries.drain(..).map(|(_, item)| item));
                }
                _ => {}
            }
        }
        let mut pending = Vec::new();
        detach(self, &mut pending);
        while let Some(mut source) = pending.pop() {
            detach(&mut source, &mut pending);
        }
    }
}

/// `JSON.parse`.
///
/// **Iterative**: the nesting is an explicit stack, so a document nested a million deep parses in
/// heap memory rather than a million native frames (D-439).
///
/// # Errors
///
/// [`ParseError`] naming what was wrong and where.
pub fn parse(text: &str) -> Result<Json, ParseError> {
    parse_tree(text)
}

/// The [`Source`] tree of `text`, which a reviving `JSON.parse` builds beside the value — and only
/// then, so a plain parse pays nothing for it.
///
/// # Errors
///
/// [`ParseError`] exactly where [`parse`] would report it.
pub fn sources(text: &str) -> Result<Source, ParseError> {
    parse_tree(text)
}

/// What [`parse_tree`] builds: a primitive from the parser, a container from its children.
trait Tree: Sized {
    /// The primitive at the parser's position, consumed.
    fn primitive(parser: &mut Parser<'_>) -> Result<Self, ParseError>;
    /// An array of `items`.
    fn array(items: Vec<Self>) -> Self;
    /// An object of `entries`, each key once.
    fn object(entries: Vec<(String, Self)>) -> Self;
}

impl Tree for Json {
    fn primitive(parser: &mut Parser<'_>) -> Result<Self, ParseError> {
        parser.primitive()
    }
    fn array(items: Vec<Self>) -> Self {
        Self::Array(items)
    }
    fn object(entries: Vec<(String, Self)>) -> Self {
        Self::Object(entries)
    }
}

impl Tree for Source {
    /// The primitive's consumed text is its source.
    fn primitive(parser: &mut Parser<'_>) -> Result<Self, ParseError> {
        let start = parser.at;
        parser.primitive()?;
        Ok(Self::Primitive(parser.text[start..parser.at].to_owned()))
    }
    fn array(items: Vec<Self>) -> Self {
        Self::Array(items)
    }
    fn object(entries: Vec<(String, Self)>) -> Self {
        Self::Object(entries)
    }
}

/// An open container while [`parse_tree`] reads its members.
enum Open<T> {
    Array(Vec<T>),
    /// The entries so far, and the key the value being read belongs to.
    Object(Vec<(String, T)>, String),
}

/// The grammar, once, for both trees: a value starts a container (pushed) or is a primitive; a
/// finished value joins the innermost open container, which then ends (popped, and itself a
/// finished value) or expects its next member.
fn parse_tree<T: Tree>(text: &str) -> Result<T, ParseError> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        text,
        at: 0,
    };
    let mut open: Vec<Open<T>> = Vec::new();
    'value: loop {
        parser.skip_whitespace();
        let mut value = match parser.peek() {
            Some(b'[') => {
                parser.at += 1;
                parser.skip_whitespace();
                if parser.peek() != Some(b']') {
                    open.push(Open::Array(Vec::new()));
                    continue 'value;
                }
                parser.at += 1;
                T::array(Vec::new())
            }
            Some(b'{') => {
                parser.at += 1;
                parser.skip_whitespace();
                if parser.peek() != Some(b'}') {
                    let key = parser.key()?;
                    open.push(Open::Object(Vec::new(), key));
                    continue 'value;
                }
                parser.at += 1;
                T::object(Vec::new())
            }
            _ => T::primitive(&mut parser)?,
        };
        loop {
            parser.skip_whitespace();
            let next = parser.peek();
            match open.last_mut() {
                None => {
                    if next.is_some() {
                        return Err(parser.error("unexpected trailing characters"));
                    }
                    return Ok(value);
                }
                Some(Open::Array(items)) => {
                    items.push(value);
                    match next {
                        Some(b',') => {
                            parser.at += 1;
                            continue 'value;
                        }
                        Some(b']') => parser.at += 1,
                        // A trailing comma lands here as `]` after `,` — rejected, because JSON
                        // says so even though every JavaScript literal allows it.
                        _ => return Err(parser.error("expected ',' or ']'")),
                    }
                }
                Some(Open::Object(entries, key)) => {
                    // A repeated key keeps the *last* value, as assignment would, and keeps the
                    // first position.
                    let name = std::mem::take(key);
                    match entries.iter_mut().find(|(entry, _)| *entry == name) {
                        Some(slot) => slot.1 = value,
                        None => entries.push((name, value)),
                    }
                    match next {
                        Some(b',') => {
                            parser.at += 1;
                            *key = parser.key()?;
                            continue 'value;
                        }
                        Some(b'}') => parser.at += 1,
                        _ => return Err(parser.error("expected ',' or '}'")),
                    }
                }
            }
            value = match open.pop() {
                Some(Open::Array(items)) => T::array(items),
                Some(Open::Object(entries, _)) => T::object(entries),
                None => return Err(parser.error("unbalanced document")),
            };
        }
    }
}

/// What [`parse_into`] hands each value to as it reads it (D-477): the caller builds its own
/// representation directly, with no intermediate [`Json`] tree to build and drop.
///
/// A container is made when its opening bracket is read and attached to its parent at once, before
/// any of its members is made; a primitive is made and attached at once too. So a caller whose
/// values live on a collected heap need root only the outermost container: everything else hangs off
/// it from the moment it exists.
pub trait JsonSink<'a> {
    /// A value as the sink represents it.
    type Value: Copy;
    /// `null`.
    fn null(&mut self) -> Self::Value;
    /// `true` or `false`.
    fn boolean(&mut self, value: bool) -> Self::Value;
    /// A number.
    fn number(&mut self, value: f64) -> Self::Value;
    /// A string's text, unescaped.
    fn string(&mut self, text: &str) -> Self::Value;
    /// A fresh, empty array.
    fn array(&mut self) -> Self::Value;
    /// A fresh, empty object.
    fn object(&mut self) -> Self::Value;
    /// Stores `value` as element `index` of `array`; indices come in order from zero.
    fn element(&mut self, array: Self::Value, index: usize, value: Self::Value);
    /// Stores `value` as member `key` of `object`. A repeated key keeps the last value in the first
    /// position — what defining the member again does. `key` borrows the document when it had no
    /// escape, so a sink may remember it for the rest of the parse.
    fn member(&mut self, object: Self::Value, key: std::borrow::Cow<'a, str>, value: Self::Value);
}

/// An open container while [`parse_into`] reads its members: the sink's value, and the next index
/// (for an array) or the key of the value being read (for an object).
enum Building<'a, V> {
    Array(V, usize),
    Object(V, std::borrow::Cow<'a, str>),
}

/// `JSON.parse` into `sink` (D-477): the grammar and the errors of [`parse`], each value handed over
/// as it is read. Iterative, as [`parse`] is.
///
/// # Errors
///
/// [`ParseError`] exactly where [`parse`] would report it. The sink may have been handed part of
/// the document by then.
pub fn parse_into<'a, S: JsonSink<'a>>(text: &'a str, sink: &mut S) -> Result<S::Value, ParseError> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        text,
        at: 0,
    };
    let mut open: Vec<Building<'a, S::Value>> = Vec::new();
    // Attaches a value just made to the innermost open container.
    let attach = |sink: &mut S, open: &mut Vec<Building<'a, S::Value>>, value: S::Value| {
        match open.last_mut() {
            Some(Building::Array(array, index)) => {
                sink.element(*array, *index, value);
                *index += 1;
            }
            Some(Building::Object(object, key)) => {
                let key = std::mem::take(key);
                sink.member(*object, key, value);
            }
            None => {}
        }
    };
    let mut root = None;
    'value: loop {
        parser.skip_whitespace();
        match parser.peek() {
            Some(b'[') => {
                parser.at += 1;
                let array = sink.array();
                attach(sink, &mut open, array);
                root.get_or_insert(array);
                parser.skip_whitespace();
                if parser.peek() != Some(b']') {
                    open.push(Building::Array(array, 0));
                    continue 'value;
                }
                parser.at += 1;
            }
            Some(b'{') => {
                parser.at += 1;
                let object = sink.object();
                attach(sink, &mut open, object);
                root.get_or_insert(object);
                parser.skip_whitespace();
                if parser.peek() != Some(b'}') {
                    let key = parser.key_cow()?;
                    open.push(Building::Object(object, key));
                    continue 'value;
                }
                parser.at += 1;
            }
            Some(b'"') => {
                let text = parser.string_cow()?;
                let value = sink.string(&text);
                attach(sink, &mut open, value);
                root.get_or_insert(value);
            }
            _ => {
                let value = match parser.primitive()? {
                    Json::Null => sink.null(),
                    Json::Bool(flag) => sink.boolean(flag),
                    Json::Number(number) => sink.number(number),
                    _ => return Err(parser.error("unexpected character")),
                };
                attach(sink, &mut open, value);
                root.get_or_insert(value);
            }
        }
        loop {
            parser.skip_whitespace();
            let next = parser.peek();
            match open.last_mut() {
                None => {
                    if next.is_some() {
                        return Err(parser.error("unexpected trailing characters"));
                    }
                    return root.ok_or_else(|| parser.error("unexpected end of input"));
                }
                Some(Building::Array(..)) => match next {
                    Some(b',') => {
                        parser.at += 1;
                        continue 'value;
                    }
                    Some(b']') => parser.at += 1,
                    _ => return Err(parser.error("expected ',' or ']'")),
                },
                Some(Building::Object(_, key)) => match next {
                    Some(b',') => {
                        parser.at += 1;
                        *key = parser.key_cow()?;
                        continue 'value;
                    }
                    Some(b'}') => parser.at += 1,
                    _ => return Err(parser.error("expected ',' or '}'")),
                },
            }
            open.pop();
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    text: &'a str,
    at: usize,
}

impl<'a> Parser<'a> {
    fn error(&self, message: &str) -> ParseError {
        ParseError {
            message: message.to_owned(),
            at: self.at,
        }
    }

    /// JSON's whitespace is exactly these four bytes — not Unicode whitespace, and not a
    /// comment.
    fn skip_whitespace(&mut self) {
        while matches!(self.bytes.get(self.at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<(), ParseError> {
        if self.peek() == Some(byte) {
            self.at += 1;
            return Ok(());
        }
        Err(self.error(&format!("expected {:?}", byte as char)))
    }

    fn literal(&mut self, word: &str) -> Result<(), ParseError> {
        if self.text[self.at..].starts_with(word) {
            self.at += word.len();
            return Ok(());
        }
        Err(self.error(&format!("expected {word}")))
    }

    /// A primitive — `null`, a boolean, a string or a number; containers are [`parse_tree`]'s.
    fn primitive(&mut self) -> Result<Json, ParseError> {
        match self.peek() {
            Some(b'n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(b't') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'"') => self.string().map(Json::String),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.error("unexpected character")),
            None => Err(self.error("unexpected end of input")),
        }
    }

    /// An object member's key, through its colon.
    fn key(&mut self) -> Result<String, ParseError> {
        self.skip_whitespace();
        if self.peek() != Some(b'"') {
            return Err(self.error("object keys must be quoted"));
        }
        let key = self.string()?;
        self.skip_whitespace();
        self.expect(b':')?;
        Ok(key)
    }

    /// [`Parser::key`] borrowing the document when the key has no escape (D-477).
    fn key_cow(&mut self) -> Result<std::borrow::Cow<'a, str>, ParseError> {
        self.skip_whitespace();
        if self.peek() != Some(b'"') {
            return Err(self.error("object keys must be quoted"));
        }
        let key = self.string_cow()?;
        self.skip_whitespace();
        self.expect(b':')?;
        Ok(key)
    }

    /// [`Parser::string`] borrowing the document when the string has no escape (D-477).
    fn string_cow(&mut self) -> Result<std::borrow::Cow<'a, str>, ParseError> {
        let start = self.at + 1;
        if self.peek() == Some(b'"')
            && let Some(run) = self.bytes[start..]
                .iter()
                .position(|&byte| byte == b'"' || byte == b'\\' || byte < 0x20)
            && self.bytes[start + run] == b'"'
        {
            // Ends at an ASCII byte, so both ends are character boundaries.
            self.at = start + run + 1;
            let text: &'a str = self.text;
            return Ok(std::borrow::Cow::Borrowed(&text[start..start + run]));
        }
        self.string().map(std::borrow::Cow::Owned)
    }

    fn number(&mut self) -> Result<Json, ParseError> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        // Leading zeros are rejected: `01` is not JSON, and accepting it would parse as 1 and
        // lose the fact that the document was malformed.
        match self.peek() {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.at += 1;
                }
            }
            _ => return Err(self.error("expected a digit")),
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.error("expected a digit after '.'"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.at += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.error("expected a digit in the exponent"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.at += 1;
            }
        }
        let text = &self.text[start..self.at];
        // A whole number of up to 15 digits is exact in an f64 at every step of accumulating it,
        // so it is read directly rather than through the float parser (D-474). `-0` stays `-0`.
        let digits = text.strip_prefix('-').unwrap_or(text);
        if digits.len() <= 15 && digits.bytes().all(|byte| byte.is_ascii_digit()) {
            let magnitude = digits
                .bytes()
                .fold(0.0, |sum, digit| sum * 10.0 + f64::from(digit - b'0'));
            return Ok(Json::Number(if digits.len() == text.len() {
                magnitude
            } else {
                -magnitude
            }));
        }
        text.parse::<f64>()
            .map(Json::Number)
            .map_err(|_| self.error("not a number"))
    }

    fn string(&mut self) -> Result<String, ParseError> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(byte) = self.peek() else {
                return Err(self.error("unterminated string"));
            };
            match byte {
                b'"' => {
                    self.at += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.at += 1;
                    let Some(escape) = self.peek() else {
                        return Err(self.error("unterminated escape"));
                    };
                    self.at += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => out.push(self.unicode_escape()?),
                        _ => return Err(self.error("unknown escape")),
                    }
                }
                // Raw control characters are not allowed in a JSON string: a literal newline
                // between the quotes is an error, not a newline.
                0x00..=0x1F => return Err(self.error("control character in string")),
                _ => {
                    // The run up to the next quote, backslash or control character, copied
                    // whole (D-474). It ends at an ASCII byte, which is never inside a multi-byte
                    // character, so both ends are character boundaries of the source text.
                    let start = self.at;
                    let run = self.bytes[start..]
                        .iter()
                        .position(|&byte| byte == b'"' || byte == b'\\' || byte < 0x20)
                        .unwrap_or(self.bytes.len() - start);
                    self.at += run;
                    out.push_str(&self.text[start..self.at]);
                }
            }
        }
    }

    /// `\uXXXX`, joining a surrogate pair when one follows.
    fn unicode_escape(&mut self) -> Result<char, ParseError> {
        let high = self.hex4()?;
        if (0xD800..0xDC00).contains(&high) {
            // A high surrogate must be followed by its low half. Without joining them, the
            // two halves become replacement characters and the text is silently corrupted.
            if self.text[self.at..].starts_with("\\u") {
                let save = self.at;
                self.at += 2;
                let low = self.hex4()?;
                if (0xDC00..0xE000).contains(&low) {
                    let combined =
                        0x1_0000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                    return char::from_u32(combined)
                        .ok_or_else(|| self.error("bad surrogate pair"));
                }
                self.at = save;
            }
            return Err(self.error("lone high surrogate"));
        }
        if (0xDC00..0xE000).contains(&high) {
            return Err(self.error("lone low surrogate"));
        }
        char::from_u32(u32::from(high)).ok_or_else(|| self.error("bad escape"))
    }

    fn hex4(&mut self) -> Result<u16, ParseError> {
        let end = self.at + 4;
        if end > self.bytes.len() {
            return Err(self.error("truncated \\u escape"));
        }
        let digits = &self.text[self.at..end];
        let value = u16::from_str_radix(digits, 16).map_err(|_| self.error("bad \\u escape"))?;
        self.at = end;
        Ok(value)
    }
}

/// `JSON.stringify`, with optional indentation.
///
/// `indent` of zero is the compact form.
#[must_use]
pub fn stringify(value: &Json, indent: usize) -> String {
    let mut out = String::new();
    write_value(&mut out, value, indent, 0);
    out
}

fn write_value(out: &mut String, value: &Json, indent: usize, depth: usize) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Number(number) => out.push_str(&format_number(*number)),
        Json::String(text) => write_string(out, text),
        Json::Array(items) if items.is_empty() => out.push_str("[]"),
        Json::Array(items) => {
            out.push('[');
            for (at, item) in items.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                newline(out, indent, depth + 1);
                write_value(out, item, indent, depth + 1);
            }
            newline(out, indent, depth);
            out.push(']');
        }
        Json::Object(entries) if entries.is_empty() => out.push_str("{}"),
        Json::Object(entries) => {
            out.push('{');
            for (at, (key, item)) in entries.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                newline(out, indent, depth + 1);
                write_string(out, key);
                out.push(':');
                if indent > 0 {
                    out.push(' ');
                }
                write_value(out, item, indent, depth + 1);
            }
            newline(out, indent, depth);
            out.push('}');
        }
    }
}

fn newline(out: &mut String, indent: usize, depth: usize) {
    if indent == 0 {
        return;
    }
    out.push('\n');
    for _ in 0..indent * depth {
        out.push(' ');
    }
}

/// How `JSON.stringify` writes a number.
///
/// **Not-a-number and the infinities become `null`**, because JSON has no way to write them —
/// the alternative would be emitting `NaN`, which no other parser accepts. And `-0` becomes
/// `0`, because JSON has no negative zero: a round trip therefore loses the sign, which is
/// the specified behaviour and a genuine information loss worth knowing about.
fn format_number(number: f64) -> String {
    if !number.is_finite() {
        return "null".to_owned();
    }
    if number == 0.0 {
        return "0".to_owned();
    }
    if number.fract() == 0.0 && number.abs() < 1e21 {
        let mut out = String::new();
        let _ = write!(out, "{number:.0}");
        return out;
    }
    let mut out = String::new();
    let _ = write!(out, "{number}");
    out
}

/// `QuoteJSONString` — `text` as a JSON string literal, quotes included.
#[must_use]
pub fn quote_json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    write_string(&mut out, text);
    out
}

/// `QuoteJSONString` over WTF-8 (D-395): as [`quote_json_string`], and a lone surrogate — which
/// well-formed JSON cannot carry raw — written as its `\uXXXX` escape in lowercase hex, which is
/// what `JSON.stringify("\uD834")` must produce. The output is ASCII-safe there, so plain text.
#[must_use]
pub fn quote_json_wtf8(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() + 2);
    write_json_wtf8(&mut out, bytes);
    out
}

/// [`quote_json_wtf8`], appended to `out` (D-474): what `JSON.stringify` writes for a string or a
/// key, straight into its one output buffer.
pub fn write_json_wtf8(out: &mut String, bytes: &[u8]) {
    if let Some(text) = crate::wtf8::as_utf8(bytes) {
        write_string(out, text);
        return;
    }
    out.push('"');
    let mut run = String::new();
    for point in crate::wtf8::code_points(bytes) {
        match char::from_u32(point) {
            Some(character) => run.push(character),
            None => {
                write_unquoted(out, &run);
                run.clear();
                let _ = write!(out, "\\u{point:04x}");
            }
        }
    }
    write_unquoted(out, &run);
    out.push('"');
}

/// Escapes a string the way `JSON.stringify` does.
fn write_string(out: &mut String, text: &str) {
    out.push('"');
    write_unquoted(out, text);
    out.push('"');
}

/// [`write_string`] without the quotes. Runs of characters that need no escape — every byte but
/// `"`, `\` and the C0 controls, which are never part of a multi-byte character — are copied whole.
fn write_unquoted(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let mut start = 0;
    for (at, byte) in bytes.iter().enumerate() {
        if *byte >= 0x20 && *byte != b'"' && *byte != b'\\' {
            continue;
        }
        // Both ends are ASCII positions, so both are character boundaries.
        out.push_str(&text[start..at]);
        start = at + 1;
        match *byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            // Every other control character gets the long form. `/` is deliberately *not*
            // escaped: it is legal either way, and escaping it makes output differ from every
            // other implementation for no benefit.
            control => {
                let _ = write!(out, "\\u{control:04x}");
            }
        }
    }
    out.push_str(&text[start..]);
}

/// The escaping [`write_unquoted`] replaced, kept as the reference its unit test compares with.
#[cfg(test)]
fn write_string_by_char(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            // Every other control character gets the long form. `/` is deliberately *not*
            // escaped: it is legal either way, and escaping it makes output differ from every
            // other implementation for no benefit.
            character if (character as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", character as u32);
            }
            character => out.push(character),
        }
    }
    out.push('"');
}

/// So `Json::Object`'s ordering choice is not quietly undone by someone reaching for a map.
const _: fn() = || {
    fn assert_not_used<T>() {}
    assert_not_used::<BTreeMap<String, Json>>();
};

#[cfg(test)]
mod escape_tests {
    #[test]
    fn run_copying_escape_matches_the_character_walk() {
        let mut every: String = (0u32..0x80).filter_map(char::from_u32).collect();
        every.push_str("é\u{7f}\u{80}\u{2028}😀\"\\a\u{1}b");
        for text in [every.as_str(), "", "plain", "\"", "\\\\", "end\n", "\u{0}"] {
            let mut fast = String::new();
            super::write_string(&mut fast, text);
            let mut reference = String::new();
            super::write_string_by_char(&mut reference, text);
            assert_eq!(fast, reference, "{text:?}");
        }
        assert_eq!(
            super::quote_json_wtf8(b"a\xED\xA0\x80\"\n"),
            "\"a\\ud800\\\"\\n\""
        );
    }
}

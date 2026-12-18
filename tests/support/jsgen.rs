//! A seeded generator of random JavaScript programs for the differential suite (§M14, D-457).
//!
//! Every program it writes is meant to be **valid, terminating and deterministic** — the same
//! output from any conforming engine — so a disagreement between engines is a bug in one of
//! them rather than noise. That rules a good deal out, on purpose:
//!
//! - **No clock, no randomness, no host**: `Date`, `Math.random`, `process`, timers, and
//!   `queueMicrotask`, which is HTML's rather than ECMAScript's (a promise job does the same).
//! - **No implementation-approximated maths.** `Math.sin`, `exp`, `log`, `hypot`, `cbrt` and
//!   non-integer `**` are allowed to differ in the last place between engines (§21.3.2), so only
//!   the exactly-rounded operations appear: `+ - * / %`, `sqrt`, `fround`, rounding, bit
//!   operations, and `**` of small integers, whose results are exact.
//! - **No implementation-defined text.** Engine error *messages*, `Error.prototype.stack`,
//!   `Function.prototype.toString`, `localeCompare`/`toLocale*`, and `Number#toString(radix)`
//!   of a non-integer. A caught engine error prints its `name`, never its `message`.
//! - **No inconsistent comparators.** A numeric `sort` comparator only sees finite numbers;
//!   the default comparator (string order) is always consistent.
//! - **Bounded everything.** Loops count to a literal bound and never write their counter in
//!   the body; recursion takes a literal argument that shrinks.
//! - **Output through `print(value)` of primitives only**, the contract every leg implements
//!   (see `tests/differential/README.md`). Structured values print through `JSON.stringify` or
//!   `join`, which are spec-ordered.
//!
//! The source of randomness is SplitMix64, written out here rather than taken from a crate, so
//! the program for a seed is a property of this file alone and survives any dependency update.
//! A seed reproduces its program exactly; the program carries its seed in its first line.

/// SplitMix64: tiny, fast, and fully determined by its 64-bit state.
pub struct Rng(u64);

impl Rng {
    /// A generator for `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..bound`. `bound` must be positive.
    pub fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }

    /// A number in `low..=high`.
    pub fn range(&mut self, low: i64, high: i64) -> i64 {
        low + (self.next_u64() % (high - low + 1) as u64) as i64
    }

    /// True with probability `percent`/100.
    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    /// One element of `items`.
    pub fn pick<'a, T: ?Sized>(&mut self, items: &[&'a T]) -> &'a T {
        items[self.below(items.len())]
    }
}

/// The program for `seed`: a header naming the seed, then a handful of independent snippets.
pub fn generate(seed: u64) -> String {
    let mut generator = Generator {
        rng: Rng::new(seed),
        names: 0,
        out: String::new(),
    };
    generator.program(seed);
    generator.out
}

/// The kinds of value a generated variable can hold, so an expression only ever reads a
/// variable it can use without a `TypeError`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty {
    Num,
    Str,
    NumArray,
}

struct Generator {
    rng: Rng,
    names: usize,
    out: String,
}

/// Numbers that sit on the edges the formatting, rounding and integer-conversion code has to
/// get right.
const EDGE_NUMBERS: &[&str] = &[
    "0",
    "-0",
    "1",
    "-1",
    "2",
    "3",
    "7",
    "10",
    "0.5",
    "-2.5",
    "0.1",
    "0.2",
    "1.5",
    "255",
    "256",
    "1e21",
    "1e-7",
    "123.456",
    "2147483647",
    "-2147483648",
    "4294967295",
    "4294967296",
    "9007199254740992",
    "Number.MAX_SAFE_INTEGER",
    "Number.MIN_VALUE",
    "Number.MAX_VALUE",
    "Number.EPSILON",
    "NaN",
    "Infinity",
    "-Infinity",
    "0.3333333333333333",
    "1e300",
    "5e-324",
    "0x7f",
    "0o17",
    "0b1011",
    "1_000_000",
];

const STRINGS: &[&str] = &[
    "\"\"",
    "\"a\"",
    "\"abc\"",
    "\"Hello, World\"",
    "\"  pad me  \"",
    "\"x-y-z\"",
    "\"42\"",
    "\"3.14\"",
    "\"  -7 \"",
    "\"0x1f\"",
    "\"1e3\"",
    "\"\u{fc}ber\"",
    "\"\u{65e5}\u{672c}\u{8a9e}\"",
    "\"caf\\u00e9\"",
    "\"tab\\there\"",
    "\"quote\\\"d\"",
    "\"a,b,,c\"",
    "\"MiXeD CaSe\"",
];

const KEYS: &[&str] = &["a", "b", "z", "10", "2", "x y", "_k", "$", "length2", "0"];

impl Generator {
    fn fresh(&mut self, prefix: &str) -> String {
        self.names += 1;
        format!("{prefix}{}", self.names)
    }

    fn line(&mut self, indent: usize, text: &str) {
        for _ in 0..indent {
            self.out.push_str("  ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn program(&mut self, seed: u64) {
        self.out.push_str(&format!(
            "// crisol-jsgen seed {seed}\n\
             // Reproduce: CRISOL_DIFFERENTIAL=1 CRISOL_DIFF_SEEDS={seed} cargo test -p crisol --test differential -- --nocapture\n"
        ));
        if self.rng.chance(25) {
            self.out.push_str("\"use strict\";\n");
        }
        let snippets = self.rng.range(4, 9);
        for _ in 0..snippets {
            let kind = self.rng.below(SNIPPETS);
            self.snippet(kind);
        }
        // Sometimes the program ends by throwing, which is the uncaught path every leg has to
        // report the same way.
        if self.rng.chance(8) {
            let thrown = self.rng.pick(&[
                "throw new RangeError(\"the end\");",
                "throw new TypeError(\"done\");",
                "throw \"a string\";",
                "throw 42;",
                "null.property;",
                "undefinedName + 1;",
                "(void 0)();",
                "class Final extends Error {} throw new Final(\"x\");",
            ]);
            self.line(0, thrown);
        }
    }

    fn snippet(&mut self, kind: usize) {
        match kind {
            0 => self.arithmetic(),
            1 => self.strings(),
            2 => self.number_formatting(),
            3 => self.arrays(),
            4 => self.objects(),
            5 => self.closures(),
            6 => self.classes(),
            7 => self.control_flow(),
            8 => self.exceptions(),
            9 => self.recursion(),
            10 => self.collections(),
            11 => self.generators(),
            12 => self.destructuring(),
            13 => self.promises(),
            14 => self.bigints(),
            15 => self.properties(),
            _ => self.bitwise(),
        }
    }

    // ----- expressions ---------------------------------------------------------------------

    fn var_of(&mut self, env: &[(String, Ty)], ty: Ty) -> Option<String> {
        let matching: Vec<&String> = env
            .iter()
            .filter(|(_, t)| *t == ty)
            .map(|(n, _)| n)
            .collect();
        if matching.is_empty() {
            None
        } else {
            Some(matching[self.rng.below(matching.len())].clone())
        }
    }

    fn num_literal(&mut self) -> String {
        if self.rng.chance(40) {
            self.rng.range(0, 100).to_string()
        } else {
            let literal = self.rng.pick(EDGE_NUMBERS);
            if literal.starts_with('-') {
                format!("({literal})")
            } else {
                literal.to_owned()
            }
        }
    }

    fn small_int(&mut self) -> i64 {
        self.rng.range(0, 6)
    }

    fn num_expr(&mut self, depth: usize, env: &[(String, Ty)]) -> String {
        if depth == 0 {
            if self.rng.chance(50)
                && let Some(name) = self.var_of(env, Ty::Num)
            {
                return name;
            }
            return self.num_literal();
        }
        match self.rng.below(16) {
            0..=3 => {
                let op = self.rng.pick(&["+", "-", "*", "/", "%"]);
                let left = self.num_expr(depth - 1, env);
                let right = self.num_expr(depth - 1, env);
                format!("({left} {op} {right})")
            }
            4 => {
                let op = self.rng.pick(&["|", "&", "^", "<<", ">>", ">>>"]);
                let left = self.num_expr(depth - 1, env);
                let right = self.num_expr(depth - 1, env);
                format!("({left} {op} {right})")
            }
            5 => {
                let op = self.rng.pick(&["-", "+", "~"]);
                let operand = self.num_expr(depth - 1, env);
                format!("({op}{operand})")
            }
            6 => {
                let function = self.rng.pick(&[
                    "Math.abs",
                    "Math.floor",
                    "Math.ceil",
                    "Math.round",
                    "Math.trunc",
                    "Math.sign",
                    "Math.sqrt",
                    "Math.fround",
                    "Math.clz32",
                ]);
                let argument = self.num_expr(depth - 1, env);
                format!("{function}({argument})")
            }
            7 => {
                let function = self.rng.pick(&["Math.max", "Math.min", "Math.imul"]);
                let left = self.num_expr(depth - 1, env);
                let right = self.num_expr(depth - 1, env);
                format!("{function}({left}, {right})")
            }
            8 => {
                // Exact: a small integer to a small integer power.
                let base = self.rng.range(-5, 5);
                let exponent = self.rng.range(0, 10);
                format!("(({base}) ** {exponent})")
            }
            9 => {
                let condition = self.bool_expr(depth - 1, env);
                let yes = self.num_expr(depth - 1, env);
                let no = self.num_expr(depth - 1, env);
                format!("({condition} ? {yes} : {no})")
            }
            10 => {
                let text = self.str_expr(depth - 1, env);
                let conversion = self.rng.pick(&["Number", "parseFloat", "+"]);
                if conversion == "+" {
                    format!("(+{text})")
                } else {
                    format!("{conversion}({text})")
                }
            }
            11 => {
                let text = self.str_expr(depth - 1, env);
                let radix = self.rng.pick(&["10", "16", "2", "36", "8"]);
                format!("parseInt({text}, {radix})")
            }
            12 => {
                let text = self.str_expr(depth - 1, env);
                let which = self.rng.below(3);
                match which {
                    0 => format!("{text}.length"),
                    1 => {
                        let index = self.small_int();
                        format!("{text}.charCodeAt({index})")
                    }
                    _ => {
                        let needle = self.str_expr(0, env);
                        format!("{text}.indexOf({needle})")
                    }
                }
            }
            13 => {
                if let Some(array) = self.var_of(env, Ty::NumArray) {
                    match self.rng.below(3) {
                        0 => format!("{array}.length"),
                        1 => format!("{array}.reduce((s, x) => s + x, 0)"),
                        _ => {
                            let probe = self.num_expr(0, env);
                            format!("{array}.indexOf({probe})")
                        }
                    }
                } else {
                    self.num_literal()
                }
            }
            _ => self.num_expr(0, env),
        }
    }

    fn str_literal(&mut self) -> String {
        self.rng.pick(STRINGS).to_owned()
    }

    fn str_expr(&mut self, depth: usize, env: &[(String, Ty)]) -> String {
        if depth == 0 {
            if self.rng.chance(50)
                && let Some(name) = self.var_of(env, Ty::Str)
            {
                return name;
            }
            return self.str_literal();
        }
        match self.rng.below(14) {
            0 => {
                let number = self.num_expr(depth - 1, env);
                format!("String({number})")
            }
            1 => {
                let left = self.str_expr(depth - 1, env);
                let right = self.str_expr(depth - 1, env);
                format!("({left} + {right})")
            }
            2 => {
                let left = self.str_expr(depth - 1, env);
                let number = self.num_expr(depth - 1, env);
                format!("`<${{{left}}}|${{{number}}}>`")
            }
            3 => {
                let text = self.str_expr(depth - 1, env);
                let start = self.rng.range(-4, 4);
                let end = self.rng.range(-2, 8);
                let method = self.rng.pick(&["slice", "substring"]);
                format!("{text}.{method}({start}, {end})")
            }
            4 => {
                let text = self.str_expr(depth - 1, env);
                let method =
                    self.rng
                        .pick(&["toUpperCase", "toLowerCase", "trim", "trimStart", "trimEnd"]);
                format!("{text}.{method}()")
            }
            5 => {
                let text = self.str_expr(depth - 1, env);
                let width = self.rng.range(0, 12);
                let fill = self.rng.pick(&["\"*\"", "\"ab\"", "\"\"", "\" \""]);
                let method = self.rng.pick(&["padStart", "padEnd"]);
                format!("{text}.{method}({width}, {fill})")
            }
            6 => {
                let text = self.str_expr(depth - 1, env);
                let count = self.rng.range(0, 3);
                format!("{text}.repeat({count})")
            }
            7 => {
                let text = self.str_expr(depth - 1, env);
                let from = self.rng.pick(&["\"a\"", "\"-\"", "\"l\"", "\",\"", "\"\""]);
                let to = self
                    .rng
                    .pick(&["\"A\"", "\"+\"", "\"$&$&\"", "\"\"", "\"$$\""]);
                format!("{text}.replace({from}, {to})")
            }
            8 => {
                let text = self.str_expr(depth - 1, env);
                let separator = self.rng.pick(&["\",\"", "\"\"", "\"-\"", "\" \""]);
                format!("{text}.split({separator}).join(\"|\")")
            }
            9 => {
                let number = self.num_expr(depth - 1, env);
                let digits = self.rng.range(0, 5);
                format!("({number}).toFixed({digits})")
            }
            10 => {
                let value = self.num_expr(depth - 1, env);
                format!("(typeof {value})")
            }
            11 => {
                let text = self.str_expr(depth - 1, env);
                let index = self.small_int();
                format!("{text}.charAt({index})")
            }
            12 => {
                if let Some(array) = self.var_of(env, Ty::NumArray) {
                    let separator = self.rng.pick(&["\",\"", "\"\"", "\" / \""]);
                    format!("{array}.join({separator})")
                } else {
                    self.str_literal()
                }
            }
            _ => self.str_expr(0, env),
        }
    }

    fn bool_expr(&mut self, depth: usize, env: &[(String, Ty)]) -> String {
        if depth == 0 {
            return self.rng.pick(&["true", "false"]).to_owned();
        }
        match self.rng.below(8) {
            0..=2 => {
                let op = self
                    .rng
                    .pick(&["<", "<=", ">", ">=", "===", "!==", "==", "!="]);
                let left = self.num_expr(depth - 1, env);
                let right = self.num_expr(depth - 1, env);
                format!("({left} {op} {right})")
            }
            3 => {
                let op = self.rng.pick(&["<", "===", "!==", ">="]);
                let left = self.str_expr(depth - 1, env);
                let right = self.str_expr(depth - 1, env);
                format!("({left} {op} {right})")
            }
            4 => {
                let operand = self.bool_expr(depth - 1, env);
                format!("!{operand}")
            }
            5 => {
                let op = self.rng.pick(&["&&", "||"]);
                let left = self.bool_expr(depth - 1, env);
                let right = self.bool_expr(depth - 1, env);
                format!("({left} {op} {right})")
            }
            6 => {
                let function = self.rng.pick(&[
                    "Number.isInteger",
                    "Number.isFinite",
                    "isNaN",
                    "Number.isSafeInteger",
                ]);
                let argument = self.num_expr(depth - 1, env);
                format!("{function}({argument})")
            }
            _ => {
                let left = self.num_expr(depth - 1, env);
                let right = self.num_expr(depth - 1, env);
                format!("Object.is({left}, {right})")
            }
        }
    }

    fn num_array_literal(&mut self, env: &[(String, Ty)]) -> String {
        let length = self.rng.range(0, 6);
        let items: Vec<String> = (0..length).map(|_| self.num_expr(1, env)).collect();
        format!("[{}]", items.join(", "))
    }

    /// A literal array of small finite integers, safe for a numeric comparator.
    fn int_array_literal(&mut self) -> String {
        let length = self.rng.range(0, 8);
        let items: Vec<String> = (0..length)
            .map(|_| self.rng.range(-20, 20).to_string())
            .collect();
        format!("[{}]", items.join(", "))
    }

    // ----- snippets ------------------------------------------------------------------------

    fn arithmetic(&mut self) {
        let a = self.fresh("n");
        let b = self.fresh("n");
        self.line(0, "{");
        let first = self.num_expr(2, &[]);
        self.line(1, &format!("let {a} = {first};"));
        let env = vec![(a.clone(), Ty::Num)];
        let second = self.num_expr(2, &env);
        self.line(1, &format!("let {b} = {second};"));
        let env = vec![(a.clone(), Ty::Num), (b.clone(), Ty::Num)];
        for _ in 0..self.rng.range(2, 5) {
            let expression = self.num_expr(3, &env);
            self.line(1, &format!("print({expression});"));
        }
        let op = self.rng.pick(&["+=", "-=", "*=", "%=", "|=", "**="]);
        let operand = if op == "**=" {
            self.rng.range(0, 3).to_string()
        } else {
            self.num_expr(1, &env)
        };
        if op == "**=" {
            self.line(1, &format!("{a} = {a} % 1000;"));
        }
        self.line(1, &format!("{a} {op} {operand};"));
        self.line(
            1,
            &format!("print({a}); print(Object.is({a}, -0)); print({b}++ + ++{b});"),
        );
        self.line(0, "}");
    }

    fn bitwise(&mut self) {
        let x = self.fresh("b");
        self.line(0, "{");
        let value = self.num_literal();
        self.line(1, &format!("const {x} = {value};"));
        self.line(
            1,
            &format!(
                "print({x} | 0); print({x} >>> 0); print(~~{x}); print({x} << 3); print({x} >> 1); print(-{x} >>> 28);"
            ),
        );
        let shift = self.rng.range(0, 40);
        self.line(
            1,
            &format!("print(({x} & 0xff) ^ {shift}); print(Math.imul({x}, {shift}));"),
        );
        self.line(0, "}");
    }

    fn strings(&mut self) {
        let s = self.fresh("s");
        let t = self.fresh("s");
        self.line(0, "{");
        let first = self.str_expr(2, &[]);
        self.line(1, &format!("const {s} = {first};"));
        let env = vec![(s.clone(), Ty::Str)];
        let second = self.str_expr(2, &env);
        self.line(1, &format!("let {t} = {second};"));
        let env = vec![(s.clone(), Ty::Str), (t.clone(), Ty::Str)];
        for _ in 0..self.rng.range(2, 4) {
            let expression = self.str_expr(3, &env);
            self.line(1, &format!("print({expression});"));
        }
        let needle = self.str_literal();
        self.line(
            1,
            &format!(
                "print({s}.includes({needle})); print({t}.startsWith({needle})); print({s}.endsWith({needle})); print({s}.lastIndexOf({needle}));"
            ),
        );
        self.line(
            1,
            &format!("print([...{s}].length); print(JSON.stringify({t})); print({s} < {t});"),
        );
        self.line(
            1,
            &format!("for (const ch of {t}.slice(0, 4)) print(ch.codePointAt(0));"),
        );
        self.line(0, "}");
    }

    fn number_formatting(&mut self) {
        self.line(0, "{");
        for _ in 0..self.rng.range(2, 5) {
            let number = self.num_expr(1, &[]);
            match self.rng.below(6) {
                0 => {
                    let digits = self.rng.range(0, 8);
                    self.line(1, &format!("print(({number}).toFixed({digits}));"));
                }
                1 => {
                    let precision = self.rng.range(1, 10);
                    self.line(1, &format!("print(({number}).toPrecision({precision}));"));
                }
                2 => {
                    let digits = self.rng.range(0, 8);
                    self.line(1, &format!("print(({number}).toExponential({digits}));"));
                }
                3 => {
                    // Radix conversion is exact only for integers.
                    let radix = self.rng.pick(&["2", "8", "16", "36", "3"]);
                    self.line(
                        1,
                        &format!("print(Math.trunc(({number}) % 1e9).toString({radix}));"),
                    );
                }
                4 => {
                    self.line(
                        1,
                        &format!("print(String({number})); print(JSON.stringify({number}));"),
                    );
                }
                _ => {
                    self.line(
                        1,
                        &format!(
                            "print(Number(String({number})) === {number} || isNaN({number}));"
                        ),
                    );
                }
            }
        }
        self.line(0, "}");
    }

    fn arrays(&mut self) {
        let a = self.fresh("a");
        self.line(0, "{");
        let literal = self.num_array_literal(&[]);
        self.line(1, &format!("const {a} = {literal};"));
        let env = vec![(a.clone(), Ty::NumArray)];
        let mapped = self.num_expr(2, &[("x".to_owned(), Ty::Num)]);
        let kept = self.bool_expr(2, &[("x".to_owned(), Ty::Num)]);
        self.line(
            1,
            &format!("print({a}.map((x, i) => {mapped} + i).filter(x => {kept}).join(\",\"));"),
        );
        let ints = self.int_array_literal();
        let order = self.rng.pick(&["a - b", "b - a"]);
        self.line(
            1,
            &format!("const sorted = {ints}.sort((a, b) => {order}); print(sorted.join());"),
        );
        self.line(
            1,
            &format!("print({ints}.sort().join()); print(JSON.stringify({a}.slice(1, -1)));"),
        );
        let pushed = self.num_expr(1, &env);
        self.line(
            1,
            &format!(
                "const c = {a}.concat([{pushed}], [[1, 2]]); c.push(\"s\"); print(c.length + \":\" + c.join(\";\"));"
            ),
        );
        let start = self.rng.range(0, 3);
        let deleted = self.rng.range(0, 3);
        self.line(
            1,
            &format!(
                "const d = c.slice(); const removed = d.splice({start}, {deleted}, \"in\"); print(removed.join() + \"/\" + d.join()); print(d.reverse().join(\" \"));"
            ),
        );
        let length = self.rng.range(0, 6);
        let element = self.num_expr(1, &[("i".to_owned(), Ty::Num)]);
        self.line(
            1,
            &format!(
                "print(JSON.stringify(Array.from({{ length: {length} }}, (_, i) => {element})));"
            ),
        );
        self.line(
            1,
            &format!(
                "print({a}.some(x => x > 3) + \",\" + {a}.every(x => x === x) + \",\" + {a}.findIndex(x => x < 1) + \",\" + {a}.includes(NaN) + \",\" + {a}.indexOf(NaN));"
            ),
        );
        self.line(
            1,
            "const holes = [1, , 3]; print(holes.length + \":\" + (1 in holes) + \":\" + holes.join(\"-\") + \":\" + JSON.stringify(holes));",
        );
        self.line(
            1,
            &format!(
                "print(new Array(3).fill(0).map((_, i) => i * i).join()); print([[1, [2]], [3]].flat(Infinity).join()); print({a}.flatMap(x => [x, x]).length);"
            ),
        );
        self.line(0, "}");
    }

    fn objects(&mut self) {
        let o = self.fresh("o");
        self.line(0, "{");
        let count = self.rng.range(1, 5);
        let mut fields = Vec::new();
        for _ in 0..count {
            let key = self.rng.pick(KEYS);
            let value = if self.rng.chance(50) {
                self.num_expr(1, &[])
            } else {
                self.str_expr(1, &[])
            };
            fields.push(format!("\"{key}\": {value}"));
        }
        self.line(1, &format!("const {o} = {{ {} }};", fields.join(", ")));
        let key = self.rng.pick(KEYS);
        let value = self.num_literal();
        self.line(1, &format!("{o}[\"{key}\"] = {value}; {o}.added = true;"));
        let deleted = self.rng.pick(KEYS);
        self.line(1, &format!("delete {o}[\"{deleted}\"];"));
        self.line(1, &format!("print(Object.keys({o}).join(\"|\"));"));
        self.line(1, &format!("print(JSON.stringify({o}));"));
        self.line(
            1,
            &format!(
                "for (const k in {o}) print(k + \"=\" + typeof {o}[k]);\n  print(Object.entries({o}).length);"
            ),
        );
        self.line(
            1,
            &format!(
                "const copy = {{ ...{o}, extra: [1, \"two\", null] }}; print(JSON.stringify(copy, null, 1));"
            ),
        );
        self.line(
            1,
            &format!(
                "print(\"added\" in {o}); print({o}.hasOwnProperty(\"missing\")); print(Object.assign({{}}, {o}, {{ a: 9 }}).a);"
            ),
        );
        self.line(
            1,
            "print(JSON.stringify(JSON.parse('{\"p\":[1,2,{\"q\":null}],\"r\":\"s\",\"5\":0}')));",
        );
        self.line(0, "}");
    }

    fn closures(&mut self) {
        let make = self.fresh("make");
        let counter = self.fresh("counter");
        self.line(0, "{");
        self.line(
            1,
            &format!(
                "function {make}(start) {{ let n = start; return {{ inc(d) {{ n += d; return n; }}, get: () => n }}; }}"
            ),
        );
        let start = self.rng.range(-5, 10);
        self.line(1, &format!("const {counter} = {make}({start});"));
        for _ in 0..self.rng.range(1, 4) {
            let step = self.rng.range(-3, 7);
            self.line(1, &format!("{counter}.inc({step});"));
        }
        self.line(1, &format!("print({counter}.get());"));
        let bound = self.rng.range(1, 6);
        let scale = self.rng.range(1, 5);
        self.line(
            1,
            &format!(
                "const lets = []; for (let i = 0; i < {bound}; i++) lets.push(() => i * {scale}); print(lets.map(f => f()).join());"
            ),
        );
        self.line(
            1,
            &format!(
                "const vars = []; for (var j = 0; j < {bound}; j++) vars.push(function () {{ return j; }}); print(vars.map(f => f()).join());"
            ),
        );
        let added = self.rng.range(1, 9);
        self.line(
            1,
            &format!(
                "const add = a => b => c => a + b * c; print(add({added})(2)(3)); const compose = (...fs) => x => fs.reduceRight((v, f) => f(v), x); print(compose(x => x + 1, x => x * 2)({added}));"
            ),
        );
        self.line(
            1,
            "function outer() { var shadow = \"outer\"; function inner() { return typeof shadow + shadow; } { let shadow = \"block\"; } return inner(); } print(outer());",
        );
        self.line(
            1,
            "const memo = (() => { const cache = new Map(); return n => { if (!cache.has(n)) cache.set(n, n * n); return cache.get(n); }; })(); print(memo(4) + memo(4));",
        );
        self.line(0, "}");
    }

    fn classes(&mut self) {
        let base = self.fresh("Base");
        let derived = self.fresh("Derived");
        self.line(0, "{");
        let scale = self.rng.range(1, 6);
        self.line(
            1,
            &format!(
                "class {base} {{\n    #secret;\n    static count = 0;\n    tag = \"base\";\n    constructor(x) {{ this.x = x; this.#secret = x * {scale}; {base}.count++; }}\n    get doubled() {{ return this.x * 2; }}\n    set doubled(v) {{ this.x = v / 2; }}\n    reveal() {{ return this.#secret; }}\n    describe() {{ return this.tag + \"(\" + this.x + \")\"; }}\n    static create(x) {{ return new this(x); }}\n    toString() {{ return \"<\" + this.describe() + \">\"; }}\n  }}"
            ),
        );
        let extra = self.rng.range(0, 9);
        self.line(
            1,
            &format!(
                "class {derived} extends {base} {{\n    tag = \"derived\";\n    constructor(x, y) {{ super(x); this.y = y; }}\n    describe() {{ return super.describe() + \"+\" + this.y; }}\n    get doubled() {{ return super.doubled + {extra}; }}\n  }}"
            ),
        );
        let x = self.num_expr(1, &[]);
        let y = self.str_literal();
        self.line(1, &format!("const d = new {derived}({x}, {y});"));
        self.line(
            1,
            "print(d.describe()); print(String(d)); print(`${d}`); print(d.doubled); print(d.reveal());",
        );
        self.line(
            1,
            &format!(
                "print(d instanceof {base}); print(Object.getPrototypeOf(d) === {derived}.prototype); print({base}.count); print(typeof {base});"
            ),
        );
        self.line(
            1,
            &format!(
                "const made = {derived}.create(4); print(made.constructor === {derived}); print(made.y); print(Object.keys(d).join());"
            ),
        );
        self.line(
            1,
            &format!("try {{ {base}(1); }} catch (e) {{ print(e.name); }}"),
        );
        self.line(
            1,
            "const literal = { v: 1, get w() { return this.v + 1; }, m() { return this.w * 10; } }; print(literal.m());",
        );
        self.line(
            1,
            "function Legacy(v) { this.v = v; } Legacy.prototype.twice = function () { return this.v * 2; }; print(new Legacy(21).twice());",
        );
        self.line(0, "}");
    }

    fn control_flow(&mut self) {
        self.line(0, "{");
        let bound = self.rng.range(2, 9);
        let skip = self.rng.range(0, 4);
        let stop = self.rng.range(3, 12);
        self.line(1, "const seen = [];");
        self.line(
            1,
            &format!(
                "outer: for (let i = 0; i < {bound}; i++) {{\n    for (let j = 0; j < {bound}; j++) {{\n      if (j === {skip}) continue;\n      if (i * j > {stop}) continue outer;\n      if (i + j > {stop}) break outer;\n      seen.push(i * 10 + j);\n    }}\n  }}"
            ),
        );
        self.line(1, "print(seen.join());");
        let start = self.rng.range(0, 30);
        self.line(
            1,
            &format!(
                "let w = {start}, steps = 0; while (w !== 1 && steps < 200) {{ w = w % 2 === 0 ? w / 2 : 3 * w + 1; steps++; }} print(steps);"
            ),
        );
        let times = self.rng.range(0, 4);
        self.line(
            1,
            &format!("let k = 0; do {{ k++; }} while (k < {times}); print(k);"),
        );
        let subject = self.rng.range(0, 5);
        self.line(
            1,
            &format!(
                "const out = []; switch ({subject}) {{ case 0: out.push(\"zero\"); case 1: out.push(\"one\"); break; case 2: {{ out.push(\"two\"); }} case \"3\": out.push(\"string three\"); default: out.push(\"default\"); case 4: out.push(\"four\"); }} print(out.join());"
            ),
        );
        let condition = self.bool_expr(2, &[]);
        self.line(
            1,
            &format!("if ({condition}) print(\"then\"); else if (!{condition}) print(\"else-if\"); else print(\"else\");"),
        );
        self.line(
            1,
            "let comma = (1, 2, 3); print(comma); print(null ?? \"nullish\"); print(0 || \"or\"); print(0 ?? \"zero kept\"); const deep = { a: { b: null } }; print(deep.a?.b?.c); print(deep.x?.y);",
        );
        self.line(0, "}");
    }

    fn exceptions(&mut self) {
        let attempt = self.fresh("attempt");
        self.line(0, "{");
        self.line(1, "const log = [];");
        let threshold = self.rng.range(0, 4);
        self.line(
            1,
            &format!(
                "function {attempt}(k) {{\n    try {{\n      if (k > {threshold}) throw new RangeError(\"too big: \" + k);\n      if (k < 0) throw {{ code: k }};\n      return \"ok\" + k;\n    }} catch (e) {{\n      return e instanceof Error ? e.name + \":\" + e.message : \"code\" + e.code;\n    }} finally {{\n      log.push(\"f\" + k);\n    }}\n  }}"
            ),
        );
        self.line(
            1,
            &format!("print([-1, 0, 2, 5].map({attempt}).join()); print(log.join());"),
        );
        self.line(
            1,
            "function override() { try { return \"try\"; } finally { log.push(\"override\"); } } print(override());",
        );
        self.line(
            1,
            "function finallyWins() { try { throw new Error(\"lost\"); } finally { return \"finally\"; } } print(finallyWins());",
        );
        self.line(
            1,
            "class AppError extends Error { constructor(m, code) { super(m); this.name = \"AppError\"; this.code = code; } }",
        );
        self.line(
            1,
            "try { try { throw new AppError(\"inner\", 7); } catch (e) { throw new TypeError(\"wrapped \" + e.message, { cause: e }); } } catch (e) { print(e.name + \"/\" + e.message + \"/\" + e.cause.code + \"/\" + (e.cause instanceof AppError) + \"/\" + (e.cause instanceof Error)); }",
        );
        // Engine-raised errors: only the *kind* is portable, never the message.
        let engine = self.rng.pick(&[
            "null.x",
            "undefined.y.z",
            "(void 0)()",
            "notDeclaredAnywhere",
            "new Array(-1)",
            "JSON.parse(\"{bad\")",
            "(1).toFixed(101)",
            "Symbol() + \"\"",
            "BigInt(1.5)",
            "({}).x.y",
            "(class { #p; static check(o) { return o.#p; } }).check({})",
            "[].reduce((a, b) => a + b)",
            "\"abc\".repeat(-1)",
            "Object.defineProperty(Object.freeze({}), \"x\", { value: 1 })",
            "new Uint8Array(-1)",
            "decodeURIComponent(\"%\")",
        ]);
        self.line(
            1,
            &format!(
                "try {{ {engine}; print(\"no throw\"); }} catch (e) {{ print(e.name); print(e instanceof Error); print(e.constructor === globalThis[e.name]); }}"
            ),
        );
        self.line(
            1,
            "try { throw null; } catch (e) { print(e === null); } try { throw undefined; } catch { print(\"bare catch\"); }",
        );
        self.line(
            1,
            "const e1 = new Error(\"m\"); print(e1.message + \"|\" + e1.name + \"|\" + String(e1) + \"|\" + Object.prototype.toString.call(e1));",
        );
        self.line(0, "}");
    }

    fn recursion(&mut self) {
        let fib = self.fresh("fib");
        self.line(0, "{");
        let n = self.rng.range(0, 18);
        self.line(
            1,
            &format!(
                "function {fib}(n) {{ return n < 2 ? n : {fib}(n - 1) + {fib}(n - 2); }} print({fib}({n}));"
            ),
        );
        let a = self.rng.range(1, 500);
        let b = self.rng.range(1, 500);
        self.line(
            1,
            &format!("const gcd = (a, b) => b === 0 ? a : gcd(b, a % b); print(gcd({a}, {b}));"),
        );
        let m = self.rng.range(0, 2);
        let k = self.rng.range(0, 3);
        self.line(
            1,
            &format!(
                "function ack(m, n) {{ return m === 0 ? n + 1 : n === 0 ? ack(m - 1, 1) : ack(m - 1, ack(m, n - 1)); }} print(ack({m}, {k}));"
            ),
        );
        let depth = self.rng.range(0, 60);
        self.line(
            1,
            &format!(
                "function isEven(n) {{ return n === 0 ? true : isOdd(n - 1); }} function isOdd(n) {{ return n === 0 ? false : isEven(n - 1); }} print(isEven({depth}));"
            ),
        );
        let n = self.rng.range(0, 25);
        self.line(
            1,
            &format!(
                "function fact(n) {{ return n <= 1 ? 1 : n * fact(n - 1); }} print(fact({n})); print(fact({n}) === Math.round(fact({n})));"
            ),
        );
        self.line(
            1,
            "const tree = { v: 1, kids: [{ v: 2, kids: [] }, { v: 3, kids: [{ v: 4, kids: [] }] }] }; const sum = t => t.v + t.kids.reduce((s, k) => s + sum(k), 0); print(sum(tree));",
        );
        self.line(0, "}");
    }

    fn collections(&mut self) {
        self.line(0, "{");
        let keys: Vec<String> = (0..self.rng.range(1, 6))
            .map(|_| {
                if self.rng.chance(50) {
                    self.num_literal()
                } else {
                    self.str_literal()
                }
            })
            .collect();
        self.line(1, "const m = new Map();");
        for (index, key) in keys.iter().enumerate() {
            self.line(1, &format!("m.set({key}, {index});"));
        }
        self.line(
            1,
            "m.delete(m.keys().next().value); m.set(\"late\", -1); print(m.size); print([...m.values()].join()); print(JSON.stringify([...m.entries()]));",
        );
        self.line(
            1,
            "print(m.has(NaN) + \",\" + m.has(-0) + \",\" + m.has(0)); m.set(NaN, \"nan\"); print(m.get(NaN));",
        );
        let items = self.num_array_literal(&[]);
        self.line(
            1,
            &format!(
                "const s = new Set({items}); s.add(\"x\"); s.add(\"x\"); print(s.size); print(JSON.stringify([...s]));"
            ),
        );
        self.line(
            1,
            "const objKey = {}; const om = new Map([[objKey, \"obj\"], [{}, \"other\"]]); print(om.get(objKey) + om.size); let order = \"\"; om.forEach((v, k) => { order += v; }); print(order);",
        );
        self.line(
            1,
            "const ws = new WeakMap(); ws.set(objKey, 5); print(ws.get(objKey) + \",\" + ws.has({}));",
        );
        self.line(
            1,
            "const grouped = {}; for (const w of [\"apple\", \"avocado\", \"banana\", \"cherry\", \"blueberry\"]) (grouped[w[0]] ??= []).push(w); print(JSON.stringify(grouped));",
        );
        self.line(0, "}");
    }

    fn generators(&mut self) {
        let range = self.fresh("range");
        self.line(0, "{");
        let n = self.rng.range(0, 8);
        let step = self.rng.range(1, 3);
        self.line(
            1,
            &format!(
                "function* {range}(n, step) {{ for (let i = 0; i < n; i += step) {{ const back = yield i; if (back) i += back; }} return \"done\"; }}"
            ),
        );
        self.line(1, &format!("print([...{range}({n}, {step})].join());"));
        self.line(
            1,
            &format!(
                "const it = {range}({n}, 1); const steps = []; let r = it.next(); while (!r.done) {{ steps.push(r.value); r = it.next(r.value % 2); }} print(steps.join() + \"->\" + r.value);"
            ),
        );
        self.line(
            1,
            "const iterable = { from: 1, to: 4, [Symbol.iterator]() { let c = this.from, t = this.to; return { next: () => c <= t ? { value: c++, done: false } : { value: undefined, done: true } }; } }; print(Array.from(iterable).join());",
        );
        self.line(
            1,
            "function* inner() { yield 1; yield 2; return 3; } function* outerGen() { const r = yield* inner(); yield r; } print([...outerGen()].join());",
        );
        self.line(
            1,
            "const [first, , third = \"default\", ...rest] = \"wxyz\"; print(first + third + rest.join(\"\"));",
        );
        self.line(
            1,
            &format!(
                "const g = {range}(10, 1); g.next(); print(JSON.stringify(g.return(7))); print(JSON.stringify(g.next()));"
            ),
        );
        self.line(0, "}");
    }

    fn destructuring(&mut self) {
        self.line(0, "{");
        let a = self.num_literal();
        let b = self.str_literal();
        self.line(
            1,
            &format!(
                "const {{ p = 1, q: {{ r }} = {{ r: \"r-default\" }}, ...others }} = {{ p: {a}, s: {b}, t: null }}; print(String(p) + \"|\" + r + \"|\" + Object.keys(others).join());"
            ),
        );
        self.line(
            1,
            "function params(a, b = a + 1, ...more) { return [a, b, more.length, arguments.length].join(); } print(params(1)); print(params(1, undefined, 3, 4));",
        );
        self.line(
            1,
            "let x1 = 1, y1 = 2; [x1, y1] = [y1, x1]; print(x1 + \",\" + y1);",
        );
        let items = self.num_array_literal(&[]);
        self.line(
            1,
            &format!(
                "const spread = [...{items}, ...\"hi\"]; print(spread.length); print(Math.max(...[1, 5, 3], 2)); print(Math.min());"
            ),
        );
        self.line(
            1,
            "const swapKeys = ({ a, b }) => ({ a: b, b: a }); print(JSON.stringify(swapKeys({ a: 1, b: [2] })));",
        );
        self.line(
            1,
            "const tag = (strings, ...values) => strings.raw.join(\"_\") + values.join(\"+\"); print(tag`a${1}b${\"two\"}c\\n`); print(String.raw`x\\ty${2}`);",
        );
        self.line(0, "}");
    }

    fn promises(&mut self) {
        let log = self.fresh("plog");
        self.line(0, "{");
        self.line(1, &format!("const {log} = [];"));
        let value = self.num_literal();
        self.line(
            1,
            &format!(
                "Promise.resolve({value}).then(v => {{ {log}.push(\"then:\" + v); return v; }}).then(v => {log}.push(\"again\"));"
            ),
        );
        self.line(
            1,
            &format!(
                "(async () => {{ {log}.push(\"async start\"); await null; {log}.push(\"after await\"); const v = await Promise.resolve(\"inner\"); {log}.push(v); }})();"
            ),
        );
        self.line(
            1,
            &format!(
                "Promise.reject(new Error(\"no\")).catch(e => {log}.push(\"caught \" + e.message)).finally(() => {log}.push(\"finally\"));"
            ),
        );
        self.line(
            1,
            &format!(
                "Promise.all([1, Promise.resolve(2), {{ then(r) {{ r(3); }} }}]).then(v => {log}.push(\"all \" + v.join()));"
            ),
        );
        self.line(
            1,
            &format!(
                "Promise.allSettled([Promise.reject(1), 2]).then(v => {log}.push(v.map(x => x.status).join()));"
            ),
        );
        self.line(
            1,
            &format!("Promise.resolve().then(() => {log}.push(\"microtask\"));"),
        );
        self.line(1, &format!("{log}.push(\"sync\");"));
        self.line(
            1,
            &format!(
                "let p = Promise.resolve(); for (let i = 0; i < 6; i++) p = p.then(() => {{}}); p.then(() => print({log}.join(\" > \")));"
            ),
        );
        self.line(0, "}");
    }

    fn bigints(&mut self) {
        self.line(0, "{");
        let a = self.rng.range(-1000, 1000);
        let e = self.rng.range(0, 70);
        self.line(1, &format!("const big = ({a}n) ** 3n + 2n ** {e}n;"));
        self.line(
            1,
            "print(big); print(String(big)); print(typeof big); print(big % 7n); print(-big / 3n); print(big.toString(16));",
        );
        self.line(
            1,
            "print(BigInt.asIntN(8, 255n)); print(BigInt.asUintN(8, -1n)); print(1n << 70n); print(BigInt(\"0x1f\") + BigInt(10)); print(5n == 5); print(2n > 1);",
        );
        self.line(
            1,
            "try { print(1n + 1); } catch (e) { print(e.name); } print(JSON.stringify({ n: String(10n ** 20n) }));",
        );
        self.line(0, "}");
    }

    fn properties(&mut self) {
        self.line(0, "{");
        self.line(1, "const target = { b: 1, 2: \"two\", a: 2, 1: \"one\" };");
        self.line(
            1,
            "Object.defineProperty(target, \"hidden\", { value: \"h\", enumerable: false }); Object.defineProperty(target, \"computed\", { get() { return this.a * 10; }, enumerable: true });",
        );
        self.line(
            1,
            "print(Object.keys(target).join()); print(Object.getOwnPropertyNames(target).join()); print(target.hidden + target.computed); print(JSON.stringify(target));",
        );
        let frozen = self.rng.chance(50);
        if frozen {
            self.line(
                1,
                "const frozen = Object.freeze({ k: 1 }); try { (function () { \"use strict\"; frozen.k = 2; })(); } catch (e) { print(e.name); } print(frozen.k + \",\" + Object.isFrozen(frozen));",
            );
        } else {
            self.line(
                1,
                "const sealed = Object.seal({ k: 1 }); sealed.k = 3; try { print(delete sealed.k); } catch (e) { print(e.name); } print(sealed.k + \",\" + Object.isSealed(sealed) + \",\" + Object.isExtensible(sealed));",
            );
        }
        self.line(
            1,
            "const proto = { greet() { return \"hi \" + this.name; } }; const child = Object.create(proto, { name: { value: \"child\", enumerable: true } }); print(child.greet()); print(Object.getPrototypeOf(child) === proto); print(proto.isPrototypeOf(child));",
        );
        self.line(
            1,
            "const sym = Symbol(\"s\"); const withSym = { [sym]: 1, plain: 2 }; print(Object.keys(withSym).length + \",\" + Object.getOwnPropertySymbols(withSym).length + \",\" + sym.toString() + \",\" + sym.description);",
        );
        let key = self.rng.pick(KEYS);
        self.line(
            1,
            &format!(
                "const computedKey = {{ [\"pre\" + \"{key}\"]: 1, [`${{1 + 1}}`]: 2 }}; print(Object.keys(computedKey).join());"
            ),
        );
        self.line(
            1,
            "const desc = Object.getOwnPropertyDescriptor({ get g() { return 1; } }, \"g\"); print(typeof desc.get + \",\" + desc.enumerable + \",\" + (\"value\" in desc));",
        );
        self.line(0, "}");
    }
}

/// How many snippet kinds [`Generator::snippet`] chooses between.
const SNIPPETS: usize = 17;

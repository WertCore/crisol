//! `RegExp`, and the mutable cursor that makes it surprising.
//!
//! Most of these are about `lastIndex`. `regress` does the matching; what a JavaScript engine
//! adds is a **cursor that lives on the object**, and that cursor is the reason a regex literal
//! with `g` behaves differently on its second call.

use crisol_builtins::{Flags, JsRegExp};

fn re(pattern: &str, flags: &str) -> JsRegExp {
    JsRegExp::new(pattern, Flags::parse(flags).expect("valid flags")).expect("valid pattern")
}

// ---- the cursor ------------------------------------------------------------------------------

#[test]
fn a_global_regex_alternates_across_repeated_tests() {
    // The canonical surprise:
    //   const r = /a/g;
    //   r.test("a")  // true  — lastIndex is now 1
    //   r.test("a")  // false — searching from 1 finds nothing, and resets to 0
    //   r.test("a")  // true  — again
    let mut r = re("a", "g");
    assert!(r.test("a"), "first call matches");
    assert_eq!(r.last_index(), 1, "and advances the cursor");
    assert!(!r.test("a"), "second call searches from 1 and misses");
    assert_eq!(r.last_index(), 0, "the miss resets the cursor");
    assert!(r.test("a"), "so the third call matches again");
}

#[test]
fn test_mutates_exactly_as_much_as_exec() {
    // `test` is `exec` with the result discarded. Implementing it as a stateless search would
    // make it disagree with `exec` on the same object.
    let mut by_test = re("a", "g");
    let mut by_exec = re("a", "g");
    by_test.test("aa");
    by_exec.exec("aa");
    assert_eq!(by_test.last_index(), by_exec.last_index());
}

#[test]
fn a_regex_without_g_or_y_ignores_the_cursor_entirely() {
    // `lastIndex` is inert without one of those flags: it can be assigned and it changes
    // nothing, which is its own source of confusion.
    let mut r = re("a", "");
    r.set_last_index(5);
    let found = r.exec("a").expect("matched despite lastIndex 5");
    assert_eq!(found.start, 0);
    assert_eq!(r.last_index(), 5, "and the assignment survives untouched");
}

#[test]
fn a_global_regex_walks_through_a_string() {
    let mut r = re("a", "g");
    assert_eq!(r.exec("aXa").expect("first").start, 0);
    assert_eq!(r.last_index(), 1);
    assert_eq!(r.exec("aXa").expect("second").start, 2);
    assert_eq!(r.last_index(), 3);
    assert!(r.exec("aXa").is_none(), "exhausted");
    assert_eq!(r.last_index(), 0, "and reset");
}

#[test]
fn sticky_anchors_at_the_cursor_rather_than_searching_from_it() {
    // The difference between `y` and `g`: a match found later in the string is not a match.
    let mut sticky = re("a", "y");
    assert!(!sticky.test("Xa"), "there is an `a`, but not at index 0");

    let mut global = re("a", "g");
    assert!(global.test("Xa"), "`g` searches forward and finds it");
}

#[test]
fn sticky_matches_when_the_cursor_points_at_it() {
    let mut r = re("a", "y");
    r.set_last_index(1);
    assert!(r.test("Xa"));
    assert_eq!(r.last_index(), 2);
}

#[test]
fn a_cursor_past_the_end_misses_and_resets() {
    let mut r = re("a", "g");
    r.set_last_index(99);
    assert!(!r.test("a"));
    assert_eq!(r.last_index(), 0);
}

// ---- flags ------------------------------------------------------------------------------------

#[test]
fn flags_report_in_the_specifications_order_not_the_source_order() {
    // `/x/yg.flags` is "gy". Echoing source order would make two equivalent regexes compare
    // unequal as strings.
    assert_eq!(Flags::parse("yg").expect("valid").to_text(), "gy");
    assert_eq!(Flags::parse("smi").expect("valid").to_text(), "ims");
    assert_eq!(Flags::parse("dgimsuy").expect("valid").to_text(), "dgimsuy");
}

#[test]
fn a_repeated_flag_is_refused() {
    // `/x/gg` is a SyntaxError, not something to ignore — accepting it lets a typo through.
    assert_eq!(Flags::parse("gg"), Err('g'));
    assert_eq!(Flags::parse("gig"), Err('g'));
}

#[test]
fn an_unknown_flag_is_refused() {
    assert_eq!(Flags::parse("q"), Err('q'));
    assert_eq!(Flags::parse("gq"), Err('q'));
}

#[test]
fn only_g_and_y_make_the_cursor_live() {
    assert!(Flags::parse("g").expect("valid").uses_last_index());
    assert!(Flags::parse("y").expect("valid").uses_last_index());
    assert!(!Flags::parse("i").expect("valid").uses_last_index());
    assert!(!Flags::parse("").expect("valid").uses_last_index());
}

// ---- matching ------------------------------------------------------------------------------------

#[test]
fn case_insensitivity_is_a_flag_not_a_pattern_rewrite() {
    assert!(re("abc", "i").test("ABC"));
    assert!(!re("abc", "").test("ABC"));
}

#[test]
fn dot_all_decides_whether_a_dot_crosses_a_line_break() {
    assert!(re("a.b", "s").test("a\nb"));
    assert!(!re("a.b", "").test("a\nb"));
}

#[test]
fn multiline_moves_the_anchors_to_line_boundaries() {
    assert!(re("^b", "m").test("a\nb"));
    assert!(!re("^b", "").test("a\nb"));
}

#[test]
fn a_group_that_did_not_participate_is_none_not_empty() {
    // `undefined` versus `""` in `exec`'s result — a real difference that a caller branches on.
    let mut r = re("(a)|(b)", "");
    let found = r.exec("a").expect("matched");
    assert_eq!(found.groups.len(), 2);
    assert!(found.groups[0].is_some(), "the taken branch captured");
    assert_eq!(found.groups[1], None, "the untaken branch did not");
}

#[test]
fn backreferences_work_which_is_why_regress_is_here() {
    // Rust's `regex` crate deliberately omits these. Real code uses them, so a "close enough"
    // engine would reject patterns that work in every browser.
    assert!(re(r"(\w)\1", "").test("aa"));
    assert!(!re(r"(\w)\1", "").test("ab"));
}

#[test]
fn lookahead_works_too() {
    assert!(re("a(?=b)", "").test("ab"));
    assert!(!re("a(?=b)", "").test("ac"));
    assert!(re("a(?!b)", "").test("ac"));
}

#[test]
fn an_invalid_pattern_is_reported_rather_than_panicking() {
    assert!(JsRegExp::new("(", Flags::default()).is_err());
    assert!(JsRegExp::new("a{2,1}", Flags::default()).is_err());
}

// ---- iterating every match -------------------------------------------------------------------------

#[test]
fn all_matches_walks_the_whole_string() {
    let mut r = re("a", "g");
    let found = r.all_matches("aXaXa");
    assert_eq!(found.len(), 3);
    assert_eq!(found[0].start, 0);
    assert_eq!(found[1].start, 2);
    assert_eq!(found[2].start, 4);
}

#[test]
fn an_empty_match_advances_rather_than_looping_forever() {
    // `/(?:)/g` has an empty match at every position. Without the bump the cursor never moves.
    let mut r = re("", "g");
    let found = r.all_matches("ab");
    assert!(
        found.len() <= 3,
        "one per position plus the end, not an infinite list: {}",
        found.len()
    );
    assert!(!found.is_empty());
}

#[test]
fn the_advance_is_by_character_so_it_cannot_split_a_code_point() {
    // A byte-wise bump would land inside a multi-byte sequence and panic.
    let mut r = re("", "g");
    let found = r.all_matches("\u{1F600}b");
    assert!(!found.is_empty());
    for capture in &found {
        assert!(
            "\u{1F600}b".is_char_boundary(capture.start),
            "match at {} is not on a boundary",
            capture.start
        );
    }
}

/// Duplicate named groups: `\k<x>` refers to whichever group named `x` participated, and the
/// `named` entry for `x` is that group's range.
#[test]
fn duplicate_named_groups_backreference_the_participating_group() {
    let flags = Flags::parse("").expect("no flags");
    let mut re = JsRegExp::new(r"(?:(?<x>a)|(?<x>b))\k<x>", flags).expect("compiles");
    let found = re.exec("bb").expect("matches bb");
    assert_eq!((found.start, found.end), (0, 2));
    assert_eq!(found.groups, vec![None, Some((0, 1))]);
    assert_eq!(found.named, vec![("x".to_owned(), Some((0, 1)))]);
    assert!(re.exec("ab").is_none());
    let mut twice = JsRegExp::new(r"(?:(?:(?<x>a)|(?<x>b))\k<x>){2}", flags).expect("compiles");
    assert!(twice.exec("aabb").is_some());
    assert!(twice.exec("abab").is_none());
}

// ---- the engine's pattern semantics (D-440) ----------------------------------------------------

#[test]
fn ignore_case_outside_unicode_mode_never_canonicalizes_into_ascii() {
    // `Canonicalize` is the simple uppercase, except a character at or above U+0080 never maps
    // into ASCII: `ſ` uppercases to `S` but stays itself, so `/ſ/i` does not match `s`.
    assert!(!re("\u{17F}", "i").test("s"));
    assert!(!re("s", "i").test("\u{17F}"));
    assert!(!re("[\u{212A}]", "i").test("k"));
    assert!(
        re("\u{39C}", "i").test("\u{B5}"),
        "Μ and µ share an uppercase"
    );
    assert!(re("\u{FF}", "i").test("\u{178}"));
    // In Unicode mode it is simple case folding, which does pair them.
    assert!(re("\u{17F}", "iu").test("s"));
    assert!(re("[\u{212A}]", "iu").test("k"));
}

#[test]
fn word_classes_under_unicode_ignore_case_include_what_folds_into_them() {
    assert!(re(r"\w", "iu").test("\u{17F}"));
    assert!(re(r"[^\W]", "iu").test("\u{17F}"));
    assert!(!re(r"\W", "iu").test("S"));
    assert!(!re(r"[^\w]", "iu").test("\u{212A}"));
    assert!(!re(r"\w", "i").test("\u{17F}"), "not outside Unicode mode");
}

#[test]
fn a_non_unicode_pattern_is_code_units() {
    // A quantifier after a pair, or after a supplementary character, binds the trail alone.
    let mut quantified = re(r"🐸?", "");
    let found = quantified.exec_units(&[0xD83D]).expect("the lead alone");
    assert_eq!((found.start, found.end), (0, 1));
    let mut class = re("[\u{1F438}]", "");
    let found = class.exec_units(&[0xD83D, 0xDC38]).expect("one unit");
    assert_eq!((found.start, found.end), (0, 1));
    // `\u{…}` outside Unicode mode is `u` repeated.
    assert!(re(r"\u{2}", "").test("uu"));
}

#[test]
fn a_unicode_back_reference_does_not_split_a_pair() {
    let mut back = re(r"foo(.+)bar\1", "u");
    let subject = [
        u16::from(b'f'),
        u16::from(b'o'),
        u16::from(b'o'),
        0xD834,
        u16::from(b'b'),
        u16::from(b'a'),
        u16::from(b'r'),
        0xD834,
        0xDC00,
    ];
    assert!(back.exec_units(&subject).is_none());
    let mut lone = subject;
    lone[8] = u16::from(b'A');
    assert!(back.exec_units(&lone).is_some());
}

#[test]
fn a_lead_escape_then_a_braced_escape_do_not_pair() {
    // `\uD83D\u{DC38}` is two code points in Unicode mode, so it cannot match the pair.
    let mut apart = re(r"\uD83D\u{DC38}", "u");
    assert!(apart.exec_units(&[0xD83D, 0xDC38]).is_none());
    let mut pair = re(r"🐸", "u");
    assert!(pair.exec_units(&[0xD83D, 0xDC38]).is_some());
}

#[test]
fn an_ascii_exec_agrees_with_exec_and_keeps_the_cursor() {
    // `exec_ascii` is `exec` without the offset conversions (D-444): over ASCII the two must find
    // the same matches and move `lastIndex` the same way, misses and the sticky flag included.
    let text = "ab12cd345 x9";
    for (pattern, flags) in [
        (r"\d+", "g"),
        (r"(\d)(\d)?", "g"),
        (r"\d", "y"),
        (r"[a-z]+", ""),
    ] {
        let (mut slow, mut fast) = (re(pattern, flags), re(pattern, flags));
        for _ in 0..6 {
            assert_eq!(slow.exec(text), fast.exec_ascii(text), "/{pattern}/{flags}");
            assert_eq!(slow.last_index(), fast.last_index(), "/{pattern}/{flags}");
        }
    }
    let mut past = re("a", "g");
    past.set_last_index(4);
    assert!(past.exec_ascii("aaa").is_none());
    assert_eq!(past.last_index(), 0, "past the end resets the cursor");
}

#[test]
fn for_each_match_walks_as_a_global_exec_loop_does() {
    // `for_each_match` is the private global loop (D-473): one search carried from match to match,
    // stepping past an empty match by a character. It must find what repeated `exec`s do, over
    // ASCII text, code units and code points, empty matches and lookbehind included.
    fn by_exec(pattern: &str, flags: &str, units: &[u16]) -> Vec<(usize, usize)> {
        let mut regex = re(pattern, &format!("{flags}g"));
        let unicode = flags.contains('u');
        let mut out = Vec::new();
        while let Some(found) = regex.exec_units(units) {
            out.push((found.start, found.end));
            if found.start == found.end {
                let at = regex.last_index();
                let pair = unicode
                    && units
                        .get(at)
                        .is_some_and(|unit| (0xD800..0xDC00).contains(unit))
                    && units
                        .get(at + 1)
                        .is_some_and(|unit| (0xDC00..0xE000).contains(unit));
                regex.set_last_index(at + if pair { 2 } else { 1 });
            }
        }
        out
    }
    for (pattern, flags) in [
        (r"\d+", ""),
        ("(?:)", ""),
        ("(?:)", "u"),
        ("a*", ""),
        ("(?<=a)b", ""),
        (r"\s+", ""),
        ("user", ""),
        ("^x", "m"),
        ("x|y", "i"),
        (".", "u"),
    ] {
        for text in [
            "",
            "ab12 cd345 x9",
            "abab\nxay\nYx",
            "a\u{1F600}b x 7",
            "useruser",
        ] {
            let units: Vec<u16> = text.encode_utf16().collect();
            let expected = by_exec(pattern, flags, &units);
            let mut regex = re(pattern, flags);
            let mut walked = Vec::new();
            regex.for_each_match(text, Some(&units), 0, &mut |found| {
                walked.push((found.start, found.end));
                true
            });
            assert_eq!(
                walked, expected,
                "/{pattern}/{flags} over units of {text:?}"
            );
            if text.is_ascii() {
                let mut walked = Vec::new();
                regex.for_each_match(text, None, 0, &mut |found| {
                    walked.push((found.start, found.end));
                    true
                });
                assert_eq!(walked, expected, "/{pattern}/{flags} over ASCII {text:?}");
            }
        }
    }
}

#[test]
fn start_predicates_find_what_trying_every_position_finds() {
    // The engine skips to where a match can start — a literal run, a first-character set, a start
    // anchor (D-473). Each case must still find every match at the same place.
    let text = "0: user0@host0.example.com alpha 0ms\n1: USER1@host1.example.com beta42 17ms\n";
    for (pattern, flags, expected) in [
        ("user", "g", 1),
        ("user", "gi", 2),
        (r"(user)(\d+)", "g", 1),
        (r"\d+ms", "g", 2),
        ("^0", "g", 1),
        ("^1", "gm", 1),
        ("^1", "g", 0),
        ("é|host", "g", 2),
        (r"(?=host)h", "g", 2),
        ("[a-c]x|example", "g", 2),
    ] {
        let mut regex = re(pattern, flags);
        let mut count = 0;
        while let Some(found) = regex.exec_ascii(text) {
            count += 1;
            assert!(found.end > found.start, "/{pattern}/{flags}");
        }
        assert_eq!(count, expected, "/{pattern}/{flags}");
    }
}

#[test]
fn one_matcher_reuses_its_buffers_across_subjects_and_encodings_d482() {
    // A search keeps the engine's backtrack stack and its loop and group records for the next one
    // (D-482), whatever input it ran over: ASCII text, code points, code units. The same matcher
    // must find what a fresh one finds, after a search that left deep state behind (a long
    // backtrack, then a match with groups set) and in any order of encodings.
    let subjects: [(&str, bool); 6] = [
        (
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab",
            true,
        ),
        ("x1y22z333", true),
        ("é1\u{1F600}22", false),
        ("", true),
        ("\u{1F600}a1", false),
        ("zzz4", true),
    ];
    for (pattern, flags) in [
        (r"(a+)+b|(\d+)", ""),
        (r"((?:a|aa)*)(\d)?", "g"),
        (r"(?<n>\d)(\d)?", "u"),
        (r"(?<=(\d))(\d)", ""),
    ] {
        let mut reused = re(pattern, flags);
        for round in 0..2 {
            for (text, ascii) in subjects {
                let units: Vec<u16> = text.encode_utf16().collect();
                reused.set_last_index(0);
                let mut fresh = re(pattern, flags);
                let expected = fresh.exec_units(&units);
                let got = if ascii && round == 0 {
                    reused.exec_ascii(text)
                } else {
                    reused.exec_units(&units)
                };
                assert_eq!(
                    got, expected,
                    "/{pattern}/{flags} on {text:?}, round {round}"
                );
            }
        }
    }
}

#[test]
fn the_matcher_that_never_backtracks_agrees_with_the_engine_d482() {
    // Patterns the single-pass matcher takes (D-482) must find, over ASCII, exactly what the
    // engine finds — every match of a global walk, sticky misses, captures, `lastIndex` — and the
    // ones it must refuse are refused. The engine's answer is taken over code units, a path the
    // single-pass matcher never runs on.
    let simple = [
        r"\d+",
        r"\s+",
        r"(\d+)ms",
        r"(user)(\d+)",
        r"([a-z0-9]+)@([a-z0-9]+)\.example\.com",
        r"^[a-z_][a-z0-9_]*$",
        r"a*",
        r"",
        r"(?:)",
        r"x?y",
        r"[^a-d]{2,3}d",
        r"\w+\W",
        r"(a)(b(c))d*$",
        r"[\d.]+e",
        r"a{0}b",
        r"[-a]+:",
        r"[a-]+:",
        r"[]",
        r"[^]+",
        r"(\S+)\s*$",
        r".+",
        r"[\]\\]+!",
        r"a{2,}b",
        r"\.\*\+",
        r"$",
        r"^",
        r"((x)?)z",
    ];
    let refused = [
        r"a|b", r"(a)+", r"a+?", r"(a)\1", r"(?=a)a", r"\d+\d", r"a*a", r"\bx", r"(?<n>a)", r"x{",
        r"a\u0041", r"é+", r"\d+x?5",
    ];
    for pattern in refused {
        assert!(!re(pattern, "g").is_simple(), "/{pattern}/ is refused");
    }
    assert!(!re(r"\d+", "gi").is_simple(), "case folding is refused");
    assert!(!re(r"^\d+$", "gm").is_simple(), "multiline is refused");
    let texts = [
        "",
        "123: user12@host3.example.com beta42 2091ms\n4: x",
        "aaa aab abab a a  \t\nxyz",
        "ab12 cd345 x9 ..e 1.2e zz",
        "user7user88ms 9ms",
        "x-a-:a]:]\\! 77",
        "abcd abcdd cd",
        "xz z yz",
    ];
    for pattern in simple {
        for flags in ["g", "gy", "", "gs", "gu", "gd"] {
            // `[\w-z]` is a SyntaxError in Unicode mode.
            let Ok(probe) = JsRegExp::new(pattern, Flags::parse(flags).expect("valid flags"))
            else {
                continue;
            };
            if pattern == r"((x)?)z" {
                // A group a match can skip is not "always participates": refused.
                assert!(!probe.is_simple(), "/{pattern}/{flags}");
                continue;
            }
            assert!(probe.is_simple(), "/{pattern}/{flags} is taken");
            for text in texts {
                let units: Vec<u16> = text.encode_utf16().collect();
                let mut fast = re(pattern, flags);
                let mut slow = re(pattern, flags);
                for step in 0..64 {
                    let before = slow.last_index();
                    let expected = slow.exec_units(&units);
                    fast.set_last_index(before);
                    let got = fast.exec_ascii(text);
                    assert_eq!(got, expected, "/{pattern}/{flags} on {text:?}, step {step}");
                    assert_eq!(fast.last_index(), slow.last_index(), "/{pattern}/{flags}");
                    let Some(found) = expected else { break };
                    if !flags.contains('g') && !flags.contains('y') {
                        break;
                    }
                    if found.start == found.end {
                        slow.set_last_index(found.end + 1);
                    }
                }
                let mut walked = Vec::new();
                fast.for_each_match(text, None, 0, &mut |found| {
                    walked.push(found);
                    true
                });
                let mut expected = Vec::new();
                slow.for_each_match(text, Some(&units), 0, &mut |found| {
                    expected.push(found);
                    true
                });
                assert_eq!(walked, expected, "/{pattern}/{flags} walk over {text:?}");
            }
        }
    }
}

#[test]
fn random_patterns_agree_on_both_matchers_d482() {
    // Random patterns over a small alphabet (D-482): wherever the single-pass matcher takes one,
    // its walk over random ASCII subjects must be the engine's.
    let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = move |bound: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed % bound as u64).expect("small")
    };
    let atoms = [
        "a", "b", "x", "-", "1", "[ab]", "[^a]", r"\d", r"\s", r"\w", r"\W", ".", "[a-x]", r"\.",
    ];
    let quantifiers = ["", "", "*", "+", "?", "{1,2}", "{2}", "{0,}", "+?"];
    let mut taken = 0;
    for _ in 0..4000 {
        let mut pattern = String::new();
        if next(6) == 0 {
            pattern.push('^');
        }
        let mut depth = 0;
        for _ in 0..1 + next(5) {
            match next(8) {
                0 => {
                    pattern.push_str(if next(2) == 0 { "(" } else { "(?:" });
                    depth += 1;
                }
                1 if depth > 0 => {
                    pattern.push(')');
                    depth -= 1;
                }
                _ => {
                    pattern.push_str(atoms[next(atoms.len())]);
                    pattern.push_str(quantifiers[next(quantifiers.len())]);
                }
            }
        }
        for _ in 0..depth {
            pattern.push(')');
        }
        if next(6) == 0 {
            pattern.push('$');
        }
        let Ok(probe) = JsRegExp::new(&pattern, Flags::parse("g").expect("valid flags")) else {
            continue;
        };
        if !probe.is_simple() {
            continue;
        }
        taken += 1;
        for _ in 0..6 {
            let text: String = (0..next(14))
                .map(|_| ['a', 'b', 'x', '-', '1', ' ', '.', '\n'][next(8)])
                .collect();
            let units: Vec<u16> = text.encode_utf16().collect();
            let mut fast = re(&pattern, "g");
            let mut slow = re(&pattern, "g");
            let (mut walked, mut expected) = (Vec::new(), Vec::new());
            fast.for_each_match(&text, None, 0, &mut |found| {
                walked.push(found);
                true
            });
            slow.for_each_match(&text, Some(&units), 0, &mut |found| {
                expected.push(found);
                true
            });
            assert_eq!(walked, expected, "/{pattern}/g over {text:?}");
        }
    }
    assert!(taken > 500, "only {taken} patterns were taken");
}

#[test]
fn class_members_after_a_class_escape_are_left_to_the_engine_d482() {
    // `[\w-z]` is \w, `-` and `z` under Annex B and a SyntaxError in a Unicode mode: never a
    // range. The single-pass matcher refuses such a class (D-482); whatever takes it, the answer
    // over ASCII must be the engine's.
    let texts = [
        "",
        "a-z.+/,",
        "0-9 a b",
        "--//..",
        "\t x\ty",
        "!@#$%^&*()_+=-",
    ];
    for pattern in [
        r"[\w-z]+",
        r"[\d-a-z]+",
        r"[\w--/]+",
        r"[a-\d]+",
        r"[\s-]+",
        r"[-\w]+",
        r"[\w-]+",
        r"[+--]+",
        r"[a-z-0]+",
        r"[--]+",
        r"[\--/]+",
        r"[\d\-x]+",
    ] {
        for flags in ["g", "gu"] {
            let Ok(mut fast) = JsRegExp::new(pattern, Flags::parse(flags).expect("valid flags"))
            else {
                continue;
            };
            for text in texts {
                let units: Vec<u16> = text.encode_utf16().collect();
                let mut slow = re(pattern, flags);
                let (mut walked, mut expected) = (Vec::new(), Vec::new());
                fast.for_each_match(text, None, 0, &mut |found| {
                    walked.push(found);
                    true
                });
                slow.for_each_match(text, Some(&units), 0, &mut |found| {
                    expected.push(found);
                    true
                });
                assert_eq!(walked, expected, "/{pattern}/{flags} over {text:?}");
            }
        }
    }
    // `[-\w]` is `-` and \w in every mode: taken.
    assert!(re(r"[-\w]+", "g").is_simple());
    for pattern in [r"[\w-z]+", r"[\d-a-z]+", r"[\w--/]+"] {
        assert!(!re(pattern, "g").is_simple(), "/{pattern}/ is refused");
    }
}

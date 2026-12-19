#!/usr/bin/env python3
"""Profiles bench programs built by a release crisol, with macOS's `sample` (D-459).

    python3 bench/profile.py --crisol target/release/crisol calls objects [--seconds 5] [--out DIR]

For each program: `crisol build` it, start the binary, let startup pass, `sample` it for
--seconds (or until it exits), then stop it. Prints, for the program's own thread, self time by
category and the top symbols by self time with their inclusive time. It keeps the raw `sample`
report, the binary and `crisol-program.o` in --out (default: a fresh temporary directory) for
disassembly (`objdump -dr --no-show-raw-insn crisol-program.o` names each helper a call reaches).
`--report` re-reads the reports already in --out without running anything.

Generated code is every symbol named `crisol_fn<N>_*` or `crisol_program`. Runtime frames only have
names if the release build kept them:

    CARGO_PROFILE_RELEASE_DEBUG=line-tables-only cargo build --release -p crisol-abi -p crisol

Symbols are demangled with the platform's `c++filt`. The program runs with CRISOL_MAX_MEMORY=1536
unless the caller set it. macOS only.
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
GENERATED = re.compile(r"^(crisol_fn\d+_|crisol_program\b)")
NODE = re.compile(r"^(?P<lead>[\s+!:|]*?)(?P<count>\d+) (?P<rest>.*)$")


def symbol_of(rest):
    """`crisol_fn1_fib  (in calls) + 408  [0x...]` -> `crisol_fn1_fib`."""
    return re.split(r"\s+\(in ", rest, maxsplit=1)[0].strip()


def program_thread(report):
    """Self and inclusive sample counts per symbol, on the thread that runs the program.

    Read from `sample`'s call graph rather than its "top of stack" table, which mixes every thread
    (the main thread is parked in `pthread_join` for the whole run). Inclusive counts each sample
    once per symbol, so recursion is not counted twice.
    """
    lines = report.split("Call graph:", 1)[-1].split("Total number in stack", 1)[0].splitlines()
    nodes = []  # (depth, count, symbol)
    for line in lines:
        found = NODE.match(line)
        if found:
            nodes.append((len(found.group("lead")), int(found.group("count")), symbol_of(found.group("rest"))))
    # The thread whose subtree reaches `crisol_thread` (or `crisol_main` on Windows-style runs).
    roots = [i for i, n in enumerate(nodes) if n[2].startswith("Thread_")]
    chosen = None
    for k, start in enumerate(roots):
        end = roots[k + 1] if k + 1 < len(roots) else len(nodes)
        if any(nodes[j][2] in ("crisol_thread", "crisol_main") for j in range(start, end)):
            chosen = (start, end)
    if chosen is None:
        return 0, {}, {}
    start, end = chosen
    total = nodes[start][1]
    inclusive, self_counts = {}, {}
    stack = []  # [depth, symbol, count, children's counts]

    def close(entry):
        _, symbol, count, children = entry
        if count > children:
            self_counts[symbol] = self_counts.get(symbol, 0) + count - children

    for depth, count, symbol in nodes[start + 1 : end]:
        while stack and stack[-1][0] >= depth:
            close(stack.pop())
        if stack:
            stack[-1][3] += count
        if all(entry[1] != symbol for entry in stack):
            inclusive[symbol] = inclusive.get(symbol, 0) + count
        stack.append([depth, symbol, count, 0])
    while stack:
        close(stack.pop())
    return total, self_counts, inclusive


def profile(name, args, out):
    work = os.path.join(out, name)
    os.makedirs(work, exist_ok=True)
    source = os.path.join(work, name + ".js")
    shutil.copy(os.path.join(HERE, "js", name + ".js"), source)
    subprocess.run([args.crisol, "build", source], check=True, capture_output=True)
    env = dict(os.environ)
    env.setdefault("CRISOL_MAX_MEMORY", "1536")
    with open(os.path.join(work, "run.log"), "wb") as log:
        child = subprocess.Popen([os.path.join(work, name)], stdout=log, stderr=log, env=env)
        try:
            time.sleep(args.warmup)
            report_path = os.path.join(work, "sample.txt")
            subprocess.run(
                ["sample", str(child.pid), str(args.seconds), "-mayDie", "-file", report_path],
                capture_output=True,
            )
        finally:
            child.kill()
            child.wait()
    report(name, report_path, args.top)


# Where self time goes, by what the symbol is for. First match wins, so the order matters: the
# allocator before "property" (a `PropertyKey` allocates), generated code before everything.
CATEGORIES = [
    ("generated code", r"^(crisol_fn\d+_|crisol_program\b)"),
    ("malloc/free", r"malloc|_free\b|^free\b|xzm_|realloc|Counting|__rust_(alloc|dealloc|realloc)|arcinner_layout|"
                    r"Arc<str>>::drop_slow|DYLD-STUB\$\$(malloc|free)|nanov2|szone"),
    ("memcpy/memset", r"memmove|memcpy|memset|bzero"),
    ("TLS (with_runtime)", r"_tlv_get_addr|tlv_"),
    ("GC (collect, mark, sweep, stack walk)", r"Heap>::(collect|mark|sweep)|compiled_roots|walk_frames|live_at|"
                                              r"drop_glue|drop_in_place|extra_roots"),
    ("heap cell access (RefCell + generation)", r"Heap>::|Scope>::|Scope as|with_rooted|handle_of"),
    ("property lookup (keys, shapes, caches)", r"own_data|Shapes>::|PropertyKey|hashbrown|proxy_parts|property_load|"
                                               r"property_store|property_define|from_utf8|memcmp|own_slot|"
                                               r"own_property|key_text|chain_lacks|define_literal|global_load|"
                                               r"computed_load|computed_store|plain_array|element_rule|"
                                               r"is_extensible|has_slot|indexed_length|index_store|property_of|"
                                               r"hash::sip|Hasher"),
    ("numeric/coercion helpers", r"to_number|numeric_operands|bigint_numeric|coerce_primitive|crisol_(add|subtract|"
                                 r"multiply|divide|remainder|relational|bit_|shift|strict_equal|truthy|negate|"
                                 r"increment|decrement|to_numeric)|fmod|to_int32|from_number"),
    ("call machinery", r"closure_code|closure_capture|sloppy_this|call_value|create_closure|crisol_apply|"
                       r"crisol_not_a_function|construct"),
    ("regexp engine", r"regress|regexp"),
    ("JSON", r"[Jj]son"),
    ("strings/number formatting", r"Vec<u16>|wtf8|utf16|string|String|flt2dec|grisu|dragon|fmt|format|to_text|"
                                  r"concat|char_|case"),
]


def demangle(text):
    """Rust v0 symbols to paths, through the platform's `c++filt` (it reads v0 on macOS)."""
    try:
        done = subprocess.run(["c++filt"], input=text, capture_output=True, text=True, check=True)
    except (OSError, subprocess.CalledProcessError):
        return text
    return done.stdout


def report(name, report_path, top):
    with open(report_path, encoding="utf-8", errors="replace") as f:
        total, self_counts, inclusive = program_thread(demangle(f.read()))
    total = total or 1
    generated = sum(c for s, c in self_counts.items() if GENERATED.match(s))
    print(f"== {name}: {total} samples on the program thread; self time in generated code "
          f"{100 * generated / total:.1f}%, in the runtime and libc {100 * (total - generated) / total:.1f}%")
    buckets = {}
    for symbol, count in self_counts.items():
        label = next((label for label, pattern in CATEGORIES if re.search(pattern, symbol)), "other")
        buckets[label] = buckets.get(label, 0) + count
    print("  by category (self):")
    for label, count in sorted(buckets.items(), key=lambda kv: -kv[1]):
        print(f"  {100 * count / total:6.2f}  {label}")
    print("  self%   incl%  symbol")
    for symbol, count in sorted(self_counts.items(), key=lambda kv: -kv[1])[:top]:
        print(f"{100 * count / total:6.2f}  {100 * inclusive.get(symbol, 0) / total:6.2f}  {symbol[:120]}")
    print()


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--crisol", required=True)
    p.add_argument("--seconds", type=int, default=5)
    p.add_argument("--warmup", type=float, default=0.3, help="seconds to let startup pass first")
    p.add_argument("--top", type=int, default=25)
    p.add_argument("--out", default="")
    p.add_argument("--report", action="store_true", help="re-read the reports already in --out; run nothing")
    p.add_argument("programs", nargs="+")
    args = p.parse_args()
    if args.report:
        for name in args.programs:
            report(name, os.path.join(args.out, name, "sample.txt"), args.top)
        return
    if sys.platform != "darwin":
        sys.exit("profile.py uses macOS's `sample`; on Linux use `perf record -g` on the built binary")
    out = args.out or tempfile.mkdtemp(prefix="crisol-profile-")
    for name in args.programs:
        profile(name, args, out)
    print(f"raw reports, binaries and objects: {out}")


if __name__ == "__main__":
    main()

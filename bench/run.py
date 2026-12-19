#!/usr/bin/env python3
"""The M13 benchmark: crisol against QuickJS and Node.js on the programs in bench/js.

Per program: build it with crisol (timed), run it once on every engine and require the three
outputs to be identical, then run each engine --runs times, round-robin so drift on the machine
lands on all three alike. Each run goes through a small C helper (rusage.c) that forks the command,
times it and reads its rusage through wait4: the figure /usr/bin/time prints, with no output format
to parse, and without this Python process's own RSS, which Linux carries across exec (D-460).

Writes results.json and results.tsv to --out, and a markdown table to --summary (default
$GITHUB_STEP_SUMMARY). Exits non-zero if any program failed to build, failed to run, or printed
something different on one engine. Standard library only, so a bare runner can run it.

    python3 bench/run.py --crisol target/release/crisol --qjs qjs --node node --runs 5
"""

import argparse
import json
import os
import re
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
PROGRAMS = os.path.join(HERE, "js")
ENGINES = ("crisol", "qjs", "node")
SCALE_LINE = re.compile(r"^const SCALE = \d+;$", re.MULTILINE)
# The measuring helper (rusage.c), compiled into the work directory by main().
RUSAGE = None


def parse_args():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--crisol", required=True, help="the crisol CLI; libcrisol_abi.a must sit next to it")
    p.add_argument("--qjs", default="qjs", help="the QuickJS CLI")
    p.add_argument("--node", default="node", help="the Node.js binary")
    p.add_argument("--runs", type=int, default=5, help="timed runs per engine per program")
    p.add_argument("--only", default="", help="comma-separated program names (without .js)")
    p.add_argument(
        "--scale",
        type=int,
        default=None,
        help="replace every program's SCALE with this (a smoke run; the numbers are then not comparable)",
    )
    p.add_argument("--timeout", type=float, default=300.0, help="seconds before one run is killed")
    p.add_argument("--out", default="bench-results", help="directory for results.json / results.tsv")
    p.add_argument("--summary", default=os.environ.get("GITHUB_STEP_SUMMARY", ""), help="markdown file to append to")
    p.add_argument("--label", default="", help="platform name for the report heading")
    p.add_argument("--profile", default="release", help="which cargo profile built --crisol, for the report")
    return p.parse_args()


def build_rusage(work):
    """Compiles bench/rusage.c, the helper every measured command runs under, into the work directory.

    Why a helper at all: on Linux ru_maxrss survives execve, so a child forked from this Python
    process reports at least Python's own peak RSS (about 15 MiB) whatever it exec'd. The helper's
    child is forked from a process of a few hundred KiB instead. See rusage.c and D-460.
    """
    helper = os.path.join(work, "rusage")
    compiler = os.environ.get("CC", "cc")
    subprocess.run([compiler, "-O2", "-o", helper, os.path.join(HERE, "rusage.c")], check=True)
    return helper


def run(argv, stdout_path, timeout):
    """Runs argv to completion under the rusage helper.

    Returns (exit status, wall seconds, peak RSS bytes, timed out). Wall time and RSS are the
    helper's measurement of its own child, so neither includes this process or the helper.
    """
    result_path = stdout_path + ".rusage"
    if os.path.exists(result_path):
        os.remove(result_path)
    with open(stdout_path, "wb") as out:
        # A session of its own, so a timeout kills the measured command along with the helper.
        proc = subprocess.Popen(
            [RUSAGE, result_path] + list(argv), stdout=out, stderr=subprocess.STDOUT, start_new_session=True
        )
        killed = []

        def kill():
            killed.append(True)
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass

        timer = threading.Timer(timeout, kill)
        timer.start()
        try:
            proc.wait()
        finally:
            timer.cancel()
    if killed or proc.returncode != 0 or not os.path.exists(result_path):
        return (proc.returncode or -1), 0.0, 0, bool(killed)
    with open(result_path, encoding="ascii") as f:
        status, wall_ns, rss = (int(x) for x in f.read().split())
    os.remove(result_path)
    return os.waitstatus_to_exitcode(status), wall_ns / 1e9, rss, False


def version(argv):
    try:
        done = subprocess.run(argv, capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return "unknown"
    text = (done.stdout + done.stderr).strip()
    found = re.search(r"version\s+(\S+)", text)
    return found.group(1) if found else (text.splitlines()[0] if text else "unknown")


def program_names(only):
    names = sorted(f[:-3] for f in os.listdir(PROGRAMS) if f.endswith(".js"))
    if only:
        wanted = [n.strip() for n in only.split(",") if n.strip()]
        missing = [n for n in wanted if n not in names]
        if missing:
            sys.exit(f"no such program: {', '.join(missing)}")
        names = wanted
    # hello first: it is the startup floor the others are read against.
    return sorted(names, key=lambda n: (n != "hello", n))


def stage(name, work, scale):
    """Copies a program into the work directory, with SCALE replaced when asked."""
    with open(os.path.join(PROGRAMS, name + ".js"), encoding="utf-8") as f:
        text = f.read()
    if scale is not None:
        text = SCALE_LINE.sub(f"const SCALE = {scale};", text)
    path = os.path.join(work, name + ".js")
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)
    return path


def read(path):
    with open(path, "rb") as f:
        return f.read()


def bench_one(name, args, work):
    source = stage(name, work, args.scale)
    binary = os.path.join(work, name)
    record = {"program": name, "status": "ok", "detail": "", "engines": {}}
    log = os.path.join(work, name + ".build.log")

    status, compile_s, build_rss, timed_out = run([args.crisol, "build", source], log, args.timeout)
    record["compile_s"] = compile_s
    record["compile_rss"] = build_rss
    if status != 0 or timed_out or not os.path.isfile(binary):
        record["status"] = "build-failed"
        record["detail"] = read(log).decode("utf-8", "replace")[-2000:]
        return record
    record["binary_bytes"] = os.path.getsize(binary)

    argv = {"crisol": [binary], "qjs": [args.qjs, source], "node": [args.node, source]}

    # The correctness gate, which doubles as one warm-up run per engine.
    outputs = {}
    for engine in ENGINES:
        path = os.path.join(work, f"{name}.{engine}.out")
        status, _, _, timed_out = run(argv[engine], path, args.timeout)
        outputs[engine] = read(path)
        # `crisol build` makes a script print its completion value, as a REPL does (cli/src/build.rs).
        # Every program here ends in a `log(...)` call, whose value is `undefined`, so that is one
        # extra last line the other two engines do not print. Drop exactly that line and nothing else.
        if engine == "crisol" and outputs[engine].endswith(b"\nundefined\n"):
            outputs[engine] = outputs[engine][: -len(b"undefined\n")]
        if status != 0 or timed_out:
            record["status"] = f"{engine}-failed"
            why = "timed out" if timed_out else f"exit {status}"
            record["detail"] = f"{engine} {why}: " + outputs[engine].decode("utf-8", "replace")[-2000:]
            return record
    record["output"] = outputs["node"].decode("utf-8", "replace").strip()
    if len(set(outputs.values())) != 1:
        record["status"] = "mismatch"
        record["detail"] = "; ".join(
            f"{e}={outputs[e].decode('utf-8', 'replace').strip()!r}" for e in ENGINES
        )
        return record

    samples = {e: {"wall": [], "rss": []} for e in ENGINES}
    scratch = os.path.join(work, name + ".timed.out")
    for _ in range(args.runs):
        for engine in ENGINES:
            status, wall, rss, timed_out = run(argv[engine], scratch, args.timeout)
            if status != 0 or timed_out:
                record["status"] = f"{engine}-failed"
                record["detail"] = f"{engine} failed during a timed run"
                return record
            samples[engine]["wall"].append(wall)
            samples[engine]["rss"].append(rss)

    for engine in ENGINES:
        wall = samples[engine]["wall"]
        rss = samples[engine]["rss"]
        record["engines"][engine] = {
            "median_s": statistics.median(wall),
            "min_s": min(wall),
            "max_s": max(wall),
            "peak_rss": max(rss),
            "samples_s": wall,
        }
    return record


def ratio(numerator, denominator):
    return numerator / denominator if denominator > 0 else float("nan")


def geomean(values):
    values = [v for v in values if v > 0 and v == v]
    if not values:
        return float("nan")
    return statistics.geometric_mean(values)


def mib(n):
    return f"{n / (1024 * 1024):.1f}"


def markdown(meta, records):
    lines = [f"## crisol vs QuickJS vs Node.js — {meta['label'] or meta['platform']}", ""]
    lines.append(
        f"crisol `{meta['commit']}` ({meta['profile']}) · QuickJS {meta['qjs_version']} · Node.js {meta['node_version']} · "
        f"{meta['runs']} timed runs per engine, median (min) wall time · "
        f"speed-up = other engine's median ÷ crisol's, so above 1 means crisol is faster"
    )
    if meta["scale"] is not None:
        lines.append("")
        lines.append(f"**SCALE overridden to {meta['scale']}: a smoke run, not a measurement.**")
    lines += [
        "",
        "| program | crisol | qjs | node | vs qjs | vs node | crisol RSS MiB | qjs RSS | node RSS | compile s | binary KiB |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for r in records:
        if r["status"] != "ok":
            lines.append(f"| {r['program']} | **{r['status']}** | | | | | | | | | |")
            continue
        e = r["engines"]
        c, q, n = e["crisol"], e["qjs"], e["node"]
        lines.append(
            "| {p} | {c:.3f} ({cm:.3f}) | {q:.3f} ({qm:.3f}) | {n:.3f} ({nm:.3f}) | {vq:.2f}x | {vn:.2f}x "
            "| {cr} | {qr} | {nr} | {ct:.2f} | {kb:.0f} |".format(
                p=r["program"],
                c=c["median_s"],
                cm=c["min_s"],
                q=q["median_s"],
                qm=q["min_s"],
                n=n["median_s"],
                nm=n["min_s"],
                vq=ratio(q["median_s"], c["median_s"]),
                vn=ratio(n["median_s"], c["median_s"]),
                cr=mib(c["peak_rss"]),
                qr=mib(q["peak_rss"]),
                nr=mib(n["peak_rss"]),
                ct=r["compile_s"],
                kb=r["binary_bytes"] / 1024,
            )
        )
    work = [r for r in records if r["status"] == "ok" and r["program"] != "hello"]
    if work:
        vq = geomean([ratio(r["engines"]["qjs"]["median_s"], r["engines"]["crisol"]["median_s"]) for r in work])
        vn = geomean([ratio(r["engines"]["node"]["median_s"], r["engines"]["crisol"]["median_s"]) for r in work])
        lines += [
            "",
            f"**Geometric mean speed-up over {len(work)} programs (hello excluded): "
            f"{vq:.2f}x vs QuickJS, {vn:.2f}x vs Node.js.** "
            f"ROADMAP §7's bar after M13 is 2x QuickJS.",
        ]
    bad = [r for r in records if r["status"] != "ok"]
    if bad:
        lines += ["", "### Failures", ""]
        for r in bad:
            detail = r["detail"].replace("\n", " ")[:500]
            lines.append(f"- `{r['program']}`: {r['status']} — {detail}")
    return "\n".join(lines) + "\n"


def tsv(meta, records):
    head = [
        "platform", "program", "status", "engine", "median_s", "min_s", "max_s", "peak_rss_bytes",
        "compile_s", "binary_bytes", "output",
    ]
    rows = ["\t".join(head)]
    for r in records:
        for engine in ENGINES:
            e = r["engines"].get(engine)
            rows.append("\t".join(str(x) for x in [
                meta["label"] or meta["platform"],
                r["program"],
                r["status"],
                engine,
                f"{e['median_s']:.6f}" if e else "",
                f"{e['min_s']:.6f}" if e else "",
                f"{e['max_s']:.6f}" if e else "",
                e["peak_rss"] if e else "",
                f"{r['compile_s']:.6f}" if engine == "crisol" and "compile_s" in r else "",
                r.get("binary_bytes", "") if engine == "crisol" else "",
                r.get("output", ""),
            ]))
    return "\n".join(rows) + "\n"


def main():
    args = parse_args()
    if shutil.which(args.crisol) is None and not os.path.isfile(args.crisol):
        sys.exit(f"crisol not found: {args.crisol}")
    args.crisol = os.path.abspath(args.crisol) if os.path.isfile(args.crisol) else shutil.which(args.crisol)
    for tool in ("qjs", "node"):
        if shutil.which(getattr(args, tool)) is None:
            sys.exit(f"{tool} not found: {getattr(args, tool)}")

    commit = subprocess.run(
        ["git", "-C", HERE, "rev-parse", "--short", "HEAD"], capture_output=True, text=True
    ).stdout.strip()
    meta = {
        "label": args.label,
        "platform": f"{sys.platform} {os.uname().machine}",
        "commit": commit or "unknown",
        "qjs_version": version([args.qjs, "-h"]),
        "node_version": version([args.node, "--version"]),
        "runs": args.runs,
        "scale": args.scale,
        "profile": args.profile,
    }

    os.makedirs(args.out, exist_ok=True)
    records = []
    global RUSAGE
    with tempfile.TemporaryDirectory(prefix="crisol-bench-") as work:
        RUSAGE = build_rusage(work)
        for name in program_names(args.only):
            print(f"== {name}", flush=True)
            record = bench_one(name, args, work)
            records.append(record)
            if record["status"] == "ok":
                e = record["engines"]
                print(
                    "   " + "  ".join(f"{k} {e[k]['median_s']:.3f}s" for k in ENGINES)
                    + f"  compile {record['compile_s']:.2f}s  output {record['output']!r}",
                    flush=True,
                )
            else:
                print(f"   {record['status']}: {record['detail'][:1000]}", flush=True)

    with open(os.path.join(args.out, "results.json"), "w", encoding="utf-8") as f:
        json.dump({"meta": meta, "results": records}, f, indent=2)
    with open(os.path.join(args.out, "results.tsv"), "w", encoding="utf-8") as f:
        f.write(tsv(meta, records))
    report = markdown(meta, records)
    with open(os.path.join(args.out, "summary.md"), "w", encoding="utf-8") as f:
        f.write(report)
    if args.summary:
        with open(args.summary, "a", encoding="utf-8") as f:
            f.write(report)
    print(report)
    return 1 if any(r["status"] != "ok" for r in records) else 0


if __name__ == "__main__":
    sys.exit(main())

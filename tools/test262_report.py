#!/usr/bin/env python3
"""The whole-corpus test262 report: this run against the last green one, case by case.

Reads the run's `all.tsv` (one line per case: outcome, path, reason, step, milliseconds, detail,
shard — written by `cli/tests/test262.rs` and tagged with its shard by `ci.yml`) and, when there is
one, the baseline run's. Every case that is not a pass is classified by *why it is new*, which is
what says where to look:

- **regression** — passed in the baseline, fails now, and test262 did not touch the file: a crisol
  change broke it. The crisol commits since the baseline are listed.
- **upstream-changed** — passed in the baseline, fails now, and test262 modified or renamed the file
  in between: read the upstream diff first.
- **new-upstream** — a case test262 added since the baseline, failing: a feature or edge crisol has
  not met yet.
- **new-path** — a case the baseline did not have, where the upstream diff is not known.
- **still-failing** — failed in the baseline too.
- **missing** — in the baseline, absent now, and not deleted upstream: a shard died or lost results.

For each it prints the step the case reached (parse, compile, link, run, throw, async, timeout, oom,
signal, exit), the time, the shard (to re-run alone with `whole_corpus_only_shard`) and the whole
detail, plus how to reproduce it. Exits 1 if anything is not a pass or any shard is missing, so the
run goes red; writes `report.md` and `failures.tsv` to `--out` and appends to `--summary`.
"""

import argparse
import collections
import os
import sys

CLASS_ORDER = [
    ("regression", "Regressions — passed before, test262 file unchanged: a crisol change broke it"),
    ("upstream-changed", "Upstream changed the case, and it fails now"),
    ("new-upstream", "New upstream cases that fail"),
    ("new-path", "Cases the baseline did not have (upstream diff unknown) that fail"),
    ("missing", "Missing — in the baseline, absent now, not deleted upstream (a lost shard?)"),
    ("still-failing", "Still failing — failed in the baseline as well"),
]
SUMMARY_ROWS = 150  # per class in the step summary (GitHub caps it at 1 MiB); report.md has all


def load(path):
    """Path → (outcome, reason, step, millis, detail, shard); a path seen twice keeps a failure."""
    cases = {}
    if not path or not os.path.isfile(path):
        return cases
    with open(path, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            fields = line.rstrip("\n").split("\t")
            if len(fields) < 2:
                continue
            fields += [""] * (7 - len(fields))
            outcome, case, reason, step, millis, detail, shard = fields[:7]
            if case in cases and cases[case][0] != "PASS":
                continue
            cases[case] = (outcome, reason, step, millis, detail, shard)
    return cases


def upstream_changes(path):
    """`git diff --name-status -M` output → (added, modified, deleted, renamed-to) sets, paths under test/."""
    added, modified, deleted, renamed = set(), set(), set(), {}
    if not path or not os.path.isfile(path):
        return None
    with open(path, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            parts = line.rstrip("\n").split("\t")
            if not parts or not parts[0]:
                continue
            status = parts[0][0]
            strip = lambda name: name[len("test/"):] if name.startswith("test/") else None
            if status == "R" and len(parts) >= 3:
                old, new = strip(parts[1]), strip(parts[2])
                if new:
                    renamed[new] = old
                if old:
                    deleted.add(old)
                continue
            name = strip(parts[-1])
            if not name:
                continue
            {"A": added, "M": modified, "D": deleted}.get(status, modified).add(name)
    return added, modified, deleted, renamed


def cell(text, limit=None):
    text = (text or "").replace("|", "\\|").replace("`", "'")
    if limit and len(text) > limit:
        text = text[: limit - 1] + "…"
    return text


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--current", required=True)
    parser.add_argument("--baseline")
    parser.add_argument("--upstream-diff")
    parser.add_argument("--commits", help="`git log --oneline` of crisol since the baseline")
    parser.add_argument("--test262-sha", default="")
    parser.add_argument("--baseline-test262-sha", default="")
    parser.add_argument("--crisol-sha", default="")
    parser.add_argument("--baseline-crisol-sha", default="")
    parser.add_argument("--baseline-run", default="", help="URL of the baseline run")
    parser.add_argument("--run", default="", help="URL of this run")
    parser.add_argument("--repo", default="WertCore/crisol")
    parser.add_argument("--ref", default="main", help="the crisol ref this run measured")
    parser.add_argument("--shards", type=int, default=0)
    parser.add_argument("--missing-shards", default="", help="comma-separated shard indexes with no results")
    parser.add_argument("--partial", action="store_true",
                        help="only some shards ran: cases absent from this run are not reported missing")
    parser.add_argument("--out", required=True)
    parser.add_argument("--summary")
    args = parser.parse_args()

    current = load(args.current)
    baseline = load(args.baseline)
    diff = upstream_changes(args.upstream_diff)
    added, modified, deleted, renamed = diff if diff else (set(), set(), set(), {})

    rows = collections.defaultdict(list)
    for case, (outcome, reason, step, millis, detail, shard) in sorted(current.items()):
        if outcome == "PASS":
            continue
        before = baseline.get(case)
        if before is None and case in renamed:
            before = baseline.get(renamed[case])
        if before is None:
            if not baseline:
                kind = "still-failing"
            elif diff is None:
                kind = "new-path"
            elif case in added or case in renamed:
                kind = "new-upstream"
            else:
                kind = "new-path"
        elif before[0] == "PASS":
            kind = "upstream-changed" if case in modified or case in renamed else "regression"
        else:
            kind = "still-failing"
        rows[kind].append((case, outcome, reason, step, millis, detail, shard))
    if baseline and not args.partial:
        for case, before in sorted(baseline.items()):
            if case in current or case in deleted:
                continue
            if any(old == case for old in renamed.values()):
                continue
            rows["missing"].append((case, "MISSING", f"was {before[0]} in the baseline", "", "", "", ""))
    fixed = sorted(
        case for case, before in baseline.items()
        if before[0] != "PASS" and current.get(case, ("",))[0] == "PASS"
    )

    total = len(current)
    passed = sum(1 for value in current.values() if value[0] == "PASS")
    base_total = len(baseline)
    base_passed = sum(1 for value in baseline.values() if value[0] == "PASS")
    outcomes = collections.Counter(value[0] for value in current.values())
    steps = collections.Counter(value[2] or "?" for value in current.values() if value[0] != "PASS")
    missing_shards = [shard for shard in args.missing_shards.split(",") if shard.strip()]
    bad = sum(len(rows[kind]) for kind, _ in CLASS_ORDER)
    green = bad == 0 and not missing_shards and total > 0

    def link(case):
        if args.test262_sha:
            return f"[{cell(case)}](https://github.com/tc39/test262/blob/{args.test262_sha}/test/{case})"
        return cell(case)

    def short(sha):
        return sha[:10] if sha else "unknown"

    out = []
    pct = 100 * passed / total if total else 0.0
    out.append(f"# test262 whole corpus — {'GREEN' if green else 'RED'}")
    out.append("")
    out.append(f"**{passed:,} / {total:,} pass ({pct:.3f}%)**"
               + (f" — baseline {base_passed:,} / {base_total:,}" if baseline else " — no baseline run found"))
    out.append("")
    out.append("| | this run | baseline |")
    out.append("|---|---|---|")
    out.append(f"| crisol | `{short(args.crisol_sha)}` ({cell(args.ref)}) | `{short(args.baseline_crisol_sha)}` |")
    out.append(f"| tc39/test262 | `{short(args.test262_sha)}` | `{short(args.baseline_test262_sha)}` |")
    out.append(f"| run | {args.run or '—'} | {args.baseline_run or '—'} |")
    out.append("")
    out.append("| outcome | cases |")
    out.append("|---|---|")
    for outcome, count in outcomes.most_common():
        out.append(f"| {outcome} | {count:,} |")
    out.append("")
    out.append("| what is new | cases |")
    out.append("|---|---|")
    for kind, title in CLASS_ORDER:
        out.append(f"| {kind} | {len(rows[kind]):,} |")
    out.append(f"| fixed since the baseline | {len(fixed):,} |")
    if diff is not None:
        out.append(f"| upstream: added / modified / renamed / deleted | "
                   f"{len(added)} / {len(modified)} / {len(renamed)} / {len(deleted - set(renamed.values()))} |")
    else:
        out.append("| upstream diff | not available (the baseline did not record its test262 SHA) |")
    out.append("")
    if missing_shards:
        out.append(f"**Shards with no results: {', '.join(missing_shards)} of {args.shards}.** Their cases are "
                   "not measured — re-run them with `whole_corpus_only_shard`.")
        out.append("")
    if steps:
        out.append("### Where the failures stopped")
        out.append("")
        out.append("| step | cases | meaning |")
        out.append("|---|---|---|")
        meaning = {
            "harness": "the case or its includes/fixtures could not be assembled",
            "parse": "crisol's parser (or a negative case that parsed when it should not have)",
            "compile": "lowering/codegen refused or failed (the detail names the construct)",
            "link": "the system linker failed (the detail is its last line)",
            "run": "ran and exited 0, but the case's own check (negative/async) was not met",
            "throw": "ran and threw — the assertion or error message is the detail",
            "async": "an async case did not print AsyncTestComplete (its failure line is the detail)",
            "timeout": "killed at the per-case time limit",
            "oom": "hit the per-program memory limit (exit 75)",
            "signal": "died on a signal — a crisol bug; the detail has the signal and stderr's last lines",
            "exit": "exited with an unexpected code — stderr's last lines are the detail",
            "spawn": "the built program could not be started",
        }
        for step, count in steps.most_common():
            out.append(f"| {step} | {count:,} | {meaning.get(step, '')} |")
        out.append("")

    full = list(out)
    for kind, title in CLASS_ORDER:
        if not rows[kind]:
            continue
        section = [f"## {title} ({len(rows[kind]):,})", ""]
        section.append("| # | case | outcome | step | ms | shard | reason | detail |")
        section.append("|---|---|---|---|---|---|---|---|")
        lines = []
        for index, (case, outcome, reason, step, millis, detail, shard) in enumerate(rows[kind], 1):
            lines.append(f"| {index} | {link(case)} | {outcome} | {cell(step)} | {cell(millis)} | {cell(shard)} | "
                         f"{cell(reason, 120)} | {cell(detail, 400)} |")
        full += section + lines + [""]
        out += section + lines[:SUMMARY_ROWS]
        if len(lines) > SUMMARY_ROWS:
            out.append(f"| … | {len(lines) - SUMMARY_ROWS:,} more in the `report.md` artifact | | | | | | |")
        out.append("")
    if fixed:
        section = [f"## Fixed since the baseline ({len(fixed):,})", ""]
        section += [f"- {link(case)}" for case in fixed]
        full += section + [""]
        out += section[: SUMMARY_ROWS + 2] + [""]

    if bad or missing_shards:
        repro = [
            "## Reproducing",
            "",
            "One case locally (from the crisol checkout, with test262 checked out at the SHA above):",
            "",
            "```sh",
            f"git -C ../test262 checkout {args.test262_sha or '<sha>'}",
            "cargo build -p crisol-abi",
            "CRISOL_TEST262_ROOT=../test262 CRISOL_REQUIRE_TEST262=1 CRISOL_TEST262_SCOPE=all \\",
            "  CRISOL_TEST262_FILTER=<path from the table> CRISOL_TEST262_RESULTS=/tmp/r.tsv \\",
            "  cargo test -p crisol --test test262 -- --nocapture",
            "```",
            "",
            "The same run on CI, for one shard (the `shard` column) at the same test262 commit:",
            "",
            "```sh",
            f"gh workflow run ci.yml -R {args.repo} --ref {args.ref} -f whole_corpus_shards={args.shards or 48} "
            f"-f whole_corpus_only_shard=<shard> -f test262_ref={args.test262_sha or '<sha>'}",
            "```",
            "",
        ]
        if rows["upstream-changed"] or rows["new-upstream"]:
            repro += [
                "Upstream's change to a case: "
                f"`git -C ../test262 diff {short(args.baseline_test262_sha)} {short(args.test262_sha)} -- test/<path>`",
                "",
            ]
        full += repro
        out += repro
    if args.commits and os.path.isfile(args.commits):
        with open(args.commits, encoding="utf-8", errors="replace") as handle:
            commits = [line.rstrip("\n") for line in handle if line.strip()]
        section = [f"## crisol commits since the baseline ({len(commits)})", ""]
        section += [f"- `{cell(line)}`" for line in commits[:200]]
        if len(commits) > 200:
            section.append(f"- … {len(commits) - 200} more")
        full += section + [""]
        out += section + [""]

    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "report.md"), "w", encoding="utf-8") as handle:
        handle.write("\n".join(full) + "\n")
    with open(os.path.join(args.out, "failures.tsv"), "w", encoding="utf-8") as handle:
        handle.write("class\tpath\toutcome\tstep\tmillis\tshard\treason\tdetail\n")
        for kind, _ in CLASS_ORDER:
            for case, outcome, reason, step, millis, detail, shard in rows[kind]:
                handle.write("\t".join([kind, case, outcome, step, millis, shard, reason, detail]) + "\n")
    if args.summary:
        with open(args.summary, "a", encoding="utf-8") as handle:
            handle.write("\n".join(out) + "\n")

    for kind, _ in CLASS_ORDER:
        if rows[kind]:
            print(f"::error title=test262 {kind}::{len(rows[kind])} case(s); first: {rows[kind][0][0]} "
                  f"({rows[kind][0][3]}: {rows[kind][0][5][:150]})")
    if missing_shards:
        print(f"::error title=test262 shards::no results from shard(s) {', '.join(missing_shards)}")
    print(f"test262: {passed}/{total} pass; " + ", ".join(f"{kind} {len(rows[kind])}" for kind, _ in CLASS_ORDER)
          + f", fixed {len(fixed)}")
    return 0 if green else 1


if __name__ == "__main__":
    sys.exit(main())

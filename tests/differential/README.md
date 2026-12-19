# differential

Identical programs run through the AOT path, dev-mode QuickJS and Node.js, with their output compared. §M14. Per DECISIONS D-03, any divergence between the AOT and interpreter paths is a P0. The design is D-457.

| Path | What |
|---|---|
| `corpus/*.js` | The hand-written programs, one feature area each |
| `corpus/*.expected` | The reference for a program no engine here can run as one, written from its specification |
| `runners/node.js` | Runs a program under Node, the reference |
| `runners/quickjs.mjs` | Runs a program under a standalone `qjs`, the dev-mode stand-in |
| `known-divergences.txt` | Open AOT bugs the suite has found, each with its reason |
| `../support/jsgen.rs` | The seeded random program generator |
| `../../cli/tests/differential.rs` | The harness |

## Running it

```sh
cargo build -p crisol-abi        # the runtime a compiled program links; `cargo test` does not build it
CRISOL_DIFFERENTIAL=1 cargo test -p crisol --test differential -- --nocapture
```

That runs the corpus and 50 generated programs (seeds 1..=50). It is off without
`CRISOL_DIFFERENTIAL`, and skips when there is no `node` or runtime archive;
`CRISOL_REQUIRE_DIFFERENTIAL=1` makes either absence a failure. The other knobs are in the
harness's module documentation: `CRISOL_DIFF_GENERATED`, `CRISOL_DIFF_SEED`, `CRISOL_DIFF_SEEDS`,
`CRISOL_DIFF_FILTER`, `CRISOL_DIFF_GC_STRESS`, `CRISOL_DIFF_JOBS`, `CRISOL_DIFF_EMIT`, and more.

A diverging program and its diff are written to `target/tmp/differential-failures/`. A generated
program's first line names its seed, and `CRISOL_DIFF_SEEDS=<seed>` runs exactly that one again.
`CRISOL_DIFF_EMIT=<dir> CRISOL_DIFF_GENERATED=1000` writes a thousand generated programs to a
directory without running anything.

## The legs

- **aot**: `crisol::build::build_script`, then the binary. Optionally run a second time under
  `CRISOL_GC_STRESS=1`.
- **node**: the reference.
- **interp**: crisol's dev mode does not exist yet (`crisol dev` is M17), so this leg is a standalone
  QuickJS, the engine `rquickjs` embeds. Its divergences are reported and do not fail the run: they
  belong to QuickJS, and nothing here can fix them. Absent unless `qjs` is on `PATH` (or
  `CRISOL_DIFF_QJS` names it).

## What is compared

Every leg runs the program as an ECMAScript **Script** and implements crisol's entry-point protocol:

- `print(value)` writes one line: primitives as `String` gives them, a BigInt with a trailing `n`,
  and anything else as `[unprintable]`. `console` is not ECMAScript and crisol has none, so programs
  do not use it.
- An uncaught throw is `uncaught: <description>` on stderr and exit status 1, reported after the
  microtask queue has drained (a script's), or at once (a timer's or `queueMicrotask` callback's). Only the description's leading kind is compared (the text before
  the first `": "`, an error's `name`). Engine error messages differ between every pair of engines,
  so a program that cares about a message catches the error and prints it.
- The script's completion value is not compared. crisol prints its program's result after the
  run, and for a Script that is always `undefined`. What a host does with a completion value is up
  to the host, so the harness drops that line.
- A program crisol refuses to parse counts as `uncaught SyntaxError`. Any other build failure is a
  divergence of its own (`refused`).
- **A corpus program with a `<name>.expected` file beside it is compared against that file**, and
  Node and QuickJS do not run it (D-465). That is how the `event-loop-raf-*` programs are checked:
  neither engine has `requestAnimationFrame`, so their reference is written from the HTML standard,
  in the form the harness renders a run — the output lines, then `[end] completed` or
  `[end] uncaught <kind>`. A rAF shim in Node was rejected because it cannot be faithful: HTML
  drains the microtasks between two callbacks of one frame, and Node drains only between
  macrotasks, where its timers can run.

## Writing a program for it

The output must be the same from any conforming engine, so a program avoids anything the
specification leaves to the implementation or the host:

- No clock, no randomness, no host API: `Date.now`, local-time `Date` methods, `Math.random`,
  `console`.
- Timers and `queueMicrotask` (D-461) are compared, with care. A timer handle is a number in crisol
  and a `Timeout` in Node, and a timer callback's `this` is the global object in crisol and the
  `Timeout` in Node, so a program never prints either. Its output must not depend on how long code
  takes: timers whose relative order depends on their delays are set in the same turn, or tens of
  milliseconds apart. A throw from a timer or `queueMicrotask` callback is an uncaught error
  reported at once, and a script that throws runs none of its timers.
- `requestAnimationFrame` (D-465) only in a program with an `.expected` file. A frame comes from a
  60 Hz clock, so nothing may race a zero-delay timer against a frame (a browser does not order
  those either): anchor timers to frames by setting them in a callback, or keep them hundreds of
  milliseconds apart.
- No approximated maths: `Math.sin`, `exp`, `log`, `pow`/`**` with non-integer or negative exponents.
  V8 gives `10 ** -5` as `0.000009999999999999999`.
- No implementation-defined text: error messages, `stack`, `Function.prototype.toString`,
  `toLocale*`, `localeCompare`, `Number#toString(radix)` of a non-integer.
- No inconsistent sort comparators.

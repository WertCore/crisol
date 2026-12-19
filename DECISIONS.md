# Crisol — Decisions

Load-bearing choices. Changing one of these means rewriting a large amount of work, so
each is recorded with the alternatives that were rejected and the consequences that were
accepted at the time.

**Format:** every decision gets a stable `D-nn` id, a status, and a record of what it costs
us. Append new decisions; do not renumber. When a decision is reversed, mark it
`Superseded by D-nn` and leave the original text in place — the reasoning is the valuable
part, not the conclusion.

Status values: `Accepted` · `Provisional` (may change once measured) · `Superseded`.

---

## D-01 — Garbage collection: precise mark-sweep with Cranelift stack maps

**Status:** Accepted (ROADMAP §2.1) · **Affects:** M9, M11, M13, M16, M19

JavaScript needs a tracing GC. Closures capture, objects cycle, promise chains form graphs.
AOT compilation does not remove this requirement.

Precise mark-sweep with compiler-emitted stack maps, using Cranelift's `r64` reference type
and safepoint support. Generational collection with a bump-allocated nursery comes later.

**Rejected — conservative (Boehm-style).** Fast to adopt, but leaks unpredictably, and
scanning the Rust stack for false pointers gets worse the more Rust code holds JS values.
The product claim is native memory efficiency; a leaky collector undermines it.

**Rejected — reference counting.** Pathological with closures and cycles. Needs a cycle
collector anyway, which is most of a tracing GC with extra steps.

**Consequences accepted:**

- Every heap-allocated JS value lives behind a `GcRef` handle, never a raw pointer.
- Native (Rust) code holding JS values roots them explicitly via a shadow stack.
- Codegen emits safepoints at calls, loop back-edges, and allocations.
- The FFI boundary is the hardest part and is designed in M9, before any host API work.

---

## D-02 — Codegen backend: Cranelift

**Status:** Accepted (ROADMAP §2.2) · **Affects:** M13, M20, M22

Pure Rust, compiles fast (which the dev loop needs), and has explicit safepoint and stack
map support designed for GC'd languages. That last point is decisive.

**Rejected — LLVM.** Better optimizer, but a heavy dependency, slow builds, and GC stack map
support that is workable but unpleasant.

**Rejected — compile to C.** What Static Hermes does, and it buys portability cheaply. But
precise GC stack maps through a C compiler are awkward, and build times get worse, not
better.

**Required design consequence:** codegen sits behind a `Backend` trait from M13. If M20
benchmarks show the optimizer is the bottleneck, add an LLVM backend for release builds and
keep Cranelift for dev builds — the same split rustc uses. Do not add a second backend
before benchmarks demand it; the GC statepoint work is the expensive part.

Cranelift target coverage (x64, aarch64) satisfies every platform in §1 including iOS and
Android arm64.

---

## D-03 — Dev builds interpret; release builds compile

**Status:** Accepted (ROADMAP §2.3) · **Affects:** M14, M16, M17

AOT compilation plus native linking takes seconds to minutes. Web developers expect
sub-second hot reload. These are irreconcilable, so there are two modes:

- `dev` — QuickJS via `rquickjs`, driving the same DOM host API. Fast iteration, HMR, real
  React DevTools.
- `release` — AOT compiled, no interpreter in the binary.

The no-interpreter promise applies to shipped artifacts, which is the only place users care
about it.

**Cost accepted:** two execution paths that must agree. Mitigated by the differential test
suite in M14, which runs the same programs through both and compares. Any divergence is a
P0 bug.

---

## D-04 — Don't write what already exists

**Status:** Accepted (ROADMAP §2.4) · **Affects:** everything

| Need | Use | Not |
|---|---|---|
| JS/TS/JSX parsing, scopes, symbols | `oxc` | hand-written parser |
| Module resolution | `oxc_resolver` | custom |
| CSS parsing | `lightningcss` | custom |
| Selector matching + cascade | `selectors` (Servo) | custom |
| HTML parsing | `html5ever` | custom |
| Flexbox/grid/block layout | `taffy` | custom |
| Text shaping | `swash` + `rustybuzz` via `cosmic-text` | custom |
| Glyph atlas + GPU text | `glyphon` | custom |
| Windowing, input | `winit` | custom |
| GPU abstraction | `wgpu` | raw Vulkan/Metal |
| Accessibility bridge | `accesskit` | custom |
| Dev-mode JS engine | `rquickjs` | custom |

The novel work is the IR, the optimizer, codegen, the GC, the runtime library, the DOM host
API, the document/text API, and the integration of all of it. That is more than enough.

---

## D-05 — Text is a public API, not an internal detail

**Status:** Accepted (ROADMAP §2.5) · **Affects:** M4, M6, M8

The eventual targets (PDF editor, document editor) live or die on text. Every serious web
editor — Google Docs, Figma, Notion — abandons `contenteditable` and renders text itself,
which means the webview was never providing the thing these apps need.

`crisol-text` therefore exposes shaped runs, cluster boundaries, cursor affinity, selection
rectangles, and line box geometry as a supported surface, not as internals.

---

## D-06 — The `Custom` node is a first-class escape hatch

**Status:** Accepted (ROADMAP §2.6) · **Affects:** M2, M3, M5, M6

A PDF page or document canvas must opt out of CSS layout entirely while still participating
in hit testing, scrolling, focus, clipping, and accessibility.

Designed in M2, not later. It is the single most important node kind for the eventual
product and the hardest to retrofit.

---

## D-07 — Performance claims we will and won't make

**Status:** Accepted (ROADMAP §2.7) · **Affects:** M8, M20 and all external communication

**Will claim:** small memory floor, fast cold start, small binaries, one rendering engine
identical on every platform, no system webview dependency, works on iOS where JIT is banned.

**Will not claim:** faster than V8 on hot code. A JIT observes real runtime types and
specializes; an AOT compiler without profile data cannot. Untyped AOT JS is closer to a
flattened interpreter than to optimized native code. Wins come from typed paths and from
eliminating startup and runtime overhead.

---

## D-08 — Support `Proxy`, and make the check cheap

**Status:** Provisional — revisit when measured at M20 (ROADMAP §3.2) · **Affects:** M9, M12, M20

`Proxy` cannot be rejected at build time if the ecosystem is a goal: Vue 3's reactivity,
MobX, Immer, Valtio and Solid stores all depend on it. But supporting it means every
property access must check whether the receiver is exotic, which erases the specialization
that makes AOT worthwhile.

Object shapes carry an `is_exotic` bit; the fast path branches on it once. Programs that
never construct a `Proxy` pay one predictable branch.

**Do not promise Vue support until this is measured.**

---

## D-09 — Mobile constraints bind from M1, not from M22

**Status:** Accepted (ROADMAP §3.6) · **Affects:** every architectural decision in Tracks A and B

iOS prohibits JIT for third-party apps, which is precisely where AOT's value is unambiguous.
Mobile is scheduled late only because the desktop path validates the architecture faster.

Nothing may assume desktop:

- **No `mmap`-with-exec anywhere.** All generated code is AOT and linked, never emitted at
  runtime. Do not let a dev-mode shortcut violate this.
- **Touch, gesture, and soft-keyboard input designed into the event model at M5**, not
  bolted on — momentum scrolling, touch targets, pointer cancellation, safe-area insets.
- **Renderer must tolerate tile-based deferred GPUs.** Avoid mid-pass render target
  switches, frequent readback, and large overdraw — cheap on desktop immediate-mode GPUs,
  catastrophic on mobile tilers.
- **Memory pressure is a termination risk, not a slowdown.**
- **Windowing abstraction must not assume a resizable desktop window.** Keep platform
  assumptions out of `ui/` entirely.
- **arm64 only.** 32-bit ARM is not supported and is not required.

"Would this work on iOS?" is a review question for every change.

---

## Decisions made during implementation

Decisions below were not in the roadmap. They were forced by contact with the code.

---

## D-10 — Rust edition 2024, workspace-inherited metadata and lints

**Status:** Accepted (M0) · **Affects:** every crate

All crates inherit `version`, `edition`, `rust-version`, `license`, `repository` and
`[lints]` from `[workspace.package]` / `[workspace.lints]`. `missing_docs` is `warn` in the
workspace and promoted to an error in CI via `-D warnings`, so documentation rots loudly
rather than silently.

Internal crates are declared in `[workspace.dependencies]` with both `path` and `version`,
which is what publishing to crates.io later requires. Doing it now costs nothing; doing it
at publish time means touching 25 manifests.

---

## D-11 — The umbrella crate gates the renderer behind a feature

**Status:** Accepted (M0) · **Affects:** M1, M8, M22

`crisol-ui` re-exports Track A. Its `render` feature (default on) gates `crisol-render-wgpu`,
and therefore `wgpu` and `winit`. A consumer that wants the tree, style, layout and paint
pipeline without a GPU or a window — a headless layout service, a snapshot test, a PDF
rasterizer — turns it off and does not compile a graphics stack it will not use.

---

## D-12 — Geometry types live in `crisol-display-list`, not in a separate crate

**Status:** Accepted (M1) · **Affects:** M1, M2, M3, M5

`Point`, `Size`, `Rect`, `Color` and `Transform` are needed by the tree, layout, paint,
events and the renderer. They could live in a `crisol-geom` crate.

They live in `crisol-display-list` instead, which has no dependencies of its own and sits
below everything that needs them. A separate geometry crate would be a 26th manifest
carrying about 300 lines. Revisit if a crate needs geometry but must not depend on the
display list; nothing does today.

---

## D-13 — The renderer consumes a display list; it does not know about the tree

**Status:** Accepted (M1) · **Affects:** M1, M2, M6, M22

`crisol-render-wgpu` takes a `DisplayList` and nothing else. It has no reference to
`crisol-tree`, no style, no layout. This keeps the GPU backend swappable, makes render
snapshot tests possible without constructing a document, and is what lets M6's damage
regions be expressed as a property of the display list rather than of the renderer.

---

## D-14 — One pipeline, one instanced draw call for rectangles

**Status:** Accepted (M1) · **Affects:** M1, M6, M22

Rounded rectangles, borders and solid fills are drawn by a single shader that
signed-distance-fields the rounded box, fed by a per-instance vertex buffer. One pipeline,
one draw call per clip group, no mid-pass render target switches.

This is D-09's tile-GPU constraint applied concretely: a naive "one draw call per node"
renderer is acceptable on a desktop immediate-mode GPU and pathological on a mobile tiler.
Building it instanced from the start costs a day at M1 and avoids a rewrite at M22.

---

## D-15 — Premultiplied alpha in the display list, sRGB surface

**Status:** Accepted (M1) · **Affects:** M1, M3, M4

`Color` stores straight (non-premultiplied) `f32` RGBA components in the sRGB color space
because that is what CSS authors write and what `lightningcss` will hand us. Premultiplication
happens in the shader, and the surface is configured with an sRGB texture format so the GPU
does the encode. Blending is therefore correct without any manual gamma arithmetic in the
display list.

---

---

## D-16 — Android entrypoint: GameActivity, not NativeActivity

**Status:** Accepted (M1) · **Affects:** M5, M22

`android-activity` refuses to compile unless the application picks one, so this was forced
the first time CI checked the `aarch64-linux-android` target — which is exactly what that
per-commit check exists to do (D-09). Deciding it at M1 rather than M22 is the point.

`winit`'s `android-game-activity` feature, which selects AndroidX `GameActivity`.

**Rejected — `NativeActivity`.** Simpler, no AndroidX dependency, and the obvious default.
But its text input is the part of the Android platform it handles worst: it cannot properly
drive the IME, which is why `GameActivity` exists. ROADMAP §2.5 says text is the core
competency and §3.6 requires soft-keyboard and IME input designed into the event model at
M5. A document editor that cannot take dictation from the Android keyboard is not a
document editor, so the simpler option is disqualified on the one axis that matters most.

**Consequences accepted:**

- Packaging at M22 must pull in the AndroidX `games-activity` AAR; a bare NDK build will not
  be enough.
- `GameActivity` compiles C++ glue, so an Android build needs the NDK's toolchain, not just
  the Rust target.
- The M5 event model must be written against `GameActivity`'s input API. Since M5 is where
  touch and IME are designed anyway, this constrains work that has not started rather than
  work that has.

---

## D-17 — Generational `NodeId`, sibling links, no `Vec<NodeId>` children

**Status:** Accepted (M2, mandated by ROADMAP §M2) · **Affects:** M2, M6, M16

Nodes live in an arena. `NodeId` carries a generation counter, so a handle to a removed node
fails a liveness check rather than silently addressing whatever was allocated into the slot
next — the failure mode that matters once JS holds DOM handles (M16).

Children are a `first_child` / `last_child` / `next_sibling` / `prev_sibling` intrusive list,
not a `Vec<NodeId>` on the parent. Inserting or removing in the middle of a 400-page
document's child list is then O(1) pointer work instead of an O(n) memmove, which is the
whole point of M6.

---

## D-18 — Dirty tracking is a bitflag set per node plus an ancestor-marked subtree bit

**Status:** Provisional — M6 will extend it (M2) · **Affects:** M2, M3, M6

Each node carries `DirtyFlags` (`STYLE`, `LAYOUT`, `PAINT`, `SUBTREE_*`). Marking a node
dirty sets its own bit and walks to the root setting the corresponding `SUBTREE_` bit, which
lets a pass skip a clean subtree in O(1) instead of visiting it.

The walk is O(depth), and it is done on mutation rather than on traversal, because mutation
is the rarer operation in a document editor's steady state (one keystroke, one dirty text
node, a 400-page tree that must not be walked).

M6 replaces the "recompute everything dirty" consumers with real invalidation, but the flag
vocabulary is fixed here so consumers do not have to change.

---

## D-19 — `CustomNode` is an object-safe trait with a measure/layout/paint/hit-test contract

**Status:** Accepted (M2, mandated by ROADMAP §2.6) · **Affects:** M2, M3, M5, M6

`CustomNode` is stored as `Box<dyn CustomNode>` in the node arena. Its four methods are the
complete protocol between the engine and a node that opts out of CSS layout:

- `measure(constraints) -> Size` — called by layout, mirrors taffy's measure function so M3
  can hand it straight to taffy
- `layout(size)` — the node lays out its own interior once the engine has given it a box
- `paint(bounds, &mut DisplayListBuilder)` — the node emits draw commands directly
- `hit_test(local_point) -> Option<CustomHit>` — the node resolves a point inside itself to
  something meaningful, so M5 hit testing does not stop at the custom node's boundary

`measure` takes constraints rather than a fixed size because a document canvas needs to know
available width to decide its own height. Deciding this at M2 is the point of §2.6.

---

## D-20 — Match with the upstream `selectors` crate and a closed selector dialect

**Status:** Accepted (M3) · **Affects:** M3, M5, M6

ROADMAP §2.4 says to use `lightningcss` for CSS parsing and Servo's `selectors` for matching.
Those turn out not to be the same crate: lightningcss embeds `parcel_selectors`, Parcel's
fork, and defines its `SelectorImpl` in a private module. The type is reachable through
public aliases but cannot be *named*, so `selectors::Element` cannot be implemented against
lightningcss's already-parsed selectors from outside the crate.

lightningcss parses stylesheets and declarations. Matching uses the upstream `selectors`
crate with a `SelectorImpl` of our own. Both depend on `cssparser` 0.37, so there is exactly
one tokenizer in the dependency graph.

**Rejected — vendor or fork lightningcss** to expose its `SelectorImpl`. Cheap today,
a merge burden on every upgrade of a crate that is still pre-1.0.

**Rejected — Servo's `stylo`** for the whole cascade. It solves this and much more, and it
is an enormous dependency built around Gecko's constraints. ROADMAP §2.4's list is about not
writing a parser or a matcher, not about not owning a cascade.

**Rejected — write the matcher.** §2.4 says no, and it is right: selector matching is
subtle in exactly the ways that produce bugs nobody can reproduce.

**Consequence, and the reason this is a decision rather than a workaround:** owning the
`SelectorImpl` means owning the *dialect*. The supported pseudo-classes are an explicit
allowlist — `:hover`, `:active`, `:focus`, `:focus-within`, `:focus-visible`, `:disabled`,
`:enabled`, `:checked`, `:invalid` — and everything else is a parse error with a source
location rather than a selector that silently never matches. That list is deliberately the
same set as `crisol-tree`'s `ElementState` bitflags: a pseudo-class the engine cannot answer
from a node does not exist.

Absent on purpose:

- `:visited`, `:target` — there is no history and no fragment navigation (ROADMAP §1).
- `::before`, `::after` — generated content needs a box in the tree. Adding them is a tree
  change, not a parser change, so they fail loudly until that work is done.
- `:has()` — it makes the matcher look *down* the tree, which turns invalidation from an
  ancestor walk into a subtree scan. Revisit at M6, when invalidation exists and the cost
  can be measured rather than guessed.

`:is()` and `:where()` are supported: they are how a stylesheet avoids the combinatorial
blow-up that makes large selector lists slow.

---

## D-21 — Computed style is an interned `Arc` in a side table, not a field on the node

**Status:** Accepted (M3) · **Affects:** M3, M6, M16

ROADMAP §M3 requires that a hundred identically-styled nodes share one `ComputedStyle`
allocation, and is explicit that this is not an optimisation to add later: per-node computed
style at document-editor scale is hundreds of megabytes, which contradicts the entire product
thesis. A four-hundred-page document is mostly paragraphs that compute to the same style.

`StyleEngine` holds a `StyleInterner`, a hash map keyed on the style itself. `restyle`
produces a `NodeMap<Arc<ComputedStyle>>` — a side table indexed by arena slot — rather than
writing a style onto each `Node`.

**Rejected — a `ComputedStyle` field on `Node`.** Simpler to reach, and it would put the
allocation back per node, which is the thing being avoided. It would also force `crisol-tree`
to depend on `crisol-style`, inverting the layering: the tree is below the cascade and has to
stay usable without it.

**Rejected — interning by hash only, without storing the key.** Half the memory, and a hash
collision silently gives two different styles the same allocation. A rendering bug that
appears only for particular pairs of styles is not worth the saving.

**Consequences, accepted now:**

- **`ComputedStyle` and everything in it must be `Eq + Hash`.** That is why `crisol-style`
  has `Px` and `Number` newtypes rather than bare `f32`: floats are compared and hashed by
  bit pattern, which is a true equivalence relation only if no NaN is present. `Px::new`
  therefore rejects non-finite input — `calc(1px / 0)` can produce one — and normalises
  `-0.0` to `0.0`, since the two have different bit patterns and would otherwise be two
  distinct styles that look identical.
- **The side table does not hear about node removal.** `NodeMap` guarantees that a new node
  reusing a slot never reads its predecessor's value, which is the property that matters. A
  handle to a removed node still reads its own stale entry until the slot is reused. Passes
  clear the map, or check the tree first — which they do anyway, since they need the node.
- **The interner needs sweeping.** Restyling churns styles, and without
  `StyleInterner::collect_unused` the map grows for the life of the process. M6 decides when
  to call it.

## D-22 — Percentages reach layout unresolved; font-relative units do not

**Status:** Accepted (M3) · **Affects:** M3, M4

A percentage resolves against a containing block that layout has not measured when the
cascade runs, so `width: 50%` stays a percentage in `ComputedStyle` and `taffy` does the
arithmetic. `em` and `rem` resolve against font sizes, which the cascade *does* know, so
they become pixels immediately.

The consequence worth remembering is that `em` inside `font-size` means the **parent's**
font size, while `em` everywhere else means this element's — otherwise `font-size: 1.5em`
would be circular. There is a test for each.

`line-height` is the exception that proves the rule: it inherits as the *multiple*, not as
the resolved length, so a child with a larger font gets a proportionally larger line box.
That is the whole point of writing `line-height: 1.5`, and resolving it during the cascade
would quietly break it.

---

## D-23 — A custom node is an element with a painter, not a thing outside the document

**Status:** Accepted (M3) · **Affects:** M3, M5, M6, M16

`NodeKind::Custom` originally held only a `Box<dyn CustomNode>`. That made a custom node
invisible to the cascade: it matched no selector, so it could not be given a `width`, a
`margin` or an `overflow`, and layout fell back to initial values for it. ROADMAP §2.6 asks
for an escape hatch that still participates in hit testing, scrolling, focus, clipping and
accessibility — and clipping is a *style*.

`NodeKind::Custom(CustomElement)`, where `CustomElement` carries an `ElementData` alongside
the painter. `<canvas>` is the model: an element with a painter attached. It has a tag,
classes and attributes, it matches selectors, and the cascade styles it.

**Rejected — leave it outside the document and style it some other way.** Every mechanism
that would have worked — a parallel style API, inheritance-only styling — is a second way to
say something CSS already says.

**Consequence:** `Tree::create_custom` takes a tag. A PDF page is `create_custom("canvas",
…)` and `canvas { width: 100% }` applies to it.

## D-24 — Custom nodes are replaced elements

**Status:** Accepted (M3) · **Affects:** M3, M4

A block-level box with `width: auto` stretches to its container. A custom node that did so
would make a PDF page the width of the window rather than the width of the page, which
defeats the point of asking it to measure itself.

Custom nodes are therefore *replaced* elements, like `<img>`: `width: auto` resolves to the
intrinsic size their `measure` reported. `StyleRef` carries a `replaced` bit that the cascade
cannot know — it is a property of the node kind, not of any declaration — and taffy is told
`is_block() == false` and `is_compressible_replaced() == true` for them.

CSS still has the final word: an explicit `width` overrides the measured one, because
`measure` is a request and the engine decides the box. There is a test for each direction.

## D-25 — A one-rule user-agent stylesheet, and why it is exactly one rule

**Status:** Accepted (M3) · **Affects:** M3 onwards

A browser's user-agent stylesheet is hundreds of rules because it has to make a document
written in 1998 render sensibly. This engine renders applications and owes nothing to that
(ROADMAP §1), so every rule has to earn its place by describing something true of *this*
engine rather than of HTML.

Exactly one rule qualifies today: `:root { width: 100%; height: 100% }`.

In a browser the root has `height: auto` and shrinks to its content, with the viewport merely
being what you can see of it. In an application the root *is* the window: without this, a
layout has no way to say "fill the space", and every author would open with this rule anyway.
Leaving it out produces a root box shorter than the window — subtly wrong rather than
obviously broken, which is the worst kind of default.

`StyleEngine::new()` loads it; `StyleEngine::without_user_agent_styles()` exists for tests
that want to see raw behaviour. An author who wants a content-sized root writes
`:root { height: auto }`, which wins because author rules beat user-agent rules regardless of
specificity.

---

## D-26 — Rounded clipping is a per-fragment test, not a stencil pass

**Status:** Accepted (M3 follow-up) · **Affects:** M3, M6, M22 · **Supersedes** the
axis-aligned-only note in D-14

A card with `border-radius` and `overflow: hidden` has to cut its content at the corners. A
scissor rectangle cannot: it leaves square corners with the content showing through. Until
M3 the engine had `border-radius` and `overflow` but clipped square, so this rendered wrong
without saying so.

The clip's axis-aligned bounds stay a scissor rectangle, and the corners become a
signed-distance test in the fragment shader, fed by two more instance vectors.

**Rejected — a stencil buffer.** The standard answer, and it costs a depth-stencil
attachment plus a second pass over the clipped geometry. Mid-pass attachment changes are
exactly what D-09 rules out for tile-based mobile GPUs.

**Rejected — a separate render pass per rounded clip.** Same objection, worse.

**Consequences accepted:**

- **One set of corners is honoured at a time.** The intersection of two rounded rectangles is
  not a rounded rectangle, so a rounded clip nested inside another keeps the innermost
  corners and intersects only the bounds. In practice an outer rounded clip's corners lie
  outside the inner one; there is a test pinning the intersection behaviour so the day that
  stops being true is a failing test rather than a rendering artefact.
- **A clip carries the box its radii were written against**, separately from the intersected
  bounds. A corner radius belongs to the box it was declared on, and clipping a rounded card
  to a smaller ancestor must not move its corners.
- Instances grow by 32 bytes. Still one pipeline, still one draw call per clip group.

## D-27 — Borders carry a colour per edge

**Status:** Accepted (M3 follow-up) · **Affects:** M3, M8

`BoxStyle` originally carried one border colour, taken from the top edge. That makes
`border-bottom: 1px solid #ddd` — one of the most common declarations there is — render in
whatever the *top* edge computed to, which is normally black, because the other three edges
keep their initial `currentColor` while only the bottom has a width.

`Edges4<Color>`, and the shader picks per fragment.

Edges meet on the **miter diagonal**, which is what CSS draws. The fragment belongs to
whichever edge it has travelled the smallest *fraction* of the way across; comparing
fractions rather than distances is what makes a thick top and a thin left edge meet on the
correct slope instead of at forty-five degrees.

**Rejected — four draw commands, one per edge.** No shader change, and it quadruples the
instance count for every bordered box while making rounded corners a special case at each
join.

---

## D-28 — Text positions are byte offsets, and cursors carry affinity

**Status:** Accepted (M4) · **Affects:** M4, M5, M6, M16

ROADMAP §2.5 makes the text layer a public API rather than an internal detail, so the
vocabulary it uses is a long-lived commitment. Two choices in it are load-bearing.

**Positions are byte offsets into the source string**, always on a `char` boundary.

- **Rejected — `char` counts.** Indexing a `String` by `char` is O(n), and every caller
  already holds the bytes.
- **Rejected — UTF-16 offsets.** What the DOM uses, and what M16 will have to convert to.
  Doing it now would make every Rust-side caller pay for a conversion that only JavaScript
  needs, at the one boundary where it is cheap to do instead.

**A cursor is an offset plus an [`Affinity`].** One byte offset can be two places on screen:
at a soft wrap it is both the end of one line and the start of the next, and at a direction
change in bidirectional text it is both the end of one run and the start of another. Affinity
is how a caller says which. Dropping it is why so many editors put the caret in the wrong
place at the end of a wrapped line, and it cannot be added later without changing every
signature that mentions a position.

**`Direction` is on every run from the first version**, even though bidirectional layout is
deferred to M8 (ROADMAP §M4 permits deferring it, but requires that the API not assume LTR).
An API that assumes left-to-right cannot be extended to one that does not, because every
caller will have baked the assumption into its own arithmetic by then. A test asserts that
Arabic is *reported* as RTL today, even though laying it out correctly is M8's work.

**A cluster is a byte range, not an offset.** The mapping is not one to one in either
direction: `é` as `e` plus a combining accent is two characters and one glyph, a ligature is
several characters and one glyph, and an emoji with a skin-tone modifier is several
characters and several glyphs that must not be split. Callers step by cluster, so one press
of an arrow key moves past a whole grapheme rather than leaving the text visibly broken.

## D-29 — Tests assert relations, not pixel positions

**Status:** Accepted (M4) · **Affects:** M4 onwards

Text tests run against whatever fonts the machine has, and those differ between a developer's
laptop and a CI runner. A test that pins an advance width to two decimal places tests the
font, not the engine, and fails for the wrong reason on a machine that happens to have a
different one.

So the text suite asserts *relations*: glyph positions increase monotonically, clusters tile
the string with no gaps, a cursor round-trips through a point, selection rectangles line up
with the lines they cover, hit testing anywhere along a line always lands on a cluster
boundary. Those hold for any font.

`CRISOL_REQUIRE_FONTS=1` turns a machine with no fonts from a skip into a failure, the same
way `CRISOL_REQUIRE_GPU` does for the renderer. A suite where everything silently skipped is
indistinguishable from one where everything passed.

---

## D-30 — One glyphon renderer per text run, so text keeps painter's order

**Status:** Accepted (M4) · **Affects:** M4, M6, M22

A `glyphon::TextRenderer` prepares a set of text areas and then draws *all of them with one
call*. A single renderer can therefore only put **all** text above or below **all**
rectangles — so a label on a card would either vanish behind the next background or float on
top of a modal that should cover it.

`crisol-text-gpu` pools renderers and uses one per run of text in the display list, drawing
each where it appears. The pool is kept across frames, so a steady-state frame allocates
nothing.

**Rejected — one renderer, all text last.** Free, and wrong in a way that only shows up on
overlapping content, which is exactly the kind of bug that survives to a release.

**Rejected — a render pass per text run.** glyphon's examples sometimes do this. It is a
mid-pass render target switch, which D-09 rules out for tile-based mobile GPUs.

The atlas, the rasterisation cache and the viewport are shared across all the renderers, so
the cost of an extra run is a vertex buffer rather than a second copy of every glyph.
`GlyphRenderer::trim` runs after each frame: without it the atlas grows to the union of every
glyph ever drawn, which for a document editor is the entire font.

## D-31 — The display list refers to text by handle, exactly as it does to images

**Status:** Accepted (M4) · **Affects:** M4, M6, M16

Shaping is expensive and happens during layout. A display list that carried glyphs would
either duplicate them every frame or pin the list to the lifetime of the layout that produced
them, and D-13 says the list is rebuilt every frame and knows nothing about the tree.

`DrawCommand::Text` carries a `TextId`, the same arrangement `ImageId` already uses. Paint
writes the text node's own packed handle (`NodeId::to_bits`, D-17's integer form), and
`crisol-layout::ShapedText` looks the shaped layout back up with it.

The correspondence between those two is asserted rather than assumed
(`paint_refers_to_text_by_the_nodes_own_handle`): if the two ever disagree the text silently
vanishes, which is not a failure mode worth debugging twice.

---

## D-32 — Pointers, not mice

**Status:** Accepted (M5) · **Affects:** M5, M7, M16, M22

ROADMAP §3.6 requires touch and gesture input designed into the event model at M5 rather
than bolted on for M22. This is what that means concretely: **there is no mouse event.**

A finger, a stylus and a mouse all produce `PointerEvent`s carrying a `PointerKind` and a
`PointerId`. An application written against a mouse today is already written against a
finger, and multi-touch needs no new event type — only more ids.

**`PointerCancel` is a distinct event, not a variant of `PointerUp`.** The system takes the
pointer away when a gesture is recognised, a call arrives, or the window loses focus
mid-drag. A cancelled press is *not* a click, and conflating the two is why so many
interfaces leave a button stuck looking pressed after an interruption. §3.6 names pointer
cancellation specifically.

**Rejected — mouse events now, touch events beside them at M22.** What the web did, and the
reason every web application carries a compatibility layer reconciling the two. The engine
would have inherited that at exactly the point it could least afford to.

`TextInput` is likewise separate from `KeyDown`, because they are not the same question: a
key press may produce no text, and text may arrive with no key press at all — which is
precisely what an IME does.

## D-33 — Listeners are a trait, and interaction state is a side table

**Status:** Accepted (M5) · **Affects:** M5, M7, M16

`Listener` is a trait, not a `Box<dyn FnMut>`. At M16 a listener is a JavaScript function and
the runtime decides how to call it; an engine that had baked a Rust closure into its dispatch
signature would need rewriting to get there. A blanket impl means a closure still works
wherever one is convenient.

Hover, focus and press state live in `EventSystem`, not on the node — the same arrangement
as computed style (D-21), and for the same reason: `crisol-tree` sits below the event system
and has to stay usable without it.

`apply_state` then writes those into each element's `ElementState`, which is what the cascade
has been matching `:hover`, `:focus`, `:focus-within` and `:active` against since M3 and
always getting `false` for. It touches only the four interaction bits; `DISABLED`, `CHECKED`
and `INVALID` belong to whoever set them.

Hover is kept as the whole ancestor chain rather than the deepest node, because `:hover` on a
container is a real thing authors rely on. Focus is kept as a single node and the chain
derived, because only one node can have focus but every ancestor is `:focus-within`.

---

## D-34 — Focus order is document order; a positive `tabindex` does nothing

**Status:** Accepted (M5) · **Affects:** M5, M7, M16

ROADMAP §M5's acceptance is *a form with three text inputs is fully keyboard-navigable*, and
§M5 puts accessibility here rather than in year three precisely because it constrains the
focus model.

Tab follows **document order**. `tabindex="0"` makes a node focusable and `tabindex="-1"`
makes it focusable by pointer and script but not by Tab. A **positive** `tabindex` is parsed,
accepted, and then treated as `0`.

A positive `tabindex` lets an author reorder the keyboard sequence independently of the
document, which is the single most reliable way to produce an interface that cannot be used
with a keyboard: the tab order stops matching the reading order, and a screen reader user
hears one thing while the focus ring goes somewhere else. Every accessibility guideline says
not to use it. Honouring it would mean the engine's own conformance depended on authors
declining a feature it offered them.

**Rejected — honour it.** Correct by the letter of the spec, wrong by its purpose, and this
engine owes the spec nothing (ROADMAP §1).

**Rejected — reject it as a parse error.** Tempting, and it would break real documents that
carry a harmless `tabindex="1"` on a single element. Treating it as `0` keeps the element
focusable, which is what the author was reaching for, without letting them reorder anything.

A disabled control is not focusable, a control whose subtree is `visibility: hidden` is
skipped, and one whose subtree is `display: none` is not there at all — which is what
`BoxStyle::generates_box` was added for. A focus ring on empty space is worse than no focus
ring.

---

## D-35 — Composition is a state machine, not a stream of keystrokes

**Status:** Accepted (M5) · **Affects:** M5, M16

ROADMAP §M5's acceptance names IME composition for Japanese on all three platforms, and it is
called out because an input method is not a keyboard with extra steps. The user types several
keys, the system shows *provisional* text that is not in the document, and only later does
that text commit — or get abandoned.

An engine that treats composition as ordinary key input gets three things wrong at once: the
provisional text ends up in the document, undo gets an entry per keystroke instead of per
word, and cancelling leaves the abandoned text behind.

So `ImeState` holds the preedit, and `apply` returns text to insert **only** on a commit.
Three consequences that each correspond to a bug applications actually ship:

- **A preedit replaces rather than appends.** An input method sends the whole provisional
  string each time, not a delta. Appending is how `にほん` becomes `にには ほにほん`.
- **A cancel is not an empty commit.** They mean opposite things to undo: an abandoned
  composition never happened, while an empty commit is a deletion.
- **Moving focus resets composition.** The provisional text belongs to the node that was
  focused; carrying it across pastes half a word into the next one.

`TextInput` being a separate event from `KeyDown` (D-32) is the other half of this: while
composition is in progress, ordinary key handling must not also run, or the character is
typed twice.

## D-36 — The accessibility tree is a second, smaller tree

**Status:** Accepted (M5) · **Affects:** M5, M6, M7

§M5 puts accessibility at M5 rather than in year three because *it constrains the tree, focus
model, and event system, and retrofitting means restructuring*. By the time the bridge was
written those constraints had already been paid — focus order is document order (D-34),
`display: none` genuinely removes a node, and the tree walks in reading order — so the bridge
is a translation rather than a redesign. That is the point of doing it now.

What a screen reader gets is a **second tree**, smaller than the box tree: only the things a
user can perceive and act on. A `<div>` used for spacing is not one of those, and a tree that
announced every one would drown the content in structure. Skipped nodes' children float up to
take their place, so a wrapper disappears without taking its contents with it.

**Full updates, not incremental ones.** M6 owns invalidation; building a diff now would mean
maintaining a cache against a story that does not exist yet, and the failure mode is a button
that announces the wrong label to one user and is never reproduced by anyone else.

**Node handles are the same packed integers** taffy takes and JavaScript will get at M16
(D-17). A screen reader routes "activate this" back by id, and a mapping that is not
reversible sends the action nowhere; there is a test for the round trip.

**What cannot be tested here:** whether VoiceOver, NVDA and Orca actually announce it
correctly. No CI runner has a screen reader attached. What is asserted is the `TreeUpdate`
they consume — roles, labels, nesting, state and focus. If that is right, the announcement is
the platform's problem. Verifying it against a real screen reader is a manual step and is
recorded in `STATE.md` as outstanding.

---

## D-37 — The layout cache belongs to the caller, not to the pass

**Status:** Accepted (M6) · **Affects:** M6, M7, M8

`LayoutContext` held taffy's measurement caches and borrowed `&mut Tree`. That makes the one
sequence M6 is about impossible: lay out, **mutate the tree**, lay out again. The mutation
needs the tree, and the context is holding it.

`LayoutCache` is now a separate thing the caller owns and lends to each pass. A frame loop
keeps one; the convenience `layout()` builds one, uses it and throws it away, which is honest
about being a full pass every time.

This was found by writing M6's acceptance test and discovering it could not be expressed.
That is the useful kind of test failure — the API was wrong, not the assertion.

## D-38 — Invalidation is conservative in a shape the selector dialect guarantees

**Status:** Accepted (M6) · **Affects:** M6, M7

A change to something a selector can see — a class, an id, an attribute, a state bit — can
affect:

- **the node itself**;
- **its descendants**, through descendant and child combinators (`.open .panel`);
- **its following siblings**, through the sibling combinators (`.open + .panel`, `.open ~ x`).

It cannot affect its ancestors or its *preceding* siblings, because **no combinator in the
supported dialect looks backwards or upwards**. That is not an accident: it is why `:has()` is
excluded (D-20). One selector would turn this from an O(subtree) walk into an O(document)
one, and the cost would be paid on every class toggle rather than only by documents that use
it.

Two other invalidation rules, each corresponding to a selector that would otherwise go stale:

- **Text becoming empty or stopping being empty dirties its parent's style**, because
  `:empty` matches on whether an element has content. An ordinary edit — non-empty to
  non-empty — dirties no style at all, which is what makes a keystroke in a large document
  cost zero cascade work.
- **Inserting or removing a child dirties all of the parent's children**, because
  `:first-child`, `:last-child` and `:nth-child` depend on position among siblings. Their
  *descendants* are left alone: a grandchild's position among its own siblings did not
  change.

**Inheritance is what makes the style walk subtle.** A subtree can be entirely clean and still
need recomputing, because its parent's style changed and half the properties inherit. So the
walk carries whether the inherited style actually changed, and stops descending only when the
subtree is clean *and* the inherited style is the same allocation as last time — which the
interner (D-21) makes a pointer comparison rather than a field-by-field one.

## D-39 — Damage is the union of old and new boxes, in absolute coordinates

**Status:** Accepted (M6) · **Affects:** M6, M8

A box that shrank or moved leaves pixels behind that have to be painted over, so the damaged
region is the union of where a box **was** and where it **is**. Taking only the new box leaves
a ghost of the old one on screen.

Boxes are stored relative to their parent (D-16), which is what makes moving a subtree one
write. Damage cannot be: the renderer scissors in absolute coordinates, and unioning
parent-relative rectangles produces a region that means nothing. The write-back walk
therefore accumulates the absolute origin as it descends.

That bug was live and passing its test until the test was strengthened to use real fonts —
with an empty font system every string measures to nothing, so no box ever changed and the
assertion held vacuously. Worth remembering: a test whose fixture cannot produce the
condition it checks for is not a test.

---

## D-40 — A damaged frame loads and repaints its own background

**Status:** Accepted (M6) · **Affects:** M6, M8

A render pass's load op covers the **whole attachment** and ignores the scissor. So a damaged
frame cannot clear: doing so would wipe exactly the region it is trying to preserve. It loads
instead, and `crisol-paint` emits a background rectangle covering the damaged region before
anything is drawn over it.

Putting that in paint rather than the renderer keeps the background colour in one place. The
renderer would otherwise have to inject an instance at index zero and shift every batch index
to match.

**The precondition, which a caller has to satisfy:** the surface must still hold the previous
frame. That is true of an offscreen target and true of a swapchain only when the present mode
preserves it. `FrameTarget::damage` documents that a caller who is unsure should pass `None` —
a stale region on screen is a worse bug than a slow frame.

## D-41 — Damage has three states, not two

**Status:** Accepted (M6) · **Affects:** M6

`Option<Scissor>` had to mean both *no damage region, so redraw everything* and *the damage
region clips to nothing, so draw nothing*. Those are opposites, and conflating them made an
off-screen damage rectangle repaint the entire surface — the exact opposite of what was asked
for.

`Damage` is therefore `Everything | Region(..) | Nothing`, and the `Nothing` case returns
before a pass is even begun: submitting an empty pass still costs a load and a store of the
whole attachment, which on a tile-based GPU is the expensive part (D-09).

The bug was live and invisible until a test asked what happens when the damage is entirely
off screen. Worth remembering as a shape: an `Option` whose `None` means two different things
is a bug waiting for the second meaning to occur.

Paint's culling has the mirror-image subtlety. A subtree whose own box misses the damage may
still contain something that hits it, because `overflow: visible` is the initial value and a
child overflowing its parent is the common case. So the test descends — but stops immediately
at a node with `overflow: hidden`, which confines its descendants and therefore cannot hide
anything that reaches further.


## D-42 — All mutation goes through `crisol-dom`, not through `Tree`

**Status:** Accepted (M7) · **Affects:** M7, M16

A mutation has to mark what it invalidates, and the rules are not guessable: changing a class
affects the node, its descendants and its *following* siblings; inserting a child affects the
parent's other children through `:nth-child`; text becoming empty affects the parent through
`:empty` (D-38). `Tree::element_mut` hands out a `&mut` that enforces none of it, and a caller
who forgets gets a stale style that reads as a cascade bug rather than as a missing call.

`crisol-dom` is the API that cannot forget. It is also the surface ROADMAP §M7 asks to be
designed *as if an external consumer exists* — the consumer is the JS runtime at M16, and
having a Rust caller drive it first is how the shape gets corrected while that is still cheap.

**Rejected: a `&mut Tree` with a convention.** Conventions are not enforced by anything, and
the failure mode is silent and delayed.

Two properties fell out of writing it that were not the original motivation. Writes are
compared before they are applied, so setting a value to what it already is costs nothing —
which matters because a reactive system makes redundant writes constantly, and it is what lets
the reactive layer notify unconditionally rather than requiring `PartialEq` everywhere.
And the counters (`DomStats`) are what M7's acceptance is actually measured in: an engine that
rebuilt the world would render the same pixels.

## D-43 — The reactive runtime is a value, not an ambient thread-local

**Status:** Accepted (M7) · **Affects:** M7, M16

Signals are ids into a `Runtime` that is passed by reference. The ergonomic alternative — a
thread-local current runtime, which is what makes `signal.get()` work without an argument in
most Rust reactive libraries — was rejected.

Two windows means two runtimes, and an ambient one turns that into a silent cross-wiring
rather than a type error. More to the point, M16 puts a JS engine behind this: a host function
has to say which runtime it is driving rather than inherit whichever thread it happens to be
called on.

The cost is real and visible at every call site: `track.get(signal)` instead of `signal.get()`.
Reads are threaded through a `Track` (pure, no DOM) or a `Cx` (reads plus the DOM), which also
makes the purity of memos a type-level fact rather than a rule in a doc comment — a memo runs
lazily at an unpredictable point inside somebody else's read, and a DOM write from there would
land at a time no caller could reason about.

**A consequence worth stating:** a read must not hold the arena borrow while the caller's
closure runs, or a nested read — filtering a list of todos by a flag each one owns — panics
inside `RefCell`. The value is moved out for the duration of the read and moved back, and a
write that lands during the read wins. An API whose reads cannot nest is not one a foreign
caller can drive, and M16's caller will nest them without asking.

**Amended (M8), because the safety half of this was not true as written.** The claim above is
that an ambient runtime turns two windows into a silent cross-wiring "rather than a type
error". Building the second window showed that this design had the same hole: a `Signal` was a
bare index, index 0 exists in every runtime, and handing window A's signal to window B's
runtime read *B's* value at that index and returned it without complaint. A test that disables
the fix reports `left: Some(99), right: None` — one window's state appearing in another's,
which is precisely the failure an ambient runtime was rejected for.

Handles now carry the id of the runtime that issued them, checked on every read, write and
disposal. Four bytes on a `Copy` handle, and it is a refusal at runtime rather than the type
error the original text implied — encoding runtime identity in the type would infect every
signature between here and M16's host functions with a parameter nobody could name. The
decision stands; the argument for it was doing less work than it claimed.

## D-44 — Components run once; effects update, not re-renders

**Status:** Accepted (M7) · **Affects:** M7, M17

A component builds its nodes, registers effects that bind specific text and attributes to
specific signals, and returns. Nothing ever re-runs it. Changing state wakes an effect, which
writes one text node.

**Rejected: a virtual DOM.** Re-running a component to produce a description and diffing it
against the last one is the better-known design, and it is what react-dom will do on top of
this at M17 anyway. Doing it here too would mean the cost is paid twice, and it makes "no
full-tree rebuilds" an optimisation to be maintained rather than the only thing the design can
express. Editing one todo's label in a thousand-item list runs **one** effect and writes
**one** text node, and there is no diff that could have been skipped.

Lists are the case that genuinely needs reconciliation, and `Keyed` does it by key: surviving
items keep their nodes and their effects. The positions that stay put are a longest increasing
subsequence of the previous order, so moving one row from the end to the front costs one move
rather than a thousand.

## D-45 — `STYLE` no longer implies `LAYOUT`

**Status:** Accepted (M7) · **Affects:** M6, M7 · **Supersedes part of** D-18

`DirtyFlags::expanded` used to expand `STYLE` into `LAYOUT` into `PAINT`, on the reasoning
that a style change can change the box and a box change changes the pixels. The second half is
sound. The first is not knowable at the point it was being asserted: `mark_dirty` is told a
style *may* have changed.

Inserting one row into a thousand-row list marks every sibling `STYLE`, because `:nth-child`
could have moved (D-38) — and so relaid out all thousand. Measured: appending one `<li>` to a
1,000-item list invalidated **1,008** layout caches. None of those boxes changed.

The implication now happens where the answer is known. `restyle_incremental` compares each
node's recomputed style against the previous pass and marks `LAYOUT` only where they differ,
which interning (D-21) makes a pointer comparison. The same append now invalidates **8**.

**The remaining direction, closed (issue #20).** Any style change used to mark `LAYOUT`,
including one that only altered a colour, so toggling `.done` on a todo row relaid the row out
to change its text colour. `ComputedStyle::layout_eq` now answers whether two styles would lay
out identically, and the pass marks `PAINT` alone when they would. The todo benchmark's
`toggle` step went from **8** layout invalidations to **4** — and the 4 that remain are not the
row, they are the footer count being rewritten in the same step, which is a text change and a
genuine relayout.

Two things about how it is written, both deliberate:

- **The comparison is asked only where the pointers already differ.** The worry when this was
  filed was that a field comparison would cost more than the pointer comparison it replaced.
  It does not replace it: the pointer comparison still decides *whether* anything changed, and
  only then is the field comparison asked *what kind* of change it was. So its cost is bounded
  by the number of nodes that genuinely restyled — normally small — and what it saves on each
  is a relayout. The precomputed per-group hash the issue suggested is not needed.
- **`layout_eq` copies the paint-only fields across and compares whole structs**, rather than
  listing the layout-affecting fields to compare. The two spellings agree today and fail in
  opposite directions later: under this one, a field added to `ComputedStyle` and forgotten is
  treated as layout-affecting, costing a relayout nobody needed. Under the other, the same
  omission skips a relayout that *was* needed and leaves a box at a stale size. A performance
  bug is recoverable; a wrong picture is not.

**How it was found:** not by reading the flag code, which looks obviously right, but because
M7's acceptance counts nodes laid out and the number came back three orders of magnitude too
large. A milestone that only checked the rendered result would have shipped it.

## D-46 — The memory claim is measured as physical footprint, not RSS

**Status:** Accepted (M8) · **Affects:** M8, §7

ROADMAP §M8 says *"< 60MB RSS idle"* and §7 says *"idle RSS … below a WebView2/WKWebView
baseline"*. Measured literally on macOS, RSS is the wrong number and flatters nobody
consistently: it counts shared read-only library pages, which every process on the machine
pays for and which are not the app's cost.

The same crisol example reports **90 MB RSS and 25.5 MB of physical footprint**. The gap is
Metal, CoreGraphics and the rest, resident once and shared by everything running. Reporting 90
would have declared the product claim dead on a number that says nothing about the product.

So the recorded figure is `phys_footprint` — what Activity Monitor calls "Memory" — with RSS
noted alongside. The Linux equivalent is PSS rather than RSS, for the same reason; the Windows
equivalent is private working set.

**This is not moving the goalposts, and it has to be applied to both sides.** The WebView
baseline is measured the same way, and the comparison is what §7 actually asks about. A
measurement that made only our side look good would be worse than none.

**The trap it took a wrong answer to find:** WKWebView is multi-process, and its helpers are
not its children — they are launched through XPC. Filtering by process name collects every
browser on the machine, which produced a first "baseline" of 1,037 MB, most of it Safari's.
Snapshot the WebKit processes before launching and diff.

## D-47 — The response view has to be virtualised for the acceptance to hold

**Status:** Accepted (M8) · **Affects:** M8

`Node` is **328 bytes** (`ui/tree/tests/sizes.rs` keeps that honest). A 5MB JSON response
expanded one node per token is on the order of 100,000 nodes: **31 MB of arena alone**, before
styles, taffy's per-node cache, or shaped text. That is half the budget spent on structure the
user can see forty rows of.

Virtualised, the same response is a window of roughly a thousand nodes — 328 KB — and the
budget goes almost entirely to the parsed JSON, which is the application's data rather than
the engine's.

**Measured afterwards, and the estimate above was low by 24×.**
`ui/umbrella/examples/bigresponse.rs` builds it: 100,002 nodes is **762 MiB**, not 31 MB. The
arithmetic was right and the accounting was not — "before styles, taffy's per-node cache, or
shaped text" waves at 95% of the cost. Per line of a 240,884-line response: dom **1,017**
bytes, style **15**, layout **14,818**.

That sharpens the conclusion rather than changing it, and it moves the target. Layout is 93%
of the cost and `Node` is 6%, so the section below — that this is not a reason to shrink
`Node` — is righter than it knew: shrinking `Node` to nothing at all would leave 94% of the
bill. What a virtualised pane must avoid building is **laid-out and shaped text**.

The window was measured too, and it holds: 103 nodes, **2.4 MiB**, first frame 15 ms and
**1.9 ms** a frame to scroll (D-50), against 3,678 MiB projected for the whole response. Most of that 2.2 MiB is the font system rather
than the nodes, so it stays flat as the window grows. The scroll extent was checked rather
than assumed — 4,335,212 px against the 4,335,212 px it should be — because a pane that is
cheap by scrolling to the wrong place would otherwise pass as a good memory number.

So the acceptance is a statement about the *application*, not only the engine, and the engine's
job is to make a virtualised list cheap: M6's incremental relayout and M7's keyed reconciler
already do, and M8's scrolling is what drives it.

**What this is not.** It is not a reason to shrink `Node` in a hurry. Two reductions are
available — packing `Color` to 8-bit sRGB, which `BoxStyle` spends 96 of its 132 bytes on, and
interning `BoxStyle` behind an `Arc` the way `ComputedStyle` already is (D-21) — and both are
worth doing on their own merits. Neither is what decides the number.

## D-48 — A second window shares the device; it does not share the runtime

**Status:** Accepted (M8) · **Affects:** M8

Opening a second window duplicates exactly what belongs to a window and nothing that belongs
to the application. The split is not a matter of taste: it is what decides whether window count
multiplies the memory floor.

**Per application, created once.** The adapter, the logical device and the queue, which D-47's
table puts at about 17 MB — most of what an idle GPU application costs against the 60 MB the
product claim allows. (That figure is inherited from a measurement taken before the sampling
problem below was understood, so treat it as an order of magnitude rather than a reading.)
The font database, which is a filesystem scan. The style engine, whose
interner means two windows computing the same style share one `Arc` (D-21). And a renderer per
*surface format* rather than per window, so two windows on one display share a glyph atlas and
one set of pipelines.

**Per window.** The surface, the tree, the layout cache, and the reactive runtime with its
signals. `WindowSurface::with_gpu` is the seam: the first window creates the device, every one
after it borrows the one already chosen — which also settles presentability, since an adapter
picked for one window on a multi-GPU laptop is the one attached to that display.

**Verified by identity, not by footprint.** The example asserts `SharedGpu::ptr_eq` between
the first window's device and every later one — the same allocation, three holders after two
windows. That check is deterministic. Memory sampling here is not: footprints taken while the
app idles under `ControlFlow::Wait` moved several MB between runs of the *same* binary, and a
one-window build at four times the window area measured *lower* than at one times, which cannot
be true. A measurement that cannot order two configurations known to differ is not evidence
that a device is shared; a pointer comparison is. The per-window cost is therefore left
unquantified until there is a deterministic way to sample it.

**What this cost.** Two runtimes is what D-43 said this milestone would need, and it was right
that the runtimes must be separate — but see the amendment there, because the second window is
also what exposed that separate runtimes were not yet *safely* separate.

## D-49 — The memory number is read from inside the process

**Status:** Accepted (M8) · **Affects:** M8, §7

§7's first kill criterion is a memory figure, so the figure has to be one that can be
re-derived rather than one that was once observed. `crisol_ui::measure` reads this process's
own memory; the `measure` feature is off by default, because an embedder has no use for it,
and ships anyway because a claim nobody can re-run is not evidence.

**Rejected — sampling from outside.** `footprint(1)` and `vmmap` are the obvious instruments
and are what produced D-47's table. They share a defect that only showed up when two readings
had to be compared: the sampler picks the moment, and a GUI process under `ControlFlow::Wait`
differs by megabytes depending on whether it has drawn a frame. Measured that way, a one-window
build at four times the window area reported **less** memory than the same build at one times.
Instrumenting the process showed why — it had never drawn at all, and neither had the runs it
was being compared against. An instrument that cannot order two configurations known to differ
is not measuring the configuration.

**The metric is per-platform and is returned with the number.** macOS `phys_footprint`, Linux
`VmRSS`, Windows `PrivateUsage`. These are not the same quantity — the first counts compressed
pages, the last counts commit charge whether resident or not — and a table that puts them in
one column without saying so is comparing unlike things. `Metric` makes that impossible to do
by accident.

**On trusting an unsafe binding.** The Mach struct is taken from `mach2` rather than declared
here: `task_vm_info` is `repr(C, packed(4))`, and a hand-rolled `repr(C)` copy differs in
alignment without differing in any way a compiler would mention. The offset of `phys_footprint`
is computed and asserted rather than written down — the assertion caught it at 144 where the
arithmetic in the comment above it said 152, which as a hardcoded constant would have reported
`compressed_lifetime` as a memory footprint. A wrong memory number is worse than no memory
number, because it still gets quoted.

**A tolerance can be wider than the thing it bounds.** The cross-check against `vmmap` passed
while deliberately reading the wrong field, because its tolerance had a 4 MiB floor and the
test process weighs 1.7 MiB. Any tolerance expressed as an absolute floor needs checking
against the smallest case it will ever see, not the largest.

## D-50 — An inline style is an origin, and it is stored as text

**Status:** Accepted (M8) · **Affects:** M8, M16

A virtualised response view (D-47) moves two spacers every scroll frame. Without somewhere to
put a per-element length, the only way to do that was to reparse a stylesheet per frame, which
made the one design that fits the memory budget unbuildable. So the CSSOM `style` gap stopped
being one of three missing DOM pieces and became the thing in the way.

**It is its own cascade origin, not a very specific selector.** `Origin::Inline` sorts above
`Origin::Author`, so an inline declaration beats `#id` without carrying a specificity that
could be out-argued by a longer selector. `important` still sorts above origin, so
`!important` in a stylesheet beats a normal inline declaration and loses to an important one —
which is the CSS rule, and falls out of the existing `Precedence` ordering rather than needing
a special case.

**Stored as text on `ElementData`, parsed by the cascade.** The parsed form would be the
obvious choice and it is not available: `Property` is lightningcss's, `crisol-css` depends on
`crisol-tree`, and storing parsed declarations on an element would either invert that or pull
a CSS grammar into the tree crate. `Option<Box<str>>` costs a pointer on elements that have no
inline style — `Node` went from 328 to 344 bytes, against the 400-byte budget
`ui/tree/tests/sizes.rs` holds — and only elements that do have one pay to parse it, only when
they are restyled.

Parsing per restyle sounds like the cost this was meant to avoid, and the measurement says it
is not: scrolling a 240,884-line response costs **1.9 ms a frame**, 12% of a 60 Hz budget, in
a debug build. Two declarations is not a stylesheet. If it ever does show up, the cache goes
beside the string rather than replacing it.

**`attribute()` has to answer for it.** `style` lives in its own field like `id` and `class`,
and all three are invisible to a caller that looks in the attribute list. Forgetting the
accessor would not just break `getAttribute("style")`: `set_attribute`'s no-op check reads
back through it, so every write would look like a change and mark the node dirty forever.
`rewriting_a_style_to_the_same_text_costs_nothing` is the test that fails if it goes missing.

## D-51 — winit 0.31, pre-release, taken now

**Status:** Accepted (M8) · **Affects:** M8, M22

M8 lists drag and drop. winit 0.30 cannot do it: `DroppedFile` carries a path and no position,
every backend has the coordinate and discards it, and macOS never implements `draggingUpdated:`
so there is no drag-over stream to highlight a target with. The engine dispatches events to
nodes by hit-testing a point, so a drop with no point has no target.

0.31.0-beta.3 replaces file drops with a real subsystem — `DragPosition` carrying a
non-optional position, typed data fetched asynchronously by id, and outgoing drags so an app
can be a source as well as a target. The backends implement it rather than declaring it:
`winit-appkit` reads `draggingLocation` and implements `draggingUpdated:`, `winit-win32`
carries a full `IDropTarget`.

**Taken as a pre-release, deliberately.** The alternative was a fork, which would have been
work thrown away the moment 0.31 shipped, or waiting, which blocks an M8 deliverable on a
schedule nobody here controls. crisol is unreleased and has no downstream to break, so the
usual argument against a beta dependency — *you inflict it on your consumers* — does not
apply yet. It has to stop applying before 1.0, which is the condition on this decision rather
than a footnote to it.

**What the upgrade cost**, so the next beta bump is estimated from evidence rather than hope:
35 errors across four examples and one library, all mechanical. `Window` became a trait, so
`Arc<Window>` is `Arc<dyn Window>` and `create_window` hands back a `Box<dyn Window>`.
`inner_size` became `surface_size`, `Resized` became `SurfaceResized`, `CursorMoved` became
`PointerMoved`, `resumed` became `can_create_surfaces`, `run_app` takes the handler by value,
and `set_cursor` takes a `Cursor` rather than a `CursorIcon`.

**Two of those had a wrong answer that compiles.** `inner_size`'s rename is suggested by the
compiler as `outer_size`, which is a different measurement — it includes decorations, and
taking the hint would have sized every surface wrong with no error anywhere. And
`MouseScrollDelta` is now `#[non_exhaustive]`: the arm added for it returns rather than
scrolling zero, because a delta this build cannot read is a scroll of unknown size and
inventing a distance for it is worse than ignoring it.

`NamedKey::Space` is gone, which is a correction rather than a loss — `keyboard-types` follows
the spec, where space is a character. The two arms that special-cased it were deleted outright
because the `Key::Character` arms beside them already did the same work.

---

## D-52 — The bundle layout is built anywhere; only the container is host-gated

**Status:** Accepted (M8) · **Affects:** M8, M21, M22

M8 lists packaging as `.app`, `.msi` and `AppImage`. The obvious shape is three host-only
code paths, each compiled and tested on its own runner. That shape is how a packager ends up
broken on two platforms out of three: the macOS path is the one the author runs, and the other
two are exercised only when someone tries to ship.

So the split is not by host but by **what actually needs one**. A `.app` is a directory with a
plist in it. An AppDir is a directory with a shell script in it. A `.wxs` is XML. None of those
need the platform they target, and all three are therefore built, and tested, on every runner.
What genuinely needs a host is the container step — `appimagetool` wants FUSE and a Linux
kernel, WiX wants Windows — and that step runs when the tool is on `PATH` and reports itself
missing when it is not, with the layout left in place because the layout *is* that tool's
documented input.

The result is that the 13 tests covering this run identically on all three CI platforms, and
the part that can only run in one place is the part that is a subprocess call.

**`crisol package` takes a binary, not a project.** `crisol build` is M13, so until it exists
there is nothing to compile from. The input is a Rust application built against `crisol-ui`,
which is exactly what §M8's acceptance describes — "built entirely in Rust". When `build`
lands, its output is handed to the same command; nothing here knows which of the two made the
executable, which is why it takes a path.

**The `UpgradeCode` is never invented.** An MSI's `UpgradeCode` must be byte-identical across
every version an application ever ships, or Windows installs the new version *beside* the old
one instead of replacing it. A generated one would work perfectly on the first release and
fail on the second, which is the worst possible time to find out. It is required, and refusing
is a one-line error rather than a silent future defect.

**An MSI version is checked against what the installer can hold**, not against a style rule.
Windows Installer packs `ProductVersion` into 32 bits: major and minor are bytes, build is
16 bits, and a fourth field is ignored entirely when comparing. So `1.2.3.4` and `1.2.3.5` are
the same release as far as upgrades are concerned, and `1.2.65536` wraps. All of these build,
install, and then fail to upgrade. Rejecting them at package time is the only place it is
cheap.

**Icons are copied, not converted.** The three platforms want `.icns`, `.png` and `.ico`, and
they disagree about sizes and colour profiles in ways a generic conversion gets wrong. A
packager that re-encodes images is a packager that owns an image pipeline; this one takes the
format the target asked for and says so.

**Signing and notarisation are not here.** Both need credentials and Apple's own tooling, and
an unsigned `.app` is still the correct input to `codesign`. Shipping to other people is M21.

**Sealing is a switch, not a consequence of what is installed.** The first version ran
`appimagetool` or WiX whenever it found one and staged when it did not, which reads as
helpful and is actually a test that cannot hold still: it passed here, where WiX is absent,
and failed on CI, where the GitHub Windows image ships it. *Whether a tool is installed* is
not something a test may branch on — a suite that does is testing the runner. `--stage-only`
makes the choice explicit, every test takes it, and the sealing path is a subprocess call
that is deliberately outside the tested surface. It is also a mode worth having on its own:
a pipeline that runs those tools itself wants their input without this one guessing at their
arguments.

**Rejected: cargo-bundle or tauri-bundler.** Both would have worked and both are more complete
than this. They are also a dependency on someone else's opinion about what a crisol application
is, at the exact milestone where that question is being answered, and `tauri-bundler` in
particular carries a WebView-shaped worldview that is the thing this engine exists to avoid.
Revisit at M21 when there is a real release process to serve.

---

## D-53 — Numbers are unboxed and everything else hides in the NaNs

**Status:** Accepted (M9) · **Affects:** M9, M11, M13, M16

ROADMAP §M9 says NaN-boxing on 64-bit and this records which way round it was done, because
the arrangement is not the obvious one and it is hard to change later: `Value` is the calling
convention as much as it is a type, so the IR (M11) and codegen (M13) are both built on this
byte layout.

**Numbers are stored as themselves; tagged values live in the space doubles do not use.** A
double has 2^52 NaN bit patterns and JavaScript can observe exactly one of them, so all but one
are free. The alternative — tag the pointers and box the doubles — costs an allocation and an
indirection on every arithmetic result. JavaScript's only number type *is* the double, so that
is the hot path by definition, and making it the slow one in order to keep pointer handling
tidy is the wrong way round.

**The tag reserves one mantissa bit beyond the quiet bit.** `TAG_BASE` is `0x7FFC…`, not
`0x7FF8…`. That extra bit is what leaves the canonical quiet NaN — the pattern every FPU
produces — on the *number* side of the line, so arithmetic that overflows into NaN needs no
handling at the point it happens. Reserving only the quiet bit would have made every NaN the
hardware produces look like a tagged value with payload zero.

**NaN is canonicalised on the way in, and this is the load-bearing safety property.** A NaN
carrying an arbitrary payload — which bit manipulation or a foreign producer can hand over,
even though arithmetic will not — can have the tag bits set. Without the rewrite it comes back
as an `Object` whose address is the mantissa, and the first thing that dereferences it crashes
a long way from the cause. That is exactly §3.1's "use-after-free bugs that appear only under
memory pressure", which is the failure mode M9 exists to design out. The rewrite costs one
predictable branch, and JavaScript cannot tell two NaNs apart, so nothing is lost.

Checked by removing it: `a_nan_with_the_tag_bits_set_is_still_a_number` fails, and the hostile
NaN is read back as an object.

**48 bits of address, refused rather than truncated.** Every platform this engine targets gives
user space a 48-bit virtual address, so a heap pointer fits exactly. `Address::new` returns
`None` above that instead of masking, because a truncated pointer is *wrong* rather than
obviously invalid and the crash lands somewhere else entirely.

**`kind()` is total over all 2^64 patterns.** `from_bits` is reachable from generated code, so
a pattern no safe constructor produces must not be able to abort the program. An unrecognised
singleton payload reads as `undefined` rather than panicking.

**A consequence worth knowing before someone reaches for `==`:** derived equality on `Value` is
JavaScript's `Object.is`, not `===`. `Object.is(NaN, NaN)` is true and bitwise equality agrees
*because* of the canonicalisation above; `Object.is(0, -0)` is false and bitwise equality agrees
because the sign bit differs. `===` disagrees with both. There is a test named after this so it
is discovered by reading rather than by debugging.

**Not decided here:** small-integer unboxing. Storing int32s in their own tag saves the
double↔int conversion in loops, and it also adds a second numeric representation that every
arithmetic site has to handle. Worth measuring against real code at M20 rather than assuming
now; nothing in this layout precludes it, since two tag slots are still free.

---

## D-54 — Shapes are a tree of remembered transitions, and lookup walks it

**Status:** Accepted (M9) · **Affects:** M9, M11, M13, §3.2, §3.4

An object carries a `ShapeId` and a flat slot array, never its own property names. Objects
built the same way share a shape, so the names are stored once for all of them — the same
argument as the style interner (D-21) applied to a different kind of repetition.

**Adding a property transitions to another shape, and the transition is remembered.** So
`{}` → `.x` → `.y` is walked once and reused forever: the second `{x: 1, y: 2}` a program
evaluates compares no names at all. Checked by removing the reuse — three tests fail, including
one that builds the same object a hundred times and asserts the table did not grow.

**Order is part of a shape's identity**, so `{x, y}` and `{y, x}` are different shapes. Not an
implementation artefact: JavaScript specifies insertion order for string keys and `Object.keys`
has to produce it.

**Assigning to a property the shape already has is not a transition.** Without that,
`for (…) obj.x = i` grows the tree once per iteration — a memory leak shaped like a hidden
class. It has its own test because it is the kind of thing that looks correct and is not.

**Lookup walks the chain to the root: O(properties).** The alternative is a flat map per shape,
which is O(1) to read and O(n²) in memory across a transition chain, for objects that are
mostly small. ROADMAP §3.4 already says where the speed comes from instead — "shape-based
lookup with a per-site monomorphic cache" — so the walk happens once per *call site* rather
than once per access, and §3.4 is equally explicit that "the generic path being the common
path in v1" is the expected budget. The cache belongs to the IR (M11). What belongs here is a
lookup whose answer is stable enough to cache, which is why `ShapeId` is dense and `Copy`.

A property table for wide shapes is the known next step if measurement asks for it. It is not
done speculatively.

**Two roots, and exoticness propagates.** §3.2's resolution is that shapes carry an `is_exotic`
bit and the fast path branches on it once, so programs that never construct a `Proxy` pay one
predictable branch rather than a check per access. Every transition inherits the bit — checked
by breaking it, because a `Proxy` that quietly became an ordinary object after one property
assignment would let the fast path specialise something it must not, and that is a wrong answer
rather than a slow one.

**`PropertyKey` is deliberately not `crisol_tree::Atom`.** The tracks do not converge until M16
(§4), and a runtime crate reaching into the UI tree for a string type would couple them years
early. The requirements differ as well: `Atom::lowercase` exists because HTML names are
case-insensitive, and applying it to a JavaScript property name would be a bug — `obj.X` and
`obj.x` are different properties. There is a test named after that.

---

## D-55 — Objects live in a slab behind checked handles, not behind raw pointers

**Status:** Accepted (M9) · **Affects:** M9, M13, §3.1

ROADMAP §3.1 names the GC/FFI boundary as M9's risk: Rust code holding a JS value must not
hide it from the collector, and getting it wrong gives use-after-free bugs that appear only
under memory pressure — "the worst possible failure mode to debug". Two decisions follow from
taking that seriously rather than agreeing with it.

**A `GcRef` is a slot index and a generation, not an address.** Reading through a handle whose
object has been collected fails its liveness check and returns `None`, even when the slot has
since been reused. That is `crisol-tree`'s `NodeId` argument (D-17) applied to a collector,
where it is worth more: a stale node handle is a bug, a stale object handle is the exact
failure §3.1 describes. Checked by freeing an object, allocating into its slot, and asserting
the old handle reads nothing.

Thirty-two bits of slot and sixteen of generation, because 48 is what a `Value` carries (D-53).
A handle that did not fit would have to be boxed and every object reference in the language
would cost an indirection. When the generation cannot advance the slot is **retired rather than
reused** — that leaks one slot per 65,536 reuses, against an ABA bug that reads one object
through another's handle.

**Rooting is a scope guard, because §M9 says to make it hard to misuse and prefers one to
manual push/pop.** There is no way to obtain a `Rooted` without a `Scope`, and a `Rooted`
borrows its scope, so the mistake is a compile error rather than something the collector
discovers later. Dropping is the only way to unroot; there is no `pop` to forget.

`alloc` and `collect` therefore take `&self` and the heap uses interior mutability. They have
to: a guard that restored the root stack on drop while allocation held `&mut self` would make
two live scopes impossible, and nested scopes are the ordinary shape of a call stack.

**Marking is precise.** An object's outgoing references are exactly the slot values that carry
an address, so nothing is retained because an integer happened to look like a pointer. There
is a test that puts a handle's bits into a slot *as a number* and asserts the target is still
collected.

### What this costs, and when it comes due

**The acceptance's ASAN clause is vacuous under this design rather than satisfied by it.**
There is no `unsafe` in `crisol-gc` or `crisol-value`, so a use-after-free in the sense ASAN
detects is not expressible. That is stronger than the acceptance asks for and it is worth
saying plainly, because "we ran ASAN and it was clean" would imply a check that did not
happen.

It is also not free and not permanent. It holds *because* objects sit in a slab behind checked
handles. At M13 compiled code will want to dereference objects directly — that is most of the
point of compiling — and at that moment the bounds and generation checks stop being free, the
representation has to grow a raw-pointer path, and ASAN starts having something to look at.
The right time to re-open this is when there is generated code to measure, not now.

**Also not decided:** generational or incremental collection. Mark-sweep stops the world and
walks everything live, which is fine for a heap that has not been measured yet and is the
first thing to revisit if pause times matter. §M9 asks for mark-sweep and that is what this is.

---

## D-56 — A cycle in the module graph is ordered, not rejected

**Status:** Accepted (M10); its MSRV clause **superseded by D-85** · **Affects:** M10, M13, M17

The easy mistake is to treat a module graph the way a build system treats a dependency graph,
where a cycle is an error to report and refuse. In ES modules a cycle is **specified
behaviour**: the modules are instantiated together, evaluated in depth-first post-order, and a
binding read before its module has evaluated is a `ReferenceError` from the temporal dead zone
rather than a link failure. `react` and `react-dom` have shipped cycles for years, so a graph
that refused one would refuse to build most real programs — and §3.3 is explicit that rejecting
constructs in code the developer did not write is the failure mode to avoid.

So `evaluation_order` cannot fail. `cycles()` reports which modules are in one, because a
consumer may want to warn or may want to explain a temporal-dead-zone error by pointing at one,
but nothing refuses to proceed. Reporting is deliberately *not* "every strongly connected
component": a component of one is a cycle only if the module imports itself, and without that
filter every acyclic module is reported and the report is useless. There is a test for exactly
that, and it fails when the filter is removed.

**The graph does not know about the parser.** §M10 wants `oxc` for parsing and `oxc_resolver`
for resolution, and both will feed this — but what a graph *is*, and what a cycle in one means,
is decided by the specification rather than by whichever crate read the source. Split, the
ordering rules are tested against hand-built graphs where a cycle takes three lines, instead of
against a `node_modules` tree where reproducing one is an afternoon.

**Both walks are iterative.** The input is somebody's dependency tree and its depth is not this
code's to bound; a recursive post-order walk turns a deep graph into a stack overflow, arriving
from a user's `node_modules` rather than from anything here. A 100,000-deep chain is in the
tests for that reason.

**Import records are kept, not merged.** `import {a} from "./m"; import {b} from "./m"` is two
import records of one module. Evaluation visits the module once regardless, but source order
decides evaluation order, so a graph that sorted or deduplicated edges would produce an order
the specification does not.

---

## D-57 — `require` is found by an exhaustive visit, not by matching the shapes we expected

**Status:** Accepted (M10); its MSRV clause **superseded by D-85** · **Affects:** M10, M12, §3.5

§M10's acceptance is "resolves and parses a real `node_modules` tree containing React,
producing a complete module graph with no unresolved imports". React 19 is CommonJS from top to
bottom — its entry is `module.exports = require('./cjs/react.production.js')` — so every edge in
that graph comes from a `require` call rather than from `import` syntax.

**A loader that understood only ESM would pass this acceptance by doing nothing.** It would walk
React, find no edges at all, and report a complete graph with no unresolved imports. That is the
trap in the acceptance's wording: *a missing edge makes "no unresolved imports" easier to
satisfy, not harder*. Any incompleteness in finding requests is therefore invisible to the very
test that is supposed to catch it.

So `require()` is found with `oxc_ast_visit`'s visitor, which walks every node, rather than by a
hand-rolled walk over the statement and expression shapes CJS "usually" takes. React's entry
puts its requires inside an `if`; its bundles put them inside functions; `require(require(x))` is
legal. A walker covering the cases someone thought of would miss edges silently, and silence is
exactly what this acceptance cannot detect.

ESM requests come from the parser's `ModuleRecord` — the specification's `[[RequestedModules]]`
— which is exactly right for `import` and `export … from` and correctly does *not* contain
`require`. The two sets are merged by source position, because `requested_modules` is a map and
its iteration order is not source order, and source order is what decides evaluation order.

**The tree is installed, not vendored.** What makes this an acceptance is `exports` maps,
conditions, CJS entry points and a dependency living in another package, laid out the way npm
lays them out. A committed fixture would satisfy the sentence and test nothing. CI installs a
**pinned** React so that a React release cannot turn a green branch red without a commit, and
`CRISOL_REQUIRE_NODE_MODULES` makes an absent tree a failure rather than a skip — the same
arrangement as `CRISOL_REQUIRE_GPU`, for the reason the workflow already gives.

**Both `NODE_ENV` branches stay in the graph.** `if (process.env.NODE_ENV === 'production')
require(A) else require(B)` contributes two edges. That is correct for a graph, which records
what *could* be imported; §3.5's concern — that the dev build's invariant machinery must not
reach a release binary — is an optimisation pass's job at M12, and it needs both branches to be
present in order to remove one. The test asserts both are there, so the day one disappears is a
failure rather than a smaller number nobody looked at.

### A note on how this decision was nearly not made

Both of this milestone's supposed blockers were asserted without measurement and both were
wrong. `oxc` was called too large for this machine's disk; it is 292 MB of `target` and builds
in fifteen seconds. The acceptance was called unreachable because `npm` is aliased to a broken
`pmg` wrapper; a real React tree was already on the machine, and the npm behind the alias runs
fine when invoked directly. Neither claim survived thirty seconds of checking, and both were
written into `STATE.md` as facts first.
## D-58 — Terminators are a field, safepoints are mandatory, and the lattice is shallow

**Status:** Accepted (M11) · **Affects:** M11, M12, M13, §3.1

Three decisions in the IR, each of which is about what the *next* milestone will be able to
rely on.

**Terminators are a separate type from operations, so a block holds a `Vec<Op>` and exactly one
`Terminator`.** "Every block ends with one terminator, and none appears in the middle" is then
not a rule the verifier enforces — it is a shape that cannot be written down. §M11's acceptance
asks for a verifier that "rejects malformed graphs", and the best way to reject a class of
malformed graph is to make it unrepresentable, leaving the verifier for what a type cannot say.

**Safepoints are mandatory on anything that can collect, and the verifier rejects both
directions.** §M11 is unusually firm — "the IR must represent safepoints explicitly or the GC
integration in M13 will not work" — so a missing one is refused rather than inferred later. The
*other* direction is refused too: a safepoint on a `Const` means whoever built the graph did not
know which operations collect, and the ones they missed are the dangerous half. Both were
checked by removing the check and watching the tests fail.

`PropertyLoad` counts as able to collect. A getter is a call, and on an exotic shape (D-54) the
lookup itself runs user code. Treating it as safe would be right for the common case and wrong
for the one that matters, which is the wrong way round when the failure mode is §3.1's
use-after-free under memory pressure.

**SSA uses block parameters rather than phi nodes.** They are equivalent, Cranelift takes block
parameters (§4 names it as the backend), and they make the verifier's job concrete: an edge
passes arguments, so argument count and type can be checked per edge instead of a phi's operands
being checked against an implicit predecessor order.

**The type lattice is deliberately shallow.** `Never ⊑ {Undefined, Null, Bool, Number, String,
Object(shape?)} ⊑ Unknown`, and that is all. A richer lattice infers more and gives the analysis
more places to be subtly wrong in a way that produces *faster incorrect code*. This one answers
the question codegen actually asks — "can I skip the check?" — and says `Unknown` whenever it
cannot be sure, which is safe and merely slow.

`Object` carries an optional shape because that is where specialisation comes from: a property
access on `Object(Some(s))` resolves to a slot at compile time. Joining two different shapes
forgets both, because the alternative is picking one, which is how a field gets read from the
wrong offset.

The laws are tested as laws — join commutative, associative, idempotent, an upper bound of both
operands, and agreeing with the subtype relation — over every pair and triple of types. A
lattice that is only *mostly* a lattice yields an analysis whose answer depends on the order
passes ran in, and that surfaces as a miscompilation weeks later rather than as a failing test.

---

## D-59 — Locals lower to slots; SSA construction is a separate pass

**Status:** Accepted (M11) · **Affects:** M11, M12

A `let` becomes a numbered slot and reading it is a `Load`, so a control-flow merge needs **no
block parameters at all**: both arms of an `if` wrote the same slot and the code after reads it.
Promoting slots to SSA values — the `mem2reg` every compiler has — is a separate pass and
belongs with the other optimisations (M12).

The alternative is constructing SSA during lowering, which means implementing Braun-style
incremental φ insertion *while also* getting the AST walk right, and then debugging the two
together when a value comes out wrong. Split, each half is checkable alone: this one emits IR
the verifier accepts, and the promotion pass is a graph-to-graph transformation with an obvious
before and after.

The IR's block parameters are therefore unused by lowering today. They are not speculative —
they are what the promotion pass will write, and having them in the IR first is why that pass
can be written without changing the IR underneath it.

**An unsupported construct is recorded, never guessed.** §3.3 says rejecting a construct in code
the developer did not write is the failure mode to avoid — but a *compiler* that silently emits
`undefined` for syntax it did not understand is worse than one that refuses, because the result
is a program that runs and is wrong. So lowering always produces a function, everything it did
not understand lands in `Lowered::unsupported`, and `Lowered::is_faithful` exists because
checking a `Vec` is empty is easy to forget and a method named after the question is not.

`unfaithful_programs_are_reported_not_guessed` takes twelve constructs the lowering does not
handle and asserts each is *named*. The corpus is what works; that test is what does not, and
the two are checked against each other rather than against a claim in a comment.

**An object literal's value is typed `Object(None)`, not `Object(Some(root))`, and the
difference is soundness rather than precision.** A type in SSA is fixed for the value's whole
life, but an object's shape changes as properties are added — so typing the result
`object#root` after two `PropertyStore`s claims the object is still empty, and a pass trusting
that would resolve `.a` to no slot at all. `Object(None)` says the one thing that stays true.

Recovering the precise shape needs either shape transitions modelled in the IR or types attached
to program points rather than to values. Both are M12's, and both beat guessing now. This was
caught by reading the first generated snapshot rather than by a test, which is the argument for
the snapshot being reviewed rather than merely regenerated.

**The corpus is representative of what lowers**, not of JavaScript. It has no arithmetic, no
functions and no `for` loops, because those do not lower yet. Saying "thirty representative
programs" without saying that would be the more flattering sentence and the less true one.

---

## D-60 — The object model follows the specification's shape, including its asymmetries

**Status:** Accepted (M12) · **Affects:** M12, M13, §3.2

`ValidateAndApplyPropertyDescriptor` (ECMA-262 10.1.6.3) is written out rather than
simplified, because every rule in it that looks redundant is load-bearing:

- A **non-configurable** property can still have its value changed if it is also **writable**.
  Freezing needs both bits, and an implementation that treats `configurable: false` as "frozen"
  rejects legal programs.
- A frozen property may be "changed" to the value it already has, by **SameValue** — so `NaN`
  to `NaN` is allowed and `0` to `-0` is not. `Value`'s derived equality *is* `Object.is`
  (D-53), so this is one comparison rather than a special case, which is the payoff for having
  canonicalised NaN back at M9.
- Writability goes true → false and never back, on a non-configurable property.
- Changing a data property into an accessor, or back, needs `configurable` — in both
  directions.
- A descriptor asking for nothing is allowed on anything, including a frozen property on a
  non-extensible object. Asking for no change is not a change.

Each is a line in the spec and a test. The code's shape follows the specification's on purpose:
when the two disagree, the diff should be obvious rather than requiring someone to re-derive
the rule.

**`[[Set]]` consults the prototype chain before deciding where to write**, which is the rule
most likely to be "simplified" away. `Object.freeze(proto)` stops `child.x = 1` from creating
an own property on the child — surprising, correct, and invisible until someone freezes a
prototype. Checked by making `[[Set]]` local and watching the test fail.

**`[[OwnPropertyKeys]]` puts array indices first, ascending, then strings in insertion order.**
`Object.keys({b: 1, 2: 2, a: 3, 1: 4})` is `["1", "2", "b", "a"]`, and code that renders a
keyed list depends on it. Only *canonical* decimals count: `"01"`, `"1.0"` and `"-0"` are
ordinary string keys, and moving them into the numeric group would reorder `Object.keys` in a
way no engine does.

**Getters are returned, not called.** `[[Get]]` on an accessor has to call a function and
nothing in this crate can call one, so it hands back `Got::Getter` and the caller performs the
call. Pretending otherwise would mean inventing a calling convention here, in the crate least
equipped to own one.

### What this is not yet joined to

[`crisol_value::Shapes`] is the fast path — a data property in a slot, resolved at compile time
(D-54). This is the general path, where a property can be an accessor, non-enumerable or
frozen. Real engines keep both and spill from the first to the second when a property stops
being ordinary.

Marrying them is the next piece of work and deliberately not done here: the join decides when
an object leaves the fast path, which is the decision §3.2's "one predictable branch" rests on,
and it deserves its own diff rather than arriving underneath a descriptor implementation.

---

## D-61 — The microtask queue is FIFO, drains to empty, and `then` is never synchronous

**Status:** Accepted (M12) · **Affects:** M12, M15

§M12 singles `Promise` out: *"job queue ordering must match spec or async code misbehaves in
ways that look like race conditions."* Nothing here is concurrent — every job runs to completion
on one thread — so the bugs look like races only because the order is observable and the code
depending on it never says so. Three rules carry that:

**`then` always queues, even on a settled promise.** `Promise.resolve(1).then(f)` does not call
`f` before `then` returns. Code that relied on the synchronous case would work until the promise
happened to be pending, which is exactly the intermittent failure §M12 describes.

**The queue is FIFO and drains to empty, including jobs queued by jobs.** That is what makes two
chains interleave step by step — `a1, b1, a2, b2`, not `a1, a2, b1, b2` — and a queue that ran
one chain to completion first would change the behaviour of every `await`-heavy program. It is
also why an endless `.then` chain starves the event loop rather than yielding: specified, not an
oversight.

**A missing handler passes the settlement through *as it was*.** A rejection arriving at
`.then(onFulfilled)` must continue as a rejection. Forwarding it as a fulfilment means
`p.then(onFulfilled).catch(handler)` never reaches the `catch`, and the program carries on with
an `Error` where it expected data — a wrong answer rather than a crash. This was written wrong
first time and caught by reading it back before the tests existed.

All three were checked by breaking them: a LIFO queue fails the interleaving test, a
fulfil-always pass-through fails the rejection-forwarding test, and a synchronous `then` fails
five.

**Reactions are Rust closures, and the queue really runs them.** Elsewhere in this crate a thing
that would need to call a JavaScript function hands it back instead ([`Got::Getter`]) — but here
*ordering is the entire content*, so returning jobs uncalled would leave nothing to test. When
the interpreter lands, a job becomes "call this function" and none of the ordering above
changes.

**Not modelled yet:** the spec's `NewPromiseResolveThenableJob` adds a tick that this does not,
so adoption costs one extra microtask here where a real engine charges two. The tests assert the
*relative* order that follows from adoption being asynchronous at all, not a tick count — an
assertion of parity would be a claim this implementation has not earned.

---

## D-62 — Three equalities, and `Map` uses the one that is neither of the others

**Status:** Accepted (M12) · **Affects:** M12

| | `NaN` vs `NaN` | `0` vs `-0` |
|---|---|---|
| `===` (strict) | different | same |
| `Object.is` (SameValue) | same | different |
| **`Map`/`Set` (SameValueZero)** | **same** | **same** |

`Value`'s derived equality is `Object.is` (D-53). That is exactly right for property
descriptors, where the spec asks for SameValue (D-60), and **wrong for `Map` keys**. Using it
would give a map with two entries that print identically and neither of which `get(0)` reliably
finds — a bug that survives every casual test, because nobody writes `-0` on purpose. It arrives
from arithmetic.

So map keys go through a wrapper that folds `-0` into `0`. NaN needs no handling because M9
canonicalises it on the way into a `Value`, which is the second time that decision has paid for
itself. Checked by removing the fold: three tests fail.

**Entries live in a `Vec` with tombstones, not only in a hash map.** Insertion order is
observable, and the spec is specific about mutation during iteration: an entry deleted before
the iterator reaches it is *not* visited, and one added during iteration *is*. A `Vec` of
positions gives both; a `HashMap` alone gives neither. It is also why an iterator over a `Map`
whose body keeps adding will not terminate — specified, not an oversight.

Re-setting an existing key keeps its **position and its original key**: a `Map` used as an LRU
by re-setting would not work, and `map.keys()` after `set(-0, …)` on a `0`-keyed map still
reports `0`.

## D-63 — JSON is strict on the way in and exact on the way out

**Status:** Accepted (M12) · **Affects:** M12

JSON looks like a JavaScript literal and is not. Trailing commas, comments, single quotes,
unquoted keys, leading `+`, leading zeros, hexadecimal, `NaN` and `Infinity` are all rejected,
because accepting any of them makes `JSON.parse` succeed on input every other parser refuses —
which turns a clear error at the boundary into corrupt data further in. Eighteen of them have a
test.

**Surrogate pairs are joined.** `😀` is one character, not two. Without joining, both
halves become replacement characters and an emoji turns into two question marks somewhere
downstream, with nothing at the point of failure to say why. Lone surrogates are refused rather
than passed through.

**A raw control character inside a string is an error**, not the character: a literal newline
between the quotes is malformed JSON even though it is obvious what was meant.

On the way out: `NaN` and the infinities become `null`, because JSON cannot write them and
emitting `NaN` would produce output no other parser accepts. `-0` becomes `0`, so **a round trip
loses the sign** — specified, and a real information loss worth knowing rather than discovering.
`/` is deliberately *not* escaped; it is legal either way and escaping it differs from every
other implementation for no benefit.

**Objects keep insertion order**, in a `Vec` rather than a `BTreeMap`. Sorting keys would
quietly rewrite every document that round-tripped through, which is the kind of change that
shows up as a spurious diff in someone else's repository.

---

## D-64 — A hole is not `undefined`, and truncation can fail halfway

**Status:** Accepted (M12) · **Affects:** M12

Everything unusual about an array comes from `length` being tied to the indices that exist:
writing an index at or beyond it raises it, writing a smaller one deletes the elements above.
Two consequences are worth writing down because both are easy to get wrong *by being
reasonable*.

**A hole is not a property holding `undefined`.** `[, 1]` and `[undefined, 1]` both read
`undefined` at index 0, and only the second answers `0 in a` with true. Every iterating method
has to decide which it means and they do not all agree — `forEach` skips holes, `map` preserves
them, `Array.from` fills them. So `has` is a separate question from `get` here, rather than
`get` returning `undefined` and leaving each caller to guess which kind of nothing it found.

**`ArraySetLength` deletes from the top down and stops at the first element it cannot delete**,
leaving `length` one above it and reporting failure. Freezing one element makes `a.length = 0`
shrink the array only as far as that element — a *partial* success.

An implementation that treated truncation as atomic would be wrong in both directions at once:
it would refuse a change the spec allows (when the obstruction is above what was asked for) and
discard elements the spec protects (if it deleted first and checked after). Checked by making it
atomic and watching the test fail.

Smaller ones that follow from the same place: `delete` leaves a hole and does **not** shorten
the array, which is the whole difference between `delete` and `pop`; a non-writable `length`
stops `push` as well as assignment past the end, because growing *is* writing `length`; and
`2^32 - 1` is a valid length but not a valid index, so `a[4294967295] = x` creates an ordinary
string-keyed property rather than an element.

---

## D-65 — The coercions are written from the grammar, not from a parser that is nearly right

**Status:** Accepted (M12) · **Affects:** M12, M13

`ToBoolean`, `ToNumber` and `ToString` are short and have an unusually high density of
surprises. Three are worth recording because getting them wrong is *easy* and *silent*.

**The falsy list is closed.** `undefined`, `null`, `false`, `±0`, `NaN`, `""`. Nothing else.
`Boolean("0")` and `Boolean("false")` are both true, and an implementation that "helpfully"
added `"0"` would break every truthiness check on a string in the ecosystem.

**`ToNumber` is not `parseInt`.** `Number("10abc")` is `NaN`; `parseInt("10abc")` is `10`.
Reaching for the lenient one because it usually works turns malformed input into a plausible
number, which is worse than a failure. `Number("")` is `0` — that is why `+[]` is `0` — and
`Number("   ")` is `0` too.

**Rust's `f64` parser is close to the grammar and not the same as it**, so the differences are
excluded explicitly rather than hoped over: `"inf"`, `"infinity"` and `"nan"` are Rust literals
and not JavaScript ones, `"1_000"` uses a separator that `ToNumber` does not allow, and a lone
`"."`, `"+"` or `"-"` is neither. Each has a test. Delegating to a parser that is *nearly* right
is the kind of shortcut that shows up years later as one engine disagreeing with the others.

**`String(-0)` is `"0"`.** The sign is observable through `Object.is` and not through text —
the mirror image of the `Map` key rule (D-62), and the reason those two cannot share one
comparison. The changeover to exponential form is exactly at `1e21` and below `1e-6`, both
specified rather than float-printing accidents, and the exponent always carries its sign
(`1e+21`, not Rust's `1e21`).

## D-66 — Well-known symbols are shared without being registered

**Status:** Accepted (M12) · **Affects:** M12

Three kinds of symbol behave differently in ways that are easy to conflate:

| | equal to another with the same description? | in the registry? |
|---|---|---|
| `Symbol("x")` | no | no |
| `Symbol.for("x")` | yes | yes |
| `Symbol.iterator` | there is only one | **no** |

The third row is the trap. Well-known symbols are shared across every realm, which *looks* like
registry behaviour — but `Symbol.keyFor(Symbol.iterator)` is `undefined`. Putting them in the
registry would make `Symbol.for("Symbol.iterator")` hand back the real one, which is exactly the
collision the registry's separate namespace exists to prevent. There is a test that asks for
that key and asserts it gets an impostor.

Also recorded because it is routinely conflated: `Symbol()` has **no** description while
`Symbol("")` has an empty one, and `description` reports `undefined` for the first.

## D-67 — Every error kind inherits from `Error`, and `name` lives on the prototype

**Status:** Accepted (M12) · **Affects:** M12

`TypeError.prototype`'s prototype **is** `Error.prototype`. That is what makes
`new TypeError() instanceof Error` true and what makes `catch (e) { if (e instanceof Error) }`
catch all of them. An implementation that gave each kind an independent prototype would pass
every test that constructs one and fail every real catch block in the wild — a failure that
only appears in someone else's code.

`name` comes from the prototype rather than the instance, which is observable:
`Object.keys(new TypeError("x"))` does not contain `"name"`, and `err.name = "Mine"` shadows
rather than replaces. `message` is the opposite — an own property, and only when non-empty,
which is why `new Error()` and `new Error("")` differ from `new Error("x")` in `Object.keys`.

`Error.prototype.toString` joins the two with `": "` **only when both halves exist**: a message
with no name is just the message, and a name with no message has no trailing colon. That detail
is in every stack trace anyone has ever read.

---

## D-68 — A `Proxy`'s traps are the easy half; the invariants are the point

**Status:** Accepted (M12) · **Affects:** M12, M13, §3.2

§3.2 makes `Proxy` a named product risk — it cannot be rejected if the ecosystem is a goal,
because Vue 3's reactivity, MobX, Immer, Valtio and Solid stores all depend on it. That
decision is about *cost*: shapes carry an `is_exotic` bit (D-54) so the fast path branches once.
This is about *correctness*, which is a separate and larger problem.

**A trap is a function call. What makes `Proxy` safe to have in a language is that the spec
checks the trap's answer against the target and throws when they disagree.** Without those
checks a proxy could report that a frozen property holds a different value than it does, and
every piece of code that reasoned about `Object.freeze` — including the engine's own optimiser —
would be reasoning about a lie.

So the invariant checks are the content, and each has a test that builds a *lying* trap and
asserts the lie is refused:

| trap | may not |
|---|---|
| `get` | report a non-configurable, non-writable property as anything but its value |
| `set` | claim success when that property's value would change |
| `has` | report a non-configurable own property as absent |
| `deleteProperty` | claim to have deleted a non-configurable property |
| `getOwnPropertyDescriptor` | report `undefined` for a non-configurable property |
| `ownKeys` | omit a non-configurable key, or invent one on a non-extensible target |
| `isExtensible` | disagree with the target **at all** |

That last row has *no latitude*, unlike the property traps where a proxy may invent properties
freely. `Object.isExtensible` is how code decides whether a shape can still change, so a proxy
that lied about it would invalidate that reasoning everywhere.

**An implementation with the traps and without the checks passes every test that uses a proxy
and fails only the ones that try to break one** — which is the direction real code exercises
after someone has already shipped a bug. Checked by removing the `get` check and watching its
test fail.

**Revocation is checked before the handler**, because revocation exists precisely to detach the
handler; consulting it first would defeat the mechanism. A revoked proxy with a lying trap
reports *revoked*, not *invalid*, and there is a test for that ordering.

## D-69 — `done` is coerced, and leaving a loop early closes the iterator

**Status:** Accepted (M12) · **Affects:** M12

`IteratorComplete` calls `ToBoolean` on `result.done`. So `{ done: 0 }` is **not** finished and
`{ done: "false" }` **is** — `"false"` is a non-empty string and therefore truthy (D-65). An
implementation comparing `done === true` loops forever on the first; one comparing `done == true`
disagrees somewhere else again. Checked by replacing the coercion with a comparison.

**The final result's `value` is a return value, not an element.** `for…of` and spread discard
it; `yield*` is the one place it is visible. Collecting has to stop *at* the done step rather
than after it.

**Leaving a loop early calls the iterator's `return`.** That is how a generator's `finally` runs
and how whatever the iterator was holding gets released. Skipping it leaks, and the leak is
invisible because the happy path — running to exhaustion — never exercises it. Exhaustion is
*not* early exit and must not close; there are tests for both directions.

**A finished iterator stays finished.** Once a done step has come out, later calls report done
again even if the underlying sequence has more. Without it an exhausted iterator asked again
would restart, and the protocol has no way to notice.

---

## D-70 — `isFrozen` is vacuously true, and `seal` differs from `freeze` by one bit

**Status:** Accepted (M12) · **Affects:** M12

`Object.isFrozen(Object.preventExtensions({}))` is **true**. Freeze was never called; the object
simply has no properties that could change and cannot gain any, so every condition in the
definition holds over an empty set. `isSealed` is the same.

This matters because code branches on `isFrozen` to decide whether it may mutate, and will take
the frozen path for an object nobody froze. An implementation that "corrected" it by tracking a
`frozen` flag would be more intuitive and would disagree with every engine. Checked by making
`isFrozen` demand at least one property and watching the test fail.

**`seal` and `freeze` differ by exactly one bit.** `seal` makes every own property
non-configurable and stops extensions; `freeze` does that *and* makes data properties
non-writable. **A sealed object's values can still change — only its shape is fixed.**
Conflating them gives either an object that reports sealed and silently accepts writes, or one
that rejects writes nobody asked it to reject. Checked by making `seal` also clear `writable`.

An accessor has no `writable` attribute, so freezing must not ask for one on it — and an
accessor does not prevent an object from being frozen.

## D-71 — `Number.isNaN` and the global `isNaN` are different functions

**Status:** Accepted (M12) · **Affects:** M12

| | `"NaN"` | `"1"` | `undefined` | `true` |
|---|---|---|---|---|
| `Number.isNaN` | `false` | `false` | `false` | `false` |
| global `isNaN` | **`true`** | `false` | **`true`** | `false` |
| `Number.isFinite` | `false` | **`false`** | `false` | **`false`** |
| global `isFinite` | `false` | **`true`** | `false` | **`true`** |

The globals coerce with `ToNumber` first; the `Number` ones do not. Reaching for whichever
happens to be in scope is how a string that looks numeric passes a guard meant to reject it —
`isFinite("1")` is `true`. Both are implemented, next to each other, so the difference is
visible at the point where someone picks one.

`Number.isInteger(5.0)` is **true**: every JavaScript number is a double, so `5` *is* `5.0` and
there is no separate integer type for this to distinguish.

`Number.isSafeInteger` stops at `2^53 - 1` because beyond it the representable doubles are
further apart than 1 — `2^53` and `2^53 + 1` are the same value. There is a test asserting that
collision directly, because the boundary means nothing without it. It is also why APIs with
64-bit ids send them as strings.

---

## D-72 — A JavaScript string is UTF-16, and is not required to be well-formed

**Status:** Accepted (M12) · **Affects:** M12, M13, M15

`JsString` stores `Vec<u16>`, not Rust's `String`.

A JavaScript string is a sequence of 16-bit code units and **may contain a lone surrogate**:
`"\uD800"` is an ordinary one-element string. Rust's `String` cannot hold that at all, so using
one would mean either rejecting legal input or silently replacing it with U+FFFD — corrupting
data at the boundary and losing the ability to round-trip anything that arrived over a network.

The cost is a conversion at every Rust boundary. What it buys is correctness on the cases that
actually occur: half an emoji arriving in one chunk of a stream, a filename from a Windows API,
a `JSON.parse` of a document written by something careless. `to_rust` returns `None` rather than
substituting, because a lossy replacement is how text gets corrupted somewhere far from where it
went wrong; `to_rust_lossy` exists and is documented as diagnostics-only.

**Length counts code units; iteration yields code points.** `"😀".length` is 2 and
`[..."😀"].length` is 1, and every index-taking method — `charAt`, `slice`, `indexOf`,
`substring` — works in code units. Slicing at an odd boundary therefore splits an emoji in half
and yields a lone surrogate. That is specified, and an implementation that "helpfully" snapped
indices to code-point boundaries would return different strings than every engine *and* stop
`slice` composing with `indexOf`.

**`slice` and `substring` differ twice**, which is what makes substituting one for the other a
reliable bug: `substring` **swaps** arguments that are the wrong way round and **clamps**
negatives to zero, while `slice` returns `""` and counts negatives from the end.

**`trim` removes the byte-order mark.** U+FEFF is not classified as whitespace by Unicode and
the specification trims it anyway — the one people miss, and the reason a file beginning with a
BOM otherwise leaves an invisible character on the front of its first field.

Three of these were checked by breaking them: making `slice` swap, dropping U+FEFF from the
whitespace set, and making `to_rust` lossy each fail their tests.

---

## D-73 — `Invalid Date` is a state, not an error, and pre-epoch arithmetic must floor

**Status:** Accepted (M12) · **Affects:** M12, M15

A `Date` is one number: milliseconds since the epoch. Three rules about that number carry most
of the correctness.

**`TimeClip` invalidates rather than clamps.** The time value must be an integer with magnitude
at most `8.64e15`; anything else becomes `NaN` and the date is permanently invalid. Clamping
would let a date **silently become a different date**, which is worse than an obviously broken
one. It must run on every construction and mutation, and `-0` is normalised so two dates either
side of the epoch do not compare unequal through a sign nobody can see.

**`day_from_time` floors; `time_within_day` uses `rem_euclid`.** Truncating puts
1969-12-31T23:00Z in day 0 rather than day -1, and a plain remainder gives it an hour of `-1`.
Both look correct for every date anyone tests by hand, and are wrong for everything before 1970.

**The epoch was a Thursday**, so the weekday offset is 4. Getting that constant wrong shifts
every weekday in the program by a fixed amount, which looks like a timezone bug and is not.

All three were checked by breaking them.

**Months wrap and days are 1-based while months are 0-based.** `new Date(2020, 12, 1)` is
January 2021 and `new Date(2020, 0, 0)` is 31 December 2019 — both specified, both used
deliberately, since `new Date(y, m + 1, 0)` is the idiomatic last day of month `m`. The
0-based/1-based inconsistency is in the language; normalising it here would make every ported
program wrong by one month.

**Only UTC.** Local-time accessors need the host's zone *and* its historical transition table,
which is M15's to supply. Implementing them against a guess would produce a date that is right
in one timezone and silently wrong in the rest — the worst available outcome, because it works
for whoever wrote it.

`toISOString` returns `None` for an invalid date rather than a string, because it **throws** a
`RangeError` where `toString` returns `"Invalid Date"` — two methods on the same object with
different failure modes, and the caller has to pick.

---

## D-74 — `regress`, because `lastIndex` is the hard part and backreferences are non-negotiable

**Status:** Accepted (M12) · **Affects:** M12

§M12 names `regress` and the reason is worth stating. Rust's `regex` crate deliberately omits
**backreferences and lookaround** to guarantee linear-time matching. JavaScript has both and
real code uses them, so a "close enough" engine would reject patterns that work in every
browser. The trade is that a pathological pattern can backtrack — a real denial-of-service
surface, and it belongs in the same conversation as any other untrusted input.

**What `regress` does not supply is the mutable cursor**, because it is not a JavaScript engine.
That cursor is the single most surprising thing about `RegExp`:

```js
const r = /a/g;
r.test("a");   // true   — lastIndex is now 1
r.test("a");   // false  — searching from 1 finds nothing, and resets to 0
r.test("a");   // true   — again
```

Three rules carry it, each mutation-tested:

- **`test` is `exec` with the result discarded**, so it mutates exactly as much. A stateless
  `test` would disagree with `exec` on the same object, which is worse than either behaviour on
  its own. Breaking this fails four tests.
- **A failed match resets `lastIndex` to zero.** That reset is what makes repeated calls
  *alternate* rather than staying false forever.
- **`y` anchors at `lastIndex`; `g` searches from it.** A sticky match found later in the string
  is not a match.

Without `g` or `y`, `lastIndex` is **inert** — assignable, and changes nothing. That is its own
source of confusion and there is a test pinning it.

`flags` reports in the specification's fixed order, so `/x/yg.flags` is `"gy"`. Echoing source
order would make two equivalent regexes compare unequal as strings. A repeated flag is a
`SyntaxError`, not something to ignore — accepting `/x/gg` lets a typo through.

**An empty match advances by one character**, or iteration never terminates: `/(?:)/g` matches
empty at every position. By *character*, not byte, so the bump cannot land inside a multi-byte
sequence and panic.

---

## D-75 — `Reflect` reports failure; `Object` throws. That difference is the point

**Status:** Accepted (M12) · **Affects:** M12

| | on failure |
|---|---|
| `Object.defineProperty` | **throws** a `TypeError` |
| `Reflect.defineProperty` | returns **`false`** |

The same split runs through `set`, `deleteProperty`, `preventExtensions` and `setPrototypeOf`.
Code that wants to *attempt* an operation and branch on the outcome has to wrap the `Object`
form in a `try`, which conflates "this was not allowed" with "something else went wrong inside a
getter". `Reflect` separates them, and that is the whole reason it exists.

**An implementation that made `Reflect.defineProperty` throw would still pass every test that
defines a property successfully.** The difference only appears on the failure path — the path
people write least and rely on most — so every test here exercises a refusal rather than a
success.

`Reflect.set` returning a boolean matters for the same reason: plain assignment *evaluates to
the value*, so it cannot report failure at all, and in sloppy mode a refused write is silent.

**`Reflect.ownKeys` includes non-enumerable properties**, unlike `Object.keys`. It mirrors the
internal method, not the iteration helper, and conflating the two was mutation-tested.

## D-76 — `new Boolean(false)` is truthy, and that is not a quirk

**Status:** Accepted (M12) · **Affects:** M12

`Boolean(x)` is `ToBoolean` and gives a primitive. `new Boolean(x)` gives an **object**, and
every object is truthy — so `if (new Boolean(false))` takes the branch.

This follows from objects being truthy, which is the same rule that makes `if (obj)` a null
check. It is not a special case for `Boolean` and must not be "fixed": a wrapper whose
truthiness followed its primitive would make `if (obj)` unreliable for every other object type.

`BooleanObject::is_truthy` is a `const fn` returning `true` precisely so the claim is in the
type rather than in a comment, and there is a test — because the assertion reads as a mistake.

## D-77 — An async step is a promise, and a rejected one ends the iteration

**Status:** Accepted (M12) · **Affects:** M12, M15

`for await` awaits each result, so the async protocol is the synchronous one with a promise
around every answer. Two consequences that are easy to miss:

**`done` is still coerced, and coerced *after* the promise settles.** A promise that fulfils
with `{ done: "false" }` finishes the loop (D-65, D-69).

**A rejected step ends the iteration and the rejection propagates.** Swallowing it and treating
it as "no more items" would turn a failed network page into a **quietly truncated list** — the
failure mode that looks like success, and the one that gets noticed weeks later by whoever
counts rows.

An already-fulfilled step promise is still asynchronous: its handler runs as a microtask (D-61),
which is what makes `for await` yield to the queue on every iteration even when nothing waits.

---

## D-78 — M12's acceptance cannot be met before M13, and the harness says so in numbers

**Status:** Accepted (M12) · **Affects:** M12, M13

§M12's acceptance is *"the relevant `test262` subset passes at >80% for implemented builtins"*.
**Every test262 test is a JavaScript program that must be executed**, and there is no way to
execute JavaScript in this repository: `compiler/codegen` is a stub scheduled for M13, `opt` is
a stub scheduled for M20, and there is no interpreter. Checked rather than assumed — the one
grep hit for "execute" was `evaluation_order`, which orders modules.

**So M12's acceptance depends on M13.** That is an ordering problem in the roadmap, not in the
implementation, and it is worth writing down: M12 is described as "large but mechanical, and
the most parallelizable work in the project", which is true of *writing* the builtins and not
true of *demonstrating* them.

**The pass rate is undefined, not 0%.** Reporting "0 of 12,719 passing" would imply the tests
ran and failed, which is a different and less accurate claim than "there is no way to run them".
The harness prints the distinction explicitly, because a number in a status table outlives the
caveat next to it.

### What the harness does do

It **measures the acceptance** rather than asserting one. Over the sparse subset for the
implemented builtins it finds:

| | |
|---|---|
| cases | 12,719 |
| need extra harness includes | 3,169 |
| expect failure (`negative:`) | 192 |
| `async` | 505 |
| distinct features required | 99 |

The frontmatter parser is hand-written against test262's restricted YAML subset — scalars, `|`
block text, `[a, b]` flow sequences — because a general parser would accept documents the corpus
does not contain while still needing the same amount of glue. The risk that carries is *silently
mis-parsing something unusual*, so the parse test runs over **all 12,719 files** rather than a
sample, and the counts were cross-checked against independent `grep`s: files, includes, negative
and async all match exactly.

`_FIXTURE.js` files are excluded. They are imported *by* tests rather than being tests, and
counting them would inflate the denominator — the wrong direction to be wrong in for a
percentage-based acceptance.

### CI

Fetched sparsely, **on Linux only**. The suite is a large checkout for a step that currently
validates a parser rather than running anything, so paying for it on three platforms would be
cost without a matching guarantee. When there is an execution engine this should widen to every
platform, because a pass rate is per-target.

`CRISOL_REQUIRE_TEST262` makes an absent suite a failure rather than a skip — the same
arrangement as `CRISOL_REQUIRE_GPU` and `CRISOL_REQUIRE_NODE_MODULES`, for the same reason. All
three paths were verified: absent-and-optional skips, absent-and-required fails,
present-and-required runs.
## D-79 — The IR had no arithmetic, and M13's acceptance needs it

**Status:** Accepted (M13) · **Affects:** M11, M13

§M11's deliverable lists the IR's ops: *"Load, Store, Call, PropertyLoad, PropertyStore,
CreateObject, CreateArray, Closure, Await, Throw, Branch, Compare"*. There is **no arithmetic
op in that list**, and M11 was built to it.

§M13's acceptance is that *"`main.ts` containing arithmetic, closures, classes, and array
methods compiles to a standalone binary"*. **All four of those were in M11's recorded
`unsupported` list**, and the first of them could not even be represented in the IR.

That is a gap in the plan rather than the implementation, and it is worth recording because the
plan reads as though M13 begins where M11 stopped. It does not: M13's acceptance requires
extending M11 first.

### `Add` is the odd operator

Every arithmetic operator except `+` coerces both operands with `ToNumber` and produces a
number. `+` does not — after `ToPrimitive`, a string operand concatenates. So `1 + 1` is `2` and
`1 + "1"` is `"11"`.

`Op::Binary` therefore types `Add` as **`Unknown`** and everything else as `Number`. Typing
`Add` as `Number` would let codegen emit a float add for a string concatenation, which is a
miscompilation rather than a slow path. `BinaryOp::is_always_numeric` exists so that decision is
asked as a question rather than assumed, and it is mutation-tested.

`+` is also the only arithmetic operator that **can collect**: `ToPrimitive` calls `valueOf` or
`toString`, which is user code. The others coerce primitives that already exist.

## D-80 — `&&`, `||` and `??` are control flow, not operators

**Status:** Accepted (M13) · **Affects:** M11, M13

`a && b` must not evaluate `b` when `a` is falsy. Lowering these as a two-operand instruction
would evaluate both — which does not merely lose an optimisation, it **changes what the program
does**: a side effect in `b` would run when the source says it must not.

So each lowers to a branch, with the result travelling through a compiler temporary. The
temporaries are named with a leading space, which the grammar does not allow in an identifier,
so a program cannot declare a variable that shadows one.

**`??` is not `||`.** It tests for `null` or `undefined`, not falsiness, so `0 ?? 1` is `0`
where `0 || 1` is `1`. Conflating them is precisely the bug that made `??` worth adding to the
language, and the lowering emits explicit comparisons against both nullish values rather than
branching on the operand. Checked by making it branch on truthiness: two tests fail, including
the corpus snapshot.

The conditional operator is the same shape for the same reason.

**A hole in an array literal is still recorded as unsupported.** `[1, , 3]` has a hole at index
1, and a hole is not `undefined` (D-64) — the IR has no way to express one, so filling it with
`undefined` would produce a value that reads the same and answers `in` differently. Recorded
rather than guessed, per D-59.

---

## D-81 — A name is captured exactly when resolving it leaves the scope

**Status:** Accepted (M13) · **Affects:** M11, M13

Closures need to know which outer variables a nested function reads. That is usually a
free-variable pre-pass over the AST. Here it falls out of resolution: **a name is a capture
exactly when looking it up walks out of the current function's scope**, so the lookup *is* the
analysis and there is no second traversal to keep in step with the first.

The distinction that makes it work is between two operations that look alike:

- `slot(name)` — *read* a name. Walks outward, and records a capture if it finds one.
- `declare(name)` — *bind* a name. Always local, and shadows whatever is outside.

`let`, `const`, `var` and **parameters** all declare. Using `slot` for a parameter would capture
the outer binding of the same name and then immediately overwrite it with the argument, so
`let a = 1; (a) => a` would close over a value it never reads. Both directions are
mutation-tested.

**Captures come back from `lower_function` as names, not slots.** The inner function knows which
slot a capture lands in; the *enclosing* one knows which value to put there. Resolving the name
again in the enclosing scope is what makes a chain work — `() => () => a` captures `a` at each
level, because the middle function's read of `a` is itself a capture.

### The check that needs more than one function

[`Function::captures`] and `Op::Closure`'s `captures` pair **by position**. A mismatch leaves a
slot uninitialised, and an uninitialised slot holds a *plausible* value — the worst kind of
wrong.

That cannot be checked by a verifier that sees one function at a time, which is why
`verify_module` exists alongside `verify`. It was added because a doc comment claimed "nothing
checks it but the verifier" and that was **false** when written — the honest repair was to make
the claim true rather than soften it, since the check is worth having.

### Not modelled

**Function declaration hoisting.** The binding appears where the declaration does, so calling a
function before its declaration reads an unset slot rather than working. Recorded in
`unsupported` rather than left silently half-right — a hoisting bug looks like a scoping bug and
is very hard to find from the symptom.

---

## D-82 — A call carries its receiver, and `this`-binding falls out of scoping

**Status:** Accepted (M13) · **Affects:** M13

`Op::Call` gained a `this_value`, and it is **not optional**. A plain `f()` passes `undefined`
explicitly rather than omitting it, because "no receiver" and "a receiver that is `undefined`"
are the same thing in the language — making one of them absent invites a lowering to forget it.

**It had already been forgotten.** `o.m()` lowered to a `PropertyLoad` followed by a `Call` with
no receiver, so `this` inside `m` was wrong. The corpus contained `let o = { a: 1 }; let v =
o.a();` and **the snapshot had been recording that wrong IR as correct** since M11 — a reviewed
snapshot only catches what a reader thinks to look for, and nobody looks for a field that does
not exist yet.

The failure mode is why it survived: losing a receiver is **silent**. The call still happens and
still returns something. Only `this` is wrong, and only inside the callee.

The object is evaluated **once** and shared between the property load and the receiver, because
`f().m()` must not call `f` twice.

### `this`-binding is one flag

A non-arrow function **declares** `this`, so it shadows. An arrow does not, so a `this` inside it
resolves outward and becomes an ordinary capture (D-81).

That is the entire rule, and it falls out of the scope machinery rather than needing logic of
its own — which is the payoff for having made `slot` (read, may capture) and `declare` (bind,
always shadows) different operations. `this` is a reserved word, so using it as a slot name
cannot collide with anything a program can write.

The program itself binds `this` too, so a top-level arrow captures it rather than inventing one.

### Testing against the dump, and not against value numbers

The receiver test was first written as a substring match on `call v4(this=v1`. That passes for
the wrong reason as soon as an earlier instruction moves — and it did, because adding `this` as
slot 0 shifted every other slot. It is now structural: find the `PropertyLoad`, find the `Call`,
and assert the call's receiver *is* the object the method was loaded from.

---

## D-84 — The Cranelift backend, and three things the plan did not anticipate

**Status:** Accepted (M13) · **Affects:** M13, M14, M20

§4 names Cranelift and §M13 needs stack maps at safepoints, which is the deciding feature
rather than a convenience. A JavaScript value is NaN-boxed into 64 bits (D-53), so Cranelift
sees `I64` everywhere and reaching a number is a bitcast — no separate float register class in
the calling convention, no boxing at a call boundary.

Three things came out differently from what the plan implies.

### The oxc pin caps Cranelift at 0.128

`oxc_allocator 0.91` depends on `bumpalo` **exactly** `=3.19.0`; Cranelift 0.132+ needs
`^3.20.2`. No version satisfies both, so the workspace cannot resolve.

D-57 pinned oxc at 0.91 because newer oxc needs Rust 1.96 against a 1.87 MSRV, reasoning that
"a parser dependency in Track B is not a reason to raise the floor for everybody". That still
holds — 0.128 is a current, supported Cranelift — but the pin now constrains the *backend* as
well, which is a stronger consequence than the original decision weighed. Worth revisiting when
either side moves.

`all-arch` is not a default feature. Without it only the host ISA is available, so three of
§M13's four named targets would fail to construct — and a backend that only built for the host
would pass every test written on one machine.

### Stack maps are per-value, not a flag

There is no `enable_safepoints` setting in this version; asking for one fails, which is how
this was found. Stack maps are requested with `declare_value_needs_stack_map` per value.

**That is the better fit.** §M11 made safepoints carry an explicit live set, and this API wants
exactly that set rather than a whole-function switch — the two line up without translation.

`Report::stack_map_entries` counts what was handed over, because §M13's deliverable is
*emission* and a test that only checks the function compiled verifies nothing about it. The
count is honest about its limit: **`cranelift-object` does not write stack maps into a section**,
so M13's GC integration will have to carry them out of band. Claiming "stack maps are emitted"
without that distinction is the kind of statement that looks true until someone goes looking for
the section.

### `+` is a call, and that is D-79 arriving in the machine code

Every arithmetic operator except `+` is typed `Number` by the IR and lowers to a native `f64`
instruction. `+` is typed `Unknown` because it may concatenate — and **an `Unknown` cannot
become a float add**, because the operands might be strings.

So `Add` lowers to a call to `crisol_add`. That is not a shortcoming: it is what every engine
does before type feedback narrows the operands, and the alternative is a miscompilation.
Narrowing it is M20's, and the IR already carries the type a pass would need. There is a test
that looks for the symbol in the object file, because an `fadd` would leave no relocation to
find.

**Everything else is refused rather than approximated.** `%`, `**` and the bitwise operators
need int32 coercion or a libm call; `===` on boxed values is a bit comparison *except* for NaN
and ±0, which is D-53's whole subject. A backend that guessed at any of them would emit code
that runs and is wrong — indistinguishable from correct code by testing the compiler, and only
visible by running the program and noticing the answer.

### A test that was wrong about liveness

The stack-map test first declared a value whose only use *was* the call's argument, and asserted
one entry. The count was 0 — **and the test was wrong, not the backend**: a value whose last use
is the call argument does not need to survive the collection. Corrected to use the value after
the call.

---

## D-85 — The floor is 1.96, and it is now verified

**Status:** Accepted (M13) · **Supersedes:** D-57's MSRV clause · **Affects:** whole workspace

D-57 pinned oxc at 0.91 to hold a 1.87 floor, reasoning that "a parser dependency in Track B is
not a reason to raise the floor for everybody". Two things have changed that.

**The pin stopped being about the parser.** `oxc_allocator 0.91` requires `bumpalo` *exactly*
`=3.19.0`, and Cranelift 0.132+ requires `^3.20.2` — so the pin capped the **backend** at 0.128
as well. A constraint chosen to protect embeddability was, by then, deciding which code
generator the project could use.

**The conflict dissolves on upgrade.** `oxc_allocator 0.150` has **no `bumpalo` dependency at
all**. Upgrading removes the wall rather than working around it, which is why this is a version
bump and not a vendored patch.

The floor is now **1.96**: oxc 0.150 needs 1.96 and Cranelift 0.135.2 needs 1.95, so 1.96 is the
lower bound of "both current". The alternative considered was a per-crate floor — 1.96 for the
two compiler crates and 1.87 for the other twenty-five, since Track A touches neither dependency
— and it was rejected in favour of one honest number for the workspace.

### The floor was never verified

This is the part worth recording. `rust-version = "1.87"` was declared and **nothing ever built
against it**: every CI job used `stable`, and there was no MSRV job. The number was an
aspiration presented as a guarantee, and a crate could have broken it at any point without
anyone noticing until an embedder complained.

There is now an `msrv` job that reads the floor **out of `Cargo.toml`** — rather than repeating
it, so the job cannot drift from the number it checks — installs exactly that toolchain, and
runs `cargo check --workspace --all-features`.

`check` and not `test`: the promise is that the crates *compile* on the floor. Running the suite
there would also bind dev-dependencies to it, which is not part of what an embedder relies on
and would raise the floor for a reason nobody asked for.

An unverified MSRV is indistinguishable from a false one — the same argument as
`CRISOL_REQUIRE_GPU`, where a skipped test and a passing test look alike.

### What the upgrade cost

Three API changes, each an improvement upstream:

- `ParserReturn::errors` became `diagnostics`.
- **Arrow bodies are a proper enum now.** The old code reconstructed concise-versus-block from a
  boolean plus a guess at the single statement inside; `get_expression()` and
  `get_function_body()` make it a type distinction, which deleted a comment apologising for the
  old shape.
- `MemFlags` became `MemFlagsData` for `bitcast`, and `finalize` takes the target's frontend
  config.

**Every frontend test passed unchanged, including the corpus snapshot.** A fifty-nine-release
jump in the parser produced byte-identical IR, which is the strongest evidence available that
the upgrade changed nothing about meaning.

### Raising the floor changed what clippy advises

A second-order effect worth recording, because it failed CI in a crate the upgrade never
touched.

Clippy gates lints on the declared MSRV. `collapsible_if` suggests a **let-chain**, which
stabilised in 1.88 — so at a 1.87 floor the lint stayed quiet, and at 1.96 it fires. One
instance existed, in `ui/umbrella/examples/todo.rs`, and CI caught it on all three desktop
platforms.

The consequence to remember: **an MSRV bump can fail CI in code the change never touched**, and
a crate-scoped local gate cannot see it. The lint fired in Track A, while every edit was in the
compiler crates.

**The second instance was inside `#[cfg(target_os = "windows")]`**, which a macOS clippy run
structurally cannot see — the first fix went green locally and failed Windows anyway. That gap
is closeable: `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu` were already installed, and
`cargo clippy --target <triple>` type-checks platform-gated code without needing a linker.

So the local gate now includes a cross-target clippy pass for the two non-host desktop targets.
Earlier in the project three CI failures were attributed to "what local runs structurally
cannot catch" — for *this* class of failure that was not true, only unattempted.

---

## D-86 — The type lattice makes `===` cheap, and deleting a test cannot fail a test run

**Status:** Accepted (M13) · **Affects:** M13, M20

The first backend refused `===` outright, reasoning that "`===` on boxed values is a bit
comparison *except* for NaN and ±0". That is true, and it was **over-cautious for the case the
IR had already proved**.

On two values the lattice typed `Number`, `===` is exactly `f64` equality: `NaN === NaN` is
false and `fcmp eq` on NaN is false; `+0 === -0` is true and `fcmp eq` on the two zeroes is
true. The hard cases are hard *because the operands are boxed*, and the lattice says when they
are not. So `===` now lowers to a native comparison when both operands are `Type::Number`, and
is still refused otherwise.

This is the first place the type lattice (D-58) has paid for itself in emitted code, and it is
worth noting the shape: the lattice did not make a *fast* path possible, it made a **correct**
one possible that had been refused for want of the information.

### The operators that are calls, and why each one

| operator | why not an instruction |
|---|---|
| `+` | may concatenate — the IR types it `Unknown` (D-79) |
| `%`, `**` | libm calls |
| `&`, `\|`, `^`, `<<`, `>>`, `>>>` | `ToInt32` wraps **modulo 2^32** |

The bitwise row is the one worth stating: Cranelift's float-to-int conversion **saturates**, so
lowering `1e10 \| 0` with it would clamp rather than wrap. That is a *wrong number*, not a slow
one, and it would look entirely plausible.

One symbol per operator rather than a single `crisol_binary(op, a, b)`: an opcode passed at
runtime is a branch the linker cannot see through, and separate symbols are what let a later
pass replace one operator without touching the others.

### Deleting a test cannot fail a test run

While replacing two superseded tests, a slice-based edit also removed the two **stack map**
tests — the ones verifying §M13's own deliverable. The suite went green, because removing a
test never fails.

That asymmetry is worth naming: every other kind of mistake in a test file shows up as a
failure, and this one shows up as a slightly smaller number that nobody is watching. Caught by
reading the list of test names in the output rather than the pass count, and the count is now
asserted alongside them.

---

## D-87 — The runtime ABI, and a contract nothing checked until link time

**Status:** Accepted (M13) · **Affects:** M13

`crisol-abi` defines the symbols generated code calls. Until it existed, every object file the
backend produced referenced undefined symbols, so "compiles" and "links" were separated by a gap
nothing measured.

Every function takes and returns `u64` — a value NaN-boxed into 64 bits (D-53). No wrapper type
at the boundary: the caller is machine code with no notion of Rust types, so a
`#[repr(transparent)]` newtype would be a comment rather than a guarantee.

### `ToInt32` is why the bitwise operators are calls

The specification truncates toward zero and wraps **modulo 2³²**. The hardware's conversion
**saturates**. So `1e10 | 0` is `1410065408` in JavaScript and `i32::MAX` if lowered as an
instruction — *both are numbers*, and only one is right. There is a test asserting the correct
value and asserting that the saturating cast gives a different one, so the reason these are
calls is visible rather than asserted.

Related, and each with a test: `%` takes the sign of the **dividend** (`-5 % 3` is `-2`, not
`1`); the shift count is masked to five bits, so `1 << 32` is `1`; and `>>>` is the only shift
whose result reads as unsigned, which is why `-1 >>> 0` is `4294967295` and it cannot be folded
in with the other two.

**A non-numeric operand yields `NaN`, never `0`.** Strings need the runtime's string table,
which does not exist yet. Returning `0` would make `"5" * 2` evaluate to `0` instead of `10` —
arithmetic that looks like arithmetic, rather than a gap that looks like a gap.

### The symbol contract

The backend declares imports **by name** and this crate defines them **by name**, and nothing
connects the two until a linker runs. A typo on either side is silent through every compiler
test — the object file still builds, with an undefined symbol in it — and fails only when
someone first tries to produce a binary.

So `crisol-abi::SYMBOLS` is the defining list, `crisol_codegen::helper_symbols()` exposes what
the backend emits, and a test compares them. It was checked by introducing a typo and watching
it fail, because a test that reads two lists and finds them equal is exactly the kind that can
pass while comparing nothing.

---

## D-88 — Compiling is not computing, and only running tells them apart

**Status:** Accepted (M13) · **Affects:** M13, M14

Every codegen test written before this one checked that a function **compiled**. None checked
what it **returned**. `6 / 3` compiling says nothing about whether it yields `2`, and the gap
had been open since the backend landed.

`Jit` compiles into this process's memory and hands back a callable address, so the tests call
the generated code and check the answer. Three of them can be made *no other way*:

- **`1e10 | 0` returns `1410065408`.** This is the assertion the whole call-not-instruction
  decision (D-87) exists for. A saturating conversion gives `i32::MAX` — a number, and the wrong
  one. Inspecting the object file cannot distinguish them; only running can.
- **`NaN === NaN` is `false` and `+0 === -0` is `true`**, checked by execution rather than by
  reasoning about which instruction was emitted (D-86).
- **A branch takes the right arm**, with the other arm returning a number too — so branching
  wrongly produces a plausible answer rather than a crash.

### Symbols are registered by the caller

The helpers are **not** resolved from the host process. The test passes them in from
`crisol-abi`, which keeps `crisol-codegen` free of a dependency on the runtime it generates
calls to, and makes the contract visible at the point of use rather than implicit in a link
order.

It also turns the symbol check from a comparison into an *exercise*: D-87's test reads two lists
and finds them equal, which is the kind of test that can pass while comparing nothing. This one
fails to **resolve** if a name is wrong.

### On shipping a JIT

§2.3 promises no interpreter in shipped artifacts. That is about the **application** binary;
`crisol-codegen` is a build-time crate and never ships inside one. M14's differential testing
needs this same ability besides — comparing two backends' results is not possible with only an
object emitter and a linker in the loop.
## D-83 — A class is sugar, and reading the snapshot found two bugs no test would have

**Status:** Accepted (M13) · **Affects:** M13

A `class` desugars here rather than becoming an IR node, because a class **is** a constructor
function whose `prototype` property holds an object carrying the methods. Every instance shares
that one prototype object — an implementation that copied methods onto each instance would work
until someone compared two objects' methods for identity, or counted `Object.keys`.

`new` is **one op**, not the sequence it stands for. That sequence has a rule no call site should
have to remember: **a constructor returning an object replaces the newly created `this`**, while
one returning a primitive does not. Spelling `new` out as allocate-then-call would put that rule
at every site, and the first lowering to forget it would produce a constructor whose explicit
`return` is silently ignored. `Op::Construct` also covers `OrdinaryCreateFromConstructor`, so the
prototype link cannot be omitted separately.

### Two bugs, both found by reading the generated snapshot

Neither was caught by a test, because both produced IR that verified and dumped cleanly.

**Methods declared after the constructor were dropped.** The lowering returned as soon as it
found the constructor. `constructor` conventionally comes first, so **the common ordering was
the broken one** — `class C { constructor() {} m() {} }` lost `m` entirely.

**`this.x = x` lowered to `x = x`.** oxc's `AssignmentTarget::get_identifier_name` reports the
**property** name for a member target, so `this.x` came back as `"x"` and was treated as a
variable. It produced a store to the parameter's own slot: no note, no error, verified fine.
That is precisely the outcome the `unsupported` list exists to prevent (D-59) — a translation
that runs and is wrong beats one that refuses, and this one *claimed to be faithful*.

The fix matches on the target's **shape** rather than asking a helper for a name. Both bugs now
have a regression test, and both mutations that reintroduce them fail.

This is the third time reading a generated snapshot has found a defect no test did — after the
object-shape soundness bug (D-59) and the missing call receiver (D-82). The pattern is
consistent: a snapshot catches what a reader notices, and misses what the IR cannot yet express.

### Recorded rather than half-done

`extends` needs the prototype chain wired through the parent *and* `super` resolved inside
methods; half of that produces a class that constructs and then fails its first inherited call.
Static members, computed method names and non-method class elements are recorded too.

---

## D-89 — Source to a running binary, and what that revealed

**Status:** Accepted (M13) · **Affects:** M13

`crisol build` now takes a file and produces a native executable: parse, lower, verify, compile,
link. §M13's acceptance is phrased as *"compiles to a standalone binary that runs and produces
correct output"*, and the tests build and **run** real programs — one that only checked the
binary existed would pass for a binary that printed nothing.

**Position-independent code is not optional.** The object has to *call* the runtime helpers, and
without `is_pic` the linker refuses with "illegal text-relocations". The failure was instructive:
a program using only `-` linked and ran, while `2 + 3` did not — because only the latter emits a
call. A backend tested solely on native instructions would never have found it.

**The entry point is C, not Rust.** Five lines, written to a temporary file and compiled by the
host's `cc`. A Rust `main` would drag in `std`'s runtime initialisation and make a compiled
program's contents depend on a Rust version rather than on what was compiled. It calls the
runtime's `crisol_print` rather than decoding the value, because the NaN-box layout is the
runtime's business and a copy of it in generated C would be a second place for it to drift.

**Build errors name the stage.** Parse, unsupported, malformed, codegen, link — because "it did
not build" is not actionable, and the interesting part is always *which* gave up. `Unsupported`
is deliberately separate from `Parse`: one is a mistake in the program and the other is a gap in
the compiler, and they need different responses from whoever reads them.

A program the compiler cannot fully handle is **refused**, not compiled with the gaps omitted
(D-59). There is a test for that, because a compiler that silently drops what it did not
understand produces a binary that runs and is wrong.

### What the acceptance actually covers

§M13 names four things. Measured by building and running:

| | |
|---|---|
| arithmetic, comparisons, control flow, locals | **works end to end** |
| closures | `Op::Closure` is not lowered |
| classes | `Op::Construct` is not lowered |
| array methods | `Op::CreateArray` is not lowered |

**One of the four.** The pipeline is real and the coverage is not there yet, and saying
"M13's acceptance path works" without that table would be the more flattering sentence and the
less true one.

---

## D-90 — The stack map table, and why it is flat

**Status:** Accepted (M13) · **Affects:** M13, M9

A precise collector needs to know, at the instant it runs, where every live reference is. Rust
code says so by pushing onto a shadow stack; **compiled machine code cannot** — its values are
in registers and frame slots, with no list anywhere. That is what a stack map is for, and
without one a collection during compiled code would free values still in use: §3.1's exact
failure.

D-87 recorded that `cranelift-object` does not write stack maps into a section. That is true of
the *writer* and not of the information: `MachBufferFinalized::user_stack_maps()` is public and
yields `(code_offset, frame_size, map)`. Carrying it across is this crate's job — the same job
Go's linker does for `pclntab`.

**Cranelift spills every live value to the frame before a safepoint.** That is the detail that
makes this tractable: the collector reads stack slots and nothing else, so no register maps are
needed. Go needed those too, but only once it began preempting goroutines *mid-function*
(1.14). Safepoints at calls and allocations stay in the simpler regime.

### Flat, one row per live value

`{ function address, code offset, frame offset }`, sixteen bytes, repeated. Not a nested
structure with per-safepoint length prefixes.

It costs a few bytes. What it buys is that **the runtime reading this table will be walking a
stack while the heap is mid-collection**, which is the worst imaginable place for a
length-prefix parser to be subtly wrong. A flat table needs no parsing at all.

The function address is a **relocation** — nothing at compile time knows where the code will
land, so the linker fills it in.

**Little-endian is written explicitly** rather than using native byte order. The object is for
the *target*, which need not be the host. All four targets are little-endian today, so this
cannot currently be observed — which is precisely what would make it a miserable bug to find
later.

An empty table is emitted for a program with no safepoints, rather than omitting the symbol:
the runtime looks it up unconditionally, and "absent" and "empty" would otherwise need
different handling for no reason.

### Still ahead

The table exists in the linked binary — verified with `nm`, not assumed. What remains is the
runtime side: walking native frames to find return addresses, matching them against the table,
and reading the live slots. Until that lands, collection during compiled code is still unsafe,
and §M13's GC stress requirement is not met.

## D-91

**The collector asks for compiled roots through a callback, rather than calling the runtime.**

Status: Accepted

`mark` started from the shadow stack alone, which is every root a Rust embedder has and none
of the ones compiled code holds. Compiled code keeps values in registers and frame slots and
pushes nothing, so without this a collection frees values a running program is still using —
the use-after-free ROADMAP §3.1 calls the worst failure mode of this milestone to debug.

The obvious wiring is for `Heap::mark` to call `crisol_abi::compiled_roots` directly. That
inverts the dependency: `crisol-abi` needs `crisol-gc` to allocate, so `crisol-gc` cannot
depend on `crisol-abi`. Instead the collector declares the hole — `set_extra_roots`, taking a
closure — and `crisol-abi::install_compiled_roots` fills it, because walking a native stack is
the ABI's business and the bit layout of a frame is not something the collector should know.

The seam is worth having for its own sake: the tests can install a provider that returns a
known handle, so the "a root only compiled code holds survives" behaviour is checked without
generating and running machine code. Both halves are tested — the paired case where nothing
reports the object and it is correctly swept is what makes the surviving case evidence.

**Consequence:** a heap with no provider installed is not wrong, it is an embedder running no
compiled code. That makes "forgot to install" indistinguishable from "nothing to install" at
the API level, which is a real hazard: the symptom is a freed live value, far from the cause.
`has_extra_roots` exists so a caller can assert it, and the compiled entry point installs
before it runs anything.

## D-92

**`Heap::transition` refuses to shrink an object.**

Status: Accepted

An object literal is lowered as an empty allocation followed by one `PropertyStore` per
property (see the comment in `lower.rs::object`), and a shape names the properties an object
has. So storing a new property must move the object to the shape that includes it, and the
heap had no way to do that — `alloc` fixed shape and slot count for the object's whole life.
Every object literal in compiled code was blocked on this, not on codegen.

Growing is the only direction allowed. Shrinking would drop the values in the slots past the
new end, and any of those may be the last reference to a live object — so a shape transition
that happened to narrow would silently turn into a collection bug, appearing later and
somewhere else. Removing a property therefore has to be written as an explicit rebuild, where
the values being discarded are discarded visibly.

New slots arrive as `undefined` rather than uninitialised, for the same reason the collector is
precise: an unwritten slot holding a plausible bit pattern is exactly what a precise marker
would read as a reference and follow.

**Consequence:** `transition` trusts its caller that the shape and the slot count agree. The
heap cannot check it, because it holds no `Shapes` table and deliberately does not — shapes are
`crisol-value`'s business. A caller that grows to a slot count disagreeing with the shape gets
an object whose properties resolve to the wrong slots, which is why the only intended caller is
the runtime's property-store path rather than embedder code.

## D-93

**Stack map offsets are measured from the stack pointer, and the frame walk reports one.**

Status: Accepted

Cranelift documents a user stack map entry as *"the offset from SP"* — given `(i64, 0x42)`,
`SP + 0x42` holds the live reference. The collector was reading `FP - offset`: the wrong origin
and the wrong direction, so every root it reported was whatever happened to sit that far the
wrong way from the other end of the frame.

Nothing failed. Every acceptance test built and ran a program that printed the right answer,
because none of them allocated enough to trigger a collection — the roots were wrong and never
consulted. `CRISOL_GC_STRESS=1` collects on every allocation, and under it the same programs
printed `NaN`: a property read from an object that had already been freed. That is the whole
argument for the stress mode ROADMAP §3.1 asks for, and it earned its place on the first run.

The walk reports each frame's **stack pointer at the call**, not its frame pointer. Both
aarch64 and x86-64 enter a function with the return address and the saved frame pointer at the
top of the callee's frame, so the callee's `fp` points at those two words and the caller's
stack pointer at the call is `fp + 16`. The walk already had that value; it was discarding it
in favour of the caller's frame pointer.

The `u32` alongside each map is a **span**, not a frame size. It had been named `frame_size`
and documented as letting the collector find slot zero from the frame pointer, which is what
made the wrong arithmetic look reasonable. It cannot: it is how many bytes the map covers, and
no arithmetic on it converts a frame pointer into a stack pointer.

**Consequence:** the walk now depends on the standard prologue on both architectures, which is
already required for the chain itself and is why `preserve_frame_pointers` is set. A target
that laid its frame out differently would need its own rule here, and there is nothing in the
code that would catch it — the stress-mode acceptance test would, which is the argument for
running it in CI on every target rather than only where it is convenient.

## D-94

**Every compiled function takes `(closure, this, new.target, argc, argv)`.**

Status: Accepted

A function used to compile to a machine function with its JavaScript arity baked into the
signature, so a call site had to know exactly which function it was reaching. A first-class
function value has no statically known arity — a callback handed to `arr.map` could take any
number of parameters — so that convention cannot express a callback at all, and with it go
closures, class methods and every array method. M13's acceptance asks for all three.

The five operands are the same for every function whatever its source arity. They land in
registers on all four targets by being the first parameters; that is the platform's own
calling convention doing the work rather than a choice made here.

`argv` points into the **caller's stack frame**, not a heap list. Two reasons, and the second
is the one that matters: there is no allocation per call, and arguments are already traced,
because the collector reads frame slots through the stack maps (D-93). A heap list would need
its own rooting and would allocate on the hottest path in the language.

*(Corrected by D-208: that second reason is about the argument **values**, which are live at
the call and so are in its stack map. The slot itself is not scanned, and the difference shows
the moment anything allocates between filling it and entering the callee.)*

`new.target` is in the signature although nothing reads it until classes. Adding a parameter
later rewrites every call site, and the slot costs a register that is free anyway.

A parameter the caller did not pass reads as `undefined`, which is what the specification says
rather than a convenience. It is read under a *select* rather than a branch: the index is
clamped to zero so the load is in bounds at any arity, the load always happens, and the result
is discarded when the parameter was not passed. `ARGV_MIN_SLOTS` is what makes the clamped load
safe, so a call with no arguments still reserves one slot — eight bytes of stack to remove a
branch from every parameter of every function.

**Rejected — a direct fast path now (the other half of the answer to "why not both").** When
the callee is statically known the uniform path is pure overhead, and that path is worth
having. It is not built first because nothing can be measured until calls work at all, and two
call paths from the start are two chances to miscompile in a way that shows up on only one of
them. It is recorded in ROADMAP M13 as the next step rather than deferred to M20, to be built
as soon as there is a number saying it is needed. Note the first fix for slow calls may not be
this: every live variable is currently spilled to the frame at every safepoint, because the IR
cannot say which slots can hold references. Narrowing that is the larger win.

**Consequence:** `this` and `new.target` arrive but are not yet bound. The frontend models
`this` as a slot it declares ahead of the parameters, and nothing in `Function` records which
slot that is — depending on "slot zero by construction" would couple the two silently, so
binding it needs a field on `Function`. Until then a program reading `this` will not compile,
which is the honest failure rather than a wrong value.

## D-95

**A closure holds its function's *index*, and the program registers a table of addresses.**

Status: Accepted

A closure has to say which code it runs. The obvious thing is to store the code address, and it
does not fit: a heap slot holds a `Value`, and a NaN-boxed value's payload is 48 bits, which is
not a promise every platform's code addresses keep. So slot zero holds the `FunctionId` as an
ordinary number and the captures follow it.

Turning that index into an address needs a table, and only the linker knows where the code
landed — the same problem the stack map table has, solved the same way (D-90): the object
carries a data symbol of relocated function addresses, and the C entry point hands it to the
runtime before anything runs.

**`crisol_closure_code` never returns null.** A value that is not a closure, or an index outside
the table, yields `crisol_not_a_function` — a real function with the uniform signature that
returns `undefined`. `5()` is a `TypeError` and throwing needs a path M13 does not have, but
the important part is that a bad callee costs a wasted call rather than a jump through a null
pointer. Putting the check in the runtime rather than at every call site costs nothing on the
hot path, and when exceptions land that helper is where the `TypeError` is raised, with no call
site changing.

**Symbols are named from the id, not the source name.** Source names are neither unique nor
valid identifiers: two `function (x) {…}` expressions are both "anonymous", a method is
"C.method", a temporary is " tmp0". Naming symbols after them made a two-anonymous-function
program fail to link with a duplicate-symbol error — and two functions sharing a *source* name
would have been worse, because one would have silently won. Function zero keeps the name the C
entry point calls; the rest carry their source name only as a readable suffix.

**Consequence:** captures are written one at a time after the allocation rather than passed to
it. A variadic call would need the backend and the runtime to agree on argument layout, and
those two meet only at link time, where a disagreement is silent. The cost is a call per
capture at closure creation, which is not the hot path — calling the closure is.

## D-96

**A closure's function index and captures are engine-private, not property slots.**

Status: Accepted

They were property slots, and it was silently wrong. A shape numbers properties from zero, so
the first property stored on a function took slot zero — where the function index lived. The
function then named whatever that property held, `crisol_closure_code` found no number, and
the call landed on `crisol_not_a_function`.

`class C {}` does exactly that to its own constructor: the class lowering stores `prototype` on
it. So **every class constructor was uncallable**, and the failure was invisible — `new C()`
still returned a correctly prototyped object, because `crisol_construct_this` runs before the
constructor. Only the constructor's *body* never ran, so instances came back with no fields and
`p.x` was `undefined`. Nothing crashed and no test caught it until one ran a class end to end.

Heap objects now carry an `internals` array beside their slots: engine state that no property
access can reach, traced by the collector like anything else, since captures are values the
program can still get at.

**Consequence:** the two kinds of state can no longer collide by construction, rather than by
everyone remembering to leave slot zero alone. It also means a function has no property slots
at all until something stores one, which is what an object literal already does.

## D-97

**A variable that is both captured and assigned lives in a heap cell, shared rather than copied.**

Status: Accepted — the defect below is fixed

`Op::Closure` copies each captured value into the closure when it is created. JavaScript
captures the *binding*, not the value, so two programs give the wrong answer today:

```js
let n = 0; let f = function () { n = 1; }; f(); n;   // gives 0, should be 1
let n = 1; let f = function () { return n; }; n = 2; f();  // gives 1, should be 2
```

Both compile, run, and print a plausible number. That is the failure mode D-59 argues is worse
than not building at all, so it is written down here rather than left to be discovered.

The fix is the standard one. Such a variable lives in a heap cell; the closure and the
enclosing scope hold the same cell, so a write through either is seen by both.

**The decision has to be made before lowering, which is why it is a separate pass.** The
lowering discovers a capture *when it happens* — a name is captured exactly when resolving it
walks out of the current scope — and by then the enclosing function's code is already emitted.
Whether a variable is a cell changes every read and write of it, so the question cannot be
answered late. `escape::shared_variables` walks the AST first and answers it for the program.

**It over-approximates by name, on purpose.** A name assigned anywhere and mentioned inside any
function anywhere is shared, so `let n = 1; function f() { let n = 2; n = 3; }` gives both `n`s
a cell although neither is shared. Being too eager costs a cell and an indirection; being too
clever costs correctness, and that failure reads a stale value rather than stopping. Real scope
resolution is worth having later — guessing at it is not.

A cell is an ordinary one-property object, so this needed no new IR operation and no new runtime
call. That is slower than a dedicated representation and is the right first version: correct
now, and a measurement before inventing machinery to make it faster.

**Consequence:** a shared *parameter* has no cell to arrive in, because the caller passes a
plain value. The callee wraps it at entry, reading the argument before `make_cell` overwrites
the slot. Captures are the opposite and must **not** be wrapped: the value arriving is already
the enclosing scope's cell, and making a second one there would hand the closure a private copy
— which is the bug, reintroduced at the use site.

## D-98

**The emitted tables declare an alignment.**

Status: Accepted

Cranelift gives a data object no declared alignment unless asked, so `crisol_stack_maps` and
`crisol_functions` were emitted with alignment 1. The runtime reads both as arrays of 8-byte
values, and `slice::from_raw_parts` asserts alignment — **including for a zero-length slice**.

For every program written until now the symbol happened to land on an 8-byte boundary. Then one
did not: `let a = []; return a.length;` put the table at an odd address and the program aborted
before running a line. Nothing about the program was unusual; the array work merely changed the
data section enough to move it.

That is the worst shape a latent bug can have — correct by luck, and the thing that breaks it
is unrelated to the thing that is wrong. Both tables now set an alignment, and the runtime
asserts it on registration rather than relying on `from_raw_parts` to notice, so a future
regression names its cause.

## D-99

**A value that may hold a reference is in the stack map, not only the slots.**

Status: Accepted

Every *slot* was declared as needing a stack map. SSA values were not, and a temporary never
stored into a slot is invisible to the collector. `[{v: 1}]` is exactly that: the object is an
SSA value used directly as an element, so allocating the array collected it.

Under `CRISOL_GC_STRESS=1` every array of objects came back holding stale handles. Without
stress nothing failed at all — and three class tests that had been passing were also wrong,
because a method closure and a receiver are the same kind of temporary.

The slots are declared unconditionally because nothing there knows what they hold. Values are
declared by their IR type, which is a real narrowing rather than a guess: a `Number` or a `Bool`
cannot be a reference by the lattice's own statement, and `Unknown` means exactly that and is
included.

**Consequence, and the more important half:** the acceptance harness now builds each program
once and runs it **twice**, the second time collecting on every allocation, requiring the same
answer. Separate stress tests would not have caught this, because the programs that find these
bugs are not the ones that look like collector tests. `[{v: 1}]` does not look like a GC test.

## D-100

**A built-in roots its receiver and arguments; a compiled function does not have to.**

Status: Accepted

Arguments arrive in `argv`, a buffer in the *caller's* frame that no stack map describes. That
is safe for a compiled callee for a reason that is easy to state and easier to forget: its
prologue copies them into stack-mapped variables, and nothing allocates in between, so the
window where they are unreachable contains no collection.

A built-in never runs that prologue. It reads `argv` directly and then allocates — and in that
window its arguments are reachable from nowhere the collector looks.

`[1, 2].map(f)` called `f` **zero times** under `CRISOL_GC_STRESS`: allocating the result array
collected the callback, and the call landed on `crisol_not_a_function`, which returns
`undefined` rather than failing. The receiver needs rooting for the same reason — `a.map(…)`
leaves `a` dead at the call site, so the array being mapped is no better off than the callback.

**Rejected — making `argv` itself a root.** Cranelift's user stack maps describe *values*, not
explicit stack slots, so the buffer cannot be declared. Rooting at the boundary that actually
needs it also keeps the cost off compiled calls, which are the common case.

## D-101

**Built-ins are closures carrying a negative function index.**

Status: Accepted

`Array.prototype.map` has to be callable exactly as a compiled function is, or every call site
would need to know which kind it holds. So a built-in is an ordinary closure whose function
index is negative: non-negative indexes the compiled function table, negative indexes the
runtime's own list.

The sign rather than a reserved range or a second internal slot, because the two tables are
disjoint by construction and there is no boundary to pick wrongly.

`Array.prototype` is built before the first array and rooted through a `Cell` that the root
provider reads. A `Cell` rather than reaching through `with_runtime`, because the provider runs
*during* a collection, which may have been triggered inside a borrow of the shape table.

**Consequence:** `crisol_closure_code` is the single place that decides what a value is
callable as, so a native and a compiled callee reach the same call site by construction. It is
also where `crisol_not_a_function` comes from, which means a built-in that goes missing degrades
to `undefined` rather than a jump through a null pointer — and, as D-100 records, that made a
collector bug look like a callback that simply did nothing.

## D-102

**Function declarations are bound before any statement in their list runs.**

Status: Accepted

A function declaration is usable above its own text — `f(); function f() {}` is ordinary
JavaScript. The lowering bound the name where the declaration appeared, so a call above it read
an unset slot. That was recorded as unsupported rather than miscompiled, which was the right
call and made **every one of test262's 12,719 cases refuse to compile**: the suite's own
`assert.js` defines its helpers below the code that uses them.

Only the declarations at the top level of a statement list are hoisted. A function inside a
block belongs to that block's scope, which needs block scoping the lowering does not model, so
those stay where they are and are still refused — visibly, rather than bound in the wrong scope
and shadowing something.

## D-103

**`switch` is a chain of comparisons and a run of fall-through blocks, not nested `if`s.**

Status: Accepted

Two behaviours rule out the obvious lowering, and both are observable:

- **Cases fall through.** A body with no `break` continues into the next, so the bodies are a
  chain rather than arms of a conditional.
- **`default` is tested last but runs in its source position.** `switch (x) { default: a();
  case 1: b(); }` runs only `b()` when `x === 1`, and `a()` *then* `b()` otherwise. Putting
  `default` last is wrong for the second; treating it as a first-match arm is wrong for the
  first.

The discriminant is evaluated once into a temporary, so `switch (f())` does not call `f` per
case.

**Consequence: `===` on values of unknown type had to become a call.** Every case comparison is
one, and the backend refused them for D-53's reasons — `NaN` has identical bits to itself and
is not equal to itself, `+0` and `-0` differ in bits and are equal. `crisol_strict_equal`
compares as numbers when both are numbers, which gets both right because IEEE equality already
says exactly that, and falls back to identity otherwise. Strings will need revisiting: two
distinct string objects with the same characters are `===` and are not the same handle.

## D-104

**Exceptions propagate as an explicit value, and the propagation is written into the IR.**

Status: Accepted

M13's deliverable says to decide between unwinding and explicit result propagation and record
it. This is the record: **explicit propagation**.

A call returns `Value::EXCEPTION` — a reserved singleton that is not a JavaScript value —
instead of a result, and the thrown value waits in the runtime. Putting the signal in the value
space rather than a second return register means adding exceptions changed no function's
signature: a call site that ignores it compiles exactly as before.

**The propagation is ordinary control flow in the IR, not metadata a backend must honour.** The
frontend follows every call with `UnaryOp::IsException` and a branch — into the enclosing
`catch` if there is one, and out of the function otherwise. So the verifier checks it like any
other graph, a dump shows it, and the backend needs no notion of a handler at all. The
alternative — a handler recorded on the instruction for codegen to act on — puts the unwinding
somewhere nothing else looks.

`throw` is an *operation* followed by that same check, not a terminator of its own. A `throw`
inside a `try` has to reach the handler, and a second path to there is how one of them ends up
missing a case.

**Rejected — unwinding.** Zero cost on the path that does not throw, which is nearly all of
them. It needs different machinery per target (Windows differs from the rest), and it has to
coexist with the frame-pointer walk the collector now depends on. Explicit propagation costs a
compare and a branch after every call, which predicts perfectly, and is the same shape as
Rust's `Result`.

**Consequence:** `Value::kind` reports the signal as `Undefined` rather than giving it a kind of
its own. It should never reach a program; if a propagation is ever missed the value behaves as
`undefined` rather than aborting, because a wrong answer in a corner is recoverable and a crash
inside a half-unwound call is not. The value in flight is also a **GC root** — the frame that
made it has returned and no handler holds it yet, so without that, throwing an object and
catching it after any allocation would catch a freed one.

## D-105

**Strings are heap cells, and `===` on them compares characters.**

Status: Accepted

A `Value` carries 48 bits and text does not fit, so a string is a cell the collector owns —
like an object, though it has no properties and no shape that matters. A literal allocates a
fresh cell **on every evaluation**, which is correct because strings are primitives and `===`
compares characters, and wasteful because `"a"` in a loop allocates each time. Interning
constants is the obvious fix and wants a table that is a permanent GC root; correctness first.

`+` concatenates when *either* operand is a string, which is why the test is on the operands
rather than on both being numbers: `1 + "2"` is `"12"` and not `3`. An object operand still
gives `NaN`, because `ToPrimitive` calls user code.

`ToNumber` had been "the number, or `NaN`". It now follows the specification for the types that
exist: a string parses, **an empty or all-whitespace one is `0` rather than `NaN`** — the one
case a plain `parse` gets wrong, since Rust rejects an empty string — a boolean is `1` or `0`,
and `null` is `0` while `undefined` is `NaN`.

**Known wrong:** `.length` counts **bytes**, and JavaScript counts UTF-16 code units. It reads
correctly for every ASCII test, which is exactly why it is written down here.

## D-106

**An uncaught throw exits non-zero, and that is what made a pass rate possible.**

Status: Accepted

test262 reports failure **by throwing**. Once exceptions existed, 221 of 379 sampled cases
"ran to completion" — and reporting that as a pass rate would have claimed 58%, because a case
whose assertion fired threw, propagated out of `crisol_program`, and the entry point printed the
signal as `undefined` and exited successfully.

The entry point now checks for the signal, reports what was thrown, and exits 1. The runner
reads exit 1 as a *failed test* and anything else — a signal, a panic — as a bug here. The real
figures are **16 passed, 205 failed, 0 crashed, 158 refused**.

That the number fell from 221 to 16 is the whole argument for the harness having reported
three numbers separately from the start, rather than collapsing "it finished" into "it passed".

## D-107

**A branch on a value of unknown type is `ToBoolean`, not a bit comparison.**

Status: Accepted

The backend lowered every branch as "does this equal boxed `true`", with a comment saying that
was sound because the IR had typed the condition `Bool`. It had not: the frontend emits a
branch on whatever `if`, `while`, `&&` and `||` are given.

So **every truthy value that was not literally `true` took the false path** — a non-empty
string, a non-zero number, any object. The shape that exposed it is test262's own error class:

```js
this.message = message || "";
```

which assigned `""` whatever it was handed, so every failing case reported an error with no
message. The condition now goes through `crisol_truthy` unless the lattice has proved it a
boolean, in which case the comparison is still right and still free.

An empty string is falsy and every other string is truthy — the one case where a string's
characters decide a branch, and the reason `is_truthy` needs the text rather than the kind.

## D-108

**Every function has a `prototype` object, and its name is bound before its body is lowered.**

Status: Accepted

Two bugs with one shape: a function that refers to itself.

`new f()` links an instance to `f.prototype` and `x instanceof f` looks for it, and only the
*class* lowering was creating one. So a plain constructor function produced objects that its own
`instanceof` denied — and test262's error class guards on exactly that:

```js
if (!(this instanceof Test262Error)) return new Test262Error(message);
```

which recursed instead of initialising. Closures now get a `prototype` eagerly. That costs an
allocation per closure that most never use; creating it on first read would avoid it, at the
price of a property read that mutates the heap.

The second: `hoist` built the closure and *then* bound the name, so a recursive function
captured the slot's value from before it was bound — nothing. The binding and its cell are now
made first, and the closure written into them afterwards. A function declaration's own name
therefore counts as an assignment in the escape pass (D-97), because that is what gives it a
cell, and a cell is what a closure can share with the scope that fills it in.

**Consequence, and the reason the pass count fell from 16 to 13:** several cases had been
passing because their checks never fired. A test whose guard took the wrong branch, or whose
error carried no message, exits cleanly and scores as a pass. Making the semantics right makes
those cases fail correctly. The harness now prints the passing cases by name so a fall can be
read rather than trusted — and reading them shows they are tests of `Object.defineProperty`,
`Promise` and `RegExp`, none of which exist here. The 13 are mostly accidents too.

## D-109

**A name that resolves to no binding is a global, and a missing global is a `ReferenceError`.**

Status: Accepted

The lowering resolved an unknown name by *declaring a local for it*. So `Object` became a fresh
empty variable holding `undefined`, and a test comparing a builtin against an expected value saw
a wrong value rather than a missing one — 101 of test262's failures read
`Expected SameValue(«undefined», …)` for exactly that reason.

A name that resolves nowhere now becomes `Op::GlobalLoad`, looked up in an object the runtime
owns. Absent means **`ReferenceError`**, which is the specification and is also the difference
between "this builtin is wrong" and "this builtin does not exist" — the failures now say which.

Globals that are functions are built-ins numbered *after* the array methods in one negative
index space (D-101), so `crisol_closure_code` needs no second rule. `Error` and its subclasses
are one implementation: they differ only in `name`, which is read off the constructor rather
than hard-coded, so adding another is a line in a table.

**Consequence:** the pass count fell from 13 to 2. Those cases were passing because a missing
builtin read as `undefined` and their checks happened not to fire; they now throw, correctly.
The number is a truer 2 than it was a 13, and the harness lists passing cases by name (D-108)
so that can be read rather than taken on trust.

**Two bugs this shook out, both about when things are reachable.** The globals table is filled
while the runtime is constructed, and the runtime is constructed lazily on first use — so
reading the table before entering `with_runtime` found it empty whenever a global was the first
thing a program touched, which is usually. And `raise` built two strings and then stored them,
leaving the first reachable only from a Rust local while the second allocated; under stress that
collected it, and the error came back with an unreadable message.

## D-110

**`Object` and `Array` are objects that are also callable, built from one negative index space.**

Status: Accepted

A global like `Object` is a function *and* a namespace: `Object({})` constructs and
`Object.keys(o)` does not. Both are the same cell — a closure carrying a built-in index, with
the methods hung on it as ordinary properties.

The index space now spans four tables in order: the array methods, the named global functions,
the namespace methods, and the ones reachable only as a namespace's own body. One space because
`crisol_closure_code` decodes a single negative number; four tables because they are bound in
different ways. **The first attempt pointed the namespace body at index 0 of the first table, so
calling `Object()` ran `Array.prototype.map`** — which is what the separate table and the named
constant exist to prevent.

`Array.prototype` is the object arrays already inherit from rather than a fresh one, or
`[].map === Array.prototype.map` would be false.

`Object.keys` and `Object.getOwnPropertyNames` are the same function, which is wrong in general
— the second includes non-enumerable properties — and right here, because nothing can make a
property non-enumerable yet.

## D-111

**Hoisting declares every name before lowering any body.**

Status: Accepted

One pass over the statements lowered each function as it was reached, so a function could not
call one declared further down: the name resolved to nothing and became a global, failing at
run time with `ReferenceError`.

test262 concatenates `assert.js` ahead of the `sta.js` that defines the error class it throws,
so **24 sampled cases failed with `Test262Error is not defined`** — the suite's own class,
reported missing by a compiler that had just compiled it.

Declaring first also gives a function its cell before its body is lowered, which is what lets a
recursive function capture itself (D-108). The two are the same requirement seen from different
directions: a body must be lowered against the complete set of bindings, not a prefix of it.

**Consequence:** this is hoisting of *bindings*, not of assignments. A call before the
declaration still reads the slot's value at that moment, which is `undefined` until the
declaration runs — right for `var`, wrong for a function declaration, whose closure the
specification installs before any statement executes. That difference is now the only part of
hoisting still missing.

## D-112

**Property access raises `TypeError` on `null` and `undefined`, and every access checks.**

Status: Accepted

Reading a property of nothing answered `undefined`. That is not a shortcut with a small cost:
`x.y.z` on a missing `x` then fails *two lines later* carrying a value that looks like a
legitimate absence, so the failure names the wrong place. 33 of test262's sampled cases were
exactly this, reported as a wrong value rather than the error they expected.

All four accesses now raise — static and computed, read and write — which means the two store
helpers had to start returning a value for the caller to check. A store is no longer an
effect-only operation in the IR; it produces the exception signal or `undefined`, and the
frontend follows it with the same branch a call gets (D-104).

Calling a non-function raises too. That needed no new machinery at all: `crisol_not_a_function`
already existed as the fallback that kept a bad callee from jumping through a null pointer
(D-95), and raising there is a one-line change no call site knew about.

**Consequence: the sampled pass count fell from 12 to 6, and the failures got sharper.** 90 now
read `TypeError: is not a function` and 33 `cannot read a property of undefined` — a method
that does not exist, called. That is a truer description of what is missing than a comparison
against `undefined`, and it is the list of builtins to write.

The cost is a branch after every property access. The IR roughly doubles for property-heavy
code, which is the price of the unwinding being visible in the graph rather than implied — and
it is the shape a later pass can collapse once the IR can prove a receiver is an object.

## D-113

**Every function inherits from `Function.prototype`, so `call` and `apply` exist.**

Status: Accepted

A closure was an object with a `prototype` *property* and no `[[Prototype]]` *link*, so `f.call`
resolved to nothing. That is not a small gap: test262 reaches a method through `call` whenever
it wants to test what the method does to a receiver it was not written for —
`Array.prototype.indexOf.call(true)` is a whole family of cases, and every one of them failed
with `is not a function`.

`this` inside `call` is the **function**, not the receiver; the receiver is the first argument.
That inversion is the whole of what `call` does.

`Function.prototype` is built first, before the array prototype and the globals, because every
function made afterwards links to it — including the two that live on it.

**Consequence:** built-in functions are now made in exactly one place. Four builders had each
been allocating a cell, writing the index and defining properties in their own way, and only
one of them would have gained the prototype link. A function made here and one made by
`crisol_create_closure` now agree on what a function *is*: a cell whose internal zero says which
code it runs, inheriting from `Function.prototype`.

## D-114

**The array methods, and what their edge cases are for.**

Status: Accepted

Fourteen more, chosen by what test262 was calling. The ones worth recording are the pairs that
differ only at an edge, because a single implementation covering both is how the edge gets lost:

- **`includes` finds `NaN` and `indexOf` does not.** The first uses SameValueZero and the second
  `===`, so `[NaN].includes(NaN)` is `true` and `[NaN].indexOf(NaN)` is `-1`.
- **`find` answers `undefined` and `findIndex` answers `-1`** when nothing matches. They share an
  implementation, which is safe only because that difference is the parameter.
- **Empty is `true` for `every` and `false` for `some`.** Both stop on the opposite answer, and
  on an empty array neither stops — so the answer is whichever the loop falls through to.
- **`concat` spreads an array argument and appends anything else whole**, which is what makes
  `[1].concat([2, 3])` three elements and `[1].concat(2)` two.
- **A negative index counts from the end** and past either end clamps, so `slice(-1)` is the last
  element and `slice(5)` on a short array is empty rather than an error.
- **`null` and `undefined` join as empty**, not as their names.

`unshift` grows the array before moving anything, so no element is overwritten before it has
moved — the same reason `reverse` reads both ends before writing either.

## D-115

**A string is measured and indexed in UTF-16 code units.**

Status: Accepted, correcting D-105

`length` counted bytes. That reads correctly for every ASCII test and wrongly for everything
else, which is the worst way to be wrong — `"é".length` was 2 and `"😀".length` was 4.
JavaScript counts UTF-16 code units, so those are 1 and 2. Every index a string method takes or
returns is in the same space, or `indexOf` and `charAt` would disagree about where something is.

Strings now inherit from `String.prototype`, which is where the methods live, so they are
reached by the same prototype walk an object's methods are.

The pairs worth recording, again because one implementation covering both is how the difference
is lost:

- **`charAt` answers `""` out of range and `charCodeAt` answers `NaN`.**
- **`substring` clamps a negative index to zero and swaps its arguments if they are reversed;
  `slice` counts a negative index from the end and does not swap.** `"hello".substring(3, 1)` is
  `"el"` and `"hello".slice(3, 1)` is `""`.
- **An empty separator splits into characters, and no separator at all gives a one-element
  array** holding the whole string rather than an empty one.

`repeat` with a negative or infinite count raises a `RangeError` rather than answering with an
empty string, which would read like a legitimate result.

**Consequence:** the receiver is read with `to_text`, not a string-only accessor, because
`String.prototype.slice.call(5)` coerces — which is exactly how test262 reaches these methods.

## D-116

**Property attributes live on the object, not in the shape.**

Status: Accepted

A production engine puts them in the shape, so every object sharing it answers without a
lookup. This does not, for a reason specific to what attributes *are*: they do not affect
layout. Putting them in the shape would mean rebuilding the chain whenever `defineProperty`
changes an existing property's writability — rebuilding a description of where values live
because something that is not where values live has changed.

The cost is real and worth stating: attribute lookup is not shape-cached, so a hot property
access that had to consult them would pay per object. Nothing does yet, because only assignment
consults `writable` and only enumeration consults `enumerable`. An object nobody calls
`defineProperty` on carries an empty map and pays nothing.

**Assignment and `defineProperty` default to opposite ends.** `o.x = 1` creates a property that
is writable, enumerable and configurable; `Object.defineProperty(o, "x", {})` creates one that
is none of those. An implementation reusing the assignment default passes every test that does
not check the difference — which is most of them, and none of the ones that matter.

Three consequences, each of which was previously wrong:

- **`Object.keys` and `getOwnPropertyNames` are no longer the same function.** D-110 recorded
  that as wrong-in-general and right-then, because nothing could make a property
  non-enumerable. Something can now.
- **A write to a non-writable property is silently ignored**, not an error. That is sloppy mode,
  which is the only mode there is here.
- **`defineProperty` writes past a non-writable property** where assignment does not, because it
  redefines rather than assigns. Sharing the write path would make a property defined
  non-writable impossible to redefine.

An absent property's descriptor is `undefined`, which is how a caller distinguishes "not there"
from "there and not writable".

**Not done: accessors.** A descriptor with `get` or `set` is ignored rather than refused, which
is the one part of this that fails quietly. Recorded here rather than left to be found.

## D-117

**`delete` marks a tombstone rather than reshaping the object.**

Status: Accepted

Removing a property from a shape leaves an object whose layout no longer matches the chain
describing it. A production engine answers that by abandoning shapes for a dictionary. This
marks the slot instead: the shape still names it, and a tombstone says it is gone.

The cost is that the slot stays allocated and every read of a once-deleted property pays a
lookup. The benefit is one representation rather than two, and re-assigning a deleted property
revives it — the shape already names the slot, so clearing the tombstone is the whole operation.
The value is cleared when the tombstone is set, or the collector would keep whatever it pointed
at alive for as long as the object lived.

**`delete` asks whether the property is gone afterwards, not whether it removed anything.** A
property that was never there answers `true`. Only a non-configurable one answers `false`, and
it answers rather than throwing, which is sloppy mode — the only mode here. `delete` on
something that is not a property access is `true` and does nothing.

One operation covers `delete o.x` and `delete o[k]`: the frontend makes a string constant for
the static form rather than the IR carrying two shapes of the same question.

**This uncovered a bug older than itself.** `key_of` returned `None` for a **string** key,
because it was written before strings existed and never revisited. So `o["a"]` silently did
nothing — a computed read answered `undefined` and a computed write was discarded, neither
saying a word. Only a number key worked, which is why every array test passed over it.

**Consequence:** the two side tables are `Option<Box<…>>` rather than inline collections.
Clippy objects to boxing a collection and is right in general; here the point is the *inline*
size, which every cell in the heap pays for including the free ones — eight bytes against
forty-eight, twice. The allocation happens only for an object that has attributes or deletions.

## D-118

**`for-in` takes its list of names before the body runs, and built-in methods are not
enumerable.**

Status: Accepted

Lowered as an ordinary counted loop over a list computed once. The specification allows a
property deleted during the loop to be skipped and one added not to be visited, so taking the
list up front is within it — and it keeps the loop from depending on an enumeration order its
own body is changing.

**Inherited enumerable properties are visited**, which is what separates `for-in` from
`Object.keys`, so the enumeration walks the prototype chain. A name found on an object shadows
the same name further up and is visited once, at the first place it appears.

`for (let k in o)` declares `k`; `for (k in o)` assigns to whatever `k` already names. Treating
the second as a declaration would shadow the outer binding, so the loop would run correctly and
leave nothing behind — a failure with no symptom inside the loop at all.

**The test for it caught that every built-in method was enumerable.** `for (k in [])` visited
`map`, `filter` and the rest: the loop was right and the properties were wrong. Every method the
specification puts on a prototype is `{ writable: true, enumerable: false, configurable: true }`,
which descriptors (D-116) had just made expressible — the feature and the bug it exposed landed
one after the other.

**Consequence:** built-in methods are now defined through one function that sets those
attributes. Four builders had been defining them four ways; the one that mattered was the one
nobody had thought about, because nothing could observe enumerability until `for-in` existed.

## D-119

**Computed property keys and template literals.**

Status: Accepted

A computed key `{[k]: v}` and a numeric key `{1: v}` both go through the computed store rather
than a static name. The numeric case could have been converted to text in the frontend, but the
number-to-name rule already lives in the runtime — putting a second copy in the compiler is how
`{1: x}` and `o[1] = x` come to disagree about what the property is called.

**The key is evaluated before the value**, which is the order the specification gives and is
observable whenever either has an effect.

A template literal is lowered as concatenation, because that is what it is. **The first piece is
always a string** even when the template opens with a substitution: starting from the empty
string is the whole reason `` `${1}${2}` `` is `"12"` and not `3`. An empty trailing piece emits
nothing, so `` `${a}${b}` `` does not pay for two concatenations with `""`.

## D-120

**`for-of` covers arrays and strings, and is not the iterator protocol.**

Status: Accepted, and deliberately partial

There is no `Symbol`, so there is no `Symbol.iterator` to look up and a user-defined iterable
cannot be recognised at all. What this covers is an array or a string; anything else raises a
`TypeError` — the error the protocol would raise for a non-iterable, reached for a different
reason. Recorded as partial rather than presented as done, because the failure for a custom
iterable is indistinguishable from the failure for a number.

**An array is indexed live, not copied.** `length` is read in the loop header each step, so a
`push` inside the body is seen and `for (const x of a) a.push(x)` does not terminate — which is
what a real engine does. Copying the elements up front would have made it terminate, which is
the quieter answer and the wrong one.

**A string is walked by code point, not code unit**: `for (const c of "😀")` runs once where
`"😀".length` is 2 (D-115). The snapshot is indistinguishable from live indexing because a
string cannot change.

**Consequence:** `for-in` and `for-of` are one loop. They differ only in what produces the list —
`Enumerate` gives names, `Iterate` gives something indexable — and sharing the lowering is what
makes `break`, `continue` and the declare-versus-assign rule identical in both without being
written twice.

## D-121

**The test count in STATE.md is measured, not incremented.**

Status: Accepted, correcting several earlier entries

The recorded total had been carried forward by hand — 1146, then 1175, 1183, 1188, 1200, 1207 —
each step adding the tests a commit introduced to the previous line. The measured workspace
total is **1146**, and every figure above it was arithmetic on a number nobody re-read.

The same narrowing had turned the gate green while it was red. Running `cargo clippy` on the
packages a change touched, rather than `--workspace`, hid a lint failure in `cli/src/build.rs`
from the commit that introduced it (`3f182a4`) until now — six commits. A per-package gate is
not a smaller version of the workspace gate; it is a different gate that happens to agree most
of the time.

Both failures have the same shape: a number or a check that was true once, reused as though it
were still being taken.

## D-122

**`crisol-builtins` exists, is tested, and nothing ships it.**

Status: Recorded, partly acted on

The crate holds seventeen modules and **230 passing tests**: an object model with `Realm`,
descriptors, `Proxy`, `Reflect`, `Promise`, `RegExp` over `regress`, `Date`, `JSON`, `Map` and
`Set`, `Symbol`, the iterator protocol, and the conversion algorithms. No production code
depends on it. `crisol-abi` — the runtime compiled programs actually call — depends only on
`crisol-gc` and `crisol-value`, and reimplements a smaller version of the same ground.

So 230 of the workspace's passing tests cover code no compiled program can reach, and
`Object.defineProperty` was written twice: once in `descriptor.rs` with `validate_and_apply`,
and once again in D-116 by someone who had not looked.

The two halves are not interchangeable. `crisol-builtins` has its own object model —
`ObjectId` indexes a `Realm`, not the collector's heap — so adopting it wholesale means moving
compiled code off `crisol-gc`, which is not a refactor.

What *is* reachable is everything that does not touch `Realm`, which is most of it:
`regexp`, `date`, `json`, `convert`, `collections`, `string`, `symbol`, `array`, `error`,
`iterator`, `promise` and `proxy` are all free of it. Those are pure algorithms over Rust types
and can be called directly.

`RegExp` is the first one taken (D-123). `Date`, `JSON`, `Map` and `Set` are the same shape of
work and are the obvious next ones — each is currently "not defined" at runtime while sitting
finished and tested in the tree.

## D-123

**`RegExp` is `crisol-builtins::JsRegExp`, and `lastIndex` lives on the object.**

Status: Accepted

The pattern is compiled when the literal is **evaluated**, not at first use, so an invalid one
raises a `SyntaxError` where it is written rather than inside whatever later called `test`.

`JsRegExp` owns a cursor, and so does the JavaScript object — `lastIndex` is writable from a
program, so it cannot live only in Rust. The property is authoritative: the compiled pattern is
set from it before each use and read back after. Two owners of a value the program can change
would disagree the first time it changed one.

Compiled patterns are memoised by source and flags. That is a memo and not ownership, which is
what makes it safe to share one compiled pattern between two objects with the same literal.

**`exec` answers `null`, not `undefined`** — `while ((m = re.exec(s)) !== null)` is the idiom
that depends on it. Its result is an array carrying `index` and `input` as properties, and
**a group that did not participate is `undefined` rather than `""`**, which is the distinction
`Captured` keeps by storing `Option` per group.

**Consequence: a rooting bug, caught by the test that read the property back.** Both the source
and the flags strings were built before either was stored, leaving the first unrooted while the
second allocated — a collection in between freed a value the object was about to hold. It read
back as `[unreadable string]`. The fix is the rule the array methods already follow: create and
store one at a time. The bug is only reachable when a collection lands in that window, so the
test that caught it was the one asserting `.source` rather than any test of matching.

## D-124

**`JSON` is `crisol-builtins::json`, and the two containers disagree about absence.**

Status: Accepted

The second of the unshipped builtins taken (D-122). `Json` is owned data with no `Realm` in it,
so the work is two converters and nothing else.

**An object drops a property JSON cannot spell; an array cannot.** `JSON.stringify({a:
undefined})` is `"{}"` and `JSON.stringify([undefined])` is `"[null]"` — an array would have to
change its length to drop an element, so the same absence has to be written two ways. A single
"skip what you cannot spell" rule gets one of them wrong.

**`undefined` for a value JSON cannot spell at the top level**, not the string `"undefined"`.
**A non-finite number is `null`**, because JSON has no spelling for `NaN` or an infinity and
refusing the whole document over one would be worse. A structure containing itself raises,
rather than producing a document that silently stops describing the value.

Not done, and recorded rather than left to be found: **the reviver and replacer arguments are
ignored.** A program passing one gets the unchanged document, which is wrong quietly.

## D-125

**A constructor's `prototype` is the object its instances already inherit from.**

Status: Accepted

`Function`, `String` and `RegExp` were each missing that link, so `Function.prototype` existed
and could not be named. Fifty test262 cases failed on `Function is not defined` while the
object they wanted was built and rooted — the same failure as D-122, one level down: the thing
existed and nothing pointed at it.

Binding all four through one loop is what makes `[].map === Array.prototype.map` and
`"".trim === String.prototype.trim` true for the same reason rather than by coincidence.

**`Function` is bound so its prototype is reachable, not because `new Function(body)` works** —
that compiles source at runtime, which this engine does not do. Calling it raises rather than
answering something wrong.

**Consequence: `property_text` returned `Some("undefined")` for an absent property**, because
`to_text` spells every value out. A caller asking whether a property exists was told yes and
handed the word — which is how `new RegExp("ab+")` came to compile the pattern `undefined`. The
test that caught it was the plain one, `new RegExp("ab+").test("abb")`, not any of the ones
written for the interesting cases.

## D-126

**`Date` is `crisol-builtins::date`, and its time value lives in a hidden property.**

Status: Accepted

The third of the unshipped builtins taken (D-122). The calendar arithmetic was already written
and tested; what was missing was somewhere to keep the time value and a prototype to hang the
readers on.

**Internal slot zero already means "callable"** — [`is_callable`] reads it, and that is what
makes `typeof f` answer `"function"`. A date borrowing it would become a function. So the time
value is a property that enumeration does not see and `delete` cannot remove, which descriptors
(D-116) made expressible. It is still readable by name, which a real internal slot would not
be; that gap is the price of not having internal slots and is written down rather than hidden.

**`getMonth` is 0-based and `getDate` is 1-based.** They disagree deliberately, and a single
field reader parameterised on the wrong thing would get one of them wrong silently.

**The local-time methods are the UTC ones.** There is no timezone database here, so `getHours`
and `getUTCHours` are the same function — correct exactly where the offset is zero and wrong by
the offset everywhere else. `getTimezoneOffset` answers `0` for the same reason, which at least
makes the three consistent with each other rather than consistently wrong in different
directions.

**An invalid date raises from `toISOString` and prints from `toString`.** The first has no
spelling for one; the second has `"Invalid Date"`. The field readers answer `NaN`. Three
different right answers to the same broken input.

`new Date()` reads the clock through `Date.now`, so there is one clock rather than two that
could drift apart.

## D-127

**A built-in knows its own name, and naming it caught the rooting rule again.**

Status: Accepted

`Array.prototype.forEach.name` is `"forEach"`, and test262 checks it for every built-in it
covers. The name was sitting in the table that created each function and had simply never been
written onto it. It is not writable but is configurable — so `f.name = "x"` silently does
nothing while `Object.defineProperty(f, "name", …)` works.

**The change broke nearly every test, and only under GC stress.** `native_function` hands back
an unrooted handle; the function becomes reachable when it is stored on the prototype.
Allocating the name string *before* storing it left a window where a collection freed the
function being named. The symptom was a method that was `undefined` under stress and fine
without it.

This is the third time this session the same rule has been the bug: **create, store, then
allocate again** — `new RegExp` (D-123), `flatMap` below, and here. The rule is not "root
carefully"; it is that a value between allocation and its first store is invisible, and every
allocation in that gap is a chance to lose it.

`flatMap` had it in a different shape: results accumulated in a Rust `Vec` while the callback
allocated, so every result but the newest was unreachable. Fixed by mapping into a rooted array
first and flattening afterwards, when no JavaScript runs and nothing can move.

## D-128

**More of `Array.prototype` and `String.prototype`, and the pairs that differ.**

Status: Accepted

- **`reduceRight` is not `reduce` over a reversed list.** The callback still receives each
  element's real index, so reversing first would hand it the wrong ones — a wrong answer rather
  than a slower one, for any callback that reads the index.
- **`flat` goes one level by default**, not all of them; `flatMap` goes exactly one, always,
  because it takes no depth.
- **`at` counts a negative index from the end and answers `undefined` out of range**, where
  `charAt` answers `""`. The two differ at exactly the place a caller conflates them.
- **`replaceAll` with a non-global pattern is a `TypeError`**, not a quiet `replace`. The
  pattern's own flags decide how many matches are replaced, so a method name that disagreed
  with them would have to pick one to ignore.
- **An empty pad filler pads nothing.** Answering the original rather than looping forever is
  the whole reason that case is written down.

**Consequence: a test expectation that could never pass.** `execute` trims the program's
output, so `check(…, "  a")` compares against `"a"` however correct the code is. The test was
wrong and `padStart` was right. Expectations now carry a sentinel where leading or trailing
space is the point.

## D-129

**`Function.prototype.bind`, and `Object.prototype` existing at all.**

Status: Accepted

test262's own `propertyHelper.js` opens with
`Function.prototype.call.bind(Object.prototype.hasOwnProperty)`. Neither `bind` nor
`Object.prototype` existed, so the helper threw while loading and **every test that includes it
failed** — whatever the test was about. That is why one commit moved `is not a function` from
121 to 51.

**A native can see its own object.** The calling convention passes the callee as the first
operand, which is what lets a bound function find its target without the engine having closures
a native could capture. The target, receiver and leading arguments are hidden properties, for
the same reason a date's time value is (D-126): internal slot zero already means "callable",
and a bound function is exactly a callable.

**The bound arguments come first and the call's own follow**, which is what makes
`f.bind(null, 1)(2)` the same as `f(1, 2)`.

`Object.prototype` is now the end of every chain — plain objects, and the other prototypes too,
so `[].hasOwnProperty` and `({}).hasOwnProperty` are one function rather than a copy each.
**Own means own**: `hasOwnProperty` answers `false` for something found on the prototype, which
is the whole reason it exists rather than `in`.

**Consequence: an ordering bug that hid one property deep.** The object at the end of every
chain has to exist before anything links to it, so it was built first — but its methods are
*functions*, and functions made before `Function.prototype` exists do not get `call`. So
`Object.prototype.toString` was fine and `Object.prototype.toString.call` was not. Allocating
the object early and populating it after `Function.prototype` is the fix, and the split is now
the documented point of having two functions.

## D-130

**An identity test between two absent things passes.**

Status: Accepted

`({}).hasOwnProperty === Object.prototype.hasOwnProperty` was green while **both sides were
`undefined`**. It went green the moment it was written and stayed green through the bug it was
supposed to catch.

Every identity assertion in the acceptance suite is now preceded by a `typeof` check that there
is something to identify. The pattern generalises past this case: an assertion whose two sides
can both be missing is not testing what it appears to test, and `===` on `undefined` is the
commonest way to get one.

## D-131

**`==`, `!=` and `in`. `===` was never the gap.**

Status: Accepted

`===` and `!==` have been lowered since the comparison operators landed, including the part that
is easy to get wrong: **strings compare by their characters, not by identity**, so `"a" === "a"`
holds however many separate cells the two came from. What the refusal list called "binary
operator ==" was *loose* equality.

`==` is a [`BinaryOp`] rather than a [`CompareOp`] on purpose. Every `CompareOp` has a machine
instruction behind it when both sides are numbers; `==` never does, because deciding what to
compare means reading both types first. Keeping it out of the comparison lattice keeps that
lattice honest about which comparisons can become an `fcmp`.

The rule is short and the consequences are not:

- **`null` and `undefined` equal each other and nothing else** — not `0`, not `""`, not `false`.
  Checked before any coercion, or `null == 0` would become `0 == 0`.
- **A boolean becomes a number first**, on whichever side it is.
- **A string meeting a number becomes a number**, never the reverse.
- **An object becomes a primitive** through `valueOf` then `toString`.
- Same type defers to `===`, so everything already right about `NaN` and the two zeroes is
  inherited rather than restated.

**Not transitive**, and the example is in the tests: `"" == 0` and `"0" == 0` are both true
while `"" == "0"` is false.

A round limit stops the recursion, because a `valueOf` returning another object would otherwise
spin. The specification throws there; throwing from inside `==` would need an exception path the
operator does not have, and that difference is recorded rather than papered over.

**Only `in` can raise**, so only `in` pays for an exception check at the call site. `instanceof`
and `+` answer for every input, and the rest coerce with `ToNumber`, which has no failing case
over this engine's values.

## D-132

**A binary operator's result type is listed, not negated.**

Status: Accepted, fixing a bug older than this change

`is_always_numeric` was `!matches!(self, Self::Add)` — "everything except `+`". That is true of
the arithmetic and also of **`instanceof`**, which answers a boolean and has therefore been
typed `number` in the IR since the day it was added. Adding `==`, `!=` and `in` would have
inherited the same wrong answer, which is how the negation compounds.

The predicate now lists the numeric operators, and a companion lists the boolean ones, so a new
operator has to be classified rather than inheriting the answer for arithmetic.

**The corpus snapshot is what caught it.** The dump prints each value's type, so `v4: number =
== v2, v3` was visible in the diff the test asked to be reviewed. No assertion anywhere
mentioned operator result types; the snapshot showed one and made it obvious.

## D-133

**Array spread, separated from array holes.**

Status: Accepted; holes remain refused

The two shared one note, `array hole or spread`, so `[...a]` looked like a gap it had not been
for any good reason — they are unrelated problems that happened to arrive at the same match arm.

**A hole is still refused**, and D-64's reasoning is unchanged: a hole is not `undefined`, the
IR has no way to say "absent", and filling one in with `undefined` produces a value that reads
the same and answers `in` differently. That is a wrong answer, not a missing feature.

Spread has no such obstacle. **The leading run is built in one `CreateArray` and only what
follows a spread is appended piece by piece**, so an array with no spread costs exactly what it
did before.

`spread` is one bit on one operation because that is the whole difference at the call site:
with it, every element of the operand is appended; without it, the operand itself is. `[...a]`
and `[a]` differ in that and nothing else.

Spreading uses the same rule `for-of` does (D-120) — an array or a string, `TypeError`
otherwise — so `[...5]` and `for (x of 5)` fail the same way. A separate rule here would have
let one of them quietly produce a one-element array.

**The corpus snapshot is the review**, and this is what it is for: the dump shows the leading
`array [v2]`, the `extend v3, ...v4` with its exception branch, and the trailing `extend v3,
v7`. Reading that is how the lowering was checked, not by trusting that it compiled.

## D-134

**`Math`, and the three places its functions are not their Rust namesakes.**

Status: Accepted

Forty-nine test262 failures were `Math is not defined`. The functions are pure `f64` work with
nothing to root, so most of them are a one-line macro. The three that are not are the whole
value of writing this down:

- **`Math.round` is not `f64::round`.** JavaScript rounds a half *upward*, toward positive
  infinity; Rust rounds it *away from zero*. They agree on `0.5` and disagree on `-0.5`, which
  is `-0` in JavaScript and `-1` in Rust. `floor(x + 0.5)` is the rule, with the non-finite
  cases passed through because adding to an infinity would not survive it.
- **`Math.sign` is not `f64::signum`**, which answers `1.0` for a zero and never `NaN`.
  JavaScript gives back `0`, `-0` and `NaN` as themselves.
- **`Math.min`/`max` are not `f64::min`/`max`**, which return the *other* operand when one is
  `NaN`. In JavaScript one `NaN` anywhere wins. With no arguments each returns the opposite
  infinity, because each has to lose to the first real argument.

Each of those would have passed a casual reading and failed a specific test, which is why each
has one.

**`Math.random` is a xorshift generator seeded from the clock, and is not suitable for anything
needing unpredictability.** The specification asks only for an implementation-dependent value
in `[0, 1)`, which is what it delivers — said plainly because the name reads like a guarantee
it is not making.

The constants are defined separately from the functions: they are properties, so they have no
table entry, and the object they hang on exists only because naming a method created it.

## D-135

**`arguments` is bound lazily, and is an array.**

Status: Accepted, with two differences from the specification recorded

The slot is created the first time a body names `arguments`, not when the function is lowered.
That is not an optimisation — the first attempt declared it in every function that binds `this`,
which **shifted every parameter down by one slot** and broke closures. It broke them only under
GC stress, because the damage was to the frame the collector reads rather than to any value a
test printed. Binding lazily means a function that never mentions `arguments` has exactly the
numbering it had before the feature existed.

**An arrow inherits the enclosing function's `arguments`**, which is the rule `this` follows and
falls out of the lookup: arrows are absent from the stack of functions that bind it, so
resolution walks past them and the ordinary capture machinery does the rest. Not a special case.

Two differences from the specification, both of which read as correct until something looks
straight at them:

- **It is an array, not an array-*like*.** Everything array-shaped works at once — `length`,
  indexing, `for-of`, spread — and `Array.isArray(arguments)` answers `true` where a real engine
  says `false`.
- **It is a copy, so it does not alias the named parameters.** Outside strict mode a real
  engine makes `arguments[0] = 1` change `a`. Here it does not, and there is a test asserting
  the difference rather than a comment hoping nobody notices.

**Consequence: the fifth rooting bug of this shape.** `crisol_create_arguments` runs in the
callee's prologue, before any of its slots exist, so the only thing describing the argument
values is the caller's frame — and the array's own allocation could collect one it was about to
hold. The rule has not changed since D-127: a value between allocation and its first store is
invisible, and every allocation in that gap is a chance to lose it.

## D-136

**`var` is hoisted, which is what made test262's own helpers work.**

Status: Accepted, fixing a bug with a large blast radius

`var` and `let` were lowered identically — declared where they appear. A `var` is
**function-scoped**, so its name exists from the top of the function whatever line declares it,
and function declarations are hoisted *above* it. So a hoisted function could not see a `var`
declared below it: the name resolved to nothing and became a global load.

test262's `propertyHelper.js` is exactly that shape — `var __getOwnPropertyDescriptor = …` at
the top of the file, read by `verifyProperty`, a hoisted function lowered before the assignment
was reached. Eighteen cases failed with `__getOwnPropertyDescriptor is not defined`, and the
variable was right there in the same file.

The hoist pass already had the insight it needed — *"every name first, then every body"* — and
simply did not include `var`. Now it collects them through blocks, loops, `try` and `switch`,
but **not into nested functions**, because a `var` belongs to the nearest enclosing *function*
and hoisting one out of a nested function would bind it in the wrong scope.

**Hoisted means declared, not assigned.** Reading before the declaring statement gives
`undefined`; `var x;` after `x = 1` must not reset it, which is why a declarator with no
initialiser does nothing at its own site.

**Consequence: a `var` initialiser counts as an assignment in the escape analysis.** The binding
already exists by then, so the declaration is a write — and without that, a function declared
above it captured the slot's value when the closure was made, which is the `undefined` the hoist
had just put there. The function was permanently blind to the value assigned a line later.

## D-137

**Three operators were answering confidently and wrongly.**

Status: Accepted

Each was found by a test written for something else, which is the argument for writing the
obvious assertions down even when the feature looks finished.

- **`typeof` threw on an undeclared name.** The lowering's own comment said it is "the only
  operator that does not throw on an undeclared identifier" — and then sent the operand through
  the ordinary global load, which raises. `typeof nothingHere` was a `ReferenceError` instead of
  `"undefined"`. It now reads the global through a variant that answers `undefined`, and clears
  the pending throw so the next `catch` is not handed an exception nobody raised.
- **`<`, `<=`, `>`, `>=` coerced both sides to `f64` unconditionally**, so every string
  comparison was a `NaN` comparison — **false in both directions**. `"a" < "b"` and `"b" < "a"`
  were both false, so a sort comparator written the ordinary way answered `0` for every pair and
  sorted nothing. Two strings now compare lexicographically and everything else numerically,
  with the `fcmp` fast path kept for operands the lattice already knows are numbers.
- **`to_text` read `[object Object]` off every object without asking it.** `String([1, 2])` was
  that string rather than `"1,2"`; the array had a perfectly good `toString` that nothing
  called. Objects are now asked, `toString` first — the mirror of the `valueOf`-first order
  `==` uses, and **the order is the whole difference**: a string context asks for text first and
  a numeric one asks for a number first.

## D-138

**`sort` and `splice`.**

Status: Accepted

**The default sort order is by text, not by number.** `[10, 9].sort()` is `[10, 9]` because
`"10"` sorts before `"9"`. **`undefined` sorts to the end and never reaches the comparator**,
which is why it is partitioned out rather than compared.

The sort is a hand-rolled merge rather than `sort_by`, because Rust's sort may **panic** when
the comparison is not a total order — and a JavaScript comparator is arbitrary user code, so
`sort(() => 1)` is legal and inconsistent. A panic in a runtime helper is not recoverable; a
strange permutation is. It is stable, as the specification has required since ES2019.

**`splice` answers the removed elements and mutates in place**, the pair of jobs that makes it
the odd one out among the array methods. **No second argument removes everything from `start`
on, and a second argument of `0` removes nothing** — different behaviours, so the argument
*count* decides rather than the value.

## D-139

**test262 gets its own CI job, because its cost grows as the engine improves.**

Status: Accepted

A refused case costs milliseconds; a compiled one costs a `cc` invocation and a link. So the
suite has got slower every time something stopped being refused — the run is now long enough
that it cannot share a job with checks that should finish quickly, and long enough that local
runs were being lost to timeouts before they reported anything.

The split is: a **smoke sample of 40** in the matrix job, which catches an outright break, and a
**dedicated job running the whole corpus** with three hours and a runner to itself. The full
numbers and the reason breakdown go to the job summary, and the log is kept as an artifact —
a pass rate says how much, and the reasons say what to do next, so both are published rather
than left in a log nobody opens.

`CRISOL_TEST262_SAMPLE` exists for iterating locally. The default is left alone for anything
reported, because **two sample sizes are two different measurements** and comparing them says
nothing.

## D-140

**CI had been red for two days and the local gate said green.**

Status: Accepted, and the gap is the point

Every one of the last twenty-five runs failed, across every commit of this session. The cause
was one line: **`cargo test` does not build a `staticlib`.** The test262 runner links compiled
programs against `libcrisol_abi.a`, which only `cargo build -p crisol-abi` emits — so on CI the
suite asserted its absence, every time, since `CRISOL_REQUIRE_TEST262` was added.

It passed locally because a developer runs `cargo build -p crisol-abi` out of habit before
testing. That habit *is* the difference between the two environments, and it is exactly what a
CI job exists to catch — so the job caught it, and nobody read the result.

D-121 recorded the same shape once already: a per-package clippy run standing in for the
workspace one. This is worse, because the substitute was not even the same machine. **Running
the five steps locally is not "running CI"**; it is running a similar thing on a host that has
been configured by everything done on it since.

**Consequence, found immediately once the corpus actually ran: compiled programs have never
linked on Linux.** A Rust `staticlib` leaves the allocator, threads and `dlopen` to the final
link; macOS's driver supplies them implicitly and GNU ld does not, so `-lpthread -ldl -lm` have
to be named. All 12,213 cases failed at the link step.

And the failure reported as the single word `link`, with the message discarded — twelve
thousand cases under one row that said nothing about why, when the message named the missing
library outright. That is the third time a diagnostic has hidden its own cause (D-113, D-129);
the reason string now carries the linker's last line.

## D-141

**One CI run per ref, and the corpus only when somebody will read it.**

Status: Accepted

The corpus job failed with `exit code 143` and *"the runner has received a shutdown signal"* —
which says nothing about the code, because it is not about the code. A push to a branch with an
open pull request fires the `pull_request` workflow, and a manual dispatch fires another; each
spawns the whole matrix, so sixteen concurrent jobs were competing and the runners were
reclaimed. **Both** runs died within seconds of each other, which is what distinguishes this
from one cancelling the other.

Two changes. A **concurrency group** keyed on the ref, so a newer run supersedes an older one
cleanly instead of racing it. And the full corpus now runs **only on `main` or on request** —
the matrix job already carries a sample of 40 as a smoke check, and a compile-and-link per case
across twelve thousand cases is not something to spend on every commit when nobody is going to
read the result.

The general point, which cost three runs to learn: **a red CI job is not necessarily a claim
about the code**. Two of the three failures this session were the environment — a missing
`staticlib`, then a reclaimed runner — and reading the error rather than assuming a regression
is what separated them.

## D-142

**The collector is wrong on Linux x86-64, and nothing could see it until the linker worked.**

Status: Open — characterised, not fixed

With `-lpthread -ldl -lm` supplied (D-140), compiled programs link on Linux for the first time
and the acceptance suite ran there for the first time. **103 of 238 cases fail, and every one
of them fails only under GC stress.** Without stress, all 238 pass. macOS arm64 passes all 238
in both modes.

That is a precise fault, not a vague one: the engine is correct on Linux and **the collector is
not**. The symptom is a live value read back as `undefined` — `let outer = function (n) { let
bump = function () { n = n + 1; }; bump(); return n; }` answers `undefined` instead of `6` when
a collection lands at every allocation.

The frame walk itself looks right for both targets and was checked rather than assumed: on
aarch64 `stp x29, x30, [sp, #-16]!` and on x86-64 `call` plus `push rbp` both leave the saved
frame pointer at `[fp]` and the return address at `[fp + 8]`, so `fp + 16` is the caller's stack
pointer at the call on each. The divergence is somewhere past that — most likely what Cranelift
reports stack map slots *relative to* on x86-64.

Not fixed here, because bisecting it needs a Linux host to run against and guessing at a
collector is how a subtle bug becomes a silent one. Recorded as the top open issue instead.

**The reason it hid for so long is the interesting part.** Three separate things had to be
wrong at once for this to stay invisible: the archive was never built in CI, so the suite
asserted its absence rather than running; the link would have failed anyway for want of three
libraries; and the failure was reported as the word `link` with the message discarded. Each of
those looked like a small infrastructure annoyance. Together they hid a real defect in the one
subsystem the project's own notes call the hardest to test.

## D-143

**The Rust frames had no frame pointers on Linux, and macOS hid it.**

Status: Accepted — the cause behind D-142

The bisect named the variable. A `Linux (arm64)` job was added for exactly this: the two known
points, `macOS (arm64)` passing and `Linux (x86_64)` failing, differ in *two* things at once.
Holding the architecture fixed against macOS and the system fixed against x86-64 leaves one
answer, and it came back **Linux (arm64): 64 failed, every one under GC stress, none without** —
the same signature as x86-64 (103 failed). So the operating system is the variable and the
architecture is not.

The cause: `preserve_frame_pointers` was set for **Cranelift's output only**. The collector
walks the stack by following frame pointers, and the frames between the allocation that
triggers a collection and the JavaScript frame whose roots it is looking for —
`crisol_create_object` → `Heap::alloc` → `collect` → `walk_frames` — are ordinary Rust.
**rustc omits the frame pointer on Linux by default.** The walk lost the chain before reaching
any compiled JavaScript, found none of its roots, and freed values that were live.

**macOS hid this for the life of the project**, and not by luck that anyone chose: Apple's ABI
*mandates* the frame pointer on arm64, so rustc emits it there whatever the flags say. Every
local run, and the only passing CI job, was on the one platform where the bug cannot appear.

Fixed with `-C force-frame-pointers=yes` in `.cargo/config.toml`, workspace-wide — the chain
runs through several crates and a gap anywhere in it breaks the walk at that point.

**One limit, stated rather than discovered later:** this does not cover `std`, which ships
precompiled without frame pointers. If the chain ever runs through a `std` frame the walk will
break there too, and no rustflag in this repository changes that — it would need `-Z build-std`
or a walk that does not depend on frame pointers at all. CI is what says whether the chain as
it stands is clear.

## D-144

**Frame pointers fixed x86-64 Linux. arm64 Linux has a second fault.**

Status: Open — separated, not solved

`-C force-frame-pointers=yes` (D-143) took `Linux (x86_64)` from **103 failures to zero**. That
diagnosis was right and is verified.

It changed **nothing** on `Linux (arm64)`: 64 failed before and 64 after, the same 52 assertions
under GC stress, and the failing test list is byte-identical. Both jobs recompiled — 503 and 409
compile lines — so the flag was applied and simply had no effect there, which is what you would
expect if rustc already emits frame pointers for `aarch64-unknown-linux-gnu`. So the two Linux
failures were never one fault wearing two hats.

What is left is specific to **aarch64 Linux** and not to aarch64: macOS arm64 passes all 238 in
both modes, on the same architecture.

**A hypothesis, held as one.** The codegen sets no calling convention, so Cranelift takes it
from the triple — `AppleAarch64` on macOS and `SystemV` on Linux, two conventions on one
architecture. If the two differ in what a stack map slot's offset is measured *from*, the walk
would read the right frames and the wrong slots, which matches the symptom: live values read
back as `undefined`, but only when a collection actually happens. That is a guess with a
mechanism, not a finding, and it is written down as such — it has not been tested, because
testing it needs an aarch64 Linux host and the last attempt at one filled this machine's disk.

**The job stays, and stays non-blocking.** Deleting it would hide a real fault on a real target;
leaving it blocking would make every run red for something already understood and recorded.
`continue-on-error` reports it without failing the build, and the line comes out the day it
goes green.

## D-145

**Teaching `to_text` to ask objects broke every uncaught error message.**

Status: Accepted — a regression I introduced, found by the first corpus run

`crisol_report_uncaught` was `to_text(thrown).or_else(describe_error)`. That ordering was
correct only while `to_text` **failed** on objects: an error fell through to `describe_error`,
which reads `name` and `message`, and printed `TypeError: …`.

D-137 made `to_text` ask an object for its text. From then on it *succeeded* — with whatever
`Object.prototype.toString` returns — so `describe_error` never ran and every uncaught error
described itself as **`[object Object]`**. In the first full-corpus run that was **581 of 1061
failures**: more than half the suite's output was a string that says nothing.

`describe_error` now runs first. The order is not arbitrary: `name` and `message` are what an
error *carries*, and reading them beats calling a `toString` that most errors inherit rather
than define.

Two things worth keeping from how this was found:

- **A fallback chain encodes an assumption about the first branch failing.** Making the first
  branch more capable silently disabled the second. Nothing about D-137 looked like it touched
  error reporting.
- **The corpus is a diagnostic instrument, not only a score.** The pass count barely moved when
  this broke; what moved was 581 failures collapsing into one indistinguishable bucket. Reading
  the *reasons* is what caught it, and the reason it was worth reading is that they had been
  informative before.

## D-146

**A `String` wrapper carries its own text, because asking it recursed.**

Status: Accepted — the twelve crashes

The corpus run reported **12 crashed**, and the runner's assertion that crashes must be zero is
what turned that into a failing job. It is the right assertion: a case that built and then died
is a bug here, not a missing feature.

All twelve were `new String(…)`. The wrapper is an ordinary object, so a method reached through
it called `this_text`, which called `to_text`, which — since D-137 taught it to ask an object —
called `String.prototype.toString`, which called `this_text`. `new String("x").slice(0, 1)`
overflowed the stack instead of answering.

Two fixes, and both are about a wrapper being a thing in its own right rather than a view:

- **It stores the text it wraps**, in a hidden property, and `this_text` *reads* an object
  receiver rather than asking it. Asking is what recursed.
- **It stores its own `length`.** On a primitive that is answered by the property load, which
  has a string cell to measure; on a wrapper nothing would find it. Fixed at construction,
  because the text cannot change.

**This is the third consequence of D-137** — after `String([1,2])` being fixed and uncaught
errors being broken (D-145). Teaching one function to ask objects for text reached further than
it looked: into error reporting, and into anything whose `toString` leads back to the asker.

## D-147

**The summary step lost its output exactly when there was something to say.**

Status: Accepted

`sed … | head -60` under `set -euo pipefail`: `head` closes the pipe once it has its lines,
`sed` takes SIGPIPE, and `pipefail` turns that into a failed step. So the job summary — the
counts and the reason breakdown — was published only when the run was short enough not to need
truncating.

## D-148

**`Map` and `Set` keep their contents in the heap, not in `crisol-builtins`.**

Status: Accepted — a deliberate departure from D-122

`crisol-builtins` has a tested `JsMap` and `JsSet` and they are **not** used, which needs saying
because D-122 argues for taking what is already written. They hold `Value`s in a Rust
collection, and a `Value` can be a reference the collector must trace. Using them would mean a
registry of live maps in the root set — and that registry would keep the contents of **dead**
maps alive too, because nothing tells it when a wrapper is collected. A leak is not a better
trade than a rewrite.

A backing array inside the heap is traced already, for free and without a leak. One array with
key and value adjacent, rather than two, so the pair can never disagree about length.

The cost is honest: lookup is a **scan** where a `HashMap` is not. Correct and linear beats fast
and leaking, and the day it matters the fix is a real hash table *in the heap*, not a Rust one
beside it.

Three behaviours worth pinning, each of which looks like a mistake until you know the rule:

- **SameValueZero, so `NaN` is its own key.** `===` says `NaN !== NaN`, and without the
  difference every `add(NaN)` would add another. `+0` and `-0` are one key.
- **Re-setting a key keeps its position.** Insertion order is observable through `forEach`, and
  a reassignment is not a reinsertion.
- **`Map.forEach` passes value *then* key** — the opposite of storage order — and
  **`Set.forEach` passes the value twice**, so a callback written for a map works on a set.

`size` is a plain property maintained on every mutation, because the specification makes it an
accessor and there are no accessors here. Iterators (`keys`, `values`, `entries`) are absent for
the same reason `for-of` is partial (D-120): there is no `Symbol.iterator` to hang them on.

## D-149

**A symbol is a heap cell, because `as_address` does not check the tag.**

Status: Accepted

Symbols are not objects and hold nothing a program can add, so the obvious representation is a
tagged payload with no allocation behind it. That would have been a live hazard:
`Value::as_address` answers for `TAG_SYMBOL` exactly as for an object, and the root walk is
`value.as_address().map(GcRef::from_address)` with **no kind check**. A bare payload would have
been traced as though it addressed a cell, on the first collection after any symbol reached a
frame.

Allocating a real cell costs one allocation per symbol and makes that impossible rather than
avoided by convention — every existing path that turns a value into a reference stays correct
without knowing symbols exist. **Identity then falls out**: two `Symbol("x")` differ because two
cells differ, rather than because anything arranged it.

**`Symbol.for`'s registry is rooted and immortal, and that is correct.** A registered symbol must
come back for the same key however long later. That is the opposite verdict to `Map` (D-148),
where an immortal registry would have been a leak — the same mechanism, judged by what the
specification asks the lifetime to be rather than by what is convenient.

`Symbol.keyFor` answers `undefined` for `Symbol("x")` even though its description is `"x"`:
**the description is not the key**, and only registration makes one.

**Not usable as property keys**, which is the limit worth stating: a `PropertyKey` is a string
wrapper, so `obj[Symbol.iterator]` cannot name a symbol. The well-known symbols exist as values
so that reading `Symbol.iterator` yields a symbol rather than `undefined` — what most feature
tests check — and so the values are already the right ones when keys learn about symbols. Until
then this is also what blocks `Map`/`Set` iterators and user-defined iterables (D-120, D-148).

## D-150

**The rest of `Array.prototype`, and two gaps that are symbol-shaped.**

Status: Accepted

`toReversed`, `toSorted`, `toSpliced` and `with` — **the copying counterparts leave the original
alone**, which is the whole reason they exist beside `reverse`, `sort` and `splice`. `toSorted`
routes through the same sort the in-place one uses, so the two cannot drift apart on the default
text ordering or on where `undefined` lands.

**`with` raises out of range where `at` answers `undefined`**: it builds an array, and there is
no array to build for an index that does not exist.

**`copyWithin` never changes the length** — a run copied past the end is truncated, not grown —
and it reads the source run before writing, because source and destination can overlap and
copying forwards in place would read values it had already overwritten.

Two gaps, both the same shape and both waiting on symbols as property keys (D-149):

- **`Array.from` cannot take a user-defined iterable.** The specification asks for an iterator
  first and falls back to `length`; with no `Symbol.iterator` to look up there is nothing to
  ask. An array, a string or any array-like works; something merely *iterable* answers empty.
- **`keys`, `values` and `entries` return objects with `next`, which `for-of` cannot find.**
  Calling them directly works, which is what most of test262's coverage of these methods does.

`{value, done}` every time, and **`done` stays `true` once reached** — an exhausted iterator does
not restart, which is what lets a caller loop on `done` without counting.

## D-151

**`Object.freeze` needed somewhere to keep "no new properties".**

Status: Accepted

Descriptors (D-116) already say what a *property* permits. Extensibility is a fact about the
**object**, and there was nowhere to put it — so it is a hidden property, for the same reason a
date's time value is one (D-126): internal slots do not exist and `Object.keys` must not see it.
Absent means extensible, so an object nobody has frozen carries nothing.

A non-extensible object refuses a property it does not already have, **silently** — the same
rule a non-writable property follows outside strict mode, and the reason `Object.freeze` is
worth anything at all.

**Freezing keeps enumerability.** A frozen object still lists its properties; it is the writing
and the deleting that stop. **Sealing leaves the values writable**, which is the whole
difference between the two.

**A primitive is frozen and sealed vacuously but never extensible** — it has no properties to
change, and none can be added. Those two answers look contradictory and both follow from the
same fact.

## D-152

**Three ways to compare, and the differences are the point.**

Status: Accepted

`Object.is` joins `===` and SameValueZero, and no two of the three agree:

| | `NaN, NaN` | `0, -0` |
|---|---|---|
| `===` | false | true |
| SameValueZero (`includes`, `Map`) | true | true |
| `Object.is` | true | **false** |

`Object.is` is the only one that separates the zeroes. Implementing it as "`===` with a `NaN`
special case" would have been wrong in exactly one cell of that table, and the test pins it.

**The `Number` predicates do no coercion where the globals do**: `isNaN("x")` is true and
`Number.isNaN("x")` is false, because the first asks *"is this not a number"* after converting
and the second asks *"is this the value `NaN`"*. **`parseInt` reads a prefix and stops** where
`Number` demands the whole string — `parseInt("12abc")` is twelve and `Number("12abc")` is
`NaN`.

## D-153

**A prototype cell read before `with_runtime` is always empty.**

Status: Accepted

`(255).toString(16)` answered `undefined`. Five CI runs went into finding out why, and the
answer was an **ordering** the code gave no sign of.

`with_runtime` is what constructs the runtime on first use, and the prototype cells are filled
in *during* that construction. The new branch in `crisol_property_load` read
`NUMBER_PROTOTYPE` **before** entering `with_runtime` — so in any program whose first act was a
property load on a primitive, nothing had built the runtime yet and the cell was still `None`.
`let n = 255; n.toString` allocates nothing beforehand; there is no earlier call to construct
anything.

Three things conspired to make it unreadable:

- **`Number.prototype.toString` worked**, because `Number` is a *global* load, which enters
  `with_runtime` and builds everything before the lookup. So the prototype was demonstrably
  populated — from inside a program that had already touched the runtime.
- **`nullish_access` answers `undefined` for a number rather than raising**, correctly, so a
  `None` prototype surfaced as a missing method rather than as anything pointing at the cell.
- **`Map` and `Set` were unaffected**, because reaching them requires naming a global first.

The fix is to read the cell inside `with_runtime`. The general rule, which the existing cells
did not need to state because nothing read them this early: **a thread-local filled during
construction cannot be read on a path that might be the thing triggering construction.**

**On method, since it cost five runs:** the hypotheses were tested by reading code that looked
correct, repeatedly. What finally worked was probes that *partition* — is the prototype
populated, does the route through the compiler matter, does `call` bypass it — each of which
eliminated half the space whatever its answer. Reading found nothing in three attempts because
the code *was* right; only the order it ran in was wrong.

## D-154

**Assigning to `array.length` resizes the array.**

Status: Accepted

`length` is not a stored property — it *is* the element count, which is why reading it is a
special case in the property load. Writing it was not, so `a.length = 0` silently added nothing
and changed nothing.

That surfaced as **three crashes**, not as a wrong answer. test262's own `buildString` helper
fills a scratch array in chunks and empties it with `codePoints.length = 0` each time. With the
assignment doing nothing, every chunk re-sent everything accumulated so far: quadratic growth in
a string being built a code point at a time, and the process killed on memory. The report was a
signal, with nothing to say which line caused it.

Growing fills with `undefined` where the specification says holes — the same approximation array
literals already make, and refused rather than faked there (D-133). Shrinking is exact.

## D-155

**A panic must not cross the `extern "C"` boundary.**

Status: Accepted

Three test262 cases were reported as **crashes**, and the names all pointed at Unicode regex
support. The first guess — that they were building enormous strings — was wrong, and fixing that
(D-154) changed nothing for them. The actual cause is that `regress` *panics* on `\p{…}`
property escapes rather than returning an error, and an unwind out of an `extern "C"` function
aborts the process.

**A pattern the engine cannot compile is a `SyntaxError` whether the compiler says so or falls
over saying it.** The compilation is now wrapped so either answer arrives as an error a program
can catch, rather than as a signal with nothing to say which pattern did it.

**Correction: property escapes were not the trigger.** A test asserting that
`new RegExp("\\p{Script=Arabic}", "u")` raises proved the opposite — `regress` compiles them.
The guard did take the crash count from three to zero, so something in that path panics; which
pattern is *not* established, and the first sentence of this entry named one on no evidence
beyond the test file names. What is known: the boundary is now safe, and the trigger is
unidentified.

This is worth stating generally: every `crisol_*` entry point is a boundary a panic must not
cross. Regex compilation is the one known to panic today; it is not obviously the only place
user input reaches library code that may.

**And a second crash was mine.** `[].length = 4294967297` tried to materialise four billion
elements, because D-154 made the assignment resize without bounding it. A length above 2^32-1
is a `RangeError`, which is both the specification's rule and the thing standing between that
assignment and the process dying. Adding a feature added a crash; the corpus said so within one
run, which is the argument for measuring after every change rather than at the end of a batch.

## D-156

**A throw is not a return value.**

Status: Accepted

`crisol_construct_result` implements the rule that a constructor answering a primitive yields
the instance rather than the primitive. The exception signal is not an object either, so it took
the same branch: a constructor that raised handed back a perfectly good empty object, and the
`try` around it saw nothing at all.

`new RegExp("(")` was silent while `/(/ ` raised correctly — the literal propagates at the call
site and the constructor's exception never reached one. Every constructor was affected, not just
this one; a user function that throws was equally swallowed.

**The shape of the bug is worth keeping**: a rule written as "if not an object, do X" is a
rule that also catches the sentinel, and the sentinel was introduced later than the rule. Every
place that tests a value's kind to decide control flow is a place where the exception signal
needs its own answer first.

## D-157

**The array methods take an array-*like*, not an array.**

Status: Accepted

`Array.prototype.filter.call(new String("abc"), …)` is not an exotic case in test262 — applying
the array methods to anything with a `length` and indexed properties is a whole family of its
coverage, and every one of them answered `undefined` because the methods insisted on real
elements and gave up when there were none.

Length and element access now go through one pair of helpers that ask an array for its element
count first and fall back to reading `length` and numbered properties. A real array therefore
costs exactly what it did; only the array-like path is slower, and it did not work at all
before.

Converted are the read-only methods — `map`, `filter`, `forEach`, `indexOf`, `lastIndexOf`,
`includes`, `join`, `slice`, `find`, `findIndex`, `findLast`, `every`, `some`, `toString`. The
mutating ones still require a real array, because writing back through numbered properties is a
different question and one this has not answered.

## D-158

**A lone surrogate is legal and cannot be represented.**

Status: Accepted, with the limit stated

`String.fromCodePoint(0xD800)` must succeed: JavaScript strings are UTF-16 and may hold an
unpaired surrogate. These strings are Rust `String`s, which are UTF-8 and may not. Raising a
`RangeError` was the wrong answer to the right problem — the specification says this succeeds —
and it accounted for forty failures, all of them introduced by the method that raised.

A replacement character stands in. That is a **visible wrong answer** rather than an error a
program cannot expect, which is the better of two bad options: a test comparing the string sees
a mismatch it can report, where a throw stops the test before it can look.

Fixing it properly means WTF-8 or a UTF-16 rope — a representation change, not a patch — and
this is the second place the UTF-8 choice has shown through (D-115 was the first, where `length`
had to count code units over a representation that does not store them).

## D-159

**A string wrapper is indexed by its characters, lazily.**

Status: Accepted

`new String("abc")[0]` is `"a"`. The wrapper holds its text whole (D-146) rather than one
property per character, so the index had nothing to find — and once the array methods learned to
read an array-like (D-157), `Array.prototype.filter.call(new String("abc"), …)` built an array
of `undefined` instead of failing outright, which is a worse answer than the one it replaced.

Characters are read out **on demand**. Defining them at construction would charge every wrapper
for a case most never reach, and a wrapper is usually made to be passed somewhere, not indexed.

**A test's expectation was the previous behaviour, not the required one.**
`Array.prototype.indexOf.call(true)` was pinned at `undefined` because that is what the old
implementation answered when it could not find real elements. The specification says `-1`: a
boolean has no `length`, so the search runs over zero elements and reports not-found. The test
was written to lock in an answer rather than to check one, and it took a change that made the
behaviour *correct* to expose that.

## D-160

**`indexOf` compared bits where it had to compare characters.**

Status: Accepted — a bug older than everything that found it

`["a", "b"].indexOf("b")` answered `-1`, and had for as long as the method existed. The
comparison was written inline:

    (None, None) => element == wanted,

which is identity, and two cells holding `"b"` are not the same cell. `same_value` — the shared
rule that compares string *text* — was written later for `lastIndexOf` and `includes` (D-114),
and `indexOf` never adopted it.

**Every test of `indexOf` used numbers**, where comparing bits happens to agree with comparing
values, so nothing caught it. What finally did was a test of something else entirely: an
array-*like* whose elements were strings (D-157). The array-like work was not looking for this
and could not have been; it just happened to be the first `indexOf` test written with a string
in it.

That is the argument for varying the *types* in a test and not only the shapes. A method that
takes any value and was only ever tested with one kind of value has been tested for one kind of
value.

## D-161

**`Array(3)` is three elements; `Array("3")` is one.**

Status: Accepted, closing a gap the code had already admitted to

`ensure_global_object` gives every namespace the plain-object body, and a comment beside it had
said for some time that this is *"right for `Object` and wrong for `Array`"*. It was: `new
Array(10)` answered `{}`, so every test that built an array that way then called a method on it
found nothing to iterate.

**One number is a length and anything else is an element.** That is the most surprising rule in
the constructor and the reason `Array.of` exists to mean the other thing (D-150). A length that
is negative, fractional, or 2^32 or more is a `RangeError`, matching what assigning to `length`
now does (D-154).

The constructor is re-pointed after the globals are built rather than special-cased inside
`ensure_global_object`: that helper's job is to make a namespace exist, and which body one of
them runs is a different question.

## D-162

**Elements are dense; the specification's arrays are not.**

Status: Accepted, as an approximation with a stated cost

`a[4294967294] = 2` is legal JavaScript — 2^32-2 is the highest array index — and a dense `Vec`
answers it by asking for every slot below as well. That is not a slow answer but a dead process,
and it arrived as the last crash in the corpus.

Past four million, an index becomes a **named property** instead of an element. The value is
still stored and still readable by the same key; what it is not is an element, so `length` does
not count it. **That is wrong**, and the reason to do it anyway is that it is wrong in a way a
test can report rather than a way that kills the run — the same trade already made for lone
surrogates (D-158).

Four million keeps a worst case near thirty megabytes, which is an array somebody might really
build. Below the cap nothing changes: an ordinary index is an element and stays fast.

Doing this properly means sparse element storage, which is a representation change of the same
size as the UTF-16 one (D-158) and the hash-table one (D-148). Three approximations now point at
the same conclusion — the heap's value representations were chosen for the common case, and
test262 is mostly not the common case.

## D-163

**Accessor properties, which D-116 recorded as ignored.**

Status: Accepted, closing the gap that entry left open

`Object.defineProperty(o, "x", {get, set})` was accepted and silently produced a data property
holding nothing. D-116 recorded that as *"the one part of this that fails quietly"*, and it has
been quiet ever since.

**An accessor is a property whose value is computed**, so the slot cannot hold what the program
sees — it holds the pair of functions. Putting the pair in the *slot the property already
occupies* means the collector traces them exactly as it traces any other property value, with
nothing added to the heap's idea of what an object holds. The attribute that says which kind of
property this is rides with the other three.

**The call happens outside the runtime borrow**, for both directions. A getter is JavaScript and
will reach back in; calling it while the chain walk still holds the borrow is re-entering what
it is inside — the same failure as D-153, arrived at from the other end. So the walk now answers
*"a value"* or *"an accessor, here is the pair"*, and the caller does the calling.

Three rules that are each one line and each observable:

- **The receiver is the object the property was reached *through***, not the one it was found
  on, so an inherited getter sees the instance.
- **A getter with no setter swallows a write**, silently outside strict mode. That is what makes
  a read-only computed property read-only.
- **A setter with no getter reads as `undefined`** — the whole of what a write-only property is.

A descriptor carrying both a value and an accessor is a `TypeError`: they describe two different
kinds of property and one cannot be both.

## D-164

**A non-configurable property is nearly immutable, and `defineProperty` now says so.**

Status: Accepted

`Object.defineProperty` wrote whatever it was given. That is not a missing check but a
contradiction: a property made non-configurable, or an object passed to `Object.freeze`, could
be quietly thawed by redefining it. The guarantee existed only until somebody asked again.

The specification allows **exactly one** change to a non-configurable property: a writable data
property may be made non-writable, and while it is still writable its value may be set.
Everything else is a `TypeError` — turning enumerability on or off, making it configurable
again, swapping a data property for an accessor, or changing the value of one already
non-writable.

The asymmetry is worth keeping in view: writability may go **down** and never up, because every
other direction would hand back something the object had already promised not to allow.

## D-165

**`Object.create`'s second argument, and the accessor definers that predate `defineProperty`.**

Status: Accepted

`Object.create(proto, descriptors)` ignored everything after the prototype. **The second
argument is a map of descriptors, not of values** — `Object.create(p, {x: {value: 1}})` gives
`x` the value one, and `Object.create(p, {x: 1})` gives it none, because `1` describes nothing.
It is handed to `defineProperties` rather than reimplemented, so the two cannot disagree about
what a descriptor means.

`__defineGetter__` and `__defineSetter__` are older than `defineProperty` and still covered by
test262, because they were the only way a program written before ES5 could make an accessor.
They route through `defineProperty` for the same reason — with one difference that is theirs
and not a mistake: **they make an enumerable, configurable property**, where `defineProperty`'s
defaults are the opposite (D-116). Two functions that do the same thing with opposite defaults
is the sort of difference that is only safe to have written down.

## D-166

**An array's `length` is its element count, so defining it resizes.**

Status: Accepted

`Object.defineProperty(arr, "length", {value: 1})` stored a `length` *property* on an array that
already derives its length from the elements. The array then reported **two lengths at once** —
the descriptor said one and the elements said two — and every question after that got whichever
answer its asker happened to consult. `arr.length` read the elements; a descriptor read the
property; `hasOwnProperty("1")` read the elements again.

Defining it now resizes, exactly as assigning to it does (D-154), so there is one answer.

**`writable: false` on a length needs somewhere to live.** A length is derived rather than
stored, so it has no slot whose attributes could carry the flag — it is a hidden property
beside it, and the assignment path consults it. That is the fourth thing kept this way (D-126,
D-146, D-151), and the list is starting to argue for real internal slots rather than a
convention plus a growing set of names to exclude from enumeration.

**On finding it:** the corpus reported a crash and reading the case did not explain one.
Reproducing the same call as an acceptance case reported a *wrong answer* instead — `2` where
`1` was wanted — which is what the harness difference is for: one reports a signal and the
other prints what the program said. The crash was downstream of the disagreement, in a helper
that trusted the two answers to match.

## D-167

**An array owns `length`, and `getOwnPropertyNames` has to say so.**

Status: Accepted

`Object.getOwnPropertyNames([0])` answered `["0"]`. An array owns its indices **and** `length`,
even though nothing stores the latter — it is derived from the element count, which is why it
was missing from a list built by walking what is stored.

It is added after the indices, because the specification fixes that order, and it is **kept out
of enumeration**: `Object.keys` and `for-in` must not see it. That needed its own filter rather
than falling out of the attribute check, because the attribute check asks a property for its
permissions and a derived length has none — so it would have answered "enumerable" by default.
The two lists differ in exactly this one name, which is the whole reason they are two lists.

**A test of mine asserted the total was zero.** It was checking that an internal flag stays
hidden, and reached for the easiest observable — a count — which encoded a second wrong belief
about arrays while testing the first thing correctly. It now asserts the flag *by name*. A
count is a bad assertion for "X is absent": it passes for the wrong reason whenever the total
is wrong for another one.

## D-168

**`__proto__` is an accessor on `Object.prototype`, answered where the walk reaches it.**

Status: Accepted

`o.__proto__` read `undefined` and `o.__proto__ = p` stored a property called `__proto__`
without re-parenting anything. Both are load-bearing: the read is how most code still asks for
a prototype, and the write is what `{__proto__: p}` in an object literal lowers to.

The obvious fix — check the name at the top of `crisol_property_load` — is shorter and wrong
twice over. An own `__proto__` (which `Object.defineProperty` can still make) could no longer
shadow it, and `Object.create(null)` would grow one, when the whole point of a null prototype
is that the chain never reaches the object that publishes the accessor. So the check sits
**inside the chain walk**, at the step that arrives at `Object.prototype`, and answers with the
receiver the walk started from. That is what an accessor does, expressed in the walk rather
than in a pair of functions the bootstrap would have to allocate before it can allocate
functions.

**The two refusals are shared.** `Object.setPrototypeOf`, the `__proto__` setter and (when it
exists) `Reflect.setPrototypeOf` all route through one `set_prototype_of`, which refuses a
cycle and refuses to re-parent a non-extensible object. A cycle is the one that matters: every
lookup that misses would walk it, and the bound that stops that being a hang
(`PROTOTYPE_CHAIN_LIMIT`) is a backstop, not a licence to build one. `Object.setPrototypeOf`
also previously accepted a number as a prototype and quietly set `null`.

## D-169

**An array's elements are own properties, so every question asked of a descriptor must answer
for them.**

Status: Accepted

`own_property` reads the shape. An array's elements are not in the shape — they are a dense
`Vec` beside it — so everything built on that function answered "absent" for exactly the
properties an array is made of:

- `Object.getOwnPropertyDescriptor([1], 0)` was `undefined`. test262's `propertyHelper` reads a
  field off that, which made it **the single largest failure reason in the corpus** (119 cases
  of "cannot read a property of undefined"), from a method that looked finished.
- `Object.freeze([1])` froze nothing. The loop it runs visits stored properties; an array has
  none, so the call ran zero iterations and looked like it had worked.
- `Object.isFrozen(Object.preventExtensions([1]))` was `true`, because an unslotted key was
  *passed over* rather than asked about.
- `Object.defineProperty(a, "0", …)` added a slot beside the element, so the array held two
  answers for one key — the element reads use, the slot descriptors use.

`derived_own_property` is the one place that answers for them, and the three callers that used
to shrug at a missing slot now ask it. Elements share **one** set of attributes for the whole
run, carried as two hidden flags, because there is nowhere per-element to put them; that is
exact for `freeze`, `seal` and `preventExtensions`, which set them for every element at once,
and approximate for a `defineProperty` that restricts a single index — which still falls
through to the slot path rather than being dropped.

**A string wrapper's characters are the same problem.** They are materialised on demand
(D-157), so nothing lists them either; `Object.keys(new String("ab"))` answered without them.

**The bookkeeping flags are now read as own properties, not as property reads.** They stand in
for internal slots, and an internal slot belongs to one object — reading one up the chain meant
`Object.freeze(proto)` made every object later created from it report itself non-extensible.
That was a prototype doing to its instances something only they can do to themselves. It is
also cheaper: a shape lookup instead of a chain walk that nearly always misses, on a path every
`for-in` takes.

## D-170

**`Object`'s statics coerce their argument; only `null` and `undefined` are the error.**

Status: Accepted

`Object.keys(null)` answered `[]`, `Object.getPrototypeOf(1)` answered `null`, and
`Object.assign(null, {})` did nothing. All three are the same mistake read two ways: treating
"not an object" as the failure condition, when the specification's failure condition is
`RequireObjectCoercible` — nullish — and everything else is wrapped first.

The two halves matter separately. Failing to throw loses the 74 corpus cases that check the
throw. Failing to *coerce* is worse than it looks: `Object.getPrototypeOf(1)` answering `null`
is not a missing answer but a wrong one, because `null` is itself a legal prototype and says
the number has none.

`Object.freeze`, `seal`, `preventExtensions` and the three `is…` queries are the exception —
they take a primitive and hand it straight back, which is ES2015's change and not an oversight.

**A string's characters come with this.** Once a primitive is coerced rather than refused,
`Object.keys("ab")` has to be `["0", "1"]` — the same properties the wrapper has, from the
same place, rather than from a second rule that could disagree.

## D-171

**A boolean wrapper stores a boolean.**

Status: Accepted

It stored `1` or `0`, which read back correctly everywhere that asked "true or false" and made
it **indistinguishable from a `Number` wrapper** — the one distinction
`Object.prototype.toString` has to make to answer `[object Boolean]`. The tag is not a detail:
it is the only classification an engine without `Symbol.toStringTag` can offer, and answering
`[object Object]` for every wrapper is what made the method useless for the job it exists for.

A representation chosen to satisfy one reader is a representation that loses whatever the other
readers would have asked. Keeping the primitive as the primitive costs nothing and answers both.

## D-172

**Enumeration order is indices first, ascending, then names in insertion order.**

Status: Accepted

Every own key went into one list in the order the shape recorded it, which is right for the
names and wrong for everything else: `Object.keys({b: 1, 2: 1, 1: 1})` answered
`["b", "2", "1"]` where the specification fixes `["1", "2", "b"]`. The order is observable
through `Object.keys`, `Object.values`, `Object.entries`, `for-in` and `JSON.stringify`, so one
wrong list is five wrong answers.

Only the **canonical** spelling is an index. `"01"` parses as one and is not an array index, so
it stays among the names — a parse alone is not the test, and using one would have moved keys a
program wrote as text.

## D-173

**`Object(x)` is `ToObject(x)`.**

Status: Accepted

It answered a fresh empty object for every argument, so `Object(o) === o` was false and
`Object(5)` had no `valueOf`. The wrapper is built here rather than by calling the `String`,
`Number` or `Boolean` globals, because a program can replace those and `ToObject` is an
internal operation that must not be reroutable — but it stores exactly what those constructors
store, so a method reached through either wrapper reads the same primitive back.

## D-174

**An index names an element, even spelled as text.**

Status: Accepted

`a[0]` reached the elements and `a["0"]` did not. They are the same property, so the second
answered `undefined` for every element an array has — and it is the spelling every path that
works by *name* uses. `Object.values([7, 8])` was `[undefined, undefined]`,
`Object.entries` the same, and `Object.assign({}, [7, 8])` copied two undefineds and a
`length`.

The computed path handled a number key; nothing handled the string one. Both spellings now go
through one `store_element` on the way in and one branch of the named load on the way out, so
they cannot disagree again. A primitive string reads its characters there too, rather than
only through a wrapper it never made.

**`Object.assign` copies the enumerable ones.** It walked every own key, which includes an
array's `length` and a wrapper's — so the target gained a `length` it had no business having.
That was invisible while the values it copied were all `undefined` anyway.

## D-175

**`Object.groupBy` walks by index, and says so.**

Status: Accepted

The specification iterates its argument. This engine cannot iterate a user-defined iterable —
a `PropertyKey` is a string, so `Symbol.iterator` cannot be looked up (D-149) — so this walks
`length` and the indices instead. That is exact for arrays, strings and array-likes, which is
what the corpus passes it, and groups *nothing* for anything else rather than grouping it
wrongly. When keys learn about symbols this becomes a real iteration and nothing else changes.

The result has **no prototype**, which is the method's whole design: the keys come out of the
data, so a group named `"toString"` has to be a group and not the inherited method.

## D-176

**A prototype points back at its constructor, and a function's `prototype` is not enumerable.**

Status: Accepted

Nothing defined `constructor` anywhere, so `({}).constructor` was `undefined` — the ordinary
way a program asks what made an object, and the property a subclass replaces. It is defined on
every built-in prototype and on every compiled function's, as writable, non-enumerable and
configurable.

Not through `define_method`, which is the other place with those attributes: that one also
names the function it defines, so `Object.prototype.constructor` would have come out called
`"constructor"`.

**And the other direction was enumerable.** A function's `prototype` was an ordinary property,
so `Object.keys(f)` reported it for every function a program can see. That is one line in
three places and it was wrong in all three.

## D-177

**`toLocaleString` calls the receiver's `toString`, not the default one.**

Status: Accepted

It was wired straight to `Object.prototype.toString`, which is right for a plain object and
wrong for every object with an override — and being a hook for exactly that override is the
only reason the method exists.

## D-178

**`defineProperty` refuses to add to a non-extensible object.**

Status: Accepted

It was the one refusal the method never made. `Object.preventExtensions(o)` stopped assignment
and let a *definition* straight through, which is precisely the hole it exists to close — and
test262's very first `defineProperty` case checks it.

An existing property may still be redefined, subject to the configurability rules: it is the
adding that stops. On an array the same rule reads as "growing the run of elements is the
addition", so defining an index past the end is refused and defining one below it is not.

**A frozen or sealed array skips the fast path.** The array-index shortcut writes the element
directly, which would have gone straight past the refusal that freezing is for; it now defers
to the generic path whenever the elements are not ordinary, and that path reads their
attributes from the derived answer (D-169).

## D-179

**An element carries its own attributes, in a rule array beside the run.**

Status: Accepted

Elements are a dense `Vec` with no room for attributes, so the first version of this carried
two flags for the whole run (D-169) — exact for `freeze` and `seal`, which restrict every
element at once, and unable to express `Object.defineProperty(a, 0, {writable: false})` at all.
That matters more than it sounds: `defineProperty` and `defineProperties` are **more than half**
of test262's `Object` directory, and a sixth of those target arrays.

The rule array has two levels. Position 0 is the rule for every element; position `i + 1`
overrides it for element `i`; a position holding `undefined` is not an override. Two levels
rather than one entry per element because the two writers want different things — freezing a
million-element array must not cost a million entries, and `defineProperty` restricts exactly
one. **Absent means ordinary**, so an array nobody restricts carries nothing and the write path
pays the one shape lookup it already paid.

**`defineProperty` now has one path.** The array-index case used to be a separate shortcut that
only handled unrestricted descriptors; the current attributes come from `derived_own_property`
either way, and only the two *writes* differ. An accessor is still the exception — the place
the pair of functions would live *is* the element — and falls through to the slot path.

## D-180

**A thrown error is an instance of what threw it.**

Status: Accepted

`raise` built a plain object with `name` and `message` on it. Every check a program makes about
what it caught — `e instanceof TypeError`, `e.constructor`, `Object.prototype.toString.call(e)`
— therefore said `Object`, for an engine that had thrown exactly the right thing.

This was invisible until `constructor` existed (D-176). Before that, test262's `assert.throws`
read `thrown.constructor.name` off `undefined` and failed with a different message; the fix to
one hole made the other one legible. **55 corpus cases changed their complaint the moment
`constructor` landed, and none of them changed their outcome** — which is the useful kind of
regression: the same failures, finally saying what they are.

The prototype is read off the global constructor rather than from a cell of its own, so
replacing `TypeError.prototype` changes what the engine throws. That is wrong for an internal
operation and right against the alternative, which is five more thread-locals kept in step by
hand.

**`name` moved to the prototype**, where one string serves every instance, and `message` became
non-enumerable — so `Object.keys(new TypeError("x"))` is empty, as it is everywhere else.
`Error.prototype.toString` exists; errors inherited `Object.prototype.toString` and described
themselves as `[object Object]`.

## D-181

**`[object Error]` is keyed on what made the object, not on what it inherits from.**

Status: Accepted

The specification reports the tag for an object carrying an internal slot the `Error`
constructors install, so `Object.create(Error.prototype)` is `[object Object]`. Reading the
prototype chain instead would have been right about every error and wrong about the one case
that distinguishes the two — which is the case the tests check, because it is the only one
where the answer is not obvious. The tag is a hidden property, as the other four internal
slots are (D-126), and stays out of every enumeration.

## D-182

**A deleted property is absent from every question, not just from enumeration.**

Status: Accepted

`own_property` read the slot the shape still names, because the shape *does* still name it —
that is what the tombstone is for. Enumeration checked the tombstone separately and everything
else did not, so a deleted property kept answering with the permissions it had before it went:
a redefinition validated against a property that is no longer there, and `Object.assign` could
be refused by a `writable: false` nothing holds any more.

Checking it in the one place that reads slots by name is what makes the rest agree, and it
tightened three answers that were separately wrong — `getOwnPropertyDescriptor`,
`hasOwnProperty` through `own_keys`, and the `defineProperty` validation.

**`Object.assign` throws on a read-only target.** It uses the throwing form of `Set`, which is
one of the few places a program not written in strict mode can see the difference between a
refused write and a silent one.

## D-183

**A descriptor has to describe something, and a namespace's constants are not enumerable.**

Status: Accepted

Three refusals `defineProperty` was not making, all found by reading what the corpus still
complained about rather than by guessing:

- **A primitive descriptor.** The check asked for a *handle*, and a string has one without
  being an object — so `Object.create({}, {p: "abc"})` defined `p` as `undefined` where the
  specification throws. The same mistake as the target check, in the line below it.
- **A `get` that is present and not callable.** Treating it as "not an accessor" made
  `{get: "string"}` a data descriptor with no value, which is a quiet wrong answer where there
  is an error to report.
- **`Math.PI` and `Number.MAX_VALUE` were enumerable.** That is visible in
  `Object.keys(Math)`, and load-bearing in `Object.defineProperties(o, Math)` — which walks
  the enumerable own properties and reads each one as a descriptor, so a constant became
  `3.14159…` where a descriptor was wanted. The constants are now readable and nothing else,
  which is the attribute set the specification gives them.

## D-184

**A built-in declares how many arguments it takes.**

Status: Accepted

`Function.length` is the count of parameters before the first with a default or a rest — a
number the specification fixes per method, not something an implementation chooses. No built-in
here had one at all, so `Object.keys.length` was `undefined`, and 227 corpus files that check
nothing else failed on methods that were otherwise complete.

The table is keyed by **owner and name**, because one name disagrees with itself:
`Number.prototype.toString` takes a radix and every other `toString` takes nothing. A method
the table does not list gets no `length`, which is what it had before — a missing answer rather
than a wrong one, and the difference matters because a wrong `length` is invisible until
something reads it.

**The numbers were read out of test262, not recalled.** 138 of the 180 appear in a `length.js`
or an older `.length ===` assertion; the rest are the specification's and unambiguous
(`Math.pow` is two, `Math.random` is zero). Transcribing 180 arities from memory would have put
wrong numbers where there had been none, which is worse than the gap — and there is no way to
derive one from a `Native`, whose signature is the same five operands for every built-in.

## D-185

**`this` at the top of a script is the global object.**

Status: Accepted

The entry point passed `undefined`, which is what `this` is inside a strict function and never
what it is at the top of a sloppy script. So `this.x = 1` did nothing, `this === globalThis`
was false, and every test that reaches a global through `this` — test262 has a lot of them —
read a property of `undefined` instead.

The entry point asks the runtime for it rather than being handed a constant, which means the
runtime is built before the program starts. That is safe in the one way it needs to be: the
stack maps are registered first, so a collection during construction has everything it needs to
walk.

**`Object.assign` coerces its target too.** `Object.assign(true, {a: 1})` answers a `Boolean`
wrapper carrying the assignment; the primitive was handed straight back, unable to carry
anything. That is the same rule as D-170 in the one static that had been missed.

## D-186

**Every `Date` setter is one operation with a different starting field.**

Status: Accepted

`Date` had every getter and no setters at all, which was the single largest failure reason in
the corpus — 70 cases of `is not a function`, nearly all of them `Date.prototype.set…`.

They are written as one function taking a starting field and a count, because that is what they
are: `setHours(h, m, s, ms)` writes four of the seven broken-down fields and
`setMinutes(m, s, ms)` writes three of the same four. Seven separate implementations would be
the same decompose-replace-recompose seven times over, with seven chances to get an argument
count subtly wrong in a way one test notices and the others do not.

Three details that are easy to get backwards and are each a test:

- **Arguments are coerced before the date is checked.** Coercion runs user code and the
  specification orders those effects first, so an invalid date still calls the `valueOf` it was
  handed.
- **The first argument is coerced even when absent**, which is why `d.setHours()` yields an
  invalid date rather than leaving the date alone.
- **`setFullYear` starts from the epoch when the date is invalid** and every other setter
  answers `NaN`. A year is enough to name a date and an hour is not.

**The UTC twins are the same function**, as the getters already were: this engine has no
local-time offset, and `getTimezoneOffset` answers zero. That is honest rather than convenient
— when an offset exists the two have to split, and the pairing here is what will make that
obvious.

`MakeDay` bounds the year before converting to the integer calendar arithmetic. A year of 1e20
would otherwise wrap into a plausible date rather than the `NaN` that `TimeClip` would have
produced anyway.

## D-187

**`Reflect` is `Object`'s operations with the failures reported rather than thrown.**

Status: Accepted

Every method is machinery a property access already uses, exposed as a function — which is why
it can exist here at all without proxies, the other half of what `Reflect` was designed for.
Seventeen corpus cases were failing on `Reflect is not defined` and nothing else.

The interesting part is the failure convention. `Object.defineProperty` throws where
`Reflect.defineProperty` answers `false`, and both run the same code — so the exception the
shared implementation raised has to be taken back off the runtime. Left there, the next `catch`
in the program would receive a throw that nothing performed, which is a far worse bug than the
one being papered over. `swallow_exception` is that, and it is the only place the pending throw
is read for a reason other than reporting it.

**Two things `Reflect` still throws for**, because they are not refusals: a target that is not
an object, and a descriptor that describes nothing. The specification's `false` is for a
definition the target declines, not for an argument that was never a request.

**`Reflect.get`'s `receiver` is ignored**, and `ownKeys` reports no symbols (D-149). The first
exists so a proxy trap can read through to a getter with the original receiver; honouring it
means giving the property walk a receiver separate from the object it is walking, which is a
change to the walk rather than to this.

**`refuses_assignment` learned about extensibility**, which `Reflect.set` needed and
`Object.assign` had wanted all along: a write to an absent property on a non-extensible object
adds one, which is exactly what it will not do — and the store ignores it silently, so nothing
downstream would have noticed.

## D-188

**An iteration method checks its callback before it reads an element.**

Status: Accepted

None of them checked. `Array.prototype.map`, `filter`, `forEach`, `every`, `some`, `find`,
`findIndex`, `findLast`, `findLastIndex`, `reduce`, `reduceRight`, `flatMap`, `sort` and both
collection `forEach`es went straight to calling what they were handed — which reaches
`crisol_not_a_function`, and that answers `undefined` by design (it exists so a bad callee
costs a wasted call rather than a jump through a null pointer).

The result was that `[1, 2].map(5)` answered `[undefined, undefined]`. Not an error, not a
crash: a plausible array of the right length, which is the worst of the three. Twelve call
sites, and the check is the same at all of them.

**A comparator is the exception**: `sort` takes one or nothing, so only a present
non-callable is refused. Without that check every comparison answered `undefined`, which
compares as neither less nor greater — so `[3, 1].sort(5)` silently kept its input order and
looked like a stable sort of an already-sorted array.

**Found by reading what the corpus still complained about**, not by inspection: "Expected a
TypeError to be thrown but no" was 62 cases and the six examples the runner prints named three
distinct causes, of which this was the most common. The other two — `ToNumber(symbol)` and a
`ToPrimitive` whose `valueOf` and `toString` both answer objects — need a fallible coercion
path that can propagate, which the current `to_number` (returning a bare `f64`) cannot.

## D-189

**A length that cannot become a number is an error, not a zero.**

Status: Accepted

`indexed_length` read `length` through `property_number`, which answers `None` for anything
that is not already a number — so a symbol, or an object whose `valueOf` and `toString` both
answer objects, became a length of zero and the method walked nothing. The specification
throws in both cases, and test262 checks each against several methods.

Two conversions fail where the rest answer `NaN`:

- **A symbol refuses to be a number.** That is the point of symbols: one exists to be unequal
  to everything, and a number it could be compared as would defeat it.
- **`ToPrimitive` with no primitive to reach.** The older `to_primitive` hands the object back
  instead, which turns a reportable error into arithmetic on `NaN`.

`coerce_number` and `coerce_primitive` are the fallible pair; `to_number` and `to_primitive`
stay for the callers that cannot throw — `==` among them, because its result is a value the
codegen does not check for the exception sentinel. **That is a real split and the wrong one
long-term**: two ways to ask a question are two answers. It is recorded rather than hidden
because closing it means giving the operators an exception path, which is its own change.

**The tests assert the order, not just the throw.** An engine that never called `valueOf` at
all would pass a test that only checks for a `TypeError`, so the case that matters records
`"vs"` and would catch a conversion that skipped straight to failing.

## D-190

**A namespace is an ordinary object, and `String()` with no argument is empty.**

Status: Accepted

Two bugs, both found by a check added for something else — `defineProperty` refusing a
descriptor that is not an object (D-183) started throwing on a case that should have worked,
and following it back found the second.

**`ensure_global_object` never linked a prototype.** `Math`, `JSON`, `Reflect`, `Object` and
`Array` all ended their chain immediately, so `Math.hasOwnProperty("x")` was not a function.
One line, and it had been wrong since those objects existed — invisible because nothing
reaches for `Object.prototype`'s methods on a namespace until a test does.

**`String()` answered `"undefined"`.** An absent argument reads as `undefined`, and
`String(undefined)` really is `"undefined"`, so the two cases have to be told apart by the
argument count rather than by the value — and they were not. The consequence was worse than a
wrong string: `new String()` wrapped nine characters, so it had nine own enumerable properties
and behaved as an array-like of letters. That is what `Object.create({}, new String())` tripped
over, and the reason it surfaced as a descriptor error three layers away.

## D-191

**A numeric argument is coerced, truncated, and able to refuse.**

Status: Accepted

Ten methods read a positional argument with `Value::as_number().unwrap_or(0.0)`, which answers
zero for a string, a symbol and an object alike. So `"abc".charCodeAt("1")` read character
zero — and looked like a working call, because the answer was a plausible character code.

`integer_argument` is `ToIntegerOrInfinity` built on the fallible coercion (D-189), and it
fixes three separate things at once:

- **A string or an object converts**, rather than reading as zero.
- **It truncates.** `"abc".charAt(1.7)` is `"b"`; indexing with the raw number left whatever
  the cast did with the fraction, which is right for every whole number anybody tests by hand.
- **`NaN` is zero and a symbol is an error**, which were the same answer before.

`charAt(NaN)` was separately wrong in the other direction — it took the `!is_finite` branch and
answered `""` where the specification says the first character.

## D-192

**A symbol can be a property key, and it is the address that identifies it.**

Status: Accepted, superseding the limitation recorded in D-149

`PropertyKey` was an `Arc<str>`, so `obj[Symbol.iterator]` could be neither set nor found:
`key_of` answered `None` for a symbol, which reads as a missing property. That was the ceiling
on the iterator protocol, on `for-of` over a user-defined iterable, and on most of what is
left in `RegExp.prototype`, where `Symbol.match`, `Symbol.replace` and `Symbol.split` are how
the methods are reached at all.

A key now carries an optional address, and **that is what equality compares**. Two symbols
described alike stay different properties, and neither is the string that describes them. The
description rides along for `Debug` only, which the type says in as many words — anything
deciding behaviour from `as_str` has to ask `is_symbol` first, or a symbol described
`"length"` becomes the property of that name.

**A symbol used as a key is rooted for the life of the program.** A key lives in the *shape*
table, which outlives any object holding the property, so a collected symbol would leave a
shape naming an address that no longer means anything — and `getOwnPropertySymbols` would hand
that back as a value. That is a leak, and it is the same bargain the specification makes for
`Symbol.for`'s registry. The alternative is teaching the collector to trace shapes, which is a
larger change than this one and buys only the memory back.

**Symbols are not names.** `Object.keys`, `getOwnPropertyNames` and `for-in` report strings;
`getOwnPropertySymbols` reports symbols and now actually has something to report. Mixing them
would put a description where a property name was expected, which is the failure the type's
documentation exists to prevent.

## D-193

**A symbol key never round-trips through its description.**

Status: Accepted

D-192 taught `key_of` to build a symbol key and stopped there, which was half the change. The
computed paths take that key, call `as_str()` on it, and hand the text to
`crisol_property_load` — so both halves of `Symbol("k")` and `Symbol("k")` arrived as the
string `"k"` and were the same property. The acceptance test that caught it asserted exactly
that two symbols described alike stay distinct; without it the feature would have looked
finished, because every test using *one* symbol passes either way.

`crisol_property_load` and `crisol_property_store` take `*const u8` and a length, so there is
no way to pass a symbol through them — the fix is a key-based pair beside them, used by the
computed paths when the key is a symbol. None of the named path's special cases apply on the
way: a symbol is never an index, never `length`, and never a character of a string, so the
symbol path is the chain walk and nothing else.

`in` and `delete` had the same shape of bug in smaller form. `in` reached for `to_text`, which
a symbol has none of, and answered `false`; `delete` asked the derived-property table by
description, which would have answered about whatever string property shared the name.

## D-194

**`for-of` asks for `Symbol.iterator` before it recognises a shape.**

Status: Accepted

`crisol_iterate` handled arrays and strings and refused everything else, so a user-defined
iterable was a `TypeError` — the protocol existed in the language and not in the engine. Now
that a symbol can be a property key (D-192), the object can be asked, and the two fast paths
are what they always should have been: shortcuts for built-ins that would answer the same way.
Asking first is also what lets a program override either, which is the point of the protocol
being a property rather than a type.

**It drains eagerly, which the caller's contract already required.** `crisol_iterate` hands
back something the loop walks by index, so the whole sequence is materialised before the body
runs once: a generator's side effects all happen up front, and an endless iterator is refused
at the dense cap rather than filling memory. Making it lazy means giving `for-of` an iterator
object to step, which is a change to the lowering and not to this.

The errors are the ones the protocol specifies — a `next` that is not callable, a step that is
not an object — and a throw from inside `next` reaches the program rather than quietly ending
the loop, which is the failure that would look like an empty collection.

## D-195

**A well-known-symbol method is an alias, not a second function.**

Status: Accepted

`Array.prototype[Symbol.iterator]` **is** `Array.prototype.values` — the specification says
the same function object, and a test comparing the two would catch a copy. So the wiring reads
the method back off the prototype and defines it a second time under the symbol key, rather
than making another native that does the same thing.

It runs after `build_globals` because it needs both halves: the prototypes and the well-known
symbols, and the symbols are made inside that.

**Only `Array.prototype` is wired**, because an alias needs something to alias. `Map` and
`Set` have no `values` or `entries` yet, and `String.prototype`'s iteration is the character
walk `crisol_iterate` already performs — pointing the symbol at some other method would be
worse than leaving the fast path to answer. The absence is asserted in the acceptance suite so
it stays visible rather than being assumed closed.

The symbol is added to the permanent key roots (D-192) even though it is also reachable from
`Symbol.iterator`, because a program can delete that property and the shapes would outlive it.

## D-196

**`o[k]()` passes its receiver, and `for-of` over an array stays live.**

Status: Accepted

Two bugs found by one acceptance run, and the second was mine.

**Only the dotted form passed a receiver.** The lowering matched
`StaticMemberExpression` and sent every other callee shape down the plain-call path with
`undefined` as `this` — so `a["push"](1)` pushed onto nothing. The comment directly above that
match says losing a receiver is silent, which is exactly what happened: the call runs,
something comes back, and only `this` is wrong. It surfaced because
`[1, 2, 3][Symbol.iterator]()` built an iterator over `undefined` and answered
`{done: true}` immediately.

**And asking the protocol first broke live iteration.** D-194 put `Symbol.iterator` ahead of
the array fast path, which is the right order in the abstract and wrong here, because this
engine drains the protocol eagerly: the loop then walks a snapshot, and `for (x of a) a.pop()`
visits three elements where the specification says two. The array iterator re-reads the length
each step and the fast path preserves that; the drain cannot.

So the order is **own symbol, then shape, then inherited protocol**. An override placed on the
object is obeyed, a plain array stays live, and a user-defined iterable still works. The cost
is that replacing `Array.prototype[Symbol.iterator]` wholesale is not obeyed for arrays —
recorded rather than hidden, and it closes when `for-of` steps an iterator instead of walking
an index.

## D-197

**Promises, with the queue held as data rather than as closures.**

Status: Accepted

`crisol-builtins::promise` has a complete agent — states, microtask ordering, `adopt`, its own
tests — and it cannot be wired to the ABI as it stands. Its queue holds
`Box<dyn FnOnce(&mut Agent, …)>`, so a reaction that calls a JavaScript handler needs the
agent while the drain loop already holds it exclusively, and every workaround reduces to two
live `&mut` to the same object. That is not a Rust obstacle to route around; it is the design
saying the host cannot drive it.

So the machinery here holds **data**: a job is `(handler, value, derived, rejected)`, and the
drain pops one under a short borrow, **drops it**, calls the handler, and takes a fresh borrow
to record the outcome. The handler can attach more reactions, settle other promises or throw,
and none of it re-enters a live borrow.

Holding data rather than closures pays a second time: **the collector can walk it**. A
`Box<dyn FnOnce>` hides its captures, so a settled value reachable only from a queued job
would be freed under the queue. The root walk now covers both structures directly.

The queue drains once, from the entry point, after the program body returns.

**The acceptance suite can only see the synchronous half.** The drain happens after
`crisol_program` returns, so nothing a handler does reaches the value the harness compares —
a test claiming to check that a handler ran would pass whether or not the drain happened at
all. What is asserted is everything observable before the return (ordering, that `then`
answers a promise, the errors) plus a clean exit, which does catch a drain that faults or
hangs. Observing the asynchronous half needs a harness that can read state *after* the drain,
and that is a change to the harness rather than to this.

## D-198

**The cost of the symbol and promise work, paid down.**

Status: Accepted

Four costs the first versions carried, found by reading the hot paths rather than by profiling
— each is on a path every program takes, so none of them needed a benchmark to be worth
fixing.

- **`key_of` allocated a `String` per symbol-keyed access.** It read the symbol's description
  so a key could carry it, and the description is only ever printed by `Debug`. Now it carries
  the empty string and the allocation is gone.
- **`key_of` rooted the symbol on every *read*.** A permanent set grew for keys the heap never
  recorded. The root belongs where a shape actually gains the address — the store path — which
  is also the only place D-192's argument applies.
- **`for-of` rebuilt `Symbol.iterator`'s key on every loop.** A globals lookup, two shape
  lookups and a heap read, per entry to a loop rather than per iteration, so a loop inside a
  hot function paid it every call. The symbol is made once and never replaced, so the key is
  cached and cloning it is an `Arc` bump.
- **`own_keys` allocated a `HashSet` per call** to remove duplicates that only an array with
  stored properties can produce — on a function every `for-in` and every `Object.keys` runs.
  It now skips the pass unless that case is actually present, and scans linearly when it is,
  because the list is short exactly when the scan happens.

**And `PropertyKey` lost a word.** `Option<Address>` costs two, because `Address` wraps a plain
`u64` and leaves Rust no niche; a sentinel outside the 48 bits an address can hold costs one.
A key sits in every shape transition and every property list, so that is eight bytes per
property of every object in the heap.

**One cost is recorded rather than fixed.** `PROMISES` grows for the life of the program: a
record cannot be freed while its promise object might still be reached, and nothing tells the
runtime when that stops being true. Closing it needs the collector to report unreachable
promise objects, which is a larger change than the machinery it would serve.

## D-199

**The eighth rooting bug, and the one the convention exists to prevent.**

Status: Accepted

`make_promise` allocated the promise object before rooting the executor it had been handed.
Under GC stress the executor — still sitting in the argument buffer — was collected, so the
closure never ran and the promise was born pending with nothing to settle it. Silent without
stress, wrong with it, exactly like the seven before.

What makes this one worth recording separately is that **every other native opens with
`live_values` and this one did not**. The convention is not decoration and it is not advice:
it is the only thing standing between an argument and the first allocation. A native that
skips it is not saving a line, it is opting out of the rule — and the failure it buys is
invisible to every run that does not collect at the wrong moment.

The body moved into a second function so the rooting is the whole of the entry point and
cannot be stepped around by a later edit adding work above it.

## D-200

**Proxies, with the marker in an internal slot and the invariants in the builtin.**

Status: Accepted

Two halves, and the interesting decisions are in how each is paid for.

**The test is an internal slot, not a hidden property.** Every property access has to ask "is
this a proxy?", and a hidden property is a shape lookup — a real tax on every program, most of
which contain no proxy at all. An internal slot is a `Vec` index inside a borrow the load path
already takes, so the common answer costs one integer compare. The marker is `null` because no
callable stores one: every function puts a number in slot zero, its index or its code pointer.

That forced a change to `is_callable`, which tested for the *presence* of slot zero rather
than its contents — so every proxy would have reported `typeof "function"`. It now requires a
number, which is strictly more precise and true of every function the engine makes.

**The invariants come from `crisol-builtins::proxy`**, which already had them: a `get` trap
cannot report anything but the held value for a non-configurable, non-writable property,
because that property is a promise the target made. Those checks are pure — they compare a
trap's answer against the target's state and call nothing — so unlike the promise agent
(D-197) they wire in as they stand. The ABI supplies a `Target` over the heap and calls the
trap; the builtin decides whether the answer was allowed.

**A proxy has no prototype of its own.** Every lookup goes to the trap or the target, so a
chain on the proxy cell would be a second answer nothing consults.

**`apply` and `construct` are not trapped**, so a proxy of a function is not callable. Doing
it means `is_callable` following a proxy to its target, on the hot path, for a case the corpus
barely exercises — recorded rather than smuggled in.

## D-201

**A promise's state lives on the promise, so a dead promise dies.**

Status: Accepted, replacing the side table in D-197

D-197 kept every promise in a `Vec` indexed by an id stored on the object. That table grew for
the life of the program: a record could not be freed while its promise might still be reached,
and nothing told the runtime when that stopped being true. It was recorded as a known leak,
which is not the same as acceptable — a loop making promises leaks a record per iteration for
ever.

The fix was already in the heap: **`Heap::reachable` traces internal slots.** So a promise's
state — settled-or-not, its value, and the list of reactions waiting on it — lives in its own
internal slots, and the whole thing is freed with the promise by the collector that already
runs. No table, no ids, no reclamation logic to get wrong, and one fewer root walk.

The reaction list is a JavaScript array in a slot, holding groups of three. It is **made on
first use**, because most promises settle before anything waits on them and those never
allocate one, and it is **dropped as it is taken** on settling — a settled promise never needs
its reactions again, and keeping them holds every handler and everything each closure captured
alive for as long as the promise is.

The microtask queue stays beside the heap, and that is fine for the reason the table was not:
a queue empties.

**`finally` was wrong, not merely incomplete.** It called the handler at the moment `finally`
was called — before the promise settled, once rather than on whichever way it went — and the
comment beside it claimed the drain did the work. It is a registered reaction now, with a
pass-through flag: the handler runs for its effect, takes no argument, has its answer
discarded, and the original settlement survives. A throw from it still replaces the outcome,
which is the one way `finally` is allowed to change anything.

**And the combinators exist**: `all`, `allSettled`, `race`, `any`, as one walk with four
endings. The empty list is where they differ most and where a shared implementation earns its
keep — `all` and `allSettled` fulfil at once, `any` rejects because no fulfilment can arrive,
and `race` stays pending because nothing will settle it.

Still missing, and named rather than implied: thenable assimilation (resolving with a
non-promise object that has a `then`), subclassing through `Symbol.species`, and
unhandled-rejection reporting.

## D-202

**The reflective traps, and where a proxy is allowed to disagree with its target.**

Status: Accepted, completing D-200

`ownKeys`, `getOwnPropertyDescriptor`, `defineProperty`, `getPrototypeOf`, `isExtensible` and
`preventExtensions`. Each forwards to the target when the handler defines nothing, which is
what a handler with one trap depends on.

Two places where the shape of the answer is not obvious:

- **`defineProperty` returning `false` is an error here.** `Object.defineProperty` throws when
  a definition does not take, and a trap answering falsish is a definition that did not take —
  where `Reflect.defineProperty` reports the same refusal as its answer. Same operation, two
  conventions, and the proxy sits under both.
- **`isExtensible` cannot lie at all.** Most invariants are corner cases about
  non-configurable properties; this one is the whole rule, since a proxy must report exactly
  what its target reports. The trap exists only to observe, and the test asserts both that
  disagreeing throws and that agreeing does not.

**`ownKeys` reports strings only**, which is what `own_keys` is for; a symbol the trap lists
is dropped there and belongs to `getOwnPropertySymbols`, exactly as for an ordinary object.

**The hot path stayed out of it.** The proxy checks went on the `Object.isExtensible` and
`Object.preventExtensions` *natives*, not on the `is_extensible` and `prevent_extensions`
helpers — those are on the element-write path, where the cost is one shape lookup and has to
stay that way. A proxy never reaches them: `proxy_store` answers first.

## D-203

**A relative index is coerced, and a throw from the coercion is the answer.**

Status: Accepted

`relative_index` — shared by `slice`, `splice`, `toSpliced`, `copyWithin`, `fill` and
`String.prototype.slice` — read its argument with `as_number` and fell back to the default
when that answered `None`. `None` covers `undefined`, but it also covers a string, an object
and a symbol, so `[1, 2, 3].slice("1")` started at zero and a `valueOf` that throws never ran
at all.

**Only `undefined` takes the default.** That is what makes `slice(1)` and `slice(1, undefined)`
the same call, and it is the whole of the rule — `null` is zero, a string converts, and a
symbol is an error. The same applied to `splice`'s delete count beside it.

This is the third cluster of the same shape, after the length read (D-189) and the positional
arguments (D-191): a conversion written as `as_number().unwrap_or(…)` is a silent default
wherever the specification has a coercion, and the tests that catch it are the ones asserting
that a throwing `valueOf` is *reached*, not the ones checking the ordinary value.

## D-204

**A string the engine will not build is an error, not an attempt.**

Status: Accepted

Coercing the count (D-203) turned a silent wrong answer into a real request for a gigabyte.
`"a".repeat("1e9")` used to read the count as zero, because `as_number` on a string answered
`None`; once it actually converted, `String::repeat` was asked for a billion characters and
the acceptance run **hung rather than failed** — forty-five minutes in a step that takes
ninety seconds.

`MAX_STRING_UNITS` is V8's limit, which is the number everything in the wild is written
against. Every engine has one; the difference is whether it says so before trying or dies
after. `repeat` and `padStart`/`padEnd` now check before allocating.

**A hang is the worst failure a test run can have**, worse than a wrong answer: it reports
nothing, holds a runner, and looks like infrastructure. The lesson is narrower than "add
limits" — it is that a conversion which starts *working* makes previously unreachable code
reachable, and the code on the other side had never been asked for anything absurd before.

## D-205

**Neither harness waits for ever.**

Status: Accepted

A case that loops took the whole run with it. `Command::output` has no timeout, so one hung
program held a CI job for forty-five minutes of a ninety-second step — twice — and reported
nothing at all. A hang is the worst failure a test run can have: no name, no output, and it
reads as broken infrastructure rather than as the bug it is.

Both harnesses now spawn, poll, and kill. In the corpus runner a killed case reports as a
**crash**, which is the honest category — it built, it ran, and it did not come back — and
crashes are already asserted empty, so the run fails with the case's path rather than
stopping. In the acceptance suite it fails with the program's name and whether it was the
GC-stress pass.

The child is killed *before* the panic, not after. A panic alone leaves the process running,
which is the runner-holding half of the problem.

**Ten seconds for a corpus case and sixty for an acceptance program.** The second is generous
because every acceptance program is run twice and the second pass collects on every
allocation, which is genuinely slow; the first is not, because a compiled case is
milliseconds of work and anything beyond that is stuck rather than slow.

**What made this urgent was a fix working.** Coercing a count (D-203) made
`"a".repeat("1e9")` a real request where it had been a silent zero — so code that had never
been handed an absurd value started receiving them. The lesson generalises past strings: a
conversion that begins converting reaches code that was previously unreachable, and that code
has never been tested with what the conversion now produces.

## D-206

**A function written inside a `try` is lowered with no handler in scope.**

Status: Accepted

`[1, 2].slice({valueOf: function () { throw new RangeError("x"); }})` did not throw. It spun,
for ever, and took a CI job with it.

The three jump-target stacks — `break`, `continue`, and the exception handler — were fields of
the whole lowering rather than of the function being lowered. A nested function therefore
began with whatever the enclosing one had pushed, so a `function` written between `try {` and
`}` lowered its `throw` as a jump to the enclosing function's **catch block**.

That is wrong twice over. It is wrong about the language: an enclosing `try` catches a throw
from a function it contains at the **call**, not at the throw, and the two are different
places — the second example in the regression test calls the function after the `try` has
finished, where there is no handler at all.

And it is wrong in a way nothing could see. A `BlockId` names a block *within one function*
and carries nothing that says which, and block numbering restarts per function — so the
enclosing function's catch block id also named a real block in the nested one. The verifier's
`NoSuchBlock` check passed. The jump went somewhere valid and wrong. Where it landed on the
very block doing the jumping, Cranelift emitted `b .`.

**So the fix is where the state lives, not a matching pop.** The stacks moved onto `Scope`,
which is pushed per function; a nested function and an arrow both start empty because that is
the only thing an empty `Vec` can do. A save-and-restore pair at the top of `lower_function`
would have fixed this exact bug and left the next one available.

**What this says about the verifier**: it cannot catch a cross-function block reference,
because the type it would have to check does not carry the function. Adding the check would
mean giving `BlockId` a `FunctionId`, which is a real option and a larger change than this
bug justifies on its own — recorded here so the next reference of this kind is not diagnosed
from scratch.

**And what it says about the corpus**: a hang is not a slow case. `a || b` where `a` throws
inside a callback, `assert.throws(TypeError, function () { … })` — test262's most common
shape is a function written inside something that catches, and the engine could not run it at
all.

## D-207

**Not everything callable can be constructed.**

Status: Accepted

`new Array.prototype.find()` is a `TypeError`, and the engine answered an object. test262 says
so in a case of its own for very nearly every built-in method it covers — `not-a-constructor.js`
is one of the largest single families in the corpus — and it asks twice: once with `new`, and
once through `isConstructor`, which is `Reflect.construct(function () {}, [], f)` and reads the
answer from whether that threw. `Reflect.construct` did not exist, so the second question was a
missing function rather than a wrong answer.

**The answer is read off the function index already in internal zero.** The native tables share
one negative index space in a fixed order, so the index says which table a function came from,
and a prototype method's table never holds a constructor. Nothing is stored per function. A flag
beside the index would have been clearer to read and would cost eight bytes on every closure a
program allocates, which for a language where closures are how everything is expressed is the
wrong eight bytes to spend.

`Math`, `JSON` and `Reflect` stopped being callable at all. They were given the plain-object
constructor by the helper that makes a namespace exist, which is right for `Object` and `Array`
— both are namespaces *and* constructors — and wrong for the three that are only namespaces:
`typeof Math` answered `"function"` and `new JSON()` answered an object.

**A compiled function is a constructor here and an arrow is not one in the language.** Telling
them apart needs the frontend to record which it lowered, because by the time a closure exists
the two are the same object. That is a change to the closure ABI rather than to this rule, and
is not made here.

## D-208

**`argv` is traced because its values are still live, not because it is a frame slot.**

Status: Accepted

D-94 says arguments need no rooting of their own, "because the collector reads frame slots
through the stack maps". That is true of the *values*, which are live SSA values across the
call and therefore in the map. It is not true of the **slot**: nothing scans those words.

The distinction had never mattered, because nothing allocates between laying the arguments out
and the callee taking them — a compiled callee's prologue reads them into locals, and a native
calls `live_values` before its first allocation. Reordering `new` to do its allocation after
`build_arguments` broke that, and `new P({y: 1}, {z: 2})` read `NaN` under stress: both
arguments were collected while the receiver was being made.

So the order in `Op::Construct` is load-bearing and is written down as such. Allocate the
receiver first, resolve the body second, lay the arguments out last — which keeps every
argument a live value over the one call that can collect.

**The general rule, which D-94 should have said**: a value is traced while something the stack
map knows about holds it. A frame slot is not that. Anything that allocates between filling
`argv` and entering the callee has to root what it wrote there.

## D-209

**The rest of the well-known symbols, and the two string methods that need a pattern.**

Status: Accepted

Five well-known symbols existed and eight did not. A `PropertyKey` carries a symbol's address
now, so the note saying they were "present but not yet usable as property keys" had stopped
being true and the list had not grown with it.

**A program branches on whether `Symbol.species` exists far more often than it uses it.** That
is what a feature test is, and one that reads `undefined` sends the program down a path
written for an engine from before the symbol existed — so the missing eight were not eight
missing features but a wrong answer to thirteen questions. Defining the symbol and acting on
it are separate; this does the first and does not pretend to have done the second.

They are defined frozen, which is what `Object.getOwnPropertyDescriptor(Symbol, "iterator")`
reads and what the specification says.

`String.prototype.match` and `String.prototype.search` were missing outright, which is a
`TypeError` rather than a wrong answer — the largest single bucket in the corpus report is
"is not a function". `match` answers **two shapes**: a global pattern gives the matched text
and nothing else, a non-global one gives what `exec` gives, and a program written for one and
handed the other reads `undefined` where it expected a group. `search` does not touch
`lastIndex`, so asking twice answers the same — which `exec` deliberately does not.

Both take a string argument as a *pattern* rather than a literal, which is the one thing about
them a reader coming from `indexOf` gets wrong, so it is a test rather than a comment.

`exec` and `match` build the same array through the same function now. They are compared
against each other in the corpus, so two builders would have been two chances to disagree
about `index`.

## D-210

**`Date.prototype.toString` is not the ISO form.**

Status: Accepted

It answered `1970-01-01T00:00:00.000Z`, which is `toISOString`'s spelling. The specification
gives `toString` a different one — `Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal
Time)` — and the difference is not cosmetic: `String(date)` is what a date turns into in every
concatenation, and `Date.parse(String(d))` is how a program round-trips one. An engine that
prints a form no other engine prints breaks both quietly.

`toUTCString`, `toDateString`, `toTimeString` and the two `toLocale*` partners did not exist
at all, which is a `TypeError` rather than a wrong answer.

**The zone is UTC and everything agrees on that.** `getTimezoneOffset` answers zero, so the
printed offset is `+0000` rather than the host's — printing a local offset beside an accessor
that says there is none would put a program that reconstructs a date from its own output an
hour out.

The day and month names are tables, which is exactly the shape of thing that is right for one
entry and wrong for the next, so the tests walk all seven and all twelve rather than sampling.

## D-211

**A global that is a function inherits from `Function.prototype`, and `new` through a bound
function constructs.**

Status: Accepted

Two gaps that only showed once `new` started checking what it was given.

`Date.bind` was `undefined`. A global is built before `Function.prototype` exists, so nothing
linked the two — which also made `Object instanceof Function` false. The *prototype methods*
had the link, and that is what made it hard to see: `Math.max.bind` worked and `Date.bind` did
not, so a program testing one concluded the other. Linked in a late pass rather than at each
creation, because this is the first point where the object exists and one pass in the right
place beats three that have to be kept in the right order.

`new (Date.bind(null, 0))()` called `Date(0)` instead of constructing it. That is not a near
miss: `Date` called as a function answers a *string*, so the `new` fell back to the bare
receiver and `.getTime` was not a function. A bound function's body now reads the `new.target`
the convention already passes it — which is what that parameter was reserved for (D-94) — and
constructs the target when it is set. The receiver the caller made is discarded on that path:
the target builds its own from its own `prototype`, which a bound function does not have.

**Both were found by the acceptance suite, not by reading.** Making a bound function report
itself constructable is what made calling-instead-of-constructing observable, and the test for
it is what found the missing prototype link one line earlier.

## D-212

**A replacement may be a function, and `$` in a string one means something.**

Status: Accepted

`"abc".replace(/b/, function (m) { return m.toUpperCase(); })` produced
`afunction (m) { return m.toUpperCase(); }c`. The replacement was run through `ToString`
whatever it was, so a function replacer substituted its own source text into the result.

That is not a missing optimisation. A string replacement cannot see a group **as a value** —
only as text — so `s.replace(/(\d+)/, n => n * 2)` has no other spelling, and the callback
form is how every non-trivial replacement in the wild is written.

The callback gets `(matched, …groups, position, whole)`, with `position` in **code units**,
the space every other index in the language is in (D-115). A byte offset would read correctly
for ASCII and wrongly for exactly the strings that make the difference visible.

The `$` patterns were not expanded either: `"$&"` was two literal characters. All of `$$`,
`$&`, `` $` ``, `$'` and `$1`–`$99` now are. **`$` is not an escape for the next character** —
`$x` stays two characters — which matters because a replacement assembled from user text
produces `$&` by accident, and smoothing that over would be a different language.

Two digits are tried before one, so `$12` is group twelve where there are twelve and group one
followed by `2` where there are not.

The string-pattern path shares the same splice rather than keeping `str::replace`. One
substitution rule, not two — and an empty needle advances by a character, without which
`"ab".replaceAll("", "-")` did not terminate.

## D-213

**A getter is called on read, so it cannot be lowered as a property holding a function.**

Status: Accepted

`({get x() { return 1; }}).x` answered the function. The object-literal lowering read the
property's *name* and *value* and ignored its **kind**, so `get x() {…}`, `set x(v) {…}` and
`x: …` were the same thing — and a class body did the same with `get x() {…}`.

This is the failure D-59 exists to prevent, and it slipped past because the rule it states is
about constructs the compiler does not *understand*. The parser understood this one perfectly.
What went missing was a field on a node the lowering was already reading, which no refusal
could have caught: the compiler had no reason to think anything was absent.

`Op::DefineAccessor` carries both halves, because `{get x() {…}, set x(v) {…}}` is one
property with two functions on it. It routes through `defineProperty` like
`__defineGetter__` does, so the three ways of making an accessor cannot disagree about what
one is.

**And `defineProperty` was rebuilding the pair from the descriptor alone**, so defining the
setter erased the getter. A partial accessor descriptor merges with the one already there —
which is what `validate_and_apply` in `crisol-builtins` has always said and what the caller
in `crisol-abi` was not doing. Distinguishing "absent" from "present and `undefined`" is part
of that: `{get: undefined}` clears the getter and omitting `get` keeps it.

**Still missing, and recorded rather than half-done**: a computed accessor name
(`{get [k]() {…}}`) is refused, because the operation carries a `PropertyKey` and not a value;
and a class body's accessors come out enumerable, where the specification says a class member
is not.

## D-214

**The array methods are generic over anything with a `length`.**

Status: Accepted

`Array.prototype.reverse.call({0: 1, 1: 2, length: 2})` did nothing. Eighteen methods opened
with `let Some((array, length)) = elements_of(this_value) else { return … }`, which is the
fast path written as though it were the only path — so every one of them was a silent no-op on
the receivers test262 spends a whole family of cases on.

Two consequences, and the second is the worse one. Reading `length` from an object **can
throw**, from a getter or from a symbol that refuses to be a number, and a method that bailed
before reading it swallowed that. `indexed_length` already propagates; the methods now use it.

`indexed_get` existed and `indexed_set` did not, which is why the reads were already generic
and the writes were not. Both now branch on `elements_of` internally, so a real array keeps
the element path and pays one test per element — which is what generality over a plain object
costs when the fast case has to stay fast.

**`length` is written back even when nothing moved.** `push()` with no arguments and `pop()`
on an empty receiver both assign it, and on a receiver that refuses the write that assignment
is where they throw. Returning early skipped it.

`reduce` on an empty array with no initial value is now a `TypeError` rather than `undefined`:
there is no value to answer with, and inventing one makes the mistake quiet where the
specification is loud. `reduceRight` already did this, which is how the disagreement was
spotted.

## D-215

**The methods that were simply absent.**

Status: Accepted

"TypeError: is not a function" is the largest single reason in the corpus report, and it is
not one problem: it is a list. These are the ones on it that are small.

`String.prototype.codePointAt` is **what `charCodeAt` is not** — the whole character rather
than half of a surrogate pair, which is the difference between counting storage and counting
text. `substr`'s second argument is a *count*, where `substring`'s is an end and `slice`'s is
an end that may be negative; three methods that look alike and disagree at every edge, so each
is tested against the others rather than alone.

`localeCompare` answers **code-unit order**, which the specification permits and this note
exists to stop anyone believing otherwise: a real collation is locale data the engine does not
carry. What the corpus checks is that the answer is consistent and correctly signed.

`isWellFormed` is always `true` and `toWellFormed` is the identity, and that is **a property
of the representation rather than an optimisation**: a string is a Rust `str`, which is UTF-8
and cannot hold a lone surrogate, so there is no ill-formed string for either to find. The
place this becomes interesting is a UTF-16 string type, which is a much larger change.

`Map.groupBy` differs from `Object.groupBy` in exactly one way and it is the reason both
exist: **its keys are values**, so grouping by `1` and by `"1"` collides in an object and not
in a map, and grouping by an object is only possible through this one.

`Error.isError` reads the mark an error was made with rather than asking `instanceof`, which
gets a cross-realm error wrong in one direction and a re-prototyped one wrong in the other.

## D-216

**`split` looks at its separator.**

Status: Accepted

`"a1b".split(/[0-9]/)` answered `["a1b"]`. The separator went through `ToString` whatever it
was, so a regular expression became the literal text `/[0-9]/` — which is never in the
subject, so the method answered the whole string and looked like a working call. That is the
worst shape of wrong: no error, a plausible result, and a program that only notices when the
data changes.

Three things the walk has to get right, and each is a test rather than a comment because each
is a place another engine and this one could quietly differ:

- **The captures go into the result.** `"a1b".split(/([0-9])/)` is three elements, and a group
  that did not participate is `undefined` rather than `""`.
- **A zero-width match where the cursor already is contributes nothing**, and a match starting
  at the end is past the last position the specification looks at. Without both,
  `"ab".split(/(?:)/)` gains a trailing `""`.
- **An empty subject is decided by whether the pattern matches it**, not by the walk — which
  never runs. `"".split(/x/)` is `[""]` and `"".split(/(?:)/)` is `[]`.

`limit` was not read at all. It truncates, and zero is an empty array rather than everything.

**What is still missing, and is the next piece of work**: `RegExp.prototype[Symbol.split]`,
and the same for `match`, `replace` and `search`. The string methods do the work themselves
rather than delegating to the pattern, so a `RegExp` subclass that overrides one is ignored
and a user-supplied `exec` is never called. That is most of what remains in the `RegExp`
areas of the corpus report.

## D-217

**A walk over an array-like is bounded by `ToLength`, and stops when a getter throws.**

Status: Accepted

Making the array methods generic (D-214) made one of them hang. `Array.prototype.reverse` on
`{length: 2 ** 53 + 2}` walked two billion positions and was killed by the case timeout —
which reported it as a crash, and one crash fails the corpus job.

Two things were wrong and only together do they explain it.

**The clamp was an array's, not an object's.** `indexed_length` stops at 2^32-1 because no
array can be longer; a plain object's `length` is whatever it says, and `ToLength` stops at
2^53-1. test262's case puts a throwing getter at index 2^53-2 precisely so that the *first*
step of the reverse reaches it — a walk clamped to four billion never gets there, and reads
`undefined` two billion times instead. `walk_length` is the second question asked separately:
it bounds a walk, where `indexed_length` bounds an allocation and the smaller clamp is the
whole point.

**And a throwing getter did not stop the loop.** `indexed_get` answers the exception signal
like any other value, which is right for a caller that stores it and wrong for a loop that
keeps going. `indexed_get_checked` is the same read with the answer the walkers need.

So the bound on these loops is no longer arithmetic — a length of 2^53 that never throws does
not finish. That is what the specification says to do, and what every engine does; the case
timeout (D-205) is the backstop, and it is the thing that turned this from a held runner into
a named failure.

## D-218

**A string method asks the pattern, and the pattern asks `exec`.**

Status: Accepted

`String.prototype.match` is not defined as "match a regular expression". It is defined as
calling `pattern[Symbol.match](this)`, and `RegExp.prototype[Symbol.match]` is defined as
calling `this.exec(…)`. Two hooks, and neither existed: the string methods did the matching
themselves, so a `RegExp` subclass that overrode either was ignored and an object that is not
a pattern at all could not stand in for one.

That is invisible until somebody overrides something, which is what makes it worth fixing
rather than noting. It is also a large share of what was left in the corpus: `RegExp.prototype`
is forty cases and most of them are the protocol.

`RegExp.prototype[Symbol.match]`, `[Symbol.search]`, `[Symbol.replace]` and `[Symbol.split]`
are new functions rather than aliases — unlike `Symbol.iterator`, which *is*
`Array.prototype.values` and must be the same object — because there is no named method on
`RegExp.prototype` that does any of these.

The string methods ask through `GetMethod` and fall through to the built-in path when there
is no such method, which is how a plain string separator still works: the same rule, not an
exception to it.

**Two details the tests pin because another engine and this one could quietly differ.** An
empty match has to be stepped over by hand, or the next `exec` finds it again for ever. And
`[Symbol.search]` puts `lastIndex` back, so asking twice answers the same — `exec` moves the
cursor by design and `search` must not.

**And a rooting bug this found**: `native_function` hands back an unrooted handle, so the
function has to reach the prototype before anything else allocates. Building its `name` first
freed it under stress, and `typeof` then answered `"object"` because what came back was a
different cell. `define_method` had the same note; the new installer did not.

## D-219

**A symbol is a property key where a descriptor is involved too.**

Status: Accepted

`Object.defineProperty(o, Symbol.iterator, …)` was a `TypeError` — on the one property a
program is most likely to define that way. Both it and `getOwnPropertyDescriptor` turned the
key into text with `to_text`, which refuses a symbol by design, so a symbol-keyed property
could be created by assignment and then neither redefined nor described.

The key goes through `key_of` now, which knows both spellings. The *string* is kept alongside
it, but only for the two questions that are genuinely about names: whether this is `length`,
and whether it is an array index. A symbol is neither, so both are skipped rather than
answered wrongly.

`own_property` and `define_ignoring_writability` grew keyed twins for the same reason
`define_keyed` exists (D-193): the named forms take a `&str`, and routing a symbol through its
description made two symbols the same property.

## D-220

**A date setter converts its arguments, in order, before using any of them.**

Status: Accepted

`d.setDate({valueOf: () => 3})` produced `Invalid Date`. The setters used `to_number`, which
answers `NaN` for an object without asking it anything — so a `valueOf` was never called and
one that threw was swallowed.

Three things the order gets right, and each is a test. The **receiver** is checked before a
single argument is converted, so `Date.prototype.setDate.call({}, o)` throws without reaching
`o.valueOf`. Every argument is converted before any is used, which is observable whenever two
of them have effects. And the receiver's handle is re-read afterwards, because a conversion
runs user code that can collect.

**And the arguments are rooted before the first conversion, not during it.** They live in the
caller's frame slot, which nothing scans (D-208) — so converting the first freed the second
and third, and `d.setHours(a, b, c)` reported that it could not convert an object to a
primitive. That is the third time this exact hazard has appeared; the rule is in D-208 and it
is worth reading before writing any built-in that converts more than one argument.

## D-221

**An iterating method binds `this` to its second argument, and a throw from the callback stops it.**

Status: Accepted

`[11].map(fn, o)` runs `fn` with `this === o`. All seven iterating methods — `map`, `filter`,
`forEach`, `find`/`findIndex`, `findLast`/`findLastIndex`, `every`, `some` — passed the *array*
as the callback's receiver and ignored the `thisArg` argument entirely. A callback that read
`this` got the wrong object, silently, because the call still happened and still returned
something.

They also did not propagate a throw. `call_value` answers the exception signal like any other
value, so a callback that threw had its signal stored as a mapped element (or read as a truthy
verdict) and the loop carried on. A throw now stops the walk and reaches the caller — and the
element reads go through `indexed_get_checked`, so a throwing getter on an array-like does too.

And `Array.prototype.values.call(undefined)` made an iterator over `undefined` that answered
`{done: true}` on the first `next` — a working empty walk where the specification's
`RequireObjectCoercible` demands a `TypeError`. `keys`, `values` and `entries` reject a nullish
receiver before allocating anything.

**Not done here, and it is why some `filter`/`slice` cases still fail**: the species protocol.
`filter` and `map` build their result with the plain array constructor rather than
`this.constructor[Symbol.species]`, so a subclass gets a plain `Array` back and the
`create-species-*` cases — which poison that lookup to observe it happening — see nothing to
throw. That is a larger change than this batch and is left for one of its own.

## D-222

**The species protocol is consulted, even though its result is discarded.**

Status: Accepted

`filter`, `map`, `slice` and `splice` build their result through `ArraySpeciesCreate`, which
reads `originalArray.constructor`, then `constructor[@@species]`, then constructs from whatever
that resolves to. test262 has a family of cases — `create-ctor-poisoned`,
`create-species-poisoned`, `create-species-abrupt`, `create-species-neg-zero` — that make each
of those steps observable and assert it happens *before* the method touches an element (a
poisoned lookup asserts the callback's call count is still zero).

None of that was happening: the four methods went straight to building a plain array.

**crisol cannot subclass `Array`** — `class X extends Array` is refused — so a species that
resolves to a real `Array`, which is every non-throwing realistic case, produces an array
indistinguishable from `ArrayCreate(length)`. So `array_species_create` is called for its
*observable lookups* — the two property reads, either of which may be a throwing getter, and
the constructor call, which may throw or may not be a constructor — and its result is
**discarded**; the method builds the array it returns as before.

That is a real deviation: a non-throwing custom species constructor has its return value
ignored where the specification would use it. It has no observable consequence while `Array`
cannot be subclassed, and it is written down here rather than hidden. When subclassing lands,
this becomes "thread the species result through as the output array", which is a larger change
to how each method stores — the reason it is not done now.

The lookup order is the specification's and is load-bearing: `.constructor` before `@@species`
before the construct, and all of it before the first element read — which is what the
call-count-zero assertions check. `splice(0, -0)` constructs with a single `+0` argument, which
`create-species-neg-zero` checks exactly.

## D-223

**A method that reads a receiver's internal slot throws when the slot is absent.**

Status: Accepted

`Date.prototype.getFullYear.call({})` answered `NaN`; `Boolean.prototype.toString.call(1)`
answered `"true"`. Both should be a `TypeError`. The pattern is `thisTimeValue` /
`thisBooleanValue`: a method that reads `[[DateValue]]` or `[[BooleanData]]` throws before
reading when the receiver does not have that slot — and test262 has a `this-value-non-*` case
for nearly every one.

The distinction the check preserves is the point: `NaN` is a *real* Date holding an invalid
time (`new Date(0/0).getTime()` is `NaN`, not a throw), and `false` is a real Boolean. Only the
absence of the slot — the hidden `__time` property, or a wrapper whose stored primitive reads
back as a boolean — is a type error. Every Date getter, `getTime`/`valueOf`, `toISOString`
(a `TypeError` for a non-date, still a `RangeError` for an invalid one) and the four `toString`
printers now go through `require_time`; `Boolean.prototype.toString`/`valueOf` through
`require_boolean`.

**And a correction to D-222**: `ArraySpeciesCreate` with a non-object, non-nullish constructor
— `a.constructor = 1` — must throw, because `1` is neither replaced by a species (it has none)
nor the default. The first cut defaulted `C` to `undefined` and used `Array`; `C` now starts as
the constructor itself and falls through to the `IsConstructor` check, which is what
`create-ctor-non-object` requires.

## D-224

**A Map or Set method throws on a receiver that is not one — including the other one.**

Status: Accepted

`Map.prototype.has.call(1)` answered `false`; `Map.prototype.get.call(new Set())` answered
`undefined`. Both are a `TypeError`: `thisMapData`/`thisSetData` check for the internal slot
before doing anything, and test262 has a `this-not-object-throw` and a
`does-not-have-mapdata-internal-slot` (called on a Set) for each method.

Map and Set share one backing store (`__entries`), so "is a collection" was not enough to tell
them apart — a Map method on a Set has to throw. Each is now branded on construction with a
distinct hidden marker (`__mapData` / `__setData`), and the methods check it: `require_map` for
`get`/`set`/`has`/`delete`/`forEach`, `require_set` for `add`/`has`/`delete`/`forEach`.

`clear` is the exception: it is **one function on both prototypes** and cannot tell which it was
reached through, so it requires only "a collection". That still rejects every non-collection
receiver — the case a program actually hits — and misses only `Map.prototype.clear.call(aSet)`,
which is harmless (both empty the same store) and which no reachable corpus case checks.

The brands are two names rather than one kind number so the test is a plain `own_flag` presence
check with no float comparison. `Map`/`Set` `keys`/`values`/`entries` are still absent — those
are the iterator protocol, a separate piece of work.

## D-225

**A string method coerces its receiver, and the search methods honour their position.**

Status: Accepted

`String.prototype.codePointAt.call(undefined)` answered a value and
`String.prototype.includes.call(Symbol())` answered `false`. Both are a `TypeError`:
`ToString(RequireObjectCoercible(this))` rejects `null`/`undefined` at the first step and a
symbol at the second. `this_text` answered `"undefined"` for the first and empty for the
second — a working call where there should be a throw. `coercible_text` returns the throw, and
the failing methods (`codePointAt`, `indexOf`, `lastIndexOf`, `includes`, `startsWith`,
`endsWith`) go through it; a number receiver still coerces, so `"".indexOf.call(1234, "3")`
keeps working.

`includes`, `startsWith` and `endsWith` also ignored their **position** argument entirely.
`"the future".endsWith("future", 10)` was `false`. The position is coerced like any index — a
symbol there throws — and the match is measured in code units: `endsWith` against the slice
ending at its argument, the other two starting at theirs. The comparison moved from byte-based
`str::contains`/`starts_with`/`ends_with` to a code-unit `units_match_at`, so a position that
splits a surrogate pair is counted the way `length` and `charAt` count (D-115).

Not done: the `IsRegExp` guard that makes `"x".includes(/re/)` a `TypeError` before coercing,
and the full `this_text`→`coercible_text` conversion for the ~20 other string methods that
should also `RequireObjectCoercible`. Both are mechanical extensions of this and left for a
sweep of their own rather than mixed in blind.

## D-226

**The rest of the string methods `RequireObjectCoercible`, completing D-225's sweep.**

Status: Accepted

D-225 fixed the six search methods and left the note that ~20 others still answered `"undefined"`
or empty for a nullish or symbol receiver. This is that sweep: every remaining
`String.prototype` method that read its receiver through `this_text` now reads it through
`coercible_text`, so `charAt`, `at`, `slice`, `substring`, `substr`, the two `toLocale*Case`
and case methods, `trim`/`trimStart`/`trimEnd`, `repeat`, `concat` and `split` all throw a
`TypeError` on `null`/`undefined`/symbol and coerce everything else.

**`toString` and `valueOf` are deliberately not converted.** They use `thisStringValue`, which
is stricter than `RequireObjectCoercible`: a *number* receiver is a `TypeError` there, not
coerced to `"5"`. `coercible_text` would coerce it, so those two keep their own reading.
`toWellFormed`/`isWellFormed` already reject nullish through `reject_nullish` and are left as
they are.

Mechanical, one pattern applied 19 times, which is why it is one commit rather than nineteen.

## D-227

**A `Number.prototype` method needs a number receiver, `thisNumberValue`-strict.**

Status: Accepted

`Number.prototype.valueOf.call("5")` answered `5`. It should be a `TypeError`:
`thisNumberValue` accepts only a number or a Number wrapper, where `this_number` coerced
anything through `ToNumber`. The same shape as Boolean (D-223) and the distinction that a
string which *happens* to coerce is still not a Number.

`require_number` replaces `this_number` — a number primitive answers itself, a wrapper answers
the primitive it stores (detected by `as_number` on the shared slot returning `Some`, which a
string or boolean wrapper does not), everything else throws. `toString`, `toLocaleString`,
`valueOf` and `toFixed` route through it; `this_number` had no other caller and is gone.

## D-228

**`every`, `some` and the `find` family `ToObject` their receiver.**

Status: Accepted

`Array.prototype.every.call(2.5, cb)` ran `cb` with the primitive `2.5` as its array argument,
so `obj instanceof Number` was false and a whole family of test262's `this-value` cases failed.
The specification's first step is `O = ToObject(this)`: a primitive is boxed, a nullish receiver
throws. `object_receiver` does that — `to_object` returns a real array unchanged, so the fast
path is untouched — and the three helpers read length and elements from the box and pass it as
the callback's third argument.

The box is rooted for the length read and the whole callback loop, since a boxed primitive is a
fresh object held by nothing else.

**Only `every`/`some`/`find`/`findIndex`/`findLast`/`findLastIndex` this batch** — the ones whose
structure is a plain scan. `map`, `filter`, `forEach`, `reduce` and `reduceRight` want the same
`ToObject` and are the follow-up; they were left out because their result-array and seed logic
makes the change bigger, and one localizable batch at a time is worth more than one broad one
that is hard to bisect when it fails.

## D-229

**The result-building array methods `ToObject` their receiver too, completing D-228.**

Status: Accepted

`map`, `filter`, `forEach`, `reduce` and `reduceRight` now box a primitive receiver through
`object_receiver`, the same as `every`/`some`/`find` in D-228. Held back there because each has
extra structure — `map`/`filter` a result array and a species probe, `reduce` a seed — but the
change is uniform: box once, root the box across the loop, and read length, elements and the
callback's array argument from it while the result array (for `map`/`filter`) stays separate.
The species probe reads the boxed receiver, matching `ToObject` then `ArraySpeciesCreate`.

With this, every callback-taking `Array.prototype` method treats its receiver the way the
specification's first step does, and a nullish one throws before the callback rather than after.

## D-230

**`indexOf`/`lastIndexOf` skip absent indices, compare strictly, and read `fromIndex`.**

Status: Accepted

`Array.prototype.lastIndexOf.call({1: null, length: 2}, undefined)` answered `0` — it read the
absent index `0` as `undefined` and matched. The specification does `HasProperty` at each index
and skips a hole; `indexed_has` (dense arrays by range, everything else through the `in`
operator, which walks the chain like `HasProperty`) is that check.

Two more corrections in the same methods:

- **Strict equality, not `SameValue`.** They compared with `same_value`, which finds `NaN` and
  separates `-0` from `0` — backwards for `indexOf`, whose rule is `===`. And `same_value` as
  written compared *bits*, so `["a", "b"].indexOf("b")` was `-1` for as long as the method
  existed, because two string cells holding `"b"` are different addresses. `strict_equal_bool`
  goes through `crisol_strict_equal`, which compares strings by value.
- **`fromIndex`.** It was ignored. `indexOf` starts there (negative counts from the end),
  `lastIndexOf` defaults it to the last index and walks down. It is coerced after the
  `len == 0` early return, which is the specification's step order and observable through a
  throwing `valueOf`.

`same_value` keeps its other callers (`defineProperty`'s value check, `includes` via
`SameValueZero`), so the rule that is right *there* is untouched.

## D-231

**`includes` is `indexOf`'s SameValueZero twin, and carried the same bugs.**

Status: Accepted

`["a", "b"].includes("b")` was false — the same `same_value`-on-bits bug as D-230, here in
`array_includes`. It also separated `-0` from `0` (SameValueZero treats them equal) and ignored
`fromIndex`.

Rewritten to match D-230's shape: `strict_equal_bool` for the comparison, plus an explicit
`NaN`-matches-`NaN` clause — which is exactly SameValueZero, the rule `includes` takes and
`indexOf` does not. `fromIndex` is read after the `len == 0` early return. The one difference
from `indexOf` is deliberate: `includes` does **not** skip a hole, it reads it as `undefined`,
so there is no `HasProperty` check — only the throwing-getter-propagating read.

## D-232

**Map and Set iterate, over a snapshot, by reusing the array iterator.**

Status: Accepted

`map.keys()`, `.values()`, `.entries()` and the Set equivalents were missing — `for (x of map)`,
`[...set]` and `Array.from(m.keys())` all failed with "is not a function", and it was the
blocker behind several Map/Set cases (including `Map.groupBy`'s tests, which use
`Array.from(map.keys())`).

**Built on the array iterator, not a new one.** Each method collects the current contents into
an array and returns an ordinary array iterator over it. That reuse is the whole point: no new
iterator prototype, no new dispatch entry in the negative-index space — the riskiest thing to
add blind — just three more entries in `MAP_NATIVES`/`SET_NATIVES`, whose offsets are
`.len()`-chained and self-adjust.

**A snapshot, not a live view.** The specification iterates lazily and observes a deletion made
mid-loop; this materialises once. Every ordinary use sees the same result, and only a program
that mutates the collection *while* iterating it can tell — the one corpus case that does
(`delete/does-not-break-iterators`) stays failing, recorded rather than hidden. Closing it needs
the live iterator object that D-194 also wants for arrays.

`Map.prototype[Symbol.iterator]` aliases `entries`, `Set.prototype[Symbol.iterator]` aliases
`values` — the same-object aliasing the array already used. And `%IteratorPrototype%` gained
`[Symbol.iterator]` returning `this` (`iterator_self`), so an iterator is its own iterable and
`Array.from`/spread drain it directly, not only the collection behind it.

## D-233

**`Object.prototype.toString` consults `Symbol.toStringTag`.**

Status: Accepted

It answered `"[object Object]"` for `Math`, `JSON` and `Reflect`, and ignored a program's own
`Symbol.toStringTag` — the code even said so, with a note that symbols could not be keys yet.
D-149 closed that; the note was stale.

`object_to_text` now computes the builtin tag (from the internal slot the receiver carries) as
the *fallback*, then reads `this[Symbol.toStringTag]` and uses it when it is a string — the
specification's order. A non-string tag is ignored; a getter that throws propagates. `Math`,
`JSON` and `Reflect` are given the tag (`"Math"` etc.), which is what
`Object.prototype.toString.call(Math)` reads.

`undefined` and `null` still answer before any lookup — they have no object to read the tag
from. The builtin `RegExp` and `Arguments` tags are still not distinguished (they need a brand
this does not carry), so `Object.prototype.toString.call(/x/)` remains `"[object Object]"` —
recorded rather than pretended.

## D-234

**`RegExp.escape` — a string that matches itself as a pattern.**

Status: Accepted

The ES2025 static was missing. It requires a string (a number is a `TypeError`, not coerced),
and produces a pattern that matches the input literally: the pattern syntax characters take a
backslash, control characters and white space and a set of punctuators become `\xHH`/`\uHHHH`,
and — the one non-obvious rule — a leading letter or digit is hex-escaped so the result can
never begin a quantifier or fuse with what precedes it.

New static method, zero blast radius: a wrong escape only fails `RegExp.escape`'s own tests, it
cannot regress anything else — which is why it was a good one to add without a local compile.

## D-235

**`String.prototype[Symbol.iterator]` — a code-point iterator as a callable method.**

Status: Accepted

`[...s]` and `for (const c of s)` already walked a string by code point through
`crisol_iterate`'s fast path, but `s[Symbol.iterator]` was `undefined` — so a program calling
the method directly, or passing it to `Array.from`, got nothing.

`string_iterator` snapshots the code points into an array and returns an ordinary array
iterator (D-232's approach), wired onto `String.prototype` under the symbol. By code point, not
code unit, so an astral character is one step. With `%IteratorPrototype%[Symbol.iterator]`
(D-232) it is itself iterable, so `Array.from(s[Symbol.iterator]())` works.

## D-236

**A length descriptor value is coerced through `ToNumber`, running `valueOf`/`toString`.**

Status: Accepted

`Object.defineProperty(arr, "length", {value: {toString: () => "2"}})` was a `RangeError`. The
length path used `to_number`, which answers `NaN` for an object without calling `valueOf` or
`toString` — so a length given as a coercible object read as `NaN` and failed the integer
check. `coerce_number` runs `ToPrimitive` (both methods, in order) and propagates a throw from
them, which is what the specification's `ToUint32(ToNumber(value))` requires.

## D-237

**`hasOwnProperty` recognises the properties that have no shape slot.**

Status: Accepted

`[].hasOwnProperty("0")` — after the index was defined — answered `false`, and so did
`hasOwnProperty("length")` on any array. The element check used `as_index`, which reads a
*number* value, but `hasOwnProperty` is called with the *string* `"0"`; the string never
parsed, the element branch was skipped, and a shape lookup that cannot see an element answered
false.

This was the single highest-impact bug in the corpus: test262's `verifyProperty` opens with
`assert(__hasOwnProperty(obj, name), name + " should be an own property")`, and `name` is a
string — so **every** `verifyProperty`-based test on an array element, `length`, or a string
character failed identically, ~127 of them in the sampled set alone.

`has_own_key` now checks the shape slot *and* `derived_own_property` (which knows elements,
`length` and string characters), and handles a symbol key by identity. `Object.prototype.
hasOwnProperty` and `Object.hasOwn` both route through it.

**Still open**: an accessor defined on an array or arguments *index that already holds an
element* is shadowed by the element on read (`arg[0]` answers the element, not the getter),
because the element and the accessor slot coexist and reads check the element first. Closing it
needs the element removed when an index becomes an accessor — element/slot unification, larger
than this and left for its own change.

## D-238

**The local acceptance loop needs `cargo build -p crisol-abi` before `cargo test`.**

Status: Accepted

A runtime change in `crisol-abi` does not reach the acceptance suite through `cargo test` alone.
The suite compiles each JS program to a native binary and links it against
`target/debug/libcrisol_abi.a` — the **staticlib**, which only `cargo build -p crisol-abi`
emits. `cargo test` rebuilds the *rlib* the harness itself uses, not the staticlib the programs
link, so a fix appears to have no effect until the archive is rebuilt. Always
`cargo build -p crisol-abi && cargo test -p crisol --test build`. (The CI has this as a
separate step for the same reason; the local loop has to do it by hand.)

## D-239

**`delete` resolves an index spelled as text, not only a numeric key.**

Status: Accepted

`delete o[key]` took the element branch only when `key` was a *number* (`as_index`, which reads
`Value::as_number`). Called with the string `"0"` — which is how the harness's `isConfigurable`
deletes, and how any `delete o["0"]` reaches the runtime — the branch was skipped, the fallback
shape lookup found no slot (an element has none), and the delete answered `true` **without
removing anything**. Paired with the D-237 `hasOwnProperty` fix this was newly observable:
`isConfigurable` deletes, then asks `!hasOwnProperty`, and the element it failed to remove was
still there, so a configurable element read back as non-configurable and `verifyProperty`
failed. The element branch now also resolves a `String` key through `canonical_index` — the same
canonicalisation the set/load paths already use (`o["01"]` is a property named `"01"`, not
element one). `Reflect.deleteProperty` routes through the same `crisol_delete`, so it is covered.

Known limit: this makes the *last* element genuinely gone (the branch truncates, and for an
array `length == element_count`), which is the common `verifyProperty` shape — a single-element
array's index `"0"`. A non-last element can only be set to `undefined`, and D-64's hole/undefined
conflation still reports it present, so `delete a["1"]` on `[1,2,3]` cannot yet make index one
absent. Real holes are the fix and are out of scope here.

## D-240

**`ArrayBuffer` and the typed arrays, built on a raw byte store.**

Status: Accepted

The corpus histogram put the typed-array family (`TypedArray.prototype`, the constructors,
`DataView`, `ArrayBuffer`, `Atomics`) at the top of the *actionable* backlog — roughly a tenth
of a broad built-ins sample, second only to `Temporal`, which is a far larger standalone feature.
So this lands the family, less `DataView`/`Atomics`/the BigInt-backed kinds, which follow.

Shape. An `ArrayBuffer` is an ordinary object carrying a brand and a **raw byte store** on its
heap cell — a new `Option<Box<[u8]>>` beside `text`, holding no references and traced like it
(nothing), fixed-length like it. A `Vec<Value>` of small numbers would cost eight times the
memory and read each byte through the number-boxing path; the requirement that crisol be tight on
memory made the raw store the only defensible choice. A typed array is an object with a brand and
four hidden properties — buffer, byte offset, element count, element kind — whose integer indices
read and write the buffer through a per-kind little-endian codec (`ElementKind`), the native order
of every target crisol builds for. Both follow the `Map`/`Set` pattern (a brand plus a backing
store), so the value representation did not change.

Integration points, each chosen to stay off the hot path:

- **Indexing** hooks `crisol_property_load`/`_store` in the one branch a digit-leading key takes,
  and only there does it test the brand — a named load (`length`, a method) and every ordinary
  object pay nothing. `crisol_computed_load`/`_store` funnel here because a typed array has no
  `elements` vector for their fast paths to hit.
- **`length`/`byteLength`/`byteOffset`/`buffer`/`Symbol.toStringTag`** are accessor getters on
  `%TypedArray%.prototype`, found by the ordinary chain walk.
- **The generic methods** (`forEach`, `reduce`, `indexOf`, `join`, `reverse`, `fill`, the
  iterators, …) are the *same* `Array.prototype` functions, aliased on: each works through
  `length` and the indices, which a typed array answers from its buffer. The ones that must build
  a typed array rather than an `Array` (`map`, `filter`, `slice`, `subarray`, `set`) are its own.
- **The constructors** join `GLOBAL_NATIVES`, so `is_constructor` and the global binding come for
  free; their prototypes are re-pointed at the shared per-kind objects in `build_globals`, exactly
  as `Array`'s and `Map`'s are. The prototype methods and getters are a new `TYPED_NATIVES` table
  appended **last** in the `crisol_closure_code` dispatch chain, where nothing before it moves.

Two rooting hazards, both GC-stress-only and both found by the macOS/Linux stress run: an argument
array reaches a constructor through `argv`, which the collector does not scan (D-208), so it is
rooted before the fresh buffer is allocated or the copy reads it back as zeroes; and the accessor
pair is built through `self.heap` rather than the free `array_of_values`, whose `with_runtime`
would re-enter the thread-local that `Runtime::new` is still initialising.

Known gaps, deferred: `DataView`, `Atomics`, `BigInt64Array`/`BigUint64Array` (no BigInt), a
resizable `ArrayBuffer`, buffer detachment, `%TypedArray%` reachable as a distinct intrinsic, and
`@@species` on the copying methods. `ArrayBuffer.isView` answers for typed arrays only until
`DataView` exists.

## D-241

**`DataView`, on the same byte store.**

Status: Accepted

The other view over an `ArrayBuffer`, and the next `ReferenceError: … is not defined` after
`Temporal` in a broad sample. It reuses everything D-240 built: the raw byte store, and the
`ElementKind` codec — extended with `read_ordered`/`to_bytes_ordered`, which reverse the bytes for
a big-endian call. That is the one thing a `DataView` needs that a typed array does not: its byte
order is an argument, defaulting to big-endian, where a typed array is always the platform's
native little-endian.

A `DataView` is branded and carries its buffer, byte offset and byte length as hidden properties,
exactly as a typed array does. `buffer`/`byteLength`/`byteOffset` are accessor getters; the
sixteen `getInt8`…`setFloat64` are two shared bodies (`data_view_get`/`data_view_set`) behind
sixteen one-line wrappers a small macro stamps out — the value is coerced before the range is
checked, since its `valueOf` is observable. The constructor joins `GLOBAL_NATIVES`, the prototype
members extend `TYPED_NATIVES` (still last in the dispatch chain, so the typed-array indices before
them do not move), and `ArrayBuffer.isView` now answers for a `DataView` too.

Deferred, as for the typed arrays: detachment, `@@species`, and resizable buffers.

## D-242

**Destructuring, in declarations and `for`-loop bindings.**

Status: Accepted

The largest `refused` cluster after BigInt, and — unlike a missing built-in subsystem — one that
is used *pervasively* through the corpus, so accepting the syntax lets far more than the directly-
counted cases run. `bind_pattern` is a recursive lowering that, given a source value and a
`BindingPattern`, declares (or, for a hoisted `var`, writes) each name:

- **Identifier** — `declare`+`bind`, as a plain `let` does.
- **`x = default`** — the default is taken only when the value is `undefined`, and its expression
  runs only then (it may have effects), through the branch-and-join a conditional uses.
- **Object pattern** — each property read by name, or through the computed path for `{[k]: x}` and
  `{0: x}`; nesting via recursion. Reading a property of a nullish source throws, which is how
  `let {a} = null` is a `TypeError`.
- **Array pattern** — through `Op::Iterate`, the same list `for-of` walks, then indexed. So it
  covers arrays and strings and matches this engine's `for-of`, holes advance without binding, and
  out-of-range reads are `undefined` (so a default fills them).

Wired into `variable_declaration` (the identifier fast path stays, since only it can be written
with no initialiser — `var x;`) and into the `for (const [a] of xs)` / `for (const {x} in o)` loop
binding.

Deferred, each with a note rather than a wrong answer: **rest** (`...r`, in both object and array
patterns — it gathers into a fresh object/array this has no runtime copy for), destructuring
**parameters** and **catch** bindings, and **assignment**-target destructuring (`[a] = x` with no
`let`). Array patterns use `Op::Iterate`'s eager materialisation rather than the specification's
step-by-step protocol, so a `.return()` on early completion is not observed — the same limit the
`for-of` lowering already has. Proper `var` hoisting of pattern names is not done; `slot` declares
on miss, so a decl-before-use `var {a} = …` still binds.

## D-243

**`class extends` and `super`.**

Status: Accepted

One new IR op, `SetPrototype { object, prototype }` (through `crisol-ir`, `crisol-codegen`, and a
`crisol_set_prototype` ABI fn over the existing `set_prototype_of`), plus frontend lowering:

- **The chain.** `class B extends A` evaluates the parent once, then links `B.prototype`'s
  `[[Prototype]]` to `A.prototype` (so an instance inherits the parent's methods and `instanceof A`
  holds) and `B`'s to `A` (so a static call reaches the parent's statics). That is all
  `SetPrototype` is for.
- **`super`.** The parent constructor and its prototype are exposed to the class body as the
  grammar-illegal locals ` super` and ` superproto`, which a method or constructor **captures**
  exactly when it writes `super` — the same closure machinery every other capture uses, so nothing
  new was needed for scoping. `super(...)` calls ` super` with the current `this`; `super.m(...)`
  loads `m` off ` superproto` but calls it with the current `this`; `super.x` reads ` superproto`.
- **The derived implicit constructor.** A derived class with no constructor gets
  `constructor(...) { super(...); }` — built by hand like the base implicit one, but recording
  `this_slot` (the base one does not, which cost an hour: the receiver was never bound, so `this`
  read `undefined` and `super()` initialised nothing) and capturing ` super`.

Simplifications, each a deliberate deviation not a silent gap: `this` is allocated up front from
`new.target.prototype` (crisol's existing model), so `super()` **initialises** rather than
allocates and the this-before-`super` TDZ is not enforced; the implicit derived constructor
forwards **no** arguments (no rest/spread yet), so `new B()` runs the parent but `new B(x)` does
not pass `x`; and `extends` of a native (`Array`, `Error`) does not adopt the exotic behaviour,
since `super()` runs the native as a plain call. Class fields and static members remain unsupported
(noted), and the corpus honesty test now names a field rather than `extends`.

## D-244

**`$262.detachArrayBuffer` and buffer detachment.**

Status: Accepted

test262's detachment tests reach for `$262.detachArrayBuffer(ab)` — the biggest single use of the
`$262` host object, and the "$262 is not defined" line in the corpus. A real engine has the *runner*
inject `$262`; crisol's runner does not, so it is registered as an engine namespace instead
(`NAMESPACE_NATIVES` + `NAMESPACES_ONLY`) — harmless, since no real program names `$262`, and it
unblocks the tests. Only `detachArrayBuffer` is provided; the other `$262` members are not.

Detaching **shrinks the byte store to zero** (`attach_bytes(handle, 0)`) and sets a `__detached`
flag. Most of the observable consequences then fall out of the shrunk store for free: `byteLength`
reads `0`, and every typed-array element read misses (`read_bytes` on a zero-length store) and comes
back `undefined`. The one thing that does not fall out is the view's `length`, which is stored at
construction — so the `length`/`byteLength` getters consult the flag and report `0` when detached.

Deferred: the exact `TypeError`-on-detached that many operations owe (a `DataView` read on a
detached buffer answers `RangeError` from the short store rather than `TypeError`), and the rest of
the `$262` surface (`createRealm`, `evalScript`, `agent`, `global`, `gc`, `IsHTMLDDA`).

## D-245

**The RegExp `v` flag (unicodeSets).**

Status: Accepted

`regress` — the JavaScript-regex crate crisol already builds on — supports unicodeSets in full
(`Flags.unicode_sets`, set operations in character classes, properties of strings). So `v` is not
an engine feature to write but a flag to wire: crisol's `Flags` gains a `unicode_sets` field, `parse`
accepts `v` and rejects `u`+`v` together (the `SyntaxError` the specification names — `v` is a
different dialect of the same mode, not an addition), `flags` reports it in the `dgimsuvy` order, and
`JsRegExp::new` passes it through to `regress`. The instance also gains `unicodeSets` (and the
previously-absent `hasIndices`) as a data property. That clears the "invalid regular expression
flags" cases that were only failing because the flag was refused, and set operations like
`/[[a-z]&&[aeiou]]/v` now match through `regress`.

## D-246

**Generators — the design, and why it is a focused effort rather than one commit.**

Status: Designed, not yet implemented

A generator cannot be a suspended native stack (crisol is AOT — there is no interpreter to
suspend, and locals are Cranelift `Variable`s that vanish on return). But it does **not** need a
codegen change either. The workable shape is a frontend state-machine transform over the existing
ops plus a runtime generator object:

- **`function* g(...)` splits into two functions.** The outer one, called as `g(...)`, allocates a
  generator object (prototype `%GeneratorPrototype%`), stores the parameters and `__state = 0` on
  it, and returns it without running the body. The inner *body* function runs the state machine
  with the generator object as its `this`.
- **The body's locals and resume-state live on that object**, as hidden properties, so they persist
  across suspension. Reading/writing a generator local lowers to a property load/store on `this`
  rather than an `Op::Load`/`Store` — the one invasive frontend change, a "generator mode" in the
  variable path.
- **Entry dispatches on `this.__state`**: a chain of `Compare`+`Branch` (no new terminator) that
  jumps to the block right after the `yield` that suspended.
- **`yield e`** → `this.__yielded = e; this.__state = N; return YIELD_SIGNAL`; the resume block
  reads the sent value from `this.__sent`. **`return e`** → `this.__return = e; return DONE_SIGNAL`.
- **Restriction:** no SSA temporary may be live across a `yield`, so statement-position and
  `x = yield e` are supported and `a + (yield b)` is refused (noted, not miscompiled) until a
  live-value spill lands.

Two prerequisites generators share with any iterable, and the reason this is multi-piece rather
than one commit: **the iterator protocol** (`for-of` today only walks arrays/strings via
`crisol_iterate`; it must learn to drive `Symbol.iterator`/`next()`), and a **lazy `for-of`**
(today it eagerly materialises through `Op::Iterate`, which would run a generator to completion up
front — wrong for an infinite one and for yield timing). Plus the runtime `%GeneratorPrototype%`
(`next`/`return`/`throw`/`Symbol.iterator`). Each is correct or it is silently wrong about laziness,
so it is landed as a deliberate sequence, not rushed.

## D-247

**Generators, implemented — the D-246 design, and the scope that made it landable.**

Status: Accepted

The design in D-246 became feasible on one discovery: `crisol_iterate` **already drains the
iterator protocol** (`iterate_by_protocol`) for anything with a `Symbol.iterator`. So a finite
generator, once it *is* a proper iterable, works in `for-of`/spread/`Array.from` with **no change to
iteration** — the feared for-of rewrite was unnecessary. `next()` steps it lazily; only an infinite
generator in `for-of` stays eager (a noted limit).

What shipped: one IR op `MakeGenerator{body, this}` (ir/codegen + `crisol_make_generator`); the
runtime `%GeneratorPrototype%` and generator object (state/done/sent/yielded/return/this/body as
hidden properties); and the frontend transform — `function*` splits into an **outer** function
(builds the generator, stores the parameters, returns it) and a **body** function whose `this` is
the generator object. The body's locals and parameters live on that object (`declare` marks them,
`read`/`write` redirect to `this."$g_<name>"`, captures excluded since they re-load from the
closure), so a loop counter and a parameter survive a `yield` — the case that makes generators
useful. `yield` stores the value and the next state and returns a signal; the entry dispatches on
the stored state to the block after the suspending `yield`; `return e` finishes with `e`.

Restriction kept from the design: `yield` is handled in statement and simple-assignment position
(where nothing is live across the suspension) and refused in a complex expression position, since
spilling a live SSA temporary across a `yield` is not done. Also deferred: `yield*` delegation, and
`return`/`throw` running the generator's `finally`/`catch` (they finish abruptly). One rooting bug
found under GC stress and fixed the D-208 way — `crisol_make_generator` roots `body`/`this` before
allocating, since the caller holds the body closure only in an SSA value the stack map does not yet
carry, so allocating first collected it and the generator carried an uncallable object.

## D-248

**BigInt — a fifth reference tag, bought by narrowing the payload one bit, with the magnitude in the heap cell's byte store.**

Status: Accepted

BigInt is unbounded, so it cannot be a machine word — it has to be a heap reference like a string
or an object, and a `Value` distinguishes those by a tag. The tag was two bits (object, string,
symbol, singleton), all four values used, and there was no spare bit above the 48-bit payload: the
tagged space below the reserved `e` bit is exactly fifty bits. So the tag became **three bits** and
the payload **47**. Nothing else could give: the exponent and quiet bits are IEEE's, and the `e`
bit is what keeps the canonical NaN on the number side (D-53).

The 47th bit came from the *slot*, not the generation. `GcRef` packed 32 bits of slot and 16 of
generation; it now packs 31 and 16. Two billion live slots is still more than any reachable heap —
the code's own comment already called four billion "more than the address space allows" — while
halving the generation would have halved stale-handle detection, the worse trade. The narrowing is
one chokepoint (`crisol-value`'s masks and `crisol-gc`'s `SLOT_BITS`); codegen never spelled the
tag layout, so it did not move, and the singletons and numbers are bit-identical.

The magnitude lives in the **existing** `bytes` byte store the ArrayBuffer work added, as
`num-bigint`'s two's-complement little-endian digits, distinguished from an ArrayBuffer by the
value's tag. The rejected alternative was a `Box<BigInt>` field on every heap cell: it would spend
eight bytes on every string, array and object to save a small allocation on the rare BigInt
operation — the wrong trade for a niche type when struct size is paid by every cell. `with_bytes`
hands the digits to `num-bigint` without a copy, so a decode is one allocation, not two.

Operators dispatch in the runtime: each arithmetic helper returns early to a BigInt path when either
operand is one (both must be, or it is a `TypeError` — these never coerce across the boundary as `+`
does with a string), and comparison and equality compare by mathematical value. `handle_of` excludes
BigInt so the hundred-plus "is this an object?" tests written as `handle_of(x).is_some()` keep
answering no, while the collector still traces it through `as_address`. The frontend types an
arithmetic result `Number` only when both operands are proven Numbers — otherwise it might be a
BigInt, a reference the collector must root, and typing it `Number` unconditionally (as it once did)
freed it under GC stress. The same operators now propagate exceptions when their result is `unknown`,
since a BigInt operator can throw where number arithmetic never does.

Shipped across four commits: the value re-encoding + every operator; the `BigInt()` function (a
Number converts here via `NumberToBigInt`, the one place it may) and `BigInt.asIntN`/`asUintN`;
`BigInt.prototype.toString`(radix)/`valueOf`/`toLocaleString`; and `BigInt64Array`/`BigUint64Array`
— two new `ElementKind`s (the fixed typed-array arrays grew 9→11, the two BigInt kinds last so the
Number tags held), whose integer-indexed get/set take the BigInt path (`ToBigInt`, where a Number is
a `TypeError` — *not* `NumberToBigInt`, which is the asymmetry that makes `bigIntArray[0] = 1` throw).
The stored bytes are `value mod 2**64`, identical for signed and unsigned; only the read distinguishes
them. Still deferred: `DataView.prototype.getBigInt64`/`setBigInt64` (a separate method surface), and
`~` on a BigInt (out of reach until `~` is supported for Numbers, which it is not).

## D-249

**async/await, as a generator driven by the promise queue.**

Status: Accepted

An async function is a generator whose suspension points are `await` rather than `yield` (D-246),
and the two are lowered through the same machinery: the frontend routes an async function to
`lower_generator` with `is_async` set, lowers each `await e` as `yield e`, and the outer function
calls `crisol_async_start(generator)` — a new one-in/one-out `UnaryOp::AsyncStart` — instead of
returning the generator. That reuses the whole state-machine transform for nothing but the driver
on top, which is the standard "spawn" of async over generators.

The driver (`crisol_async_start` + `async_drive`) creates the promise the function settles, steps
the generator to its first `await`, wraps the awaited value with `Promise.resolve`, and attaches a
resume callback through the existing `promise_then`. The callback is a native carrying the generator
and the result promise as hidden properties — the same pattern `new_settling_function` uses for a
promise's own `resolve`/`reject`. On fulfilment it resumes the generator with the value; on the
generator returning it resolves the promise; on the body throwing (`generator_resume` answers the
exception signal) it rejects. No new microtask machinery: `await` rides the promise queue that
already exists, so ordering ("a" before the await runs synchronously, the caller's code next, the
continuation in the drain) falls out for free.

Scope kept deliberately at the generator transform's: `await` is taken in statement, simple-
assignment, initialiser and `return` position — where nothing is live across the suspension — and
refused in a complex one (`f(await x)`, `await a + await b`), the same restriction `yield` carries.
Deferred: **a rejected `await` rejects the result promise rather than resuming the body's
`try`/`catch`** (that needs resume-with-throw at the suspension point, the same gap a generator's
`throw` has); a bare `return aPromise` is fulfilled with the promise rather than adopting it
(`return await p` resolves first and is the common form); async generators (`async function*`, which
need `Symbol.asyncIterator`); and `for await`. A hoisted async declaration cannot capture a `let`
declared below it — a general hoisting-order property (its body lowers before the `let`), not an
async one; a `var` or a function expression captures normally.

## D-250

**Spread into calls and object literals, over the array-spread machinery.**

Status: Accepted

`[...xs]` already lowered through `Op::ArrayExtend`, which drains an iterable into an array under
construction. The two remaining spreads reuse that shape:

- **`f(...xs)`** — a spread argument makes the count dynamic, so the arguments are gathered into a
  fresh array (each `...` drained through `ArrayExtend`, each plain argument appended) and the call
  goes through a new `Op::CallSpread` → `crisol_apply(callee, this, array)`. That is
  `Function.prototype.apply`'s core — extract the array's elements, `call_value` — without the
  reroutable `apply` lookup, so a program cannot intercept an internal call. A call with no spread
  stays a fixed-operand `Op::Call` and costs exactly what it did before; only a spread call pays for
  the array.
- **`{ ...src }`** — a new `Op::ObjectExtend` → `crisol_object_spread(object, source)` copies src's
  own enumerable properties onto the literal, the `Object.assign` copy loop over `enumerable_keys`.
  Because the target is a fresh literal it *defines* rather than assigns — no read-only or setter
  concerns — and a nullish source is a no-op, not an error. A getter on the source that throws stops
  the copy and propagates.

Both `CallSpread` and `ObjectExtend` `can_collect` and are exception-propagated at the site, since a
drained iterator, a getter, or the call itself can throw. Deferred: **`new C(...xs)`** (construct
spread needs the apply-construct path) and destructuring rest (`[...a]`/`{...r}` on the binding
side, which gathers rather than spreads).

## D-251

**Optional chaining, and the nullish-test bug it uncovered.**

Status: Accepted

`a?.b`, `a?.[k]` and `f?.()` lower entirely in the frontend: a `ChainExpression` becomes a result
slot, a shared short-circuit block and an end block, and each link recurses through `chain_expr` so a
nested `?.` reaches the *same* short block. At each `?.`, a branch on the base's nullishness either
jumps to short (the whole chain becomes `undefined`) or continues; a non-optional link is an ordinary
access or call. That the short-circuit skips the rest of the chain — `a?.b.c` with `a` null is
`undefined`, not a throw on `.c` — is exactly why the wrapping `ChainExpression` is needed rather than
handling `optional` on each member in isolation. Optional calls keep the receiver the same way the
plain call path does. Deferred: a spread argument inside an optional call, and `a?.#x`.

Building it surfaced a latent bug in `is_nullish` (used by `??` since D-?, and now `?.`): it computed
`x === null | x === undefined`, but `|` is `crisol_bit_or`, which returns a **number** (`1`/`0`) while
the result was typed `Bool`. The branch that consumes a `Bool` condition bit-compares it to boxed
`true` (that is sound *only* for a real boolean), so a number `1` failed the compare and every nullish
operand took the wrong edge — `null ?? x` would have answered `null`. It went unseen because `??` had
no nullish-left test. Replaced with `x == null` (loose), which is true for exactly `null` and
`undefined` and answers a real boolean, and is one comparison rather than three.

## D-252

**Class instance fields, injected into the implicit constructor.**

Status: Accepted

`class C { x = 1 }` runs each field initialiser on every instance, in source order, in the
constructor — after `super()` for a derived class, at the top for a base one. The frontend collects
the non-static, non-computed `PropertyDefinition`s and, when the class has **no explicit
constructor**, injects `this.field = <initialiser>` (or `undefined`) into the implicit constructor it
already synthesises: `emit_field_inits` runs at the top for a base class and right after the `super()`
call for a derived one, which is where the specification puts them. Because an initialiser can read an
enclosing binding, the base implicit constructor now returns its real captures rather than an empty
list, and records `this_slot` (it did not need to while its body was empty).

Scope: a class with **both** fields and an explicit constructor is refused (noted) rather than
silently dropping the fields — injecting into a user-written body, around a `super()` that may sit
anywhere in it, is the harder half and is not done. Also deferred: static fields, computed-name
fields, private fields (`#x`), and static blocks.

## D-253

**try/finally — a completion record replayed after one finally block.**

Status: Accepted

The finally block runs on **every** way out of the protected region: falling off the end, an
uncaught throw, `return`, `break` and `continue`. Rather than duplicate the finally at each exit (and
re-lower its body N times), each exit writes a completion code and a value into two slots and jumps
to a single finally block; the block runs the body once and then *replays* the completion — `1`
returns, `2` re-throws, and a break/continue gets a code registered in the finalizer's `pending`
list. A `Finalizer` on a per-scope stack carries the block, the slots, and the `breaks.len()`/
`continues.len()` at push time, which is what tells a plain `break` exactly which finallys its jump
crosses (those pushed at the same loop depth).

Nested finallys chain naturally: the finalizer is popped *before* its body lowers, so a `return`
inside the body routes through the outer finalizers still on the stack, and `emit_return` is the same
code the plain `return` statement uses. A break crossing two finallys registers a code in each,
linked innermost-to-outermost, the outermost jumping to the loop target. A finally that completes
abruptly itself (`try { return 1 } finally { return 2 }` is `2`) wins for free: its own statements
terminate the block before the replay is reached. `throw` routes through the handler stack — the
try's body handler is the catch (if any) or the finally's throw path — so a throw the catch rethrows,
or one with no catch, still runs the finally. Generators reuse the same `emit_return` (a return runs
the finally, then the generator finish), so `try/finally` in a generator falls out.

## D-254

**Compound assignment applied its operator — a bug fix found while building try/finally.**

Status: Accepted

`AssignmentExpression` lowering ignored `assignment.operator` and stored the right side directly, so
`x += 1` compiled as `x = 1`, `sum += v` as `sum = v`, and so on for every `-=`/`*=`/`&=`/… form —
silently wrong, and pervasive. It went unseen because no test used a compound operator; it surfaced
as `try { s += "t" } finally { s += "f" }` answering `"f"` (each `+=` an overwrite) while the same
program with `s = s + …` was correct, which is what isolated it from try/finally itself.

Fixed: an arithmetic/bitwise compound reads the target, applies the binary operator with the right
side, and stores — the target reference evaluated once, so `o[k()] += v` calls `k` a single time, and
the combine propagated since a BigInt mix or a getter can throw. The logical forms (`&&=`, `||=`,
`??=`) short-circuit: the right side is evaluated and stored only when the current value permits
(truthy, falsy, nullish). Plain `=` is untouched. A member target for a *logical* assignment is the
one case still refused.

## D-255

**The four weak built-ins, held strongly — and the argument-rooting rule a native constructor obeys.**

Status: Accepted

`WeakMap`, `WeakSet`, `WeakRef` and `FinalizationRegistry` are registered as global constructors with
prototypes. This collector is a non-moving mark-sweep that traces every reachable cell, so all four
hold their referents **strongly**: a `WeakRef` never reports its target collected, and a registry's
cleanup callback never runs. That is observably weaker than the specification only for a program that
forces a collection and depends on one happening — the shape test262 marks as such — while every
synchronous operation (`get`/`set`/`has`/`delete`/`add`/`deref`/`register`/`unregister`) and every
CanBeHeldWeakly type check behaves as required. A weak map and set reuse the `Map`/`Set` backing array
and `find_entry` machinery, minus the `size` a weak collection does not have; a `WeakRef` is a
one-entry collection; a registry keeps `[target, held, token]` triples so `unregister` can find them.

The methods live in one `WEAK_NATIVES` table chained last in `crisol_closure_code`, installed on the
four prototypes by hand (they take disjoint subsets, so the one-table-per-prototype build loop does
not fit). Symbols that are not registered qualify as weak keys, per the spec's 2023 addition.

The lesson worth keeping is a GC-safety rule this exposed. `new WeakRef(o)` was reclaiming `o` under
GC stress even while the `WeakRef` was reachable. The cause was ordering: the constructor read the
argument, then called `new_weak_collection` — a *GC-heap allocation* — and only then rooted the
argument. An argument arrives in `argv`, which the compiled caller does not keep on its stack once the
call is made, so the allocation's collection ran with the target unrooted and freed it, leaving the
WeakRef holding a stale handle. `Map`/`Set`'s `set`/`add` never hit this because they only grow a Rust
`Vec`, which is not a safepoint. **A native that allocates on the GC heap must root every argument it
intends to keep before the first allocation, not before the eventual store.** Found only because the
acceptance harness re-runs each case under `CRISOL_GC_STRESS`; a normal run collects too rarely to
land in the window. (Also: `cargo build -p crisol` does not rebuild the `staticlib` a compiled program
links — `cargo build -p crisol-abi` does. A runtime edit tested through the CLI is invisible until it
is rebuilt, which cost real time here.)

## D-256

**The typed-array-producing prototype methods, and the `of`/`from` statics.**

Status: Accepted

`%TypedArray%.prototype` gains `map`, `filter`, `sort`, `toSorted`, `toReversed` and `with`, and every
per-kind constructor gains the `of` and `from` statics. These are the members that must *build* a typed
array; the ones that only read and write through the integer indices (`forEach`, `reduce`, `indexOf`,
`fill`, `reverse`, `keys`, …) were already the identical `Array.prototype` functions, aliased onto the
shared prototype (D-243's `alias_array_methods`), because a typed array answers those indices from its
buffer. A builder cannot be shared that way — its result must be a typed array of the receiver's kind,
not a plain one — so each is its own native, chained onto the end of `TYPED_NATIVES` so the indices
before it do not move. `sort`'s default order is *numeric* (`NaN` last, `-0` before `+0`; BigInt by
value), not the string order `Array.prototype.sort` imposes, which is the whole reason it is not aliased.

The statics resolve their kind from the receiver: each constructor carries a `TA_CTOR_KIND` stamp, so
one shared `of`/`from` native reached through `Int8Array.of`, `Float64Array.from`, … builds the right
array. `from` reads an array directly and drains anything else through its iterator (arrays, typed
arrays, strings, sets, maps, generators); a plain array-like without a `Symbol.iterator` reaches the
"not iterable" path rather than the array-like one — the one corner still owed.

Every one of these obeys D-255's rule, which cost several stress-only failures to relearn: a callback,
a comparator, a `with` value, and each element read by `sort` all had to be rooted *before* the result
buffer or the element snapshot was allocated. Reading a BigInt array's elements is itself a string of
allocations — one BigInt per element — so `sort` stashes them in a rooted holder array as it reads,
rather than into a bare `Vec` the collector cannot see (`typed_array_snapshot`).

## D-257

**The scattered built-in gaps: three error kinds, two Number formatters, DataView's BigInt, matchAll.**

Status: Accepted

An audit of what the runtime actually implements — dispatch tables, not the arity-only stubs — turned
up a short list of genuinely-missing members, now filled:

- `EvalError`, `URIError` and `AggregateError`. The first two are one table line each: `make_error`
  already reads its name off the constructor's prototype, so they differ only in a binding.
  `AggregateError` needed its own constructor for the `errors` array it drains from its first argument
  (its message is the *second*); `make_error`'s body was extracted into `build_error_object` for the two
  to share. All three chain through `Error.prototype`, so `instanceof Error` holds.
- `Number.prototype.toExponential` and `toPrecision`. Rust's `{:e}`/`{:.*e}` do the rounding; the only
  massaging is a `+` on a non-negative exponent (`jsify_exponent`), since Rust omits it and JS does not.
  `toPrecision` reads the decimal exponent back out of the exponential form to choose between fixed and
  exponential notation, the specification's own split (`e < -6 || e >= precision`).
- `DataView.prototype.getBigInt64`/`setBigInt64`/`getBigUint64`/`setBigUint64`. These reuse the typed
  array BigInt codecs (`ElementKind::I64`/`U64`), which are little-endian, and reverse the eight bytes
  for a big-endian access. They are keyed by name rather than through `DATA_VIEW_KINDS`, whose kinds are
  the Number ones.
- `String.prototype.matchAll`. It collects every match up front and hands back an *array iterator* over
  the results — a real iterator with `next` and `[Symbol.iterator]`, though not the distinct
  `%RegExpStringIteratorPrototype%`. A non-global `RegExp` argument is the required `TypeError`.

Two audit entries turned out to be **already implemented** and were left alone: `Symbol.prototype`'s
`description` reads back through the hidden slot the symbol already stores it in, and every `RegExp`
flag getter (`source`, `flags`, `global`, `ignoreCase`, …) already answers. One is **deferred**:
`String.prototype.normalize` needs Unicode decomposition tables this build does not carry, and an
identity stand-in would be a lie that fails every real case — so it stays absent, like full `Intl`.

## D-258

**The ES2024 `Set` combinators. (`Map.groupBy` was already there.)**

Status: Accepted

`Set.prototype` gains `union`, `intersection`, `difference`, `symmetricDifference`, `isSubsetOf`,
`isSupersetOf` and `isDisjointFrom`. The four that return a set collect the surviving elements into a
`Vec` — reading an element allocates nothing, so this is safe before the result is built — and hand
them to a shared `build_set`, which allocates the set with the values rooted across it and then adds
each with a `SameValueZero` dedup (`find_entry`, not Rust bit-equality, so `0` and `-0` coincide and
`NaN` matches `NaN`). The three predicates answer a boolean with no allocation at all.

The specification accepts any *set-like* object — one exposing `size`, `has` and `keys` — and reads
membership through the argument's `has`. This reads a real `Set`'s entries directly and refuses
anything else (`require_set_argument`), which is right for every ordinary call and wrong only for a
`Map` or a hand-rolled set-like passed as the argument — the one part still owed, and the reason these
are not yet fully conformant. `Map.groupBy` needed nothing: it was already implemented and registered,
one of several audit "gaps" that were not.

## D-259

**Function parameters: default values, rest, and destructuring — in ordinary functions and in generators.**

Status: Accepted

Three parameter forms were missing or wrong, all on the same binding path. **Defaults were silently
ignored** — `function f(a = 5)` returned `undefined` for `f()`, because the loop bound parameters by
`get_identifier_name()` and dropped everything else. **Rest parameters were unbound** — `...xs` lives
in `FormalParameters::rest`, which the loop never looked at, so `xs` was a `ReferenceError`.
**Destructuring parameters were refused** outright.

The fix reuses what the declaration path already had. A plain identifier with no default keeps the fast
path (its slot *is* the binding, the argument lands there). Everything else — a default, an object
pattern, an array pattern — takes a fresh slot for the incoming argument, applies the default with the
existing `default_if_undefined`, and hands the value to the existing `bind_pattern`. The one oxc-shaped
surprise: a top-level parameter default is **not** an `AssignmentPattern` in `param.pattern`; oxc keeps
it in a separate `param.initializer`, so the pattern reads as a bare `BindingIdentifier` and the default
has to be pulled from the sibling field. A rest parameter is `arguments.slice(fixed)` — the arguments
array already exists and `slice` already builds a real `Array`, so no new IR op was needed; an arrow,
which has no `arguments` binding, gets its own argument array materialised into a fresh slot that the
collector fills from the arrow's own `argv`.

Generators and async functions bind parameters in two halves — an outer stub receives the arguments and
stashes each on the generator object under `$g_<name>`, and the body declares those names as generator
locals that redirect to it. Both halves now walk the patterns through one shared `collect_binding_names`,
so they agree on the full set of names a destructuring or rest parameter introduces, not just a single
identifier. No runtime change — this is entirely in the frontend lowering.

## D-260

**Destructuring, the rest of it: rest patterns, a destructured catch parameter, and destructuring assignment.**

Status: Accepted

Declaration destructuring already lowered (D-242); three forms around it did not. **Rest patterns**
(`let [a, ...r]`, `let { a, ...r }`) were refused for want of a runtime copy. An array rest is
`values.slice(n)` over the already-iterated values — the same slice a rest parameter uses — and an
object rest is `{ ...source }` with the named keys deleted, both built from ops that already existed
(`Iterate`, `PropertyLoad`+`Call`, `CreateObject`+`ObjectExtend`+`Delete`). A **destructured catch
parameter** (`catch ({ code })`) now runs through `bind_pattern` like any other binding, instead of the
identifier-only fast path.

**Destructuring assignment** (`[a, b] = pair`, `({ x } = o)`) was the "assignment target" refusal. It
differs from a declaration because the targets already exist and can be members, not just new names —
`[o.x, arr[i]] = pair` assigns through `PropertyStore`/`ComputedStore`. A new `assign_to` walks an
`AssignmentTarget` the way `bind_pattern` walks a `BindingPattern`, with `assign_maybe_default` for the
array-element and renamed-property defaults; the plain `=` handler now delegates to it entirely, so
identifiers, members, and destructuring targets share one path. oxc's assignment-target enums use the
INHERIT macro, so the element targets come back through `as_assignment_target()` (an `Option`, since the
with-default case is a sibling variant), not by matching the flattened variants directly. Entirely a
frontend change; no runtime op was added.

## D-261

**Static class members: static methods, fields, and accessors.**

Status: Accepted

A `static` method or field belongs to the constructor, not the prototype — `C.f()` and `C.x`, not
`new C().f`. The class lowering builds the prototype and its members inside one loop, but the
constructor does not exist until after it (it may be the implicit one), so static members are
*collected* during the loop — the methods already lowered to closures — and installed on the
constructor once it is built: `PropertyStore` for a method or field, `DefineAccessor` for a static
getter/setter. Inheritance of statics was already handled: the constructor's own `[[Prototype]]` is
linked to the parent constructor (D-243), so `class B extends A {}` reaches `A.f` with no extra work.

A static field's initialiser runs at class definition, in the class scope — so `this` is the enclosing
one rather than the constructor, and the class's own name is not yet bound. `static x = 5` and
`static y = Other.value` (nearly all of them) are right; `static y = this.x` or `static y = C.x` reach a
wrong `this` / an unbound name, recorded as the gap still owed, alongside static blocks and
computed-name members, which stay refused.

## D-262

**Labeled statements, and `yield*` delegation.**

Status: Accepted

`break`/`continue` to a label were refused because the loop machinery tracked only anonymous
innermost `break`/`continue` targets. A `labels` stack on the scope now maps each label to its
`break` target and (for a loop) its `continue` target. A `LabeledStatement` whose body is a loop or
switch pushes the label onto a `pending_labels` stack; the construct's `enter_loop` (or the switch)
drains them, registering each against its own targets — so `a: b: for (…)` attaches both. A label on
anything else is a `break`-only target: a fresh block the statement falls through to, which `break
label` jumps to instead. `continue` to a non-loop label is refused, as the grammar requires.

`yield* inner` at statement level drains the iterable through `Op::Iterate` and yields each value in a
loop whose counter and array live in generator-local slots, so they survive each suspension. This is
the value-delegation that `yield*` is used for; it does **not** forward a `.next(v)` sent in to the
inner iterator, nor produce the inner's return value, so `yield*` in value position (`x = yield* g()`)
stays refused rather than returning the wrong thing. `lower_yield` was split so the suspend-and-resume
core (`yield_value`) takes an already-evaluated value, which the delegation loop reuses per element.

## D-263

**Instance fields run inside an explicit constructor (for a base class).**

Status: Accepted

`class C { x = 1; constructor() { … } }` was refused: fields were only injected into the *implicit*
constructor. Now a base class's field initialisers run at the top of an explicit constructor's body,
ahead of the user's code — the same order and the same `emit_field_inits` the implicit one uses.

Two things had to move. The constructor is lowered *after* the member loop rather than inside it,
because the fields it must run are collected throughout the loop and are not complete until it ends; it
is stashed as its AST and lowered last. And `lower_function` took a `constructor_fields` parameter,
emitted after the parameters are bound and before the body — empty for every function but a base
class's constructor. A **derived** class still refuses the combination: its fields must run after
`super()` returns, wherever that call sits in the body, and synthesising that is not done — so the note
stays for that case, rather than running the fields at the wrong time.

## D-264

**Logical assignment to a member, and spread in `new`.**

Status: Accepted

`o.a ||= v`, `o.a &&= v`, `o.a ??= v` were refused for a member target — `logical_assignment` handled
only identifiers. It now resolves the target first (a slot for an identifier, an evaluated object and,
for a computed key, an evaluated key for a member), reads the current value through that, and routes the
result through a temporary so the short-circuit and the assignment both write one place. The object and
any computed key are evaluated **once**, before the branch, so `o[k()] ||= v` runs `k` a single time
whether or not it assigns.

`new F(...xs)` was the remaining "spread argument" refusal. Its arguments are gathered into an array —
exactly as a spread call's are — and it constructs through `Reflect.construct(F, array)`, whose default
new-target is the target, which is what `new` uses. That reads the `Reflect` global, so replacing
`Reflect.construct` is observable — a narrow deviation taken deliberately over adding a whole
`ConstructSpread` IR op (enum, codegen, runtime) for a form this rare.

## D-265

**Computed class method names.**

Status: Accepted

`class C { [k]() {} }` and, more usefully, `class R { [Symbol.iterator]() {} }` — which makes instances
iterable — were refused. A computed instance method now evaluates its key (before the method value, the
order the specification gives) and installs through `Op::ComputedStore` on the prototype, exactly as an
object literal's computed method does. A symbol key stores under the symbol, so a class can define the
well-known-symbol methods.

What stays refused: a computed **accessor** name (`get [k]() {}`), because `DefineAccessor` carries a
`PropertyKey`, not a value — the same gap object literals have; a **static** computed member, which
needs the constructor that is not built until after the member loop; and a computed **field** name,
whose key is evaluated once at definition but whose value runs per instance, which the field machinery
does not thread yet.

## D-266

**Derived class fields run after `super()` — class fields are now complete.**

Status: Accepted

The last field refusal: `class D extends B { x = 1; constructor() { super(); } }`. A derived class's
field initialisers must run immediately after `super()` returns, which is where `this` first exists, not
at the top of the constructor (a base class's run at the top — D-263). `lower_function` tells the two
apart by scanning the body for a bare `super(...)` statement: with one, the fields are emitted right
after it as it is lowered (so a field initialiser reads what the parent set — `x = this.v + 5` works);
with none, at the top as before. No new parameter — the body itself says which class it is. With this,
instance fields lower in every constructor shape: base or derived, implicit or explicit.

The corner left: a derived constructor that accesses `super()` other than as a bare statement (nested in
an expression, or absent entirely) does not get the after-super injection — but a derived constructor
that never calls `super` is already a `this`-before-`super` error, and the bare-statement form is all
real code uses.

## D-267

**Async generators and `for await…of`.**

Status: Accepted

`async function*` and `for await (x of …)` — the last big subsystem. An async generator is a generator
whose consumer sees promises: `next`/`return`/`throw` each answer one. It reuses the whole generator
machinery; the outer stub, instead of returning the generator (sync) or `crisol_async_start`'s promise
(async function), returns the body turned into an async generator — a new `UnaryOp::AsyncGenerator`
that sets the brand and the `%AsyncGeneratorPrototype%`, whose methods answer promises. The driver
(`async_gen_drive`) steps the body to the next *yield*, chaining any *await* with `.then` the way an
async function's spawn does, then settles the promise with `{ value, done }`. Yield and await share the
one suspension, so the body records which it was in `GEN_AWAITING` (the frontend threads `is_await`
through `yield_value`), and the driver reads it to tell "surface this to the consumer" from "await it
and resume". `[Symbol.asyncIterator]` answers the generator itself.

`for await (x of iterable)` reuses the `await` suspension, so it lowers only inside an async body. It
takes the iterator (`iterable[Symbol.asyncIterator]`, falling back to `[Symbol.iterator]` so a sync
iterable works), then loops: `awaited = await iterator.next()`, branch on `awaited.done`, bind
`awaited.value`. One `await` sits in the loop header and is re-entered each turn, exactly as a
`while (true) { await … }` is — the generator state machine already handles a loop with a suspension in
it. The same loop serves async and sync iterables because `await` of a non-promise is the value itself.

**Verification, stated plainly.** The acceptance harness observes only a program's synchronous return;
async values settle in the microtask drain after it. So this is verified locally for *shape* (an async
iterator whose `next()` is a promise, `[Symbol.asyncIterator]` returning self), for the full pipeline
*running and draining without faulting under GC stress*, and for the correct refusal of `for await`
outside an async body — and its *resolved values* are left to test262 in CI, a tradeoff taken
deliberately. Recorded shortcuts, the same the sync generator and async function already take: `yield x`
does not `Await(x)` first, and a rejected await or a `.throw()` rejects the result rather than resuming
an inner `catch`.

## D-268

**The comma operator and tagged templates.**

Status: Accepted

Two expression forms that fell through to the unsupported list, both common enough in test262 to matter.
`(a, b, c)` evaluates each for its effects and answers the last. `` tag`a${x}b` `` calls `tag(strings,
x, …)` where `strings` is the array of cooked pieces (`undefined` where an escape is invalid, which a
tag is allowed to see) carrying a `raw` array of the uncooked ones — reusing `CreateArray` and an
ordinary call, with a member tag passing its object as `this`. The template object is not frozen or
cached across evaluations (every engine caches it per call site); a recorded shortcut with no effect on
a tag that only reads it.

## D-269

**Non-declaration for-of/for-in targets, and a spread in an optional call.**

Status: Accepted

`for (o.x of …)` and `for ([a, b] of …)` — a for-of/for-in target that is a member or a destructuring
*assignment* (not a `const`/`let` declaration) — now bind through `assign_to`, the same path plain
destructuring assignment uses, reached via `ForStatementLeft::as_assignment_target()`. And `f?.(...xs)`
gathers its arguments into an array and goes through `CallSpread` exactly as a non-optional spread call
does, rather than refusing.

**Array holes stay refused**, and the reason is now the runtime, not the frontend: a sparse write
(`a[2] = v`) fills the skipped indices with `undefined` rather than leaving them absent, so `0 in a` is
`true` and `forEach` visits them. True holes need the heap array and every method that walks it (`in`,
`forEach`/`map`/…, `hasOwnProperty`) to distinguish an absent slot from one holding `undefined` — a
runtime-wide change, deferred rather than half-done in the frontend.

## D-270

**Computed accessors, computed fields, and static computed members.**

Status: Accepted

`{ get [k]() {…} }`, `class { get [k]() {…} }`, `class { [k] = v }`, and the `static` forms of
all of these now lower, completing the computed-member work D-265 began (which did instance
*methods* only).

The enabler is one new op, `ComputedDefineAccessor { object, key, getter, setter }` — `DefineAccessor`
with the key as a value rather than an interned `PropertyKey`, so it coerces through `ToPropertyKey`
at run time and may be a symbol (`get [Symbol.iterator]()`). It routes through the same
`object_define_property` the named accessor does, so a partial descriptor still merges: a `get [k]`
and a `set [k]` on one key become a single accessor rather than the setter erasing the getter.

A computed field's key is evaluated **once, at class definition, in source order** with the other
members — not once per `new`. The key is parked in a synthetic class-scope slot (` fieldkey<n>`,
named apart from any identifier by its leading space) that the constructor captures and reads; the
field *value* still runs per instance in the constructor, as every field initialiser does. Static
computed members defer the same way the named statics do (D-261): the key is evaluated in the loop
and the member installed on the constructor once it exists. A numeric field key (`class { 1 = 5 }`)
takes this path too, since its name is likewise not known until coerced.

**Two pre-existing bugs surfaced while verifying this, neither introduced here — a computed field
behaves identically to a named one on both:**

- A field initialiser that *directly* writes an outer variable (`class C { x = ++n }`) does not
  persist the write: the variable is captured-and-assigned by the constructor through the injected
  initialiser, but the cell-promotion scan does not look inside field-initialiser expressions, so
  the write lands in a by-value copy. A field initialiser that *calls* a function which mutates
  (`x = inc()`) is fine, as is the same write in an explicit constructor body.
- The class name is not bound inside any method body (`class C { m() { return C; } }` throws
  `ReferenceError: C`). `this` reaches the constructor for statics, so it is a workaround, not a
  fix.

Both block real test262 cases and are filed as follow-ups rather than folded in here.

## D-271

**A class binds its own name inside its method bodies.**

Status: Accepted

`class C { m() { return C; } }`, `static make() { return new C(); }`, and self-recursion through
`C` all reached a `ReferenceError` before — the class name was bound only *after* the class value
existed, so no method could see it. It is now bound at the top of the class lowering, before any
method, as a cell the methods capture and the finished constructor is written back into at the
bottom — the same forward reference a named function's own name already used (see `hoist`). The
escape pass gains a `visit_class` that counts the class name as assigned, which is what gives that
name a cell when a method captures it, mirroring the function-name rule beside it.

For a class *declaration* this inner binding is also the outer one — the same slot — so the
declaration statement no longer binds the name a second time (which would shadow the cell the
methods share with a plain slot). For a named class *expression* the name is scoped to the body in
the specification; binding it in the enclosing scope here lets it leak, a deliberate simplification
rather than standing up a separate class scope for the one name.

Two neighbours are **not** fixed by this and stay as filed follow-ups, because both are the same
shape as bugs already recorded rather than this one:

- A *field initialiser* that reads the class name (`class C { tag = C.id }`) still sees `undefined`:
  a field initialiser is not syntactically inside a function body, so the escape pass does not count
  the name as captured there, and the constructor takes a by-value copy from before the write-back.
  This is the field-initialiser-capture gap (the write-side of which D-270 already noted).
- A forward reference between sibling classes (`class A { m() { return new B(); } } class B {}`)
  throws: unlike function declarations, class declarations are not hoisted, so `B`'s binding does
  not exist when `A`'s method is lowered. That wants class-name hoisting into a TDZ binding.

## D-272

**A field initialiser shares an outer variable's cell, rather than copying it.**

Status: Accepted

An instance field initialiser runs in the constructor, so `class C { x = ++n }` writes the outer
`n` and `class C { x = C.id }` reads the class's own name — both through the *binding*, exactly as a
closure body would. But the escape pass (which decides what is boxed in a shared cell) counted a
name only when it appeared syntactically inside a function body, and a field initialiser is not
one. So `n` was copied, its write landed in a dead copy, and the class name was read before D-271's
cell was filled. Both read `undefined`/stale.

The fix is one case in the escape pass: a **non-static** `PropertyDefinition` is walked with the
depth raised, so names in its initialiser count as captured and get a cell the constructor shares.
A static field runs at class definition in the enclosing scope, so it is left at the current depth.
The computed key runs at definition in both cases; walking a non-static one a level too deep only
over-approximates, costing a spare cell, which is the trade the pass already makes everywhere.

This also closed the two field-initialiser gaps D-270 and D-271 had filed — the write-side (`x =
++n`) and the read-of-class-name (`x = C.id`) were the same missing cell.

## D-273

**Class declaration names are hoisted; a class expression's name is scoped to its body.**

Status: Accepted

`class A { m() { return new B(); } } class B {}` threw `ReferenceError: B`: unlike a function
declaration, a class is not hoisted, so when `A`'s method was lowered `B`'s binding did not exist
and `B` resolved to a global load. `hoist` now gives every class *declaration* in a scope its name
and cell up front — only the binding, not a value, since a class is in its temporal dead zone until
its own statement runs, which is where the constructor is written back. So an earlier class (or a
hoisted function) can capture a sibling declared later, and mutual recursion between two classes
works. The lowering reuses that pre-made slot (D-271 made the write-back land in it) rather than
shadowing it with a second one.

The matching fix on the expression side: a named class *expression*'s name is scoped to its body in
the specification, so `var C = 1; var X = class C { m() { return C; } }` must leave the outer `C`
alone — the method sees the class, the outer `C` stays `1`, and nothing named `C` escapes. The inner
name now gets a genuinely fresh slot (not `declare`'s, which reuses the outer one and so overwrote
it), and what the name meant outside is restored once the body is lowered. This retires the leak
D-271 had accepted as a simplification.

With this, the three class-binding follow-ups filed during D-271/D-272 are all closed; private
fields and `yield` in expression position remain the open class/generator gaps.

## D-274

**Private fields and methods, modelled as properties keyed by the name with its `#` kept.**

Status: Superseded by D-417

`#x`, `this.#x`, `#x in obj`, private methods and accessors, and their static forms all lower now.
A private member is an ordinary property whose key is the name with the `#` left on — `"#x"` — which
a program cannot write as an identifier, so `obj.x`, `obj["x"]`, an object literal, and a public
field of the bare name all miss it. Reads and writes (`this.#x`, `this.#x += 1`), a private method
call (which passes its receiver, so `this.#a()` inside `#b` keeps its `this`), a private accessor
pair, and `#x in obj` (asked as the ordinary `in` against that key) are each the ordinary property
machinery with the mangled key — so private members reuse fields, methods, accessors, and the brand
check already in place rather than a parallel store.

What this does **not** model, and why it is acceptable for now: the key is a string, so `obj["#x"]`
can forge access; the property is enumerable like every other, so a private field shows in `for-in`;
and two classes that both declare `#x` share the key rather than owning distinct private names.
Access is lexically confined to the declaring class in every case, so these show only under
deliberate probing, not in the private state the feature exists for — the same kind of trade D-213
made for accessor enumerability. A hard brand would need a non-enumerable, unforgeable per-class
slot the frontend has no op for yet.

Two neighbours stay refused: `obj.#x++` (private update), which is the same gap as `obj.x++` for a
*public* member — update of any member, not just a variable, is unsupported — and `a?.#x` (a private
field at the end of an optional chain), a rare combination the chain lowering does not yet route.

## D-275

**`++` and `--` on a member target.**

Status: Accepted

`obj.x++`, `a[i]--`, and `this.#x++` were all refused — `update` only handled a bare variable, so a
counter on an object, an array element, or a private field could not be stepped in place, which is
most of what `++` is for outside a `for` header. It now handles a static member, a computed member,
and a private field as well: read the current value, apply the step, write it back, and answer the
old value for a postfix form or the new one for a prefix. A computed target evaluates its object and
key once, so `a[i()]++` calls `i` a single time, and the load and store are propagated like any
member access that can raise.

The step stays a plain `+ 1`/`- 1`, the same the variable form has always used — so a numeric
counter, which is nearly every `++`, is right, and a string or BigInt operand has the same coercion
gap a variable's `++` already had rather than a new one. `super.x++` is still not handled; it is the
rare case and `super` as a plain object does not lower.

## D-276

**`yield` (and `await`) in expression position: a call argument or a binary operand.**

Status: Accepted

`f(yield x)`, `o.m(yield x)`, and `a + (yield b)` lower now, as do their `await` forms in an async
body — the two commonest places a suspension appears mid-expression. The obstacle was that an
operand evaluated before the `yield` is a compiler temporary, and a `yield` compiles to a return
from the generator function; when the generator is re-entered at its resume block that temporary is
gone. The fix spills each live operand into a generator-local slot — a property of the generator
object, which already survives a suspension because that is how named locals do — before the
`yield`, and reads it back after. A call spills its callee, receiver, and each argument; a binary
operator spills its left side across a right that can suspend. `value_expression` sees through the
parentheses a `yield` operand needs, and lowers the plain `yield`/`await` once nothing else is live.

**Safe by construction for what is *not* done.** Only a handler that spills lowers a `yield` in its
operands; everywhere else the general arm still refuses `yield in expression position`. So a `yield`
in an array element, an object value, a conditional branch, or a logical operand is refused, not
miscompiled — a missed spill costs a refusal, never a value lost across a resume. Those positions
are the remaining work. Verified by stepping the generator, whose values are synchronous, unlike an
async result.

## D-277

**`yield`/`await` in a conditional, a logical operand, and an array element.**

Status: Accepted

Extends D-276 to three more positions. A conditional (`c ? yield a : b`) and a logical operand
(`a && (yield b)`) need no spill at all: each already lowers through separate blocks with a result
slot, the test or left side is consumed by the branch before any suspension, and a branch writes
its value to the slot only after its own `yield` has resumed — so nothing of the expression is live
across a suspension, and lowering every part through `value_expression` is enough. An array element
(`[a, yield b, c]`) does need the spill: the array being built and the elements already in it must
survive, so the array is kept in a generator-local slot and extended one element at a time, reloaded
around each `yield`; the value just computed is appended before the next element runs, so it never
crosses a later suspension. A hole in such an array stays refused.

Still refused, so still safe rather than miscompiled: a `yield` as an object property value, a `new`
argument, or a spread-call argument. And note a **pre-existing** limitation this surfaced but does
not touch: a generator that *returns or yields a freshly built array or object* has that value freed
under GC stress (a value held in a generator local first is fine) — so these were verified by
deriving a number from the result rather than returning the array, and the rooting bug is filed
separately.

## D-278

**A generator's iterator result roots its value before allocating the result object.**

Status: Accepted

`iterator_result` built the `{ value, done }` object *first* and rooted `value` only afterwards, so
under GC stress the allocation of the result object collected a `value` that was live only in a
register — the collector does not scan those (D-208). A generator that returned or yielded a freshly
built array or object therefore wrapped a freed pointer, which read back as `NaN` or `undefined`; a
value that had been stored in a generator local first survived only because that store kept it
reachable. Rooting `value` across the allocation — the ordering `crisol_make_generator` documents
and already follows — fixes it, and with it the canonical `return [yield a, yield b]` that D-277
could build but not return under stress. Primitives were never affected, since they are not heap
references; this is why generators of numbers always passed.

## D-279

**`new.target`.**

Status: Accepted

`new.target` lowers now: the constructor for a `new` call, `undefined` for a plain one. The backend
already received it as the third incoming argument (`this` is the second) but nothing read it; the
frontend now binds it into a slot the same lazy way `arguments` is — declared the first time a body
mentions it, so a function that does not keeps its old slot numbering — and an arrow finds the
enclosing function's slot by walking out, exactly as it does for `this`. A generator or async body
is answered a constant `undefined`: neither can be constructed, so its `new.target` is always
`undefined` and needs no slot. At the top level, where there is no function to own it, likewise
`undefined`.

Correct in every position a program reads it except one, filed as a follow-up: `new.target` in a
**parent** constructor reached through `super()` reads `undefined` rather than the derived class that
was `new`ed. The chain should carry it unchanged, but `super()` lowers to a plain call, which passes
`new.target` as `undefined`; forwarding it needs a call that carries an explicit `new.target`, which
the IR does not have yet. The newed class's own constructor — base or derived — sees it correctly,
which is the common case.

## D-280

**A private member at the end of an optional chain — `a?.#x`, `a?.#m()`.**

Status: Accepted

The optional-chain lowering handled a static and a computed member but refused a private one, the
last member shape it did not cover. `a?.#x` now lowers through a `chain_private` that mirrors
`chain_static` — the base goes through the chain (so an earlier `?.` short-circuits), an own `?.`
short-circuits on a nullish base, and the read is the `#`-kept key D-274 uses, so a private field at
the end of a chain is the ordinary private read behind the chain's guard. `a?.#m()` falls out too,
since a private-field callee already passes its receiver (D-274). A trailing TS non-null (`a?.b!`)
stays refused, which is not JavaScript.

## D-281

**`yield`/`await` in an object property value, a computed key, a spread source, and a `new` argument.**

Status: Accepted

The last common expression positions, after D-276/277. An object literal with a `yield` keeps the
half-built object in a generator-local slot and adds each property after reloading it; a computed key
is spilled across the value, and the key is taken through `value_expression` so `{ [yield k]: v }`
lowers too. A `new` with a `yield` argument spills its callee and earlier arguments exactly as a call
does. An accessor's value is a function literal, built synchronously, so only its *computed key* can
suspend.

**One bug this exposed and fixed:** `expression_may_yield` — which a call, binary, or array consults
to decide whether to spill *its* operands — had no `ObjectExpression` arm, so `f({ a: yield 1 })` left
the callee unspilled and produced malformed IR (a value used in the resume block its definition did
not reach). Adding the arm makes an object with a `yield` compose inside every other spilling
position.

Only `f(...(yield xs))` — a `yield` as the *source of a spread call argument* — stays refused: that
path gathers into an array through its own loop, which does not spill yet. It is the one remaining
expression position, and refused rather than miscompiled.

## D-282

**Array holes: a true-absent element, distinct from a stored `undefined`.**

Status: Accepted

`[1, , 3]`, a sparse write (`a[5] = x`), and the gaps they make were the last common construct the
frontend refused — the IR had no way to say "absent", so a hole would have been `undefined`, which
answers `in` and the hole-skipping methods wrong. There is now a `Value::EMPTY` singleton, a sixth
alongside `undefined`/`null`/`true`/`false`/the exception marker, living only in the element store.
Its `kind()` is `Undefined`, so a read of a hole is `undefined`; what tells it apart is a direct bit
check. The frontend emits a new `Constant::Empty` for an elision, and `set_element` fills a grown
array's gap with it.

The read and write split cleanly. `element_at` turns a hole into `undefined`, so every method that
*visits* a hole as `undefined` — `indexOf`'s found value, `join`, `includes`, `find`, iteration,
`JSON.stringify` (which then writes `null`) — is correct for free. The questions that must tell an
absent slot from a present `undefined` call `element_present`: `in`, `hasOwnProperty`, a descriptor
query (`derived_own_property`), and `HasProperty` (`indexed_has`, which is how `indexOf` and
`lastIndexOf` skip holes). The methods that *skip* holes — `forEach`, `map` (which also keeps a hole
in the result), `filter`, `every`, `some`, `reduce`, `reduceRight` (the last two seeding from the
first/last present element) — check `element_is_hole` before visiting an index.

Two deviations remain, noted not hidden: `new Array(n)` fills `n` `undefined`s rather than `n` holes
(the array factory still initialises dense, left so the broad change stayed bounded), and `slice`,
`concat`, and spread *densify* a hole to `undefined` rather than preserving it. Both are graceful
wrong answers in a corner, not crashes, and the common holes — literal, sparse, and the method
semantics above — are right.

## D-283

**`yield`/`await` as the source of a spread call argument — the last expression position.**

Status: Accepted

`f(...(yield xs))`, and a `yield` in any argument beside a spread, were the one expression position
still refused after D-281. The spread call gathers its arguments into an array through its own loop;
it now, when an argument can suspend, spills the callee, the receiver, and that array into generator
locals, extends the array one argument at a time reloading it around each `yield` — exactly as the
array literal does (D-277) — and reads all three back before `CallSpread`. With this every place a
`yield` or `await` can appear in an expression lowers; the corpus's refusal test no longer has a
`yield` case to name.

## D-284

**`new.target` flows through `super()` to a parent constructor.**

Status: Accepted

D-279 left one position wrong: `new.target` in a *parent* constructor reached through `super()` read
`undefined` rather than the derived class that was `new`ed, because `super()` lowered to a plain call
and a plain call forces `new.target` to `undefined`. There is now an `Op::SuperCall` — a call that
carries an explicit `new.target` — which `super(args)` and the implicit derived constructor emit,
passing on the frame's own `new.target` (the derived constructor's `incoming[2]`). The implicit
derived constructor, which `new B()` runs when `B` has no explicit one, gains a `new_target_slot` the
same way it already records `this_slot`, so the backend binds `incoming[2]` for it to forward. A
three-level chain carries the original target the whole way down. `super.m()` — a super *method*
call, not a constructor call — is untouched; only the constructor `super()` forwards. This closes the
last `new.target` gap D-279 filed.

## D-285

**The `debugger` statement lowers as a no-op.**

Status: Accepted

`debugger;` is a breakpoint hint with no runtime semantics, so it lowers to nothing — the same as the
empty statement — rather than being refused as an unhandled statement. It appears in test262 files as
an incidental no-op, and refusing it failed cases that have nothing to do with debugging.

## D-286

**A freshly created array of a given length is all holes.**

Status: Accepted

D-282 represented holes but left `new Array(n)` and `a.length = n` filling `undefined`, because
`make_array` — the one array factory — initialised its element store with `undefined`. It now fills
with `Value::EMPTY`, so a length-sized array starts all holes, which is what both of those produce in
the specification. `new Array(n)`'s constructor dropped the `set_element(n - 1, undefined)` that only
existed to force the length (`make_array` already sizes the store), and the two `a.length = n` grow
paths fill the new tail with `EMPTY` rather than a trailing `undefined`.

The factory is shared, so every method that builds a result starts from holes — but each fills the
slots it sets (or truncates to what it kept), so a dense result stays dense: `map` fills the mapped
indices and leaves source holes as holes; `filter`/`slice`/`concat`/`Array.from` populate every slot
they keep. The two-element pair and one-element internal arrays set both slots before use. The full
suite confirms no densely built array regressed. This closes the `new Array(n)` deviation D-282 noted.
(Spread densifying a hole to `undefined` is *not* a deviation — iteration visits a hole as `undefined`
by specification. The one that remains is `slice`/`concat`, which should *preserve* a hole they copy.)

## D-287

**`slice` and `concat` preserve a hole they copy.**

Status: Accepted

The last array-hole deviation D-286 named. `slice` copied a source hole as `undefined`; it now skips
the copy, and since the result starts all holes (D-286) the slot stays a hole. `concat` flattens its
arguments into a list and builds the result from it — it now pushes the hole marker for an absent
element instead of `undefined`, and `array_of_values` turns that marker back into a hole. So
`[1, , 3].slice()` and `[1, , 3].concat([4])` stay sparse. A dense array copies dense, and spread
still densifies — correctly, because iteration visits a hole as `undefined` by specification. With
this the array-hole model matches the specification in every operation; no deviation remains.

## D-288

**A `print` global, and the test262 runner runs async cases.**

Status: Accepted

The runner skipped every `async`-flagged case — yet async/await (D-249), async generators (D-267),
and await-in-expression (D-276/281) were all built. Two things let those run and count. First, a
`print` global: `doneprintHandle.js`'s `$DONE` calls `print`, which crisol did not have; it now maps
to the same `ToString`-to-stdout the entry point's result print uses. Second, the runner no longer
skips `async` — it assembles the case (the harness `includes`, `$DONE` among them, already prepend),
builds it, runs it, and — because the entry point drains the microtask queue before exiting — reads
the marker `$DONE` printed: passed iff `Test262:AsyncTestComplete` appears, failed on a
`Test262:AsyncTestFailure` or no marker at all.

`print` also made async *values* checkable for the first time: an awaited result settles in the drain,
which no synchronous return could observe, so D-249's "values left to CI" caveat is now covered by
local acceptance tests (`await Promise.resolve(42)` prints `42`). The module runner stays skipped
until the module pipeline lands.

## D-289

**A grown array's gap reads as a hole at the store layer (stale test and comment corrected).**

Status: Accepted

D-282 made `set_element` fill a gap past the end with the `EMPTY` hole marker rather than `undefined`,
and `make_array` start every element as `EMPTY`. A `crisol-gc` unit test —
`writing_past_the_end_grows_the_array` — still asserted the gap read back as `Value::UNDEFINED`, and
`set_element`'s doc comment still described the old "fills with undefined, not quite the spec"
behaviour the inline comment already contradicted. Both now match the code: the raw store holds
`EMPTY`, and a JS-visible read is what maps a hole to `undefined` (the abi `element_at` layer), not
the store accessor the test exercises.

The staleness survived because the regression run before each commit was `cargo test -p crisol
--test build` — the acceptance suite — which never compiles the `crisol-gc` test binary. Running
`cargo test --workspace --all-features` surfaced it. The per-commit gate is now the workspace run,
so a change in one crate that invalidates a sibling crate's test is caught before it is pushed, not
a release later.

## D-290

**`await`/`yield` in a compound-assignment right side, and in class `async`/generator methods.**

Status: Accepted

Two forms still refused `await`/`yield` where the language allows them, and both are the same
omission: a place the suspension machinery was not threaded through.

A compound assignment (`s += await x`, `o.x += await y`, `a[i] += await z`) evaluates its target,
then its right side, then combines them. When the right side suspends, the already-evaluated
left-hand pieces — the current value, and a member target's receiver and computed key — are SSA
temporaries, which do not survive a yield (only generator *locals*, kept on the generator object,
do). Each of the four `compound_assignment` arms now spills those live values before lowering a
right side that may suspend and reloads them after, exactly as the binary, call, and array positions
already did (D-276 through D-283): the identifier arm spills the current value; the static-member arm
the receiver and current; the computed-member arm the receiver, key, and current; the private-field
arm the receiver and current.

Class bodies lowered every method with `lower_function`, so `async m() { await x }`, `*g() { yield }`,
and `static async m()` refused `await`/`yield` — while an object literal's methods, which take a
different path, already worked. A `lower_method` helper now routes a class method through the
generator machinery exactly when it is `async`, `*`, or both, the same test a `function` declaration
applies; a getter, a setter, and the constructor are never `async` or generators, so they are
unaffected. This also makes the private compound-await case reachable, since a private field appears
only inside a class method — `this.#n += await p` lands in a class async method and the receiver
survives the suspension.

## D-291

**Async arrow functions, and a closure that captures a generator or async function's local.**

Status: Accepted

An async arrow — `async x => await y` — is an async function with lexical `this`. It now lowers
through the generator machinery like any `async` form (so `await` works), but with the two things a
plain arrow also has: it does not bind its own `this`, and it may have a concise expression body.
`lower_generator` gained a `binds_this` flag — `false` for an arrow, so the outer stub does not
declare `this` but resolves it outward and captures the enclosing one, which the body then sees under
`GEN_THIS_KEY` exactly as a method's `this` does — and an `expression_body`, lowered as `return EXPR`
(its `await` suspends first, via `value_expression` + `emit_return`). There is no `async *` arrow, so
the async-generator flag is always false.

Making that work surfaced an older, broader bug: **a closure could not capture a local or parameter
of an enclosing generator or async function** — it read `undefined`, even a plain arrow, even before
any `await`. Such a variable lives on the generator object so it survives a suspension, but three
things did not account for that:

- `close_over` read the capture from the variable's raw slot, which for a generator local holds
  nothing. It now reads from the generator object — the value for a plain local, the cell for a
  shared one.
- A *shared* (mutated-and-captured) generator local needs its cell to survive a suspension too, and
  to be the thing captured so a write stays visible. `make_cell` now stores that cell on the
  generator object, and `read`/`write` go through it there, instead of in the raw slot the first
  suspension would lose.
- A generator body never ran the `hoist` pass, so a shared `var` in it was never given a cell at all
  (a parameter was, which is why only `var`s broke). It now hoists like an ordinary body — which also
  gives a generator correct `var`-before-declaration and nested-`function` hoisting.

Together these fix the forms that pervade async code: `arr.forEach(x => sum += x)` inside an async
function, `new Promise(resolve => { ... })` capturing `resolve`, and a value captured before an
`await` and read after it — each verified to return the right result under GC stress.

## D-292

**A loop's own state survives a suspension in its body, and `for await` awaits each value.**

Status: Accepted

Two bugs made `await` inside a loop — and `for await` itself — wrong, both pre-existing and newly
visible now that the runner runs async cases (D-288).

A `for-of`/`for-in` loop keeps its list and position, and `for await` its iterator and last result,
in compiler temporaries. `indexed_loop`, `lower_for_await_of`, and `async_iterator_method` wrote those
with a raw `Op::Store` but read them with `self.read` — and inside a generator `self.read` redirects
to the generator object while the raw store did not, so the two disagreed; and in any case a raw slot
does not survive a suspension. Each now uses `self.write`/`self.read` throughout, so inside a generator
the loop state lives on the generator object and survives. `for (x of xs) { await … }` kept only its
first element before — one turn, then the lost list read as exhausted — and now runs to the end;
`for await` ran zero turns (its iterator was lost immediately) and now iterates. Outside a generator
the two lower to the same raw slot access as before, so nothing else changes.

`for await` also now awaits each *value*, not only each iterator *result*. Falling back to a sync
iterable's `[Symbol.iterator]` is `CreateAsyncFromSyncIterator`, which awaits every value it yields, so
`for await (x of [p1, p2])` must bind the resolved values, not the promises (arithmetic on which gave
`NaN`). Awaiting an already-settled value — a true async iterator's, or a plain one — passes it
straight through, so the one path serves both a sync iterable and an async one.

## D-293

**A rejected `await`, and `generator.throw()`, resume the body with the throw at the suspension point.**

Status: Accepted

An `await` of a rejected promise, and `generator.throw(v)` on a suspended generator, used to settle the
async result as rejected / finish the generator and throw at the caller — neither ran a `try`/`catch`
*inside* the body (the D-249 caveat). Both now resume the body with the value thrown at the point it
suspended, so an enclosing `catch` runs and the body continues from there.

One flag carries it. The runtime sets `GEN_THROW` on the generator object before a resume that is a
throw — `async_resume_call` on a rejected await, `generator_throw` on a `.throw()` — alongside the usual
`GEN_SENT`. Each suspension point, on resume, reads and clears the flag; when it was set it raises the
sent value through `propagate`, exactly as a `throw` statement does, so the body's own handler takes it
(or, with none, it becomes the body's result). A normal resume reads the flag as absent and returns the
sent value as before.

`generator.throw()` on a generator that is finished, or not yet started (no `next` has run its body to a
`yield`), has no suspension to resume: it completes the generator and throws at the caller, as the
specification's completed/`suspendedStart` cases require. An uncaught throw — in either form — still
propagates: the body finishes with the exception, which rejects the async result or re-throws out of
`.throw()`. Verified across catch-and-continue, `finally`, a rejected `Promise.all`, a rethrow to an
outer `try`, an `Error` object's `message`, and a loop that catches each turn — each under GC stress.

## D-294

**ES modules: a graph of `import`/`export` files compiles to one program (compiler support).**

Status: Accepted

A module graph now lowers to a single program. Each module's body becomes an *init* function; the
synthetic entry (`crisol_program`, function 0) builds a registry — one exports object per module — and
calls each init in dependency order, passing the registry. An init reads its imports from the registry
and writes its exports into its own slot. **Every module lowers into one `Lowering`**, so the
`FunctionId`s come out sequential and nothing renumbers closures across modules — the one mechanical
trap a multi-unit compile usually carries just does not arise.

`lower_modules(entry)` discovers the graph breadth-first (relative specifiers, canonicalised), orders it
post-order (dependencies first), and lowers each module with `lower_module`: the registry is the init's
one parameter — reached by the grammar-illegal name `" registry"`, so a nested function captures it like
any outer binding; `this` is `undefined`, as a module's is; an imported name resolves at every read,
nested functions included, to `registry[from].name` rather than a slot or a global; and the exports are
snapshot into `registry[index]` after the body runs. Every form is handled: `export const/function/
class`, `export { a as b }`, `export default`, `export { x } from`, `export *`, and `export * as ns`;
`import` named, default, and namespace. `build_modules` reuses the single-file code generation and link,
with the entry *not* printing a completion value (a module has none) but still draining the microtask
queue, so an `await` inside a module settles.

**Deviations, recorded not hidden.** Bindings are *snapshot* at a module's end, not live — correct for
an acyclic graph, since an importer runs after its dependencies; wrong only for a value mutated and then
observed across modules, and for a circular import (the snapshot runs too late). `export *` copies with
`ObjectExtend`, which includes `default`, which the specification omits. A forward reference to an
exported function, above its own line, is not hoisted. The test262 runner still skips `module`-flagged
cases; assembling the harness as a module is the next step.

## D-295

**The test262 runner runs `module`-flagged cases.**

Status: Accepted

With the module pipeline in place (D-294), the runner no longer skips `module` cases. A module case
assembles exactly as any other — the harness (`assert.js`, `sta.js`, its includes) ahead of the test —
and that whole source is written as one module **beside the test**, so its relative `import`s resolve to
the sibling `_FIXTURE.js` modules, and compiled with `build_modules`. The build artifacts go under the
work directory rather than the checkout, and the one temp entry is removed after. The harness's
`var`/`function` declarations become the module's own top-level bindings, which the test's assertions
read; an `import` is hoisted above them, so a fixture's value is in hand before the assertions run.

Judging is shared with the script path, factored into `judge`: an async case passes only if
`Test262:AsyncTestComplete` was printed (its `$DONE` calls the `print` global and the entry drains the
microtask queue, exactly as for a script), a sync case passes on a clean exit, and exit 1 is a reported
throw — a failed assertion. Verified end to end on a synthetic case: a module importing a sibling
`_FIXTURE.js`, harness prepended, runs its `assert.sameValue` and exits 0. The corpus pass count now
includes modules; the actual run is CI's, since the runner needs a `CRISOL_TEST262_ROOT` checkout.

## D-296

**The test262 runner injects `doneprintHandle.js` for async cases.**

Status: Accepted

An `async`-flagged case calls `$DONE(err)` to report completion or failure but — by test262 convention —
does not list the harness file that defines it; the runner is expected to add `doneprintHandle.js`.
`assemble` did not, so `$DONE` was an undefined global and an async case threw a `ReferenceError` the
instant it referenced `$DONE`, counting as a failure rather than running. `assemble` now prepends
`doneprintHandle.js` whenever the case is `async`, alongside the always-present `assert.js`/`sta.js`.
Confirmed against the corpus: cases that reported "`$DONE` is not defined" or "async did not complete"
now print `Test262:AsyncTestComplete` and pass (e.g. `Promise/all/S25.4.4.1_A2.2_T1`). A runner change
only — no compiler or runtime change — so the acceptance suite is unaffected; the gain is in CI's async
count. (Lesson: running the full corpus locally to validate fills the disk — validate with a handful of
cases and let CI measure.)

## D-297

**`ToPropertyDescriptor` rejects an accessor combined with `writable`, not only with `value`.**

Status: Accepted

A property descriptor is invalid when it carries both an accessor field (`get`/`set`) and a data field,
and a data field is `value` *or* `writable`. The check tested only `value`, so `{ set, writable }` and
`{ get, writable }` slipped through and defined a property instead of throwing — the test262
`ToPropertyDescriptor` cases (`15.2.3.6-3-4` and kin) expect a `TypeError`. It now also notes whether
the descriptor carries `writable` and throws for either data field. Valid accessor and data descriptors
are unaffected, confirmed by acceptance.

## D-298

**A function carries `.length` and `.name`.**

Status: Accepted

A user function had neither property, so every test262 case checking a callback's or a declared
function's arity or name failed. Each is now a non-enumerable, non-writable, configurable own property,
`length` before `name`. The frontend records two values on each lowered function: `arity` (the
formal-parameter count before the first default or rest — ExpectedArgumentCount) and `js_name` (empty
for an anonymous function or arrow, the class name for a constructor, the bare method name for a
method). `close_over` stamps them with a new `Op::NameClosure`, lowered to `crisol_name_closure`, which
defines the two properties with the right attributes. **NamedEvaluation** is covered where the name
comes from the binding: `var f = function () {}`, `const g = () => {}`, and an object method or
anonymous property value (`{ m() {} }`, `{ a: () => 1 }`) take their binding's name — re-stamping, which
`crisol_name_closure` does idempotently (overwrite in place, not a duplicate slot). A named function
expression keeps its own name. Deviations: a getter/setter's name is the bare key rather than `"get x"`,
and NamedEvaluation through a plain assignment (`o.x = () => {}`) is not inferred.

## D-299

**`Promise.all`/`race`/`allSettled`/`any` accept any iterable, not only an array.**

Status: Accepted

The combinators are specified over the iterator protocol, so a `Set`, a generator, a string, or a
user-defined iterator are all valid inputs. `combine_promises` read the argument by index — a `length`
and `[0]`, `[1]`, … — which quietly made `Promise.all(aSet)` an empty-input fulfilment rather than a
wait on the set's promises. It now drains the argument once with `crisol_iterate` before the existing
index loop: that returns a real array for every iterable (and the value itself for an array, so an array
pays no copy), and a non-iterable raises — propagated exactly as the old array-like length check did.
The resolved value preserves iteration order. Confirmed by acceptance over a set, a generator, a string,
and `allSettled`/`race`, plus the non-iterable `TypeError`, under GC stress. Not addressed here: the
combinators still resolve each entry through the internal `promise_resolve` rather than the receiver's
`C.resolve`, so a subclass that overrides `resolve` is not yet honoured.

## D-300

**`new Map(iterable)` and `new Set(iterable)` drain their argument instead of ignoring it.**

Status: Accepted

The constructors made an empty collection and dropped the argument entirely, so `new Map([["a", 1]])`
and `new Set([1, 2])` — the usual way both are built — produced something empty. They now drain the
argument through `crisol_iterate` and insert each element with the existing `map_set`/`set_add`, so the
insertion-order and SameValueZero-dedup rules are the single implementation both the constructor and the
method share. A map requires every entry to be an object it can read `"0"`/`"1"` off (per
*AddEntriesFromIterable*, a non-object entry is a `TypeError`); a set takes each value as-is. A nullish
argument is the empty collection, so `new Map()` and `new Map(undefined)` agree. The argument is rooted
at entry — before `new_collection` allocates — because it is often a throwaway array literal the caller
no longer holds, which a collect-on-every-allocation run would otherwise reclaim before the drain (the
same discipline `make_weakref` documents). Confirmed by acceptance over arrays, a generator, a string,
dedup, and the non-object-entry `TypeError`, under GC stress.

## D-301

**`Object.fromEntries` drains the iterator protocol, not an array by index.**

Status: Accepted

`fromEntries` read its source with `elements_of` + `element_at`, so `Object.fromEntries(aMap)` — the
natural inverse of a thing that is not an array — returned `{}`. It now drains the source with
`crisol_iterate` and reads each entry's `"0"`/`"1"` with a general `Get` (so a non-array pair works
too), raising on a non-iterable as the specification's `GetIterator` does. The key is coerced with the
same `to_text` the previous code used, so string and number keys behave as before; symbol keys, which
that coercion does not produce, remain unhandled. Confirmed by acceptance round-tripping a `Map` and a
generator of pairs, plus the non-iterable `TypeError`, under GC stress.

## D-302

**`new WeakMap(iterable)` and `new WeakSet(iterable)` drain their argument too.**

Status: Accepted

For consistency with D-300, the weak constructors no longer ignore their iterable. The drain is the same
`fill_collection`, given a `weak` flag that routes the insert through `weakmap_set`/`weakset_add` —
which additionally reject a key that cannot be held weakly, so `new WeakMap([[1, 2]])` is the `TypeError`
the method already gives for `set(1, 2)`. A weak map still requires each entry to be an object. The one
drain now serves `Map`, `Set`, `WeakMap`, and `WeakSet` alike. Confirmed by acceptance populating a weak
map and set from an iterable and rejecting a primitive key, under GC stress.

## D-303

**`String.raw` is present.**

Status: Accepted

The raw-string tag was missing, so `String.raw` was `undefined` and every test262 case covering it
failed. It now reads `template.raw`, walks it with `ToLength(raw.length)`, and appends each segment's
text interleaved with the substitutions — ``String.raw`a${1}b` `` is `"a1b"`, and a raw backslash
survives (``String.raw`a\nb` `` is four characters, where the cooked form is three), which is the whole
reason the tag exists. A segment or substitution goes through `ToString`; a position with no substitution
contributes the empty string rather than `"undefined"` — the detail a naive `argument` read gets wrong —
and a symbol is a `TypeError`. The accumulator is a Rust `String`, so a collection triggered by a
`ToString` that runs user code cannot disturb it, and the template and arguments are rooted across it.
Registered with `length` 1 and `name` `"raw"`. Confirmed by acceptance — the tagged form, a direct call,
a missing substitution, an empty template, and the backslash case — under GC stress.

## D-304

**`Promise.withResolvers()` is present.**

Status: Accepted

The ES2024 convenience returning `{ promise, resolve, reject }` was missing. It builds a pending promise
with `new_promise_object` and the same `new_settling_function` resolve/reject the constructor hands its
executor, only exposed as three enumerable data properties instead of passed inward — which is what lets
code settle a promise from outside an executor without the `let resolve; new Promise(r => resolve = r)`
dance. Registered with `length` 0 and `name` `"withResolvers"`. Like the combinators it uses the
intrinsic promise rather than the receiver `this` as its constructor, so a subclass's `withResolvers`
still answers a base promise — the species limitation noted in D-299. Confirmed by acceptance: the shape,
resolving from outside, and rejecting to `catch`, under GC stress.

## D-305

**The iterator helpers — `Iterator` and a shared `%Iterator.prototype%`.**

Status: Accepted

ES2025's iterator helpers were absent — `Iterator` was `undefined`, so every `built-ins/Iterator/*`
case failed. This adds a single `%Iterator.prototype%` carrying the eager terminals
`reduce`/`toArray`/`forEach`/`some`/`every`/`find` and the lazy `map`/`filter`/`take`/`drop`/`flatMap`,
plus `[Symbol.iterator]` (returns `this`). The array-iterator and generator prototypes **reparent onto
it** — the one chain change the spec prescribes — so `[1, 2, 3].values().map(f).toArray()` and
`gen().take(2)` reach the helpers through inheritance. A lazy helper answers an object inheriting a new
`%IteratorHelperPrototype%`, whose single `next` steps the recorded chain; its `kind`/`source`/`callback`/
`limit`/`counter`/`inner`/`done` live in the helper's own non-enumerable slots, so the state survives
across calls and the collector traces it (no separate rooting needed). The eager terminals step the
source directly and run `IteratorClose` the moment the answer is settled, so `some`/`every`/`find` stop
early and a `take` over an endless generator terminates. `Iterator` itself is the abstract constructor:
a direct `Iterator()` or `new Iterator()` is a `TypeError`. Its `prototype` is linked in
`build_symbol_keyed_methods`, not `build_globals`, because the prototype is built there — it needs the
well-known `Symbol.iterator`, which is made after `build_globals` runs — so the link is deferred to where
both sides exist. The two new native tables are appended after every other table, so the `.len()`-computed
dispatch offsets self-adjust. **Deferred:** `Iterator.from` (the valid-iterator wrapper), the async
iterator helpers, and the `[Symbol.toStringTag]` accessor. Confirmed by acceptance — every helper, a
lazy filter→map→take chain, early-close, an infinite-source `take`, a generator inheriting the helpers,
and `.length`/`.name` — under GC stress.

## D-306

**`Iterator.from` — a valid Iterator for any iterable, iterator, or string.**

Status: Accepted

The `Iterator` constructor gained its one static, completing the iterator-helper surface begun in D-305.
`Iterator.from(obj)` runs `GetIteratorFlattenable` (strings allowed, unlike the `flatMap` variant):
`obj[Symbol.iterator]()` when there is one, or `obj` itself when it is already an iterator, raising a
`TypeError` for a non-iterable non-string primitive. If the resulting iterator already inherits
`%Iterator.prototype%` — an array iterator, a generator, another helper — it is returned untouched;
otherwise it is wrapped so `Iterator.from(foreign).map(f)` works. The wrapper reuses the D-305 helper
machinery with a new passthrough kind `IH_WRAP`, so no second prototype or dispatch path is needed — a
deviation from the spec's distinct `%WrapForValidIteratorPrototype%` (the wrapper reports as an Iterator
Helper), accepted for the reuse. `from` is a static on the constructor, installed where the constructor
is linked, from a third native table appended after the helper table so the `.len()`-computed offsets
still self-adjust; `length` 1, `name` `"from"`. Confirmed by acceptance — wrapping a raw iterator and
mapping it, draining an array and an array iterator, a string by code point, and the non-iterable
`TypeError` — under GC stress.

## D-307

**The Promise combinators reject, rather than throw, when the argument cannot be iterated.**

Status: Accepted

`Promise.all`/`race`/`allSettled`/`any` apply *IfAbruptRejectPromise* to a failure while obtaining or
stepping the iterator: a non-iterable argument, or an iterator whose `next` throws mid-drain, settles the
returned promise as **rejected** — it does not throw out of the combinator. `combine_promises` returned
the exception from its `crisol_iterate` drain (the D-299 behaviour), which surfaced as a synchronous
throw; it now takes the pending exception and rejects `result`, so `Promise.all(5).catch(f)` and
`Promise.allSettled(throwingIterable).catch(f)` receive the reason. This is the deviation a corpus census
surfaced as an `allSettled` "crash" (a non-zero exit from the uncaught throw). Confirmed by acceptance —
a non-iterable and a throwing iterator both route to the rejection handler; the array-input paths are
unchanged.

## D-308

**`%Iterator.prototype%` and `%IteratorHelperPrototype%` carry `[Symbol.toStringTag]`.**

Status: Accepted

`Object.prototype.toString.call` named an iterator helper `"[object Object]"` because neither prototype
had a `[Symbol.toStringTag]`. Each now has a getter — `"Iterator"` on `%Iterator.prototype%` and
`"Iterator Helper"` on `%IteratorHelperPrototype%` — installed as accessors the way `%TypedArray%`'s tag
is, so `Object.prototype.toString.call(gen().map(f))` reads `"[object Iterator Helper]"` and the bare
prototype reads `"[object Iterator]"`. The two getters live in the `ITERATOR_STATIC_NATIVES` bucket
(indices after `from`), keeping the single appended table. Deviation: the specification makes
`%Iterator.prototype%`'s tag a get/set accessor (the setter ignores prototype writes); this is get-only,
matching the engine's other tag getters. Confirmed by acceptance under GC stress.

## D-309

**`AsyncIterator` and `%AsyncIterator.prototype%` — the foundation and `toArray`.**

Status: Accepted

The async counterpart of D-305. A new `%AsyncIterator.prototype%` carries `[Symbol.asyncIterator]`
(returns `this`), a `[Symbol.toStringTag]` getter (`"Async Iterator"`), and the first async helper,
`toArray`; every async generator **reparents onto it**, so `asyncGen().toArray()` works. `AsyncIterator`
is the abstract constructor (direct construction is a `TypeError`), linked to its prototype in
`build_symbol_keyed_methods` like `Iterator`. Unlike the sync side, consumption is a promise chain:
`toArray` *drains* the async iterator — calling `next()`, awaiting the promise it answers, collecting the
value, and recursing — then resolves with the array. The drain is two native reactions
(`async_drain_step`/`async_drain_reject`) sharing one result promise and accumulator through the step
closure's non-enumerable slots, re-armed each step via `promise_then`; a non-object step or a rejected
`next()` rejects the result. Two native tables are appended last (`ASYNC_ITERATOR_NATIVES` methods +
`ASYNC_ITERATOR_INTERNAL_NATIVES` reactions/getter), so the `.len()`-computed offsets self-adjust.
Confirmed by acceptance: `toArray` over a three-value and an empty async generator resolves correctly,
the abstract constructor throws, and `Object.prototype.toString` names the prototype — under GC stress.
**Deferred:** the remaining async terminals (`forEach`/`reduce`/`some`/`every`/`find`) and the lazy async
helpers (`map`/`filter`/`take`/`drop`/`flatMap`) + `AsyncIterator.from`.

## D-310

**`AsyncIterator.prototype.forEach` and `reduce`.**

Status: Accepted

Two more eager async terminals, built on the D-309 drain. Both fully consume the iterator, so each is
`async_drain(this).then(processor)`: `forEach`'s processor runs the callback over the drained array in
order and resolves with `undefined`; `reduce`'s folds it, resolving with the accumulator, or rejecting a
`TypeError` for an empty iterator with no initial value. The processors are two more reactions in
`ASYNC_ITERATOR_INTERNAL_NATIVES`, carrying the callback (and, for `reduce`, the initial value) in their
own slots; a bad receiver or non-callable argument answers an already-rejected promise
(*IfAbruptRejectPromise*). Deviation: the callback's own result is not awaited between elements (correct
for a synchronous callback, the common case; an async callback is not sequenced) — and, because the drain
consumes fully, this shape suits `forEach`/`reduce` but not the short-circuiting `some`/`every`/`find`,
which stay deferred with the lazy helpers and `AsyncIterator.from`. Confirmed by acceptance — `forEach`
summing three values, `reduce` with and without an initial value, and the empty-`reduce` rejection —
under GC stress.

## D-311

**`AsyncIterator.prototype.some`/`every`/`find` — short-circuiting, not draining.**

Status: Accepted

Unlike `forEach`/`reduce` (D-310), these settle before the iterator is exhausted, so they cannot drain —
an endless async iterator would hang. Each steps one value at a time: pull `next()`, await it, run the
predicate, await *that*, and stop the moment the answer is decided. The three reactions
(`async_search_step`/`async_search_verdict`/`async_search_reject`) share a state bag — the iterator,
predicate, kind tag, running index, result promise, and the reactions themselves — so the walk resumes
across each promise hop; `some`/`find` settle on the first truthy verdict (with `true`/the value),
`every` on the first falsy (with `false`), and exhaustion gives `false`/`true`/`undefined`. On a hit the
source is closed (`iterator_close`, fire-and-forget — its `return()` promise is not awaited, a small
deviation). Three more reactions join `ASYNC_ITERATOR_INTERNAL_NATIVES`. Confirmed by acceptance:
`some`/`every`/`find` over a three-value async generator, **and `some` over an endless one terminating
early** (the proof the short-circuit is real), under GC stress. Still deferred: the lazy async helpers
(`map`/`filter`/`take`/`drop`/`flatMap`) and `AsyncIterator.from`.

## D-312

**The lazy async helpers begin — `AsyncIterator.prototype.map` and `take`.**

Status: Accepted

The async counterpart of the lazy sync helpers (D-305). A new `%AsyncIteratorHelperPrototype%` — which
inherits `%AsyncIterator.prototype%`, so a helper also has the terminals — carries one async `next`:
it pulls `source.next()` once, awaits it, and resolves a promise of `{ value, done }`. `map` additionally
awaits the mapper's result before yielding it; `take` counts down and closes the source when the limit is
reached. Both do exactly one `source.next()` per step (no re-pull loop), which is why they land first:
`take` over an endless async generator terminates, the proof the helper is lazy. State (kind, source,
callback, limit, counter, done) lives in the helper's own slots; each `next` builds fresh step/reject
reactions carrying the helper and the pending result promise. `map`/`take` throw synchronously on a bad
receiver or argument (they return a helper, not a promise). Five reactions and the `next`/`return`
methods join `ASYNC_ITERATOR_INTERNAL_NATIVES`; `%AsyncIteratorHelperPrototype%` is built beside
`%AsyncIterator.prototype%`. Confirmed by acceptance — `map`, `take`, an endless-source `take`, and a
`map`→`take` chain — under GC stress. Still deferred: `filter`/`drop`/`flatMap` (they re-pull across
async hops) and `AsyncIterator.from`.

## D-313

**Lazy async `filter` and `drop` — re-pulling across async hops.**

Status: Accepted

Unlike `map`/`take`, these may consume several source values before one `next()` resolves, so the pull is
factored into `async_helper_pull(helper, result)` and the step reaction re-arms it: `drop` skips its
`limit` values by re-pulling, then yields; `filter` awaits the predicate and, on a falsy verdict,
re-pulls rather than settling. A new `async_helper_filter_verdict` reaction carries the kept value and
either resolves `{ value, done }` or re-pulls. Because the pull is shared, a `filter` feeding a `take`
over an endless async generator both re-pulls past the odd numbers and short-circuits at the limit —
`nat().filter(even).take(3)` resolves `[0, 2, 4]` rather than hanging. Confirmed by acceptance: `filter`,
`drop`, and that `filter`→`take` chain, under GC stress. The async iterator helpers are now complete
except `flatMap` (nested async iteration) and `AsyncIterator.from`.

## D-314

**Lazy async `flatMap` — nested async iteration.**

Status: Accepted

The last lazy async helper, and the only one that nests. A `flatMap` helper holds a current inner
iterator (`AH_INNER`): `next` drains that inner first, and only when it is exhausted pulls the outer
source for the next value. The step awaits the mapper, then `GetIteratorFlattenable` turns its result
into the inner — the mapped value's `[Symbol.asyncIterator]()` if it has one, else its
`[Symbol.iterator]()`, so both an async-generator inner and a plain array inner flatten (a sync inner's
`next()` result is simply awaited like any other). Two reactions join the set: one receiving the awaited
mapper result (installs the inner and pulls it) and one stepping the inner (yield a value, or clear the
inner and re-pull the outer). The outer/inner pulls reuse `async_helper_pull`/`async_helper_inner_pull`.
Confirmed by acceptance: `flatMap` over an array inner (`[x, x*10]`) and over an async-generator inner,
under GC stress. **The async iterator helpers now match the sync set — only `AsyncIterator.from` and
`Iterator.concat`-style extras remain.**

## D-315

**`AsyncIterator.from` — the async counterpart of `Iterator.from`.**

Status: Accepted

The last piece: a valid async iterator for any source. `GetIteratorFlattenable` prefers the source's
`[Symbol.asyncIterator]()`, falls back to `[Symbol.iterator]()` (a sync iterable — an array, a string's
chars — is accepted and stepped the same way, since the wrapper awaits each `next()` result), and treats
a source with neither as already an iterator; a nullish or non-object non-string source throws. If the
resulting iterator already inherits `%AsyncIterator.prototype%` (an async generator, another helper) it
is returned untouched; otherwise it is wrapped with a new passthrough helper kind `AH_WRAP` that yields
each value unchanged, so `AsyncIterator.from(syncIterable).map(f)` works. `from` is a static on the
`AsyncIterator` constructor, installed where the constructor is linked. Confirmed by acceptance: `from`
over an array (then `map`), over an async generator (returned unwrapped), and the non-iterable
`TypeError`, under GC stress. **With this the iterator helpers — sync and async — are complete:
`Iterator`/`AsyncIterator` globals, both prototypes with all eleven helpers each, `from` on both, and the
`[Symbol.toStringTag]`s.**

## D-316

**`Array.fromAsync` — an array from an async (or sync) iterable.**

Status: Accepted

The async sibling of `Array.from`: it returns a promise that drains the source, **awaiting each value**
(and, with a map function, awaiting its result) before collecting, then resolves with the array. State
lives in a bag the reactions share; the drive is pull → step → await value → (await mapper) → collect →
pull, settling when the source is done, rejecting on any fault or a non-callable map function
(*IfAbruptRejectPromise*). It reuses `async_from_iterator` (D-315) to obtain the source's async or sync
iterator — so `Array.fromAsync([Promise.resolve(1), 2])`, `Array.fromAsync(asyncGen())`, and a map
function all work. Registered as an `Array` static with `length` 1. Confirmed by acceptance: an array of
promises, an async generator, and the map-function form, under GC stress. **Deviation:** a non-iterable
array-like source (`{ length, 0: … }`) is not handled yet — it rejects rather than index-walking; the
iterable path (the common case, and all previously-failing since the method was absent) is a strict gain.

## D-317

**A non-writable array `length` refuses every resize.**

Status: Accepted

An array's `length` is its element count, not a stored property — there is no slot to hang `[[Writable]]`
on — so when `Object.defineProperty(a, "length", {writable: false})` pins it, the fact is recorded in a
hidden `__fixedLength` marker (this already existed, as did the check on the `a.length = n` assignment
path). What was missing was every *other* way to resize: an index past the end (`a[5] = 9`), and the
methods `push`/`pop`/`shift`/`unshift`/`splice`. The index store now refuses to grow a pinned array the
same way a non-extensible object refuses a new slot — silently, as a non-strict write. The methods each
raise a `TypeError`: the specification has them finish by writing `length` with the Throw flag, so a call
that would change the length on a pinned array throws, and it throws *before* touching anything, leaving
the array whole. A call that would **not** change the length — `push()`/`unshift()` with no arguments,
`pop()`/`shift()` on an empty array — is the same-value write the specification allows, and passes. The
guard (`length_resize_refused`) is one marker probe, taken only by the resizing methods and only when a
rare marker is present, so the ordinary array hot path is unchanged. Confirmed by acceptance under GC
stress. **Deviation:** an *array-like* (non-array) object with a non-writable `"length"` data property is
not covered — the marker is set only on real arrays; the methods there resize as before. `splice` raises
up front rather than after shifting the tail, which a program cannot observe on an array it cannot resize.

## D-318

**Shrinking an array stops at a non-configurable element.**

Status: Accepted

`ArraySetLength` does not blindly drop elements: shrinking deletes from the top down and halts at the
first element it may not remove, leaving `length` one past it. Crisol does carry per-element attributes on
a dense array (the `__elementRules` side table, read by `element_rule`), so a non-configurable element is
representable — the truncation simply ignored them. `truncate_respecting_rules` now walks down from the
old length, lets the first non-configurable element be the floor, and truncates to there. A plain
`a.length = n` assignment keeps whatever length that leaves without complaint (a non-strict `[[Set]]`
swallows the `false` that `ArraySetLength` returns); `Object.defineProperty(a, "length", …)` surfaces the
blocked shrink as a `TypeError`, but only after the deletions above the blocked element have happened, and
after any `writable: false` on the same descriptor has been applied — the order `ArraySetLength` uses. The
fast path is preserved: an array nobody has run `defineProperty` over has no side table, so it truncates
in a single step with no per-element walk. Confirmed by acceptance under GC stress. **Deviation:** `pop`,
`shift`, and `splice` deleting an individual non-configurable element still drop it rather than throwing
(`DeletePropertyOrThrow`); only the length-shrink path consults configurability so far.

## D-319

**A throwing `done` getter is propagated, not read as a boolean.**

Status: Accepted

`drain_iterator` — the shared drain behind `Promise.all`/`allSettled`/`race`/`any`, the `Map`/`Set`/
`WeakMap`/`WeakSet` constructors, and `Object.fromEntries` — read the step result's `done` with a bare
`is_truthy(property_of(outcome, "done"))`, checking neither for an exception nor rooting across the call.
A `done` *getter* that throws therefore had its exception's bits interpreted as a boolean and the drain ran
on past it — which, with a poisoned iterator, was a crash rather than the rejection the specification
requires (`Promise.allSettled` over such an iterator must reject with the thrown error). The read now
mirrors the one for `value` directly below it, and the newer `iterator_step` helper (D-305): rooted across
the getter (user code that may allocate), checked for `is_exception()`, and returned as the answer when it
threw. So the combinators reject and the collection constructors raise, with the iterator's own error.
Confirmed by acceptance under GC stress (an `allSettled` and a `new Set` over an iterator whose `done`
getter throws). **Not fixed here (the other three census crashes, all one architectural limit):** crisol's
arrays are dense, so a length near `2^32` (`a.length = 4294967295`, `Object.defineProperties(a, {length:
{value: 2^32-2}})`) tries to materialise billions of slots, and `reduceRight` over an array-like whose
`length` is near `2^53` walks a clamped-but-still-four-billion range — both need a sparse representation,
which is a larger change than a conformance fix.

## D-321

**A bound function is named and sized.**

Status: Accepted

`Function.prototype.bind` built a callable that carried its target, bound `this`, and leading arguments,
but gave it no `name` and no `length` — both read back `undefined`, where a program (and a swathe of
test262) expects `"bound f"` and a number. It now stamps them before returning: `length` is the target's
own `length` (read as a property, a non-numeric or absent one counting as zero) less the count of bound
arguments and floored at zero; `name` is `"bound "` prepended to the target's `name` (a non-string one
counting as empty, so a nameless target yields `"bound "`). Both go on with `define_named`, which is the
function-property attribute set exactly — not writable, not enumerable, configurable — so `b.name = "x"`
is a silent no-op and `Object.defineProperty(b, "name", …)` works, matching an ordinary function. Binding a
bound function stacks the prefix and keeps reducing the length (`q.bind(null,1).bind(null)` is
`"bound bound q"` of length one). Confirmed by acceptance under GC stress. **Deviation:** a getter's or
setter's `name` is still empty rather than `"get x"`/`"set x"` — that is a separate fix in the frontend's
accessor lowering, not the runtime, and is left for its own decision.

## D-320

**An accessor is named `"get x"` / `"set x"`.**

Status: Accepted

The deviation D-321 left: a getter or setter from an object literal or a class body read back with an
empty `name`. An accessor function is always anonymous, so `NamedEvaluation` is the only name it ever
gets — `"get "` or `"set "` before the property key. The fix turned out to belong in the runtime, not the
frontend as D-321 guessed: `crisol_define_accessor` is the single entry both the literal and the class
forms reach (via `Op::DefineAccessor`), and it already holds the key and the anonymous functions. It now
stamps the name there, with `define_named` for the function-property attributes (not writable, not
enumerable, configurable). Crucially this is *not* done on the `Object.defineProperty` / `__defineGetter__`
path (`define_accessor`), where the supplied function keeps whatever name it already had — so
`Object.defineProperty(o, "x", {get: named})` leaves `named.name` alone, as the specification requires.
Confirmed by acceptance under GC stress (a literal's getter/setter, a class's prototype and static
getters, and a `defineProperty` getter that keeps its own name). **Deviation:** a *computed* accessor
(`{get [k]() {…}}`) is not named yet — that path (`crisol_computed_define_accessor`) must render the key,
including the bracketed form a symbol takes, which is left for when computed-method naming is done too.

## D-322

**`Object.assign` propagates a throwing source getter and a refused write.**

Status: Accepted

The copy loop read each source value with `crisol_property_load` and passed it straight to the store
without checking it — so a source getter that threw had its exception copied across as if it were an
ordinary value, and `Object.assign` returned normally where it should have thrown. It now reads the value
first, returns it when it is an exception (the same unchecked-load slip D-319 fixed in the iterator
drain), and only then does the write — which is also the specification's order, `Get` before `Set`. The
`refuses_assignment` check (read-only property, or a new property on a non-extensible target — both a
`TypeError`, since `Object.assign` uses the throwing form of `Set`) now runs after the read rather than
before, so a source getter's throw wins over a target refusal, as the step order requires. The value is
rooted across the store, which a shape transition can make allocate. `{ ...src }` spread was already
correct (`crisol_object_spread` checked the load); this brings `assign` in line. Confirmed by acceptance
under GC stress: a throwing source getter, a read-only target, a non-extensible target, and an ordinary
multi-source copy.

## D-323

**A computed accessor is named from its key.**

Status: Accepted

D-320 named the non-computed accessors; this is its computed sibling, `{get [k]() {…}}` and
`class { get [k]() {…} }`, in the same runtime spot — `crisol_computed_define_accessor`, which already
holds the key as a value. A new `computed_key_name` renders that value the way `NamedEvaluation` does: a
string key as itself, a numeric key as its text (`number_text`), and a symbol key as `"[description]"` —
empty for a symbol with no description, which is the specification's `[[Description]]`-undefined case. The
rendered key goes through the same `name_accessor` D-320 uses, so a computed getter reads back as
`"get pq"`, a symbol one as `"get [tag]"`. Confirmed by acceptance under GC stress (a computed string-key
accessor, a symbol-key accessor, and a class computed accessor). **Deviation:** a computed *method*
(`{[k]() {…}}`) is still unnamed — the runtime cannot tell a method shorthand from a data property
`{[k]: fn}`, so naming it needs the frontend to signal the method case (a new op carrying the key),
which is left for its own decision, together with the non-computed method path if that proves to want it.

## D-324

**A computed method is named from its key.**

Status: Accepted

The deviation D-323 named: a computed *method* (`{ [k]() {…} }`, `class { [k]() {…} }`) and an anonymous
function value under a computed key (`{ [k]: function () {} }`) read back with an empty name. The runtime
cannot do this — a computed store carries only an object, a key, and a value, and cannot tell a method
shorthand or an anonymous-function value (both of which `NamedEvaluation` names) from an arbitrary
function stored under a computed key (which it must not rename). Only the frontend knows, syntactically,
which it is. So this adds one IR op — `NameComputed { closure, key }` — threaded through the ir
(`operands`/`can_collect`/display), codegen (a new `crisol_name_computed` import), and the runtime (the
function of that name, which renders the key with the same `computed_key_name` D-323 added and reuses
`crisol_name_closure`'s in-place overwrite, leaving the `.length` the frontend already stamped). The
frontend emits it exactly where `NamedEvaluation` applies — a computed property whose value is an
anonymous function (`anonymous_function_arity` is `Some`), for the object literal's generator and
non-generator paths, and for a class body's instance and static computed methods (named at close-over
time, before a static one is parked). A named function value keeps its own name; a non-function value is
untouched. Confirmed by acceptance under GC stress, and by the codegen symbol-table test and the frontend
corpus snapshot (unchanged). **Deviation:** a computed *field* with an anonymous value (`[k] = () => {}`)
is still unnamed — field `NamedEvaluation` is a separate path from the method/value one fixed here.

## D-325

**Every length-changing array method throws on a non-writable length — even when it would not change it.**

Status: Accepted

D-317 refused `push`/`pop`/`shift`/`unshift`/`splice` on a non-writable-length array *only when the call
would change the length*, letting the no-op calls through as "same-value writes." That was the wrong
model. Those methods write `length` with `[[Set]]`, and `[[Set]]` on a non-writable data property returns
false **whatever the value** — the SameValue exception that lets `a.length = a.length` succeed lives in
`[[DefineOwnProperty]]` (`ValidateAndApplyPropertyDescriptor`), which only the `a.length = n` *assignment*
path uses, not the methods. So `[].pop()` on an empty non-writable-length array, `push()`/`unshift()` with
no arguments, and a no-op `splice` all throw, and test262 asserts exactly that
(`pop/set-length-zero-array-length-is-non-writable`). The fix drops the `changes_length` condition:
`length_resize_refused` is now just the `__fixedLength` marker check, so any of the five methods on a
locked array is a `TypeError`. The `a.length = n` assignment path (D-318) keeps its same-value allowance,
which is the correct asymmetry. Confirmed by acceptance under GC stress (no-op `push`/`pop`/`unshift`/
`splice` on a pinned array all throw). **Not addressed:** `splice`'s own `@@species`-created result object
with a non-configurable `"0"` (`CreateDataPropertyOrThrow`) — a separate, species-specific path.

## D-326

**An in-place array mutator throws on a frozen array instead of rewriting it.**

Status: Accepted

`sort`, `reverse`, `fill`, and `copyWithin` wrote their elements through the *raw* element store
(`heap.set_element`, or `indexed_set`'s in-bounds branch), which does not consult writability — so on a
frozen array they did not merely fail to throw, they silently **rewrote** it, corrupting an object the
program had locked. The specification writes each element with the Throw flag, so a non-writable element
in the written range is a `TypeError`. A shared `elements_write_refused(object, start, end)` now guards
each: `sort`/`reverse` over the whole array, `fill` over its `start..end`, `copyWithin` over its
destination run — raised before any element is written (for `sort`, after the comparator has run; for
`copyWithin`, after the source reads), so the array is left whole. The guard is range-precise, so a
non-writable element *outside* the written range does not block the write, and it keeps a fast path: an
array with no per-element rule table answers in one probe, so the ordinary in-place sort pays nothing.
Confirmed by acceptance under GC stress (all four throw on a frozen array and leave it unchanged, an
unrestricted array still sorts, and a `fill` clear of a non-writable element still writes). **Deviation:**
an *array-like* (non-array) receiver with a non-writable indexed property is not covered — these walk it
through the slot path, which refuses the write silently rather than throwing, as it did before.

## D-327

**`RegExp.prototype[Symbol.match]` reads `flags`, not the `global` accessor.**

Status: Accepted

`Symbol.match` chose its global-vs-single shape by reading the `global` accessor directly. The
specification reads `ToString(Get(rx, "flags"))` and looks for `g` in the string — a difference that is
observable two ways: a `flags` getter that throws must propagate (it was swallowed, because the `global`
read never touched it), and a matcher that reports one thing on `flags` and another on `global` must be
read by `flags`. It now reads `flags`, returns it when it is an exception, and takes `global` from whether
the flags string contains `g`. For an ordinary pattern `flags` and `global` agree, so matching is
unchanged. Confirmed by acceptance under GC stress (an ordinary global match, a non-global match, and a
throwing `flags` getter that now propagates). **Deviation / not done here:** the rest of the RegExp
`Symbol.*` error-propagation cluster — `Symbol.replace`/`Symbol.search`/`Symbol.matchAll` swallowing a
throwing `lastIndex`/`flags`/`exec` — needs an error channel threaded through shared helpers that return a
bare `f64` (`last_index_of`) or walk intricate paths (`replace_using_pattern`); it is left for a focused
pass rather than bolted on.

## D-328

**`RegExp.prototype[Symbol.search]` propagates a throwing `lastIndex`.**

Status: Accepted

Continuing D-327's thread: `last_index_of` — the helper `Symbol.search` and `Symbol.match` use to save,
compare, and restore `lastIndex` — returned a bare `f64` through `property_number`, whose `as_number()`
turns a thrown exception into `None` and then `0.0`. So a `lastIndex` getter that threw was swallowed
rather than propagated, where the specification's `Get(rx, "lastIndex")` is a `?`-guarded step. The helper
now returns `Result<f64, u64>` — reading the property, returning the exception as `Err`, and otherwise the
same "number or zero" it gave before — and its three callers (`Symbol.search`'s save and restore, and
`Symbol.match`'s empty-match step) propagate the `Err`. Behaviour is identical for an ordinary pattern
whose `lastIndex` is a plain number; only the throwing-getter case changes. Confirmed by acceptance under
GC stress (an ordinary search, and a `lastIndex` getter that throws, which now propagates). **Still not
done:** `Symbol.replace`/`Symbol.matchAll` error propagation, which runs through the larger
`replace_using_pattern` and species machinery — a separate focused pass.

## D-329

**An array length past the dense limit is recorded, not materialised.**

Status: Accepted

An array's length *is* its dense element count (`heap.element_count`), so there was no way to have a length
larger than what the array held: `a.length = 4294967295` ran `set_element(4294967294, EMPTY)` and tried to
allocate four billion holes. That is a crash, not a `RangeError` a test could catch, and it took out the
whole class of tests that set a near-`2^32` length and read it back (`push/S15.4.4.7_A3`,
`Object/defineProperties/15.2.3.7-6-a-150`). The real fix — a logical length in the GC cell — is a change
to the collector's object model and far too broad; so this records the length **beside** the array instead,
as a hidden `__sparseLength` ([`SPARSE_LENGTH`]) set only when the length exceeds `DENSE_ELEMENT_LIMIT`, and
makes `indexed_length` and the `length` *getter* report the larger of the dense count and that record. One
`resize_array` helper now backs both length-set paths (the `a.length = n` assignment and the
`Object.defineProperty` length): materialise when small, record when huge, and forget the record when a
later length falls back within the dense part. `push` gained the `RangeError` its final length write owes
when the new length would pass `2^32 - 1` (the pushed element is written first, so it survives the throw).
`indexed_set_length` maintains the record so a push whose high index landed in a slot still reports the
right length.

Chosen over: **(a)** a logical-length field in the GC cell — correct and general, but a rewrite of the heap
object model with GC and shape-sharing fallout, unjustified for a handful of huge-length tests; **(b)**
storing `length` as an ordinary property — the "two lengths at once" bug the array code already carries a
warning about, where the stored length and the element count disagree and each reader consults whichever it
happens to. This keeps `indexed_length` the single authority (the record only ever *raises* the answer above
the dense count, never lowers it), and an ordinary array never carries the record, so its shape and the
existing 462 acceptance cases are untouched. **Deviations:** a method that iterates the dense part
(`map`, `forEach`) sees only what is materialised, not the logical length — correct is impossible anyway, as
a `2^32`-length array cannot be walked; shrinking a recorded length does not delete the high *slots* it ran
past (they were already named-property stores, not elements); and the array-like `reduceRight`-over-`2^53`
case is untouched (it is the separate non-array `indexed_length` clamp, left for its own pass).

## D-330

**An array-like's length caps at 2^53-1, and its absent indices are holes.**

Status: Accepted

The length D-329 left for its own pass. `LengthOfArrayLike` is `ToLength(Get(O, "length"))`, which caps at
`2^53 - 1`; `indexed_length` clamped an array-like's length to `u32::MAX` instead — "a length no array can
exceed", true for an array but not for an array-like, which is an ordinary object and not bound by the array
index space. A top-down method over one near the integer limit
(`reduceRight/length-near-integer-limit`: elements at `MAX_SAFE_INTEGER - 1` and `- 3`) then started four
billion indices *below* its first element and walked down to it — a timeout, where the specification's walk
throws in three steps. The clamp is now `MAX_SAFE_INTEGER`. A full bottom-up iteration of such a length is
still infeasible, but `u32::MAX` never made that terminate either (four billion is a timeout too), and no
test asks for one — `reduce` has no matching test precisely because bottom-up cannot finish. Fixing the
clamp exposed a second gap in the same path: `element_is_hole` answered `false` for *every* array-like index
(it only knew the dense `EMPTY` marker), so the hole-skipping methods folded each absent index of an
array-like in as `undefined` instead of stepping over it — `reduceRight` processed the hole between the two
present elements. Its array-like arm now asks `indexed_has` (the proto-walking `HasProperty` the
specification uses), which fixes `reduceRight`, `reduce`, `forEach`, `map`, and the rest at once; the dense
arm is byte-for-byte unchanged, so an ordinary array is untouched. That exposed two further cases that reach
the same arm and are *not* holes, which the regression caught: a **boxed string** — `every.call("abc", …)`
folds three characters — whose code units `indexed_has` missed because `in` (`crisol_in`) did not look
through the wrapper's `__primitive` to the text (now it does, which also makes `0 in new String("abc")`
true); and a **typed array**, whose elements live in a byte buffer rather than the `Value` vector and which
has no holes at all, so its arm short-circuits to "present". **Deviations:** a bottom-up method over a
`2^53`-length array-like still cannot finish (inherent, untested); and a method that *materialises* a result
sized to such a length would exhaust memory — but that was already true under the `u32::MAX` clamp (four
billion is no more allocatable than nine quadrillion), and no test constructs one.

## D-331

**An error carries the `cause` from its options bag.**

Status: Accepted

The ES2022 second argument to the error constructors — `new Error(message, { cause })` — was ignored, so
`.cause` read `undefined`. `make_error` (which every non-aggregate error type shares) and
`make_aggregate_error` (whose bag is the third argument) now run `InstallErrorCause`: when the options
argument is an object with an own `cause`, it is copied onto the error as a **non-enumerable** `cause`,
exactly as `message` is. "When present" is the test the specification makes — `new Error("x")` and
`new Error("x", {})` leave `cause` absent, while `new Error("x", { cause: undefined })` defines it — so the
check is presence, not truthiness. **The GC-stress run earned its keep here:** the options bag, held only
in the constructor's frame, was collected during `build_error_object`'s allocation before the cause was
read, so `cause` came back `undefined` under stress though the ordinary run was green; rooting `options`
across the build fixed it. **Deviation:** `cause` is read from the bag's own data slot, so a `cause`
*accessor* is not invoked — the value form (`{ cause: x }`) is what the language and the tests use.

## D-332

**`Symbol.toPrimitive` governs an object's coercion.**

Status: Accepted

`ToPrimitive` ran straight to `valueOf`/`toString`, ignoring `@@toPrimitive` — so an object that defines it
coerced by the wrong rule. A shared `symbol_to_primitive(value, hint)` now runs the first step: if the
object has a callable `Symbol.toPrimitive`, call it with the hint and demand a primitive (a thrown error or
a non-primitive return is propagated as the specification requires), and only in its absence fall to the
ordinary order. The three `ToPrimitive` entry points pass the hint the specification assigns: the
`valueOf`-first path (`coerce_primitive`, used by `ToNumber`) passes `"number"` or `"string"` by its
existing flag; the string path (`to_primitive_text`, used by `String(x)` and templates) passes `"string"`;
and the `==` path (`to_primitive`) passes `"default"`. The two no-throw paths keep their contract — a
throwing `@@toPrimitive` there falls through rather than raising — while `coerce_primitive` propagates it.
**The GC-stress run caught two rooting holes** this surfaced: the just-found `@@toPrimitive` method was
collected across the `new_string(hint)` allocation (rooted now); and `Array.prototype.at` did not root its
receiver across the argument coercion, which now runs user code, so the array was collected mid-call and
the read answered `undefined` — `at` roots it now. **Deviations:** arithmetic on an object stays `NaN` by
this engine's own deliberate choice (`crisol_add`), so `@@toPrimitive` is not consulted there, and `Number(x)`
follows the same `to_number` path; the number hint reaches `@@toPrimitive` through the `coerce_number`
builtins (`at`, `slice` bounds, …), other callers of which may still want the same receiver-rooting audit `at`
just got.

## D-333

**`JSON.parse` applies a reviver.**

Status: Accepted

The second argument was ignored, so `JSON.parse(text, reviver)` returned the parsed document untouched.
It now runs `InternalizeJSONProperty`: when the reviver is callable, the parsed value is placed on a
synthetic root under the key `""` and walked bottom-up — each nested element first (an array by index as a
string, an object by its own enumerable names, snapshotted before the walk), then `reviver(key, value)`
with `this` the holder, whose result replaces the property or, when `undefined`, deletes it. A reviver that
throws propagates. **The GC-stress run found the bug that made this look done when it was not:** `json_parse`,
unlike most builtins, takes no `live_values` guard, so the `reviver` — held only in its frame — was collected
during `from_json`'s allocation of the parse tree, and `is_callable` then read it as absent and skipped the
walk entirely; the ordinary run passed because nothing collected it. Rooting `reviver` across `from_json`
fixed it, and the walk itself roots the holder, key, value, and each revived result across its own
allocations and user calls. **Deviation:** the walk runs on the freshly parsed tree, which has only plain
data properties, so it does not attempt the specification's general `HasProperty`/`DefineOwnProperty` dance
that a reviver mutating the tree mid-walk could otherwise observe.

## D-334

**`new Date(string)` parses the string.**

Status: Accepted

The one-argument `Date` constructor ran `ToNumber` on its argument unconditionally, so a string — the common
`new Date("2020-01-02T03:04:05Z")` — became `NaN` and every such date was `Invalid Date`, even though
`Date.parse` and its `parse_iso_date` already understood the format. The constructor now follows the
specification's one-argument path: a `Date` argument is copied by its stored time directly (before any
coercion); otherwise `ToPrimitive` decides, and a resulting **string is parsed** as a date through the same
`parse_iso_date`, while anything else is `ToNumber`'d as a time value. `given` is rooted across `ToPrimitive`
— which may run a `valueOf` — because this constructor, like a few others, takes no `live_values` guard, the
recurring shape of the GC-stress bugs this run surfaced. **Deviations:** `parse_iso_date` is the same
simple-form parser `Date.parse` carries (no timezone offsets like `+05:00`, no RFC-2822 / locale strings),
so this widens where strings are *accepted* to exactly where `Date.parse` already did, no further.

## D-335

**`JSON.stringify` applies an array replacer as a key allowlist.**

Status: Accepted

The second argument was ignored. An *array* replacer is now read into an ordered, de-duplicated list of
property names — each element that is a string or a number (a number as its text) — and threaded through
`to_json`: an object serializes exactly those names, in that order, and a name the object lacks reads
`undefined` and is dropped. The list applies to every object in the structure (it is passed down the
recursion unchanged), while array elements are serialized as they are, never filtered — which is the
specification's split between `SerializeJSONObject`'s PropertyList and `SerializeJSONArray`. This path runs
no user code of its own (a listed key is read with the same property load the default walk already uses),
so it carries none of the function-replacer's rooting weight. **Not done:** a *function* replacer, which
would have to call back per property with the holder and key (the serialization mirror of the D-333 reviver,
needing `to_json` to thread a holder/key and an exception channel) — `json_allowlist` returns `None` for it,
leaving every key to serialize, so a function replacer is inert rather than wrong.

## D-336

**`JSON.stringify` serializes what `toJSON` returns.**

Status: Accepted

`to_json` serialized every object by its own shape, so a value with a `toJSON` method — `Date` chief among
them — was ignored, and `JSON.stringify(new Date())` was `"{}"` rather than the ISO string. `to_json` now
takes the property key and, as its first step (`apply_tojson`), replaces an object that has a callable
`toJSON` with `toJSON(key)`'s result before dispatching on it; a `Date`'s returns its ISO string, a custom
one may return anything, and a throwing one propagates. Three changes made that fit: the key is threaded
into the recursion (an array element's is its index as a string, an object property's is its name, the top
value's is `""` — the holder the specification wraps it in); the error channel became `Result<…, u64>` so a
thrown `toJSON` — and the cycle `TypeError`, now raised at its site — travels out as the exception rather
than a bare marker; and because a `toJSON` can return a **fresh** object outside the rooted input graph, the
value is rooted across each child's key-string allocation and recursion (the GC-stress run confirmed a
`toJSON` returning `[1, 2]` survives). **Not done:** a *function* replacer, the one remaining `JSON`
callback, which needs the same per-property call threaded with the holder (`json_allowlist` still returns
`None` for it, so it stays inert); and the `space` argument is still a number only, not a string pad.

## D-337

**`JSON.stringify` applies a function replacer.**

Status: Accepted

The last of the `JSON` callbacks. Building on D-336's restructured `to_json` — which already threaded the
key, carried an exception channel, and rooted across user calls — the per-property hook (`apply_json_hooks`)
now, after `toJSON`, calls a callable replacer as `replacer(holder, key, value)` and serializes what it
returns, dropping the property when that is `undefined`. This needed the holder threaded alongside the key
(a child's holder is the array or object it sits in; the top value's is a wrapper object that holds it under
`""`, created only when a function replacer is actually present, so the no-replacer path allocates nothing
extra), and both the holder and the replacer rooted across every call. A throwing replacer propagates
through the same channel. The array form stays the allowlist of D-335 — `json_allowlist` answers `None` for
a function, so `JSON.stringify(x, fn)` takes the function path and `JSON.stringify(x, ["a"])` the allowlist,
never both. With this the `JSON` callbacks are complete: parse reviver (D-333), stringify array replacer
(D-335), `toJSON` (D-336), and function replacer. **Still not done:** the `space` argument as a string pad
(it is a numeric indent only).

## D-338

**A proxy cannot lie about a non-extensible target's prototype or its extensibility.**

Status: Accepted

Crisol already enforced the proxy invariants whose check it had wired through `crisol_builtins`'s
`checked_*` helpers — `get`, `set`, `has`, `deleteProperty`, `isExtensible` — but two traps returned their
answer unchecked: `getPrototypeOf` and `preventExtensions`. `getPrototypeOf` now rejects a non-object,
non-null answer, and, when the target is not extensible, requires the answer to be the target's actual
prototype (`SameValue`, which for objects and null is identity) — because code uses `getPrototypeOf` to
reason about a shape that can no longer change, and a lie there is unsound everywhere. `preventExtensions`
now throws when the trap claims success while `IsExtensible(target)` is still true, so a sealed-looking view
cannot sit over an object that can still grow. Both are abi-only, inline checks using the `is_extensible`
and `object_get_prototype` the no-trap paths already call. **Deliberately split off:** the *property*-trap
invariants — `ownKeys`, `getOwnPropertyDescriptor`, `defineProperty` — whose checks need either an error
channel threaded through handlers that currently return `Option`/`u64` without one, or a descriptor-object
→ `Property` parse (D-339); and `setPrototypeOf`, whose trap crisol does not invoke at all yet.

## D-339

**A proxy's `getOwnPropertyDescriptor` answer must agree with its target.**

Status: Accepted

`proxy_descriptor` returned the trap's answer unchecked. It now holds it to the target. The answer must be
an object or `undefined`; then it is compared against the target's own descriptor (read with the same
`object_own_descriptor` the no-trap path uses): a trap that answers `undefined` cannot hide a target
property that is non-configurable; a trap that answers a descriptor cannot invent a property the target
lacks when the target is non-extensible, nor mark a descriptor non-configurable unless the target backs it
with a non-configurable property of its own. These are the common clauses of `[[GetOwnProperty]]`'s
invariant — enforced inline (abi-only, no new plumbing), using the `is_extensible` and the descriptor's
`configurable` flag. Hiding an ordinary (configurable) property is still allowed, as it must be.
**Not covered:** the full `IsCompatiblePropertyDescriptor` reconciliation (writable/value agreement between
the reported and target descriptors), which would want the descriptor-object → `Property` parse D-338
flagged. **Still open for the property traps:** `ownKeys` (its check, `checked_own_keys`, is ready, but the
`own_keys` helper that would carry the throw is called in many places with no error channel) and
`defineProperty` (needs `IsCompatiblePropertyDescriptor` built from scratch).

## D-340

**A proxy's `setPrototypeOf` is invoked, and agrees with a non-extensible target.**

Status: Accepted

D-338 flagged that crisol never invoked the `setPrototypeOf` trap: `Object.setPrototypeOf`, `Reflect.setPrototypeOf`
and the `__proto__` setter all funnelled through `set_prototype_of`, which read and wrote the object's own
prototype slot directly — on a proxy that bypassed the handler entirely. `set_prototype_of` now detects a proxy
(via `proxy_parts`, after the object-or-null type guard that the specification places ahead of `[[SetPrototypeOf]]`)
and routes to a new `proxy_set_prototype`: revocation faults; an absent trap re-parents the target (which may itself
be a proxy); a present trap is called with `(target, proto)`, a falsy answer is a `false` status, and a truthy answer
on a **non-extensible** target must name the prototype the target already has (`SameValue`, read with the same
`object_get_prototype` the no-trap path uses) — the mirror of `getPrototypeOf` (D-338). The three entries already
disagreed about a refused write (`Reflect` reports `false`; the other two throw), so the shared helper's `Err` grew
from a bare `&'static str` into `SetPrototypeError::{Refused(&str), Thrown(u64)}`: `Refused` carries the status-false
message the faulting entries throw, `Thrown` carries a proxy's already-pending exception (a revoked handle, a trap
that threw, or the invariant) so it reaches all three unchanged. The ordinary (non-proxy) refusals — cycle,
non-extensible — moved from `Err(&str)` to `Err(Refused(&str))` with identical outcomes.

Rejected: routing the proxy check in each of the three entry points instead of the shared helper (three copies of
the same dispatch, and each already computes the handle the helper takes); and widening `Ok(false)` to mean both
"wrong-type, ignored" and "status false" (the `__proto__` setter must stay silent for the first and throw for the
second, so they cannot collapse). **Still open for the property traps:** `ownKeys` and `defineProperty`, as D-339
records — this closes the prototype traps, leaving only those two unchecked.

## D-341

**A proxy's `defineProperty` answer must agree with its target.**

Status: Accepted

`proxy_define` called the trap and threw only when it answered falsish; a truthy answer was taken on faith. It now
holds a truthy answer to the target, the mirror of `getOwnPropertyDescriptor` (D-339) read from the writing side.
Using the same `object_own_descriptor` the no-trap path takes and the `descriptor_flag` helper `Object.defineProperty`
already uses, after a truthy trap result it reads the target's own descriptor and whether the incoming descriptor pins
the property non-configurable, then rejects three lies: adding a property to a **non-extensible** target; reporting a
**new** property as non-configurable (one the target lacks and so could never later remove); and pinning as
non-configurable a property the target **still lets be reconfigured**. The target descriptor's `configurable` flag is
read immediately (before any further allocation can move the unrooted descriptor object), the same rooting shape D-339
uses. Abi-only, inline, no new plumbing — `proxy_define` already returns `u64`, so `raise` is the channel.

**Deviations.** The full `IsCompatiblePropertyDescriptor` reconciliation (value/writable/get/set agreement between a
redefinition and an existing non-configurable target property) is still not covered — the same parse D-339 deferred.
And `Reflect.defineProperty` reports an invariant violation as `false` rather than re-throwing: it wraps
`object_define_property` in `swallow_exception` (the pre-existing way it turns `Object`'s throw into a boolean), which
cannot tell a status-false refusal from a thrown invariant. `Object.defineProperty` — the entry test262 exercises for
these invariants — throws correctly. **Still open:** `ownKeys`, whose `own_keys` helper returns `Vec<String>` to many
callers with no error channel and no symbol support — the one property trap left unchecked.

## D-342

**A proxy may not report or define a descriptor its target's frozen property would reject.**

Status: Accepted

D-339 (`getOwnPropertyDescriptor`) and D-341 (`defineProperty`) each covered the structural invariants — presence,
extensibility, configurability — but both deferred the full `IsCompatiblePropertyDescriptor` reconciliation: whether a
descriptor reported for, or defined on, a **non-configurable** target property actually agrees with it. That check
already existed, unused by the proxy paths: `crisol_builtins::validate_and_apply` is the spec's
`ValidateAndApplyPropertyDescriptor` written out, and the proxy target wrapper's `own_property` already yields the
target's current property as a `Property`. This wires the two together. A new `partial_descriptor_of` reads a descriptor
object into the `PartialDescriptor` the validator takes — the same present-vs-absent field reading `Object.defineProperty`
does — and both `proxy_descriptor` and `proxy_define`, when the target property exists and is non-configurable, call
`validate_and_apply(Some(&current), &partial, is_extensible(target))` and throw on `Err`. A configurable property accepts
any change, so the check is skipped there (the validator would return `Ok` regardless). This catches a trap that changes
the value of a frozen (non-configurable, non-writable) property, re-widens its writability, or swaps its kind — the
asymmetric rules that live in one place so the target and its proxy cannot disagree about them.

Rejected: hand-rolling the reconciliation inline (it is exactly `validate_and_apply`, and a second copy would be a second
thing to keep in step with the spec). Reuses D-339/D-341's rooting discipline — `is_extensible` first, then the partial,
then the current property, with the pure validator last so no allocation sits between building a descriptor and reading
it. **Deviation retained:** `getOwnPropertyDescriptor` does not run `CompletePropertyDescriptor` on the reported
descriptor first, so an omitted `enumerable`/`writable` is read as absent rather than completed to `false` — the
value/kind/writable mismatches test262 exercises are caught; a reported descriptor that omits a field a non-configurable
enumerable property fixes is not. `Reflect.defineProperty` still reports a violation as `false` (D-341). **Still open:**
`ownKeys` — the one property trap left unchecked, as D-341 records.

## D-343

**A proxy trap that is present but not callable is a `TypeError`.**

Status: Accepted

`proxy_trap` — the engine's `GetMethod` for a handler — collapsed two of the spec's three answers into one:
`is_callable(method).then_some(method)` returned `None` both for an **absent** trap (`undefined`/`null`, which forwards to
the target) and for one **present but not a function** (which the spec faults). A handler written `{ get: 5 }` was
treated as a pass-through rather than the error it is. It now returns `Result<Option<u64>, u64>`: `Ok(None)` absent,
`Ok(Some)` callable, and `Err(bits)` for a present-non-callable (a raised `TypeError`) or a `[[Get]]` on the handler that
itself threw (a handler that is a proxy — previously swallowed to `None` and silently forwarded). The ten property and
prototype traps propagate the `Err`; `ownKeys` keeps the old non-throwing lookup inline, because it still has no error
channel back to `own_keys`'s many callers (its invariant is deferred, D-341). Apply/construct are unaffected — crisol has
no `Trap::Apply`/`Construct`, so callable proxies take a different path.

Rejected: having `proxy_trap` set the pending exception and return `None` — the caller could not then tell "forward" from
"a throw to propagate", and `ownKeys`'s path would strand the pending exception. Found by a test262 sample, where every
`trap-is-not-callable` case across the traps failed.

## D-344

**`in` and `delete` on a trap-less proxy must root it across the dispatch.**

Status: Accepted

`crisol_in` and `crisol_delete` are the `in` and `delete` operators, lowered to direct calls — so unlike an
`Object.*`/`Reflect.*` builtin, whose arguments the invoker roots, their operand arrives unrooted. Both extracted
`(target, handler)` from the proxy and called `proxy_has`/`proxy_delete`, which read the handler for a trap — a `[[Get]]`
that allocates. Under GC stress the unrooted proxy, and the target reachable only through it, were collected during that
read, so the no-trap forward ran against a freed object and answered wrong (`'a' in new Proxy({a: 1}, {})` was `false`).
Both now root `[object, target, handler]` across the dispatch; the `PropertyKey` owns its text (`Arc<str>`) and needs
none. The builtin-dispatched traps were already safe — this closes the two operator paths.

Rejected: rooting inside `proxy_has`/`proxy_delete` — too late, since the target can be freed before the call, being
reachable only through the unrooted proxy the caller still holds. Discovered while writing the D-343 forward test (the
pre-existing failure it surfaced was not D-343's change — the forward body is byte-identical).

## D-345

**`RegExp.prototype` exposes its flags as accessor getters.**

Status: Accepted

Picked from a test262 sample (the runner at `cli/tests/test262.rs` against `scam-repo/test262`, which reports what *ran
and then threw* — the actionable conformance signal), where the single largest cluster was `RegExp.prototype` getters
answering "cannot read a property of undefined": crisol kept `source`/`flags`/`global`/… as per-instance **data**
properties, so `getOwnPropertyDescriptor(RegExp.prototype, 'flags').get` was `undefined` and every `name`/`prop-desc`/
`this-val-invalid`/`cross-realm` case failed. `RegExp.prototype` now carries the ten as **accessor** getters
(`REGEXP_GETTER_NATIVES`), with the spec's `this`-handling: the bare prototype answers `"(?:)"` / `""` / `undefined`;
`get flags` is brand-less and composes the string in canonical order `dgimsuvy` through `[[Get]]` (so it works on the
prototype and any object); `get source` and each individual flag getter fault on a non-RegExp, and answer `undefined`/
`"(?:)"` on the prototype. The getter group is appended **after every existing native table** so no earlier index in the
shared `crisol_closure_code` space moves (the same discipline D-305 records), with a `regexp_getter_natives_base()`
helper shared by the dispatch and the install; installed via the existing `install_accessor`, named `"get <flag>"` once
reachable on the prototype.

Scoped deliberately: **instance data properties are kept.** An instance's own `global`/`source`/`flags` shadows the
prototype getter, so `/x/g.global` and the engine's internal `property_of(this, "flags")` readers are untouched — zero
risk to the existing behaviour and no instance-shape change. The brand is therefore a duck-type (own `flags`/`source`
slot stands in for `[[OriginalFlags]]`), which the `this-val-invalid` cases (`{}`, `[]`, `arguments`, a function) all
fail correctly; a hand-built faker carrying those own properties would pass, which no test exercises. **Deviations:**
an instance still owns enumerable flag data properties (so `Object.keys(/x/g)` is non-empty, and `/x/ig.flags` returns
the stored order rather than canonical — both pre-existing); and `get source` returns the stored pattern rather than
`EscapeRegExpPattern`'s escaped form. Fully removing the instance data properties (hidden `[[OriginalFlags]]`/
`[[OriginalSource]]` slots + a real brand in `INTERNAL_PROPERTIES`) is the follow-up that would close those.

## D-346

**`ToString` of a string-method argument faults on a symbol.**

Status: Accepted

Another test262-sample cluster: `'abc'.padEnd(10, Symbol())` and the `searchString` of `indexOf`/`lastIndexOf`/
`includes`/`startsWith`/`endsWith` must throw a `TypeError`, because `ToString` of a symbol does. The receiver's
coercion already faulted (`coercible_text`), but the argument paths reached for `to_text`, whose `None` they spent as a
default — reading the symbol as `""` (so `padEnd` padded with nothing, `startsWith` answered `false`) instead of
throwing. A new `string_argument` helper rejects a symbol and otherwise coerces exactly as before; the six argument
sites call it and propagate its `Err`. `padEnd`'s fill is still read only after the length check, matching `StringPad`'s
order (`'abc'.padEnd(2, Symbol())` returns `"abc"` without reaching the fill). `indexOf`/`lastIndexOf` keep accepting a
regular expression argument (they have no `IsRegExp` guard, and should not).

Scoped to the symbol case deliberately. **Not covered:** an argument object whose `toString`/`@@toPrimitive` throws is
still swallowed to a default by `to_text` rather than propagating (the `return-abrupt-from-searchstring` cluster), and
`includes`/`startsWith`/`endsWith` still lack the `IsRegExp` guard that makes a regular expression `searchString` a
`TypeError` — both are separate items. Other argument coercions (`split` separator, `replace` pattern/replacement,
`concat`) were left on `to_text` here; they carry regex/replacement handling that wants its own pass.

## D-347

**`includes`/`startsWith`/`endsWith` reject a regular expression searchString.**

Status: Accepted

The `IsRegExp` guard D-346 flagged. `String.prototype.includes`/`startsWith`/`endsWith` must throw a `TypeError` when
their `searchString` is a regular expression — the step that stops `'a/b'.startsWith(/a/)` from matching a regex coerced
to its own text. A new `is_regexp` writes out the spec's `IsRegExp`: not an object → false; otherwise `Get(@@match)`
(crisol already reads it through `symbol_method`) decides by `ToBoolean` when present, falling back to crisol's
`source`-based brand when it is absent. The three methods run it before `string_argument`, matching the spec order
(`IsRegExp` then `ToString`, so a regex faults before a symbol would). `Err` carries an abrupt `@@match` read (a getter
that throws) through unchanged. `indexOf`/`lastIndexOf` are untouched — they take a regular expression and coerce it,
and have no such guard.

Rejected: duck-typing on `source` alone (misses a plain object with a truthy `@@match`, and cannot honour one a program
sets to `false`). **Not extended here:** `replaceAll`, whose `searchValue`-is-a-non-global-regexp check still uses the
`source` duck-type rather than `is_regexp`, so an abrupt `@@match` there is not yet propagated (the
`replaceAll/searchValue-isRegExp-abrupt` case) — a small follow-up now that `is_regexp` exists.

## D-348

**A string-method argument whose coercion throws propagates it.**

Status: Accepted

The abrupt-coercion half of D-346. `to_primitive_text` already returns the exception sentinel when a
`toString`/`valueOf` throws, but `to_text` — which the argument paths reached — folds that into its `None` and
spends it as the empty string, so `'abc'.padEnd(10, { toString() { throw } })` padded with `""` instead of
propagating. `string_argument` now routes an object argument through `ToPrimitive` (string hint) itself: a thrown
`toString`/`valueOf` returns as `Err`, a `valueOf` that answers a symbol is a `TypeError`, and an object that yields
no primitive at all is a `TypeError` (`ToString` of a non-primitive). A primitive still coerces exactly as before.
This covers every argument site already on `string_argument` (`padStart`/`padEnd` fill; `indexOf`/`lastIndexOf`/
`includes`/`startsWith`/`endsWith` searchString).

The argument is **rooted across `to_primitive_text`** — the first method's result allocates, and a bare argument
the caller holds was otherwise collected mid-coercion under GC stress, so `valueOf` read a freed object and the
fallback silently failed. The swallow had hidden that latent bug; turning it into a throw surfaced it, and the root
fixes it. **Not extended:** other coercions still on `to_text` (`split` separator, `replace` pattern/replacement,
`concat`) — their own pass.

## D-349

**`replaceAll`'s global-regexp guard goes through `IsRegExp`.**

Status: Accepted

The follow-up D-347 flagged. `String.prototype.replaceAll` must reject a non-global regular-expression `searchValue`
with a `TypeError`, and the spec keys that on `IsRegExp` (`@@match`) — but crisol keyed it on the `source` duck-type,
which cannot see a `@@match` getter, so an abrupt read (`searchValue-isRegExp-abrupt`) was not propagated and a
`@@match`-only object slipped past. The guard now runs `is_regexp` (D-347) up front, gated on `all` because
`replace` has no such guard (it never calls `IsRegExp`): a regular expression whose `flags` lack `g` throws, an abrupt
`@@match` propagates as `Err`, and a `@@match`-only object is caught. The duplicate `source`-based global check inside
the regex-replacement branch is removed; that branch still recognises a real regex by `source` to drive
`replace_using_pattern`/`@@replace`, which is unchanged. A global regex, and a plain string pattern, still replace
every occurrence.

Rejected: rerouting the whole `@@replace` dispatch through `IsRegExp`/`GetMethod` (a larger restructure of
`replace_with`'s regex branch than the guard needs) — left for if the `@@replace`-on-a-non-regex cases surface.

## D-350

**An error subclass constructor inherits the `Error` constructor.**

Status: Accepted

`build_globals` linked each error subclass *prototype* to `Error.prototype` (so `e instanceof Error` holds) but left
the subclass *constructor*'s `[[Prototype]]` at `Function.prototype`, so `Object.getPrototypeOf(RangeError)` was
`Function.prototype` rather than `Error`. The constructors (`TypeError`, `RangeError`, `ReferenceError`, `SyntaxError`,
`EvalError`, `URIError`, `AggregateError`) now inherit the `Error` constructor. The link is set in a small pass **after**
the one that gives every global constructor `Function.prototype` — placing it in the error loop had it immediately
overwritten by that later pass, which is the bug the first attempt hit and the reason the pass order is called out.

## D-351

**`Object`'s key coercion runs `ToPropertyKey` on an object key.**

Status: Accepted

`Object.getOwnPropertyDescriptor`/`defineProperty` coerced their key argument with `key_of`, which answers `None` for an
object — so `getOwnPropertyDescriptor(o, { toString() { return "x" } })` read nothing and the caller faulted on the
`undefined` descriptor. A new `to_property_key` writes out `ToPropertyKey`: a symbol stays a symbol, a primitive becomes
a string key, and an object is run through `ToPrimitive` (string hint) — rooted across the call (D-348) — before
`key_of`, with a throwing `toString`/`valueOf` propagated and an object that yields no primitive a `TypeError`. Both
statics use it; `Reflect.getOwnPropertyDescriptor`/`defineProperty` inherit the fix through them. `hasOwn`/
`hasOwnProperty` already coerced via `to_text`, so they were unaffected. **Not extended:** computed member access, `in`
and `delete` still coerce object keys through their own `to_text`/`key_of` paths (they handle the common case but do not
propagate a throwing coercion) — the operator layer is a separate pass.

## D-352

**`Error.prototype.toString` requires an object receiver.**

Status: Accepted

The brand check was `handle_of(this).is_none()`, but a string is a cell with a handle, so
`Error.prototype.toString.call("x")` read a `name` off the string rather than throwing. It now requires `kind == Object`,
so a primitive receiver is the `TypeError` the specification calls for; an ordinary (non-error) object is still accepted,
since the method only reads `name`/`message`.

## D-353

**A global `RegExp.prototype[Symbol.match]` propagates a throwing match result.**

Status: Accepted

First piece of the RegExp protocol work. `@@match` for a global pattern loops `RegExpExec(rx, S)` (which honours a
user `exec`, so this part of the protocol already existed — `STATE.md`'s "it does not exist" predates it) and reads
`ToString(result[0])` from each result. That read went through `to_text(...).unwrap_or_default()`, which **swallowed a
throwing `toString` to `""`** — and since the loop only exits on a `null` result, an `exec` that never returns `null`
(the `g-coerce-result-err` case) had no exit at all and spun until the process was killed. It now coerces through
`string_argument` (D-346/D-348), so a throwing `ToString(result[0])` is returned as the abrupt completion the spec
requires (21.2.5.6 step 8.g.iv), which both propagates the error and terminates the loop. The normal path is unchanged —
`string_argument` of a real match string is the same `to_text` as before.

**Remaining RegExp-protocol pieces** (scoped, not yet done): `@@replace`/`@@split` delegate to the built-in matcher
(`replace_using_pattern`/`compiled.all_matches`) instead of looping `RegExpExec`, so a user `exec` is ignored and the
`exec`-invocation/`groups`-coercion cases fail — the rewrite is to build the `Captured` list from a `RegExpExec` loop and
feed the existing `splice_matches`, with UTF-16↔byte index conversion and named-group handling. And `@@matchAll` is not
installed (absent from `REGEXP_SYMBOL_NAMES`), so `RegExp.prototype[Symbol.matchAll]` is `undefined` — it needs a
`RegExpStringIterator`.

## D-354

**`RegExp.prototype[Symbol.matchAll]` is a lazy `%RegExpStringIteratorPrototype%` iterator.**

Status: Accepted

Second piece of the RegExp protocol work (after [D-353]). The method was absent from
`REGEXP_SYMBOL_NAMES`, so `RegExp.prototype[Symbol.matchAll]` read `undefined` — `rx[Symbol.matchAll](s)` was not
callable, and `String.prototype.matchAll` could not delegate to it (its `symbol_method(pattern, "matchAll")` check never
found one, so an overridden `exec` was ignored in favour of the compiled matcher).

It is now installed, and deliberately **lazy**: the returned iterator calls `RegExpExec` one match at a time from its
`next`, rather than collecting every match up front. Eager collection would re-create exactly the hang D-353 removed from
the global `@@match` loop — a user `exec` that never answers `null` would spin — whereas a lazy iterator runs for only as
many steps as the caller takes. It also honours an overridden `exec`, which the eager `String.prototype.matchAll` path
(built on `compiled.all_matches`) cannot.

Mechanics. Two natives — `regexp_symbol_match_all` and the iterator's `regexp_string_iterator_next` — are **appended to
the end of `ANONYMOUS_NATIVES`** (indices 18/19) rather than slotted into the contiguous `REGEXP_SYMBOL_METHODS + offset`
block the `REGEXP_SYMBOL_NAMES` loop walks: appending leaves every existing anonymous-native index (`ITERATOR_SELF`,
`STRING_ITERATOR`, the `ASYNC_GEN_*` set) untouched, where inserting would have shifted them and, per the warning on that
table, "resolved every later method to its neighbour." `Symbol.matchAll` is therefore installed by hand, outside the
loop. The iterator is a plain object carrying hidden `__matcher`/`__subject`/`__global`/`__done` slots (read the way the
array iterator reads `__target`), with `%RegExpStringIteratorPrototype%` — a new prototype that inherits
`%Iterator.prototype%` (so the iterator is its own iterable and reaches the helpers) and carries the single `next`, plus
a `Symbol.toStringTag` data property naming it `"RegExp String Iterator"`. The original pattern is walked directly rather
than a `SpeciesConstructor` clone, so a global `matchAll` moves the pattern's own `lastIndex` — the one shortcut, shared
with every other method in this protocol; `lastIndex` is **not** reset to zero at creation, which matches the
specification (`@@matchAll` copies the current `lastIndex`, where `@@match` resets it).

A knock-on fix: `String.prototype.matchAll`'s non-global-`RegExp` `TypeError` moved **ahead of** the delegation. The
check previously sat after the `symbol_method` delegation; now that every `RegExp` carries a `Symbol.matchAll`, every one
delegates, and a check left behind it would never run (spec 22.1.3.14 puts the global check before `GetMethod`).

**Remaining RegExp-protocol piece** (scoped, not yet done): `@@replace`/`@@split` still delegate to the built-in matcher
(`replace_using_pattern`/`split_using_pattern` → `compiled.all_matches`/`exec`) rather than looping `RegExpExec`, so a
user `exec` is ignored and the `exec`-invocation / `groups`-coercion cases fail. The spec-correct rewrite works directly
off `exec` result objects (reading `index`, `length`, indexed captures, and `groups`) rather than reconstructing the
byte-offset `Captured` the built-in path uses — it does not reuse `splice_matches`.

## D-355

**Named capture groups, carried on `Captured`, surface through every built-in match path.**

Status: Accepted

Third piece of the RegExp protocol work (after [D-353], [D-354]). `(?<name>…)` compiled and matched — a named
group is numbered too, so it was already in the positional `groups` — but the *name* was thrown away: `exec`/`match`
results had no `groups` object, a `$<name>` replacement was two literal characters, and a function replacer got no
trailing groups argument. This was the "groups coercion" gap the earlier decisions deferred, and the blocker the
protocol's remaining `@@replace`/`@@split` work was waiting on.

The names now live on `crisol_builtins::Captured` itself — a new `named: Vec<(String, Option<(usize, usize)>)>`,
populated in `exec`/`all_matches` from `regress`'s `Match::named_groups()`. **Putting them on `Captured` rather than
threading a regex handle through the ABI is what makes the gap close through the *existing* built-in paths** — `exec`,
`match`, `matchAll`, and `replace` all already carry a `Captured`, so one field reaches every one of them without the
`RegExpExec`-loop rewrite. That rewrite is still the only way to honour a *user-overridden* `exec`, but the far more
common named-group behaviour no longer needs it.

Three readers were added. `match_result` builds the result's `groups` object — a **null-prototype** object (so a group
named `toString` is the capture, not the inherited method), or `undefined` when the pattern names nothing, which is what
`m.groups === undefined` feature-tests rather than an empty object. `expand_replacement` handles `$<name>`, but **only
when the pattern has named groups** — with none, `$<` stays two literal characters, so a replacement built by
concatenating user text does not change meaning the day a group is named; an unknown or non-participating name
contributes nothing yet still consumes the whole `$<name>`. `call_replacer` appends the groups object as the function
replacer's last argument, again only when a group is named, so `(m, p, s) =>` is not handed an argument it never expects.

**Remaining RegExp-protocol piece** (scoped): `@@replace`/`@@split` still use the built-in matcher rather than looping
`RegExpExec`, so a user-overridden `exec` is ignored. With named groups now on `Captured`, an exec-rewrite would be
purely about honouring that override — a narrower, lower-value change than it was. `@@split`-via-`exec` additionally needs
a sticky-flag `SpeciesConstructor` clone the engine shortcuts.

## D-356

**A RegExp protocol method propagates a throwing subject `ToString`.**

Status: Accepted

Fourth piece of the RegExp protocol work. `@@match`, `@@matchAll`, `@@replace`, `@@split`, and `@@search` each begin
by coercing their `string` argument with `ToString` (a `?`-prefixed step). The argument may be an object whose `toString`
throws, or a symbol — the `*-coerce-*-err`, `arg-1-coerce-err`, and `string-tostring-throws` cases hand them exactly that.
Every one of these read the subject through `to_text(given).unwrap_or_default()`, which **swallowed the throw to `""`** and
then matched on the empty string, so a program that threw in `toString` saw a match result instead of its exception.

They now coerce through `string_argument` (D-346/D-348) via a shared `subject_text`, so the exception is returned as the
abrupt completion it is. The normal path is unchanged — `string_argument` of a string, or of a number like `123`, is the
same text `to_text` produced — so only the throwing and symbol cases change, which is the whole of the fix. This is the
cheap half of the remaining `@@replace` work; the `exec`-invocation and `result`-coercion cases still need the
`RegExpExec`-loop rewrite (see below).

**Remaining RegExp-protocol piece** (scoped): `@@replace`/`@@split` still use the built-in matcher rather than looping
`RegExpExec`, so a user-overridden `exec` is ignored (`exec-invocation`), and the result-object coercions
(`result-coerce-length-err`, `result-coerce-capture-err`) and `lastIndex` set (`g-init-lastindex-err`, which needs an
ordinary `Set` that honours a throwing setter, not the `define` `set_last_index` uses) are unreached. The rewrite also
needs a code-unit↔byte converter and `AdvanceStringIndex`, neither of which exists yet. `@@split`-via-`exec` additionally
needs a sticky-flag `SpeciesConstructor` clone the engine shortcuts.

## D-357

**`RegExp.prototype[Symbol.replace]` is built on `RegExpExec`, not the built-in matcher.**

Status: Accepted

Fifth piece of the RegExp protocol work. `@@replace` delegated to `replace_using_pattern`, which recompiled the source
and ran the built-in `all_matches`/`exec` — so a program that overrode `exec` was ignored (`exec-invocation`), and the
result-object coercions the specification performs (`ToLength(Get(result, "length"))`, `ToString(Get(result, i))`,
`ToString(Get(result, 0))`, `ToIntegerOrInfinity(Get(result, "index"))`) never ran, so their throwing cases
(`result-coerce-length-err`, `result-coerce-capture-err`) passed silently. It now loops `RegExpExec` and reads each result
object exactly as 21.2.5.8 says.

Why not reuse `splice_matches`/`expand_replacement`. Those read a `Captured` — byte ranges into the subject. An `exec`
result gives **strings** for its captures and a **code-unit** `index`, with no byte ranges (a user `exec` may return any
object), so the spec's `GetSubstitution` is defined over strings and code-unit positions, not ranges. `@@replace` gets its
own `substitution_from_exec` and `call_exec_replacer`, the string-shaped twins of the `Captured` ones, and the subject is
sliced through `byte_offset_of_code_unit` since the positions arrive in code units (D-115). An empty global match is
stepped by `advance_string_index` (`AdvanceStringIndex`, Unicode-aware), and `lastIndex` is written through an ordinary
`Set` (`crisol_property_store`, via `set_honoring`) so a throwing setter is the answer (`g-init-lastindex-err`) — not the
`define` `set_last_index` uses, which would bypass it. `String.prototype.replace` already delegates to this through
`@@replace`, so both reach `exec`; `replace_using_pattern` stays only as the fallback for a `source`-bearing object that
has no `@@replace`.

**Remaining RegExp-protocol piece** (scoped): `@@split` still uses the built-in matcher, so its `exec` override is ignored.
`@@split`-via-`exec` additionally needs a sticky-flag `SpeciesConstructor` clone the engine shortcuts, which is why it is
left for a dedicated change.

## D-358

**`RegExp` `lastIndex` is in code units, converted to bytes at the `regress` boundary.**

Status: Accepted

`JsRegExp` kept `last_index` as a **byte** offset — it is what `regress`'s `find_from` searches by, and what a match's
`range.end` is — while everything the specification and the rest of the engine count is in **code units** (`match_result`'s
`index` already reported code units). The two agreed for ASCII and diverged for anything else, a latent bug that D-357 turned
into a **panic**: `@@replace`'s empty-match advance set `lastIndex` in code units (`AdvanceStringIndex`), and the next `exec`
handed that number to `find_from` as a byte offset, landing inside a multi-byte sequence (`u-advance-after-empty`, a global
unicode replace over an astral character).

`exec` now treats `last_index` as code units: the cursor is converted with `byte_of_code_unit` on the way in, the match end
with `code_unit_of_byte` on the way out, and the past-the-end check compares against `code_unit_len`. A cursor that lands
inside a surrogate pair resolves past the pair, so the byte offset is always a character boundary and never splits a code
point. `all_matches` is unaffected — it walks a local byte cursor and never consults `last_index`. The visible change is that
`rx.lastIndex` after a non-ASCII match now reads the code-unit index the specification defines (e.g. `3`, not the byte `5`),
which `match_result`'s `index` already agreed with.

## D-359

**`RegExp.prototype[Symbol.split]` is built on `RegExpExec` and a sticky splitter clone.**

Status: Accepted

Sixth and final piece of the RegExp protocol work — the one earlier decisions deferred as the hardest. `@@split`
delegated to the built-in `split_using_pattern` (`all_matches` on a recompiled source), so neither a species subclass nor
an overridden `exec` was honoured (`species-ctor-*`, the `exec` cases), and the cursor walked bytes, which split astral
input inside a surrogate pair (`u-lastindex-adv-thru-failure`).

It now follows 22.2.6.14. `SpeciesConstructor(rx, %RegExp%)` resolves the constructor — `regexp_species` returns the
default (a direct `crisol_create_regexp` clone) for an absent `constructor` or nullish `@@species`, a custom constructor to
`Construct`, or a throw — and the splitter is that constructor built with a `y`-flagged copy of the flags. The main loop
sets `lastIndex` to `q`, runs `RegExpExec(splitter, S)`, reads the match end back as `e`, and advances an unmatched or
zero-width position by `AdvanceStringIndex` — all in **code units**, which only works because `lastIndex` is now code units
too (D-358, the prerequisite this piece was waiting on behind the others). Captures are appended **as `exec` yields them**,
not coerced, so a non-participating group stays `undefined` where `@@replace` would stringify it. `split_using_pattern`
stays as the fallback for a `source`-bearing object with no `@@split`, mirroring `replace_using_pattern`.

**The RegExp `Symbol.*` protocol is now complete** — `@@match`, `@@matchAll`, `@@replace`, `@@split`, and `@@search` all
run on `RegExpExec`, honour an overridden `exec`, propagate their coercions' throws, and carry named groups.

## D-360

**The `regress` regular-expression engine is on 0.12.**

Status: Accepted

The RegExp `Symbol.*` protocol is complete (D-353–D-359), so the remaining test262 RegExp failures are the engine's, not
the protocol's: `\p{…}` property escapes matching an older Unicode than the suite expects, and edge cases in `v`-flag
unicode-sets and inline `(?i:…)` modifiers. All of that is `regress`'s to carry, and the pin was `0.10`. Bumped to `0.12`,
which regenerates the Unicode property tables against a newer Unicode and carries the engine's own fixes. The API `JsRegExp`
uses — `Regex::with_flags`, `find_from`, `Match::{range, captures, named_groups}` — is unchanged, so the bump is a
dependency update with no call-site changes; the acceptance regression is the guard that matching did not shift under it.

A property that still lags its latest Unicode value (e.g. `\p{Cased}` on a code point added very recently) is `regress`'s
data, not a crisol bug — recorded rather than chased per code point.

## D-361

**The RegExp protocol methods require an Object receiver and propagate a throwing `exec` getter.**

Status: Accepted

Two conformance gaps the post-0.12 corpus surfaced. First, `@@match`/`@@matchAll`/`@@replace`/`@@split`/`@@search`
guarded their receiver with `handle_of(this).is_none()`, but a string or symbol is heap-allocated — it *has* a handle —
while not being an Object, so `RegExp.prototype[Symbol.search].call("string")` slipped past and matched instead of
throwing (`this-val-non-obj`). The guard is now `kind() != Object`, the specification's `Type(rx) is not Object` check.

Second, `RegExpExec` read `exec` with `property_of` and tested `is_callable`; a throwing `exec` **getter** returned the
exception sentinel, which is not callable, so it was swallowed and the built-in ran instead (`g-get-exec-err`). The
exception is now propagated — `GetMethod` reads the property, and an accessor that throws is the answer.

(`g-init-lastindex-err` — a `Set` of `lastIndex` on a non-writable property throwing — is left: it needs a
throw-on-non-writable `Set`, where `crisol_property_store` follows sloppy semantics and ignores it silently.)

## D-362

**`RegExp.prototype.exec`/`test` throw on a receiver that is not a RegExp.**

Status: Accepted

`exec` and `test` read the pattern through `with_pattern`, which answers `None` when the receiver has no `source`/`flags`
to compile — a non-RegExp. Both then treated that `None` as "no match": `exec` returned `null` and `test` returned
`false`, so `RegExp.prototype.exec` called as a plain function (`this` undefined) answered `null` where the specification's
`RequireInternalSlot([[RegExpMatcher]])` demands a `TypeError` (`S15.10.6.2`/`S15.10.6.3`). They now distinguish the two:
a RegExp with no match is still `null`/`false`, but a receiver `with_pattern` cannot read a pattern from is a `TypeError`.

## D-363

**The `d` flag reports match indices.**

Status: Accepted

**Re-landed after the GC-stress `NaN` was root-caused (see D-369).** The feature was briefly reverted because
`"ab".match(/(a)(b)/d).indices[0]` read back `NaN` under GC stress while `/re/d.exec(s)` did not. The earlier note blamed a
"GC tracing subtlety below the RegExp layer" and an "x86_64-only" quirk — both wrong. The real fault was general and had
nothing to do with the `d` flag or `match_indices_array` (whose rooting is correct, which is why `exec` was always clean):
`crisol_add` did not root its operands across the string conversion, so `m.indices[0] + "/"` — an *array* on the left of `+`
— freed the `"/"` string while converting the array, and `to_text` returning `None` surfaces as `NaN`. The d-flag test was
simply the first thing to concatenate a freshly-built array under GC pressure. Fixed in D-369; the feature below is unchanged.

With `d`, a match result carries an `indices` array beside its captures: `indices[0]` is the `[start, end]` of the whole
match, `indices[i]` the pair for group `i` (or `undefined` where the group did not participate), and `indices.groups` a
null-prototype object of the named groups to their pairs — or `undefined` when the pattern names nothing, mirroring
`result.groups`. The positions are **code units** (D-115), converted from the byte ranges `Captured` already carries, so no
new matching is needed — only `MakeMatchIndicesIndexPairArray`, built in `match_result` when the pattern's flags contain
`d`. The flag is threaded to `match_result` from each caller (`exec`, the non-global `String.prototype.match`, the eager
`matchAll`); the lazy `@@matchAll` iterator reaches it through `exec`.

## D-364

**Duplicate named groups report the capture that participated.**

Status: Accepted

ES2025 allows the same group name in distinct alternatives (`/(?<x>a)|(?<x>b)/`), which `regress` 0.12 parses and reports
as two positional groups sharing a name. The `groups` object (and `indices.groups`) is keyed by name, so building it by
walking the captures last-wins set `groups.x` to the *non-participating* alternative's `undefined` whenever the match took
the earlier branch. `deduped_named` now collapses repeats by name, keeping the range that participated — at most one
alternative matches, so there is a single answer — which both `named_groups_object` and `named_indices_object` build from.
A pattern with no duplicates is unchanged, in source order.

## D-365

**`@@replace`/`@@split` throw when `Set`-ing `lastIndex` on a non-writable property.**

Status: Accepted

A global `@@replace` (and `@@split`) sets `lastIndex` through `set_honoring`, which called `crisol_property_store` — a
sloppy-mode `Set` that **silently ignores a non-writable data property**. The specification's `Set(rx, "lastIndex", …,
true)` runs with `Throw`, so a `lastIndex` made non-writable is a `TypeError` (`g-init-lastindex-err`). `set_honoring` now
rejects an own, non-writable, non-accessor `lastIndex` with a `TypeError` before the store; a throwing *setter* is still
left to the store, which calls it and surfaces the throw. `own_non_writable_data` does the own-property attribute lookup
(`shape_of` → `lookup` → `attributes_of`), checking it is present, not deleted, a data property, and not writable.

## D-367

**An invalid regular-expression literal is a `SyntaxError` at compile, not at evaluation.**

Status: Accepted

A `RegExp` literal lowered to a `CreateRegExp` op that compiled the pattern only when the literal was *evaluated*, so an
invalid one — an unsupported `\p{…}` property, a malformed class, a bad quantifier — threw a `SyntaxError` at runtime. The
specification makes it an **early (parse-phase) error**: the program containing it must not run at all. test262's
negative-syntax cases rely on this (they call `$DONOTEVALUATE()` at the top, which a correct engine never reaches), so
crisol parsing the file and deferring the error failed them even though `regress` rejects the pattern.

The frontend now validates every regex literal when the source is compiled — a small `oxc_ast_visit` pass (`regex_diagnostics`)
that compiles each pattern+flags through the same `regress` engine the runtime uses and turns any failure into a parse
diagnostic, so compilation fails before anything runs. Using the runtime's own engine means what the compiler rejects and
what `new RegExp(…)` rejects agree. A valid literal is unaffected (it compiles twice — once to validate, once at eval — a
cost worth the correctness, and bounded by the number of literals). Covers both the script and module parse paths.

## D-366

**`RegExp[Symbol.species]` is a getter answering its receiver.**

Status: Accepted

`SpeciesConstructor` — which `@@split` (D-359) and `@@matchAll` use to build their clone — reads `constructor[@@species]`,
and `RegExp` had no such accessor, so the default-constructor fallback was the only path. `RegExp` now carries
`get [Symbol.species] { return this; }`, installed on the constructor via `install_accessor_keyed`, reusing the existing
`iterator_self` native (it, too, returns its receiver) so no new native is added. The getter is **installed before it is
named** — `native_function` returns an unrooted handle reachable only once stored, and building its `name` string
allocates — the same ordering the `Symbol.matchAll` install uses. Its `length` is `0` and the accessor is configurable and
non-enumerable with no setter, which is the descriptor `Object.getOwnPropertyDescriptor(RegExp, Symbol.species)` is checked
for.

(A false-start blamed this on a GC bug when a stale `libcrisol_abi.a` made the getter look collected under stress; a fresh
archive and a from-scratch worktree both showed the GC traces accessor-pair getters correctly — the engine was never at
fault. Recorded so the next stale-archive symptom is read correctly.)

## D-368

**The test262 runner credits a parse-phase negative test when the compiler refuses it.**

Status: Accepted

A `negative: { phase: parse }` (or `early`) case is a program that must **not** compile — the parse-phase `SyntaxError` is
the whole point. The runner scored every build failure as `refused`, so once D-367 made invalid regex literals (and the
other early errors) fail at compile, those cases moved from `failed` to `refused` rather than to `passed` — crisol was
doing the right thing and getting no credit. `attempt` now reads the `negative` metadata: a parse/early case that fails to
build is `passed`, and one that compiles when it should not have is `failed`. This is what a standard test262 harness does —
it credits the refusal without re-deriving the exact message, since the only error a parse phase raises is a `SyntaxError`.
Runtime-phase negatives are left as they were (scored by what they throw), to avoid crediting a throw of the wrong type.

## D-369

**`+` roots both operands across the string conversion.**

Status: Accepted

`crisol_add` took the string-concatenation branch when either operand was a string and ran `(to_text(left),
to_text(right))`. `to_text` of an object **allocates** — an array joins its elements into a fresh string — and under GC
pressure that allocation collects. The two operands arrived as plain C arguments, which the caller's stack map does not
cover: a safepoint is recorded at the *return address*, where the call's arguments are already dead, but the collection
happens *during* the call. So whichever operand had not yet been converted was unrooted and could be freed mid-convert;
`to_text` then returned `None` and `+` produced a spurious `NaN`. The asymmetry this created is the tell — `obj + "str"`
converts the object first (allocating while `"str"` is still needed) and failed, while `"str" + obj` converts `""`/`"str"`
first (no allocation) and passed. The fix wraps the branch in `with_rooted(&[left, right], …)`, the same idiom every other
ABI path that holds a value across an allocation already uses. This is the general bug that D-363's `indices` test first
exposed — any array freshly concatenated under collection hit it, not just match-index pairs. The arithmetic operators do
**not** share it: `to_number` of an object short-circuits to `NaN` without converting (a deliberate choice — it would mean
running user `valueOf`), so they never allocate while holding the other operand.

## D-370

**The matcher reads the original source and flags, not the observable view.**

Status: Accepted

A `RegExp` stores `source` and `flags` as ordinary own properties, and `with_pattern` (the builtin matcher) recompiled from
them. That let a program change what a pattern matches: `Object.defineProperty(re, "source", { value: "b" })` made the
matcher compile `/b/`, and `defineProperty(re, "unicode", { value: true })` fed the `flags` getter (which assembles its
string from the individual boolean properties, per spec) a `"u"` the matcher then honoured. The specification forbids this —
`RegExpBuiltinExec` reads `[[OriginalSource]]`/`[[OriginalFlags]]`, immutable slots fixed at construction, so shadowing the
observable `source`/`flags`/`unicode` property changes what the property *reports* but never how the pattern *matches*.

Crisol now keeps the originals in two internal slots written at construction with a new `define_internal` (non-writable,
non-configurable, non-enumerable — a slot the program can neither redefine nor assign through, named with an unspellable
`[[…]]` key like the iterator internals). `with_pattern` and the `d`-flag `hasIndices` check read those, falling back to the
observable properties for a receiver built some other way or `RegExp.prototype` itself. The observable properties keep their
current shape, so shadowing them still *reads back* as the shadow — only the match is insulated. This does not try to make
the public `source`/`flags`/`global`/… prototype getters rather than own data properties (crisol's long-standing
simplification); it fixes only the matcher's input, which is what the conformance gap was about.

## D-371

**The collector reaches a live slot from its own function's frame pointer.**

Status: Accepted

A safepoint's live offsets are measured from the stack pointer of the function they belong to. The collector reached them
as `callee_fp + 16 + frame_offset` — the frame pointer of the matched frame (the function's *callee*, the runtime routine it
had called) plus sixteen. That equals the function's stack pointer only when the callee saved its frame record `{fp, lr}` at
the very top of its frame. Mach-O and x86-64 always do; aarch64-linux does not — LLVM there places callee-saved registers
*above* the record, so `callee_fp + 16` fell short by that area (a per-function +8/+16/+24), the live slot was read at the
wrong address, and the closure or constructor a running program held in a compiled frame was freed: `TypeError: is not a
function` across the suite, only on aarch64-linux. This was the D-144 "second fault" — frame pointers (D-142/143) fixed
`Linux (x86_64)` and Hidden linkage (below) fixed the others, and this target was left `allow_failure` until now.

Three findings pinned it, all from CI diagnostics on the red job: the scan *did* match frames (so neither the frame walk nor
the stack-map relocation was at fault); near-misses were benign (macOS has them too and passes); and at matched frames the
row's slot read a number while a pointer sat a few slots higher — a wrong *base*, varying per function, which is the callee
frame-record-placement tell.

The fix reaches the slot from the function's **own** frame pointer, which is independent of how its callee was laid out.
Each stack-map row now carries the function's SP-to-FP span (Cranelift's `active_size`), the collector finds the function's
frame pointer one frame out from the matched callee, and reads `caller.base - 16 - span + frame_offset`. Cranelift keeps a
compiled function's frame record at the top of its own frame, so this is correct on every target and reduces to the old
`callee_fp + 16` wherever that was already right. The row grew to twenty-four bytes (pointer, code offset, frame offset,
frame size, padding); `StackMapRow`, the emitter, and `live_at` moved together.

Two linkage/link-mode changes landed alongside and are part of the same platform fix: compiled functions are declared
`Linkage::Hidden` rather than `Export`, so the absolute relocation that fills each row's function pointer binds to the real
entry instead of a preemptible PLT address in a PIE (this is what fixed Windows and `Linux (x86_64)`); and Linux links
`-no-pie` so that relocation binds at static-link time. The CI "Build the runtime archive" step runs under `bash` so
Windows stops dying on PowerShell's `rm -f`.

## D-372

**A native constructor reached through `new`/`super()` initializes the receiver; the implicit derived constructor forwards its arguments.**

Status: Accepted

`new C(...)` and `super(...)` hand the callee a receiver already allocated from `new.target.prototype`
(`OrdinaryCreateFromConstructor`, in `construct_this`/`allocate_receiver`), shared down the class chain. `RegExp` ignored it
and returned an object of its own, so `class R extends RegExp {}` instances were the bare receiver — subclass prototype, no
matcher slots — and every accessor threw "requires a RegExp". `make_regexp` now passes that receiver to `initialize_regexp`
(`RegExpInitialize`), which installs `[[OriginalSource]]`/`[[OriginalFlags]]`/`lastIndex` on it and keeps its prototype,
falling back to `%RegExp.prototype%` only for a fresh object or a receiver allocated with none. `Reflect.construct(RegExp,
[p], F)` takes the same path through `construct_with`.

Two lowering gaps surfaced with it. The implicit derived constructor forwarded **no** arguments (D-243 predates spread), so
`class B extends A {}; new B(5)` ran `A` with nothing; it now binds its own `arguments` array and emits a new
`Op::SuperCallSpread`, the `super(...args)` the specification describes (elements read directly, not through
`%Array.prototype%[@@iterator]`). And an explicit `super(...a)` lowered to `Op::CallSpread`, which passes `new.target =
undefined`, so a native parent saw a plain call; it now emits `Op::SuperCallSpread` too, which codegen routes to the new
`crisol_apply_new_target(callee, this, new_target, arguments)`. The RegExp slots joined `INTERNAL_PROPERTIES`, so
`Object.getOwnPropertyNames(/a/)` is `["lastIndex"]`.

The keyed and weak collections (`Map`, `Set`, `WeakMap`, `WeakSet`, `WeakRef`, `FinalizationRegistry`) had the same flaw —
`class M extends Map {}` instances lacked the brand and every method threw "this is not a Map" — and now initialize the
receiver through the shared `constructed_receiver(this, new.target, brand)`.

Not covered: a parent constructor that *returns* an object still does not replace the derived `this` (the shared-receiver
model), and a collection's `size` is still an own data property rather than a `%Map.prototype%` accessor.

## D-373

**Hoisted function declarations see their scope's `let`/`const`; every statement list hoists; `for (let …)` is per-iteration.**

Status: Accepted

Three scoping gaps, found while triaging `RegExp/prototype/exec/regexp-builtin-exec-v-u-flag` ("text is not defined"):

1. `hoist` lowered function declarations before the scope's `let`/`const` existed, so `const t = 1; function f() {
   return t; }` resolved `t` as a global. `hoist` now pre-declares the list's lexical names (binding only — the value
   still arrives at the statement), and escape analysis counts a `let`/`const` beside a function declaration as assigned,
   so a capture of it is a shared cell rather than a copy of the empty slot. The first `bind` of such a slot reuses the
   pre-made cell (`Scope::predeclared`) instead of making a second one.
2. `Statement::FunctionDeclaration` lowers to nothing on the understanding that `hoist` bound it — but only function
   bodies and the program were hoisted, so a function declared in a block, `try`/`catch`/`finally`, or a `switch` case
   was silently dropped. Each of those statement lists now hoists (a switch hoists all its cases before dispatch).
3. `for (let i = …; …; i++)` shared one `i` across iterations, so closures read its final value.
   `CreatePerIterationEnvironment` is now emitted at the top of the update block: each cell-held `let` header binding
   gets a fresh cell carrying the current value.

The IR corpus snapshot changed only by slot renumbering (lexical slots are declared earlier).

## D-374

**Sloppy-mode functions coerce `this`; strictness is tracked lexically.**

Status: Accepted

Every function bound its incoming `this` unchanged, which is strict semantics; a sloppy function called bare must see the
global object, and one called with a primitive a wrapper (`OrdinaryCallBindThis`). The lowering now tracks strictness —
a module, a class body, or a `"use strict"` directive prologue (program or function), inherited by nested functions —
and marks a non-strict function that binds its own `this` `sloppy_this`. Codegen routes such a function's incoming
`this` through `crisol_sloppy_this` (nullish → `crisol_global_object`, primitive → `to_object`). Arrows (lexical `this`),
generator bodies (whose `this` is the generator object), and strict code are untouched. The test262 runner now prefixes
`"use strict";` for `onlyStrict` cases, as reference runners do, so those keep running strict.

`RegExp.prototype[@@match]` also stops looping on a throwing `Get(result, "0")`: `string_argument` treats an exception
sentinel as the throw itself, and the global loop checks the read (`g-get-result-err`, the corpus's only crash).

## D-375

**`super(...)` binds `this` to the parent's result; built-in globals and constructor prototypes get their spec attributes; `delete` leaves a hole.**

Status: Accepted

The derived `this` was always the receiver `new` allocated and shared down the chain, so a parent constructor that
returned an object was ignored, and a built-in parent that built its own object (`Date`, `Array`, `Promise`, `Boolean`,
…) left the subclass instance slot-less. The value of `super(...)` now goes through `crisol_super_result(callee,
receiver, result)` (codegen after `Op::SuperCall`; `crisol_apply_new_target` after a spread): a primitive keeps the
receiver, an object replaces it, and a built-in's own object additionally takes the receiver's prototype — the
`new.target.prototype` that `GetPrototypeFromConstructor` would have given it. The lowering writes that value into the
`this` slot, and a derived constructor (explicit or implicit) answers `this` when it runs off the end or hits a bare
`return;`, so `crisol_construct_result` sees the bound object. One mechanism subclasses every built-in that does not
initialize its receiver.

The global object's built-in properties are now non-enumerable (`NaN`/`Infinity`/`undefined` also non-writable and
non-configurable) and each built-in constructor's `prototype` is `{ !writable, !enumerable, !configurable }`
(`settle_global_attributes`, run once at the end of bootstrap): `Object.keys(globalThis)` was fifty-odd names and every
`<Constructor>/prop-desc` case failed.

`delete a[i]` truncated the array when `i` was the last index (shrinking `length`) and otherwise wrote `undefined`, so the
element stayed own; it now writes a hole (`Value::EMPTY`, D-286) and leaves `length` alone.

## D-376

**`JSON` follows the specification's walk; `Number` conversion and formatting are spec-exact.**

Status: Accepted

`JSON.stringify` built a Rust JSON tree and printed it, which hid the observable protocol. It now emits text directly
through a `JsonSerializer` (`SerializeJSONProperty`/`Object`/`Array`): every `Get`, `toJSON` (asked of BigInts too, via
`GetV`), replacer call and wrapper coercion (`ToNumber`/`ToString` on `Number`/`String` objects) happens in order; arrays —
including proxies of arrays, via a new spec `IsArray` (`is_array_checked`, also behind `Array.isArray`) — use
`LengthOfArrayLike`; the replacer array coerces numbers and wrappers and dedupes; `space` objects unwrap; BigInt is a
`TypeError`; the top-level wrapper is defined, not assigned. `JSON.rawJSON`/`JSON.isRawJSON` are added (a frozen
null-prototype object branded `[[IsRawJSON]]`, written verbatim). `JSON.parse` takes `ToString(text)` with propagation
and its reviver walk uses `IsArray`, `LengthOfArrayLike`, a throwing `[[Delete]]`, and `CreateDataProperty` (a refusal is
silent, a proxy trap's throw is not). JSON slice: 97 → 149 of 165.

`number_text` is now `Number::toString`: both zeroes are `"0"` (`String(-0)` was `"-0"`), and the exponent form is used
outside `1e-6 ≤ |x| < 1e21`. `StringToNumber` is the spec grammar (`0x`/`0o`/`0b`, exact `Infinity`, JS whitespace) rather
than Rust's `f64::from_str`, which took `inf`/`nan` in any case. `toFixed`/`toExponential`/`toPrecision` round **half-up on
the double's exact expansion** (Rust rounds half-even), render `-0` as `0`, and coerce with `ToIntegerOrInfinity`;
`toString(radix)` writes fraction digits and rejects `NaN`/`±∞` radices. `Number.prototype`/`Boolean.prototype` carry
`+0`/`false`; `new Number()` with no argument wraps `0`; only `new` brands the receiver; `Number(1n)` converts;
`Number.MIN_VALUE` is `5e-324`; `Number.parseFloat === parseFloat`. Number slice: 241 → 337 of 340.

Eleven acceptance cases shared a scratch-directory name with another, so parallel runs deleted each other's half-linked
binary (an intermittent `ld: cannot open output file` on CI); they are renamed and `acceptance_case_names_are_unique`
guards it.

## D-377

**Array holes see the prototype chain; index accessors run; Promise follows the specification's protocol; class members are non-enumerable.**

Status: Accepted

*Arrays.* A dense hole was absent to every method and read straight as `undefined`, so an index inherited from
`Array.prototype`/`Object.prototype` was invisible to `indexOf`/`map`/`forEach`/`reduce`/…. `indexed_has` and
`element_is_hole` now fall back to `HasProperty` for a hole, and `indexed_get` to a full `Get`. `defineProperty` with an
accessor on an array index leaves a hole in the elements (growing them, so `length`, when the index is past the end) and
stores the accessor in the named slot every hole read falls through to; a later data definition deletes that slot.
`own_keys` lists present elements only, so a hole is not an own property.

*`JSON.rawJSON` brand.* The raw-JSON brand was a string-named own property a script could define on any object, making
`JSON.stringify` emit that object's `rawJSON` text unescaped. Raw-JSON objects and their validated text now live in a
thread-local side table keyed by `GcRef` (which carries the generation, so a reused heap slot inherits nothing).

*Promise.* The engine settled derived promises directly, adopted only native promises, ignored `this`/`new.target`, and
implemented `finally` as a pass-through flag. It now follows §27.2: `CreateResolvingFunctions` shares an
`[[AlreadyResolved]]` cell; resolving reads `then` once (a throw rejects) and adopts any callable-`then` object through a
queued `NewPromiseResolveThenableJob`; `NewPromiseCapability(C)` constructs non-intrinsic constructors with a
`GetCapabilitiesExecutor` (the `%Promise%` intrinsic keeps a native fast path); reactions resolve or reject their capability;
`then` uses `SpeciesConstructor`; `catch` is `Invoke(this, "then")`; `finally` builds `thenFinally`/`catchFinally` closures
that resolve through `C.resolve`; `Promise.resolve`/`reject`/`withResolvers` use `this`; the constructor requires `new` and
takes `new.target.prototype`; and the combinators step the iterator one value at a time through `C.resolve` and
`Invoke(next, "then")` with real element functions (`[[AlreadyCalled]]`, remaining-elements count, `AggregateError` with
non-enumerable `errors`), closing the iterator on an abrupt completion. Closure state lives in internal (non-writable)
slots. `[Symbol.species]` getters now exist on `Promise`, `Array`, `Map` and `Set`, not only `RegExp`.

*Classes.* A class's prototype had no `constructor` property, its methods and accessors were enumerable, and
`C.prototype` was writable. A new `Op::HideMembers` runs after the last method is defined and before the first static
field: it makes every own property of the prototype and the constructor non-enumerable and locks `C.prototype`; the
lowering also stores `prototype.constructor`. Static computed methods now install before static fields, as the
specification orders class element evaluation.

## D-378

**Reflect, Symbol and Error details; `Promise.try`.**

Status: Accepted

`Reflect.set` with a receiver distinct from the target now runs `OrdinarySet` against it — the property found on the
target's chain decides (an accessor's setter runs with the receiver as `this`; a writable data property makes the write
land on the receiver, defining an existing data property's value or creating one, refusing an accessor or non-writable
one) — where it wrote the target. `Reflect.ownKeys` appends symbol keys after the string keys (`[[OwnPropertyKeys]]`
order), where it reported strings only. `Reflect.defineProperty` runs `ToPropertyDescriptor` once into a plain copy, so a
throwing field getter or non-callable accessor propagates; the definition's refusal becomes `false`.

`Symbol.prototype.valueOf`/`toString` use `thisSymbolValue` (a wrapper answers its symbol; another receiver is a
`TypeError`), and `get Symbol.prototype.description` exists. `Error.prototype.stack` is the error-stack-accessor
proposal's accessor pair: the getter answers a string for an object with `[[ErrorData]]` (crisol records no call sites, so it
is the `name: message` header), `undefined` without it, and a `TypeError` for a non-object; the setter is
`SetterThatIgnoresPrototypeProperties` (string values only, never on `Error.prototype` itself). `InstallErrorCause` uses
`HasProperty` and `Get`, so an inherited `cause` counts and a throwing proxy `has` trap or getter propagates. `Promise.try`
is added.

## D-379

**Object literals define their properties.**

Status: Accepted

An object literal's `{ k: v }` and `{ [k]: v }` lowered to `Op::PropertyStore`/`Op::ComputedStore` — `[[Set]]` — so an
inherited setter on `Object.prototype` ran instead of an own property being created, and an inherited non-writable
property could refuse the literal. The specification's `PropertyDefinitionEvaluation` is `CreateDataPropertyOrThrow`. New
`Op::PropertyDefine` (interned key, the same calling cost as a store) and `Op::ComputedDefine` lower to
`crisol_property_define`/`crisol_computed_define`, which define an own enumerable, writable, configurable data property,
replacing whatever the literal put under that key earlier (a getter included). The one exception is a plain (non-computed,
non-shorthand) `__proto__: v`, which still stores and so sets the prototype (Annex B); `{ ["__proto__"]: v }` and the
shorthand `{ __proto__ }` define an own property. The IR corpus snapshot changed only by `set` → `define` on literal
properties.

## D-380

**Top-level script functions are global-object properties; `Promise.allKeyed`/`allSettledKeyed`.**

Status: Accepted

A script's top-level bindings live in slots, so nothing put them on the global object: `function $DONE() {}` at the top
of a script was invisible to `Object.prototype.hasOwnProperty.call(globalThis, "$DONE")`, which is exactly how test262's
`asyncHelpers.js` `asyncTest` checks for the async harness — so all ~150 built-ins cases using `asyncTest` failed with "async
did not complete" before running. `program()` (scripts only; modules are strict and unaffected) now also defines each
hoisted top-level function declaration on `globalThis` (`CreateGlobalFunctionBinding`). The binding stays a slot — reads are
not routed through the global object — so reassigning the name later is not mirrored; `var` bindings are not mirrored at
all. Full global-binding semantics (every top-level name a global-object property) is the remaining gap.

`Promise.allKeyed` and `Promise.allSettledKeyed` (await-dictionary) reuse the combinator machinery: `C.resolve` and
`Invoke(then)` over the input's own enumerable keys in `[[OwnPropertyKeys]]` order, with keyed element functions, settling to a
null-prototype object (`CreateKeyedPromiseCombinatorResultObject`); a non-object input or any abrupt step rejects.

## D-381

**Run-time compilation: indirect `eval` and `new Function` JIT-compile through the AOT pipeline.**

Status: Accepted

`Function` was bound only so `Function.prototype` could be reached (calling it threw), and `eval` of a string was an
`EvalError` — the engine had no compiler at run time. There is still no interpreter: source text handed over at run time
goes through the **same** frontend and Cranelift backend as the program, into executable memory via `cranelift-jit`
(already in the workspace for codegen's execution tests), and runs as native code.

- **Linking.** `crisol-abi` depends on `crisol-frontend`/`crisol-codegen`/`crisol-ir` behind a default-on `jit` feature,
  so the compiler is inside `libcrisol_abi.a`. Generated code calls `crisol_*` helpers by name; with no linker,
  `jit::runtime_symbols()` maps every name `crisol_codegen::runtime_symbols()` can emit to the function's address in
  this binary (a table, not `dlsym` — an executable does not export its symbols). The table is checked against the
  backend's list before the first compile and by a test, so a helper added to the backend and not the table is a refusal,
  not a call to address zero.
- **Function indices.** `Jit::compile_unit(functions, base)` compiles one lowered program (unique `crisol_jit<N>_…`
  symbols per unit, one finalize) and adds `base` to every `FunctionId` an `Op::Closure` names. Units are numbered from
  `JIT_FUNCTION_BASE = 1<<24`, and `crisol_closure_code` resolves an index at or above it through the JIT's own table;
  the program's registered `crisol_functions` table is untouched.
- **GC.** The JIT ISA sets `preserve_frame_pointers` (as the AOT one does) so the frame walk passes through run-time
  frames. Each unit's safepoints are registered **before it runs**, as `(return address → [(frame_offset, frame_size)])`
  — the same SP-relative offset and span the `StackMapRow` table carries (D-371) — and `compiled_roots` consults them for
  every frame alongside the program's rows. Probes and the acceptance cases pass under `CRISOL_GC_STRESS=1`, including
  closures made by run-time code and called later from the program.
- **Lifetime.** Compiled code is never freed (`JITModule` is per runtime thread and leaks its pages): a closure over it
  can be held anywhere.
- **`new Function(p…, body)`** (`CreateDynamicFunction`): each argument `ToString`'d in order (rooted; a throw
  propagates), source `(function anonymous(<p,…>\n) {\n<body>\n})` parsed as a Script, which **must be one function
  expression spanning the whole text** — a body that closes the function early parses as several statements and is a
  `SyntaxError`, not run. Function 0 evaluates it in the global scope (it captures nothing) and returns the closure;
  `name` is `"anonymous"` (`next_js_name`, since the lowering otherwise treats that word as "no name"), `length` from the
  parameters, a fresh `prototype`, and `[[Prototype]]` from `new.target.prototype` when that is an object (so `class F
  extends Function` works). Deviation: the name `anonymous` is bound inside the body. `GeneratorFunction`/`AsyncFunction`
  constructors are not exposed (the runtime has no such globals); the frontend already accepts the kinds.
- **`eval(x)`** is **always indirect**: a non-string returns unchanged; a string is parsed as a Script (no top-level
  `return`; parse failure → `SyntaxError`), run with `this` = the global object, and answers its completion value — the
  last expression statement executed in the program function (blocks/if/loops included, not nested functions);
  `undefined` if none. Sloppy code's top-level function declarations are defined on the global object on entry (as
  D-380), and its `var`s start from the global's current value and are stored back to the global object on normal
  completion (so a throw midway publishes nothing; reads inside the script stay slot loads). Strict eval code keeps
  both to itself. **Direct eval is out of scope**: `eval(s)` inside a function does not see that function's locals.
- **Errors.** Parse failure → `SyntaxError`; a construct the lowering does not handle (or malformed IR) → `EvalError`
  naming it, never a partial program.
- **Known gap**: the AOT program's own top-level `var`/`let` bindings are slots, not global-object properties (D-380), so
  run-time code cannot read them (`var x = 1; eval("x")` is a `ReferenceError`); top-level function declarations and
  anything stored on `globalThis` are visible.
- **Size and build cost.** Debug `libcrisol_abi.a` 63 MB → 211 MB; `cargo build -p crisol-abi` after a runtime edit
  ~28 s (oxc/Cranelift are already built for the CLI). A debug three-line program was 10.5 MB and would be 45 MB with the
  compiler linked in; the link now passes `-Wl,-dead_strip` (macOS) / `-Wl,--gc-sections` (Linux), which brings it to
  25.6 MB. Link time is unchanged (~0.3 s). A runtime built with `--no-default-features` drops the compiler and answers
  both with an `EvalError`.

## D-382

**The run-time compiler is linked only into programs that can use it.**

Status: Accepted

D-381 linked oxc and Cranelift into every program: the `eval`/`Function` natives called the JIT directly, the natives table
is always reachable, so dead stripping could not remove the compiler — a three-line debug program was 25.6 MB (10.5 MB
before D-381). Run-time compilation must cost nothing for a program that does not use it, in size, memory or start-up.

- **The compiler is reached only through a hook.** `eval` and `Function` call `dynamic_eval`/`dynamic_function`, which read
  a `OnceLock<DynamicCode>` that starts empty — no static reference to the compiler. `crisol_enable_dynamic_code()`
  (`#[no_mangle]`) installs `jit::eval`/`jit::dynamic_function` into it and is the **only** code that names them.
- **The entry point calls it only when needed.** The build scans the lowered IR for a read of the global `eval` or
  `Function`, or a property of that name (`globalThis.eval`); a local that shadows either name is a slot read, not a global
  load, so it does not count. Only then does the generated `main` declare and call `crisol_enable_dynamic_code()`.
  Otherwise nothing references the compiler and `-dead_strip` (macOS) / `--gc-sections` (Linux) remove it.
- **Escape hatch.** `crisol build --dynamic-code` forces it in for code that reaches `Function` indirectly
  (`(function () {}).constructor("…")`, a computed key) — which the scan cannot see. Without it, such code gets an
  `EvalError` naming the flag, never a wrong answer.
- **Lazy when present.** The JIT module, its symbol table and its registries are created on the first compile; the hook
  check is one atomic load per `eval`/`Function` call and the collector's run-time-frame check one thread-local read per
  collection.

Measured (debug, macOS arm64): plain program **25.6 MB → 6.2 MB** (smaller than the 10.5 MB before D-381, because dead
stripping now also drops unused runtime code); a program that uses `eval`/`new Function` stays 25.6 MB. Windows links
without dead stripping and keeps the compiler (no change in behaviour, only size).

## D-383

**`Function`/`eval` with literal source is compiled at build time.**

Status: Accepted

D-382 made the run-time compiler cost nothing for programs that never use `eval`/`Function`, but a program that does
use them still paid for it in full: oxc and Cranelift linked in (a 25.6 MB debug binary), and every call parsed and
compiled its text while the program ran. Most such calls pass literal source, which the build can compile ahead of
time like the rest of the program.

- **Precompilation.** When the lowering meets `Function(…)`, `new Function(…)` or `eval(…)` whose callee is the global
  (not a local of that name) and whose arguments are all string literals (or substitution-free templates), it runs the
  same `lower_dynamic_function`/`lower_eval` the JIT would, appends the unit's functions to the program with their ids
  renumbered past its own, and lowers the call to `Op::PrecompiledDynamic { kind, entry, arguments }`.
- **Guarded, so never observable.** `crisol_precompiled_dynamic` looks the global up itself; if it is still `%Function%`
  /`%eval%` (cached at bootstrap) it runs the precompiled entry with `this` the global object — exactly what the run-time
  path would run — and otherwise calls or constructs whatever the global now holds with the original strings.
- **Errors keep their timing.** Source that does not parse compiles to a unit that throws the parser's `SyntaxError`
  when the call runs, as the specification requires — not at build time, and without a run-time compiler.
- **Linking follows actual need.** The build's scan counts a read of the global `Function`/`eval` only if the value can
  reach a call: a property read (`Function.prototype.call`), the right side of `instanceof`, `typeof`, a comparison, or
  the unwind `return` of its own exception check compile nothing; storing, passing, returning or calling it does. A
  program whose dynamic code is all literal links no compiler at all.

Measured (debug, macOS arm64): a program using literal `new Function`/`eval` throughout is **6.3 MB** (was 25.6 MB), and
2 000 iterations of `new Function("a", "return a + 1")(i)` take **0.04 s** against **0.97 s** through the JIT (~24×):
the code is native from the first call, with no parse or compile at run time. Computed source still goes through the
JIT, linked only when such a call is present.

## D-384

**Block-scoped declarations shadow; they no longer overwrite.** A function's locals were one name→slot map, so a
`let`/`const`/`class` inside a block reused the slot of an outer binding with the same name: `let x = 1; { let x = 2; }
x` was `2`, and `const a = 1; if (c) { const a = 2; } a` likewise.

- **A fresh slot per shadowing declaration, for the block's lifetime.** On entering a lexical environment, each name it
  declares that already resolves in the function gets a new slot (with a cell when a closure shares the name, made at
  entry as `hoist` does). On leaving, the old mapping is restored, and a name that was new to the block stops resolving,
  so `{ let fresh; } typeof fresh` falls through to the global lookup.
- **Where.** Plain blocks; `try`, `catch` and `finally` bodies; the `catch` parameter; the `switch` case block (one
  environment for all cases); `for (let/const …;;)` heads; and `for (let/const … of/in …)` heads. In a generator the
  shadowing slot gets its own key on the generator object, so the two bindings never share the property across a
  `yield`.
- **Free at run time.** It is a lowering-time renaming: no environment objects, no extra loads. A name that is not
  shadowed keeps the single slot it had before.
- Function declarations in blocks stay function-scoped (Annex B), as before.

## D-387

**A direct `eval` of a literal is lowered inline, in its caller's scope.** D-383 compiled literal `eval` source at
build time, but as a separate global-scope unit, so `function f() { var x = 1; return eval("x + 1"); }` threw
`x is not defined`. Direct eval's whole point is the caller's scope.

- **Inline.** The source is parsed when the caller is lowered, and its statements are lowered right there, between a
  guard and a join: locals, `this`, `arguments` and `new.target` are the caller's own slots, a `throw` reaches the
  caller's handlers, and the completion value (the last expression statement's, at the eval's own depth) is the call's
  value.
- **Scoping.** The eval's `let`/`const`/`class` live only for the eval (D-384's lexical environments). A sloppy eval's
  `var`s and functions join the caller's function scope, and at a script's top level they are also defined on the
  global object, as an indirect eval's are. A strict eval (strict caller or its own directive) keeps them to itself.
- **Captures.** Escape analysis parses the literal and walks it at the call's depth, so a closure the eval code
  creates, or an outer variable it assigns, gets a cell exactly as written-out code would.
- **Guarded, so never observable.** `crisol_precompiled_dynamic` kind 2 answers the hole marker while the global
  `eval` is the built-in, and the inline code runs; otherwise the replacement is called with the original strings.
  Source that does not parse becomes a `throw new SyntaxError(…)` at the call; source the lowering cannot handle falls
  back to the run-time compiler.
- **Cost.** One runtime call and a compare at the call site; no run-time compiler is linked (a literal-only program is
  6.3 MB, as in D-383) and no parse happens at run time.

## D-388

**An array literal defines its elements.** `CreateArray` filled each element with `crisol_computed_store` — a
`[[Set]]` — so an accessor up the chain took part: with a getter-only `Array.prototype[0]`, `[true]` lost its element
to the refused write and `[true][0]` answered the getter's `false` (test262's `indexOf`/`lastIndexOf` `-9-b-i-*` cases).
The specification's `ArrayLiteral` is `CreateDataPropertyOrThrow`.

- Elements are now written by `crisol_array_initialize(array, index, value)`: a direct write into the element store of
  the array `crisol_create_array` just made, with the index a plain integer. No property lookup, no prototype walk, no
  typed-array or proxy check — every literal is cheaper to build than before, as well as correct.
- The hole marker still writes a hole, so `[1, , 3]` keeps its gap (D-282).

## D-389

**Async generators await what they yield and return, and a rejected await is thrown into the body.** Three shortcuts
recorded in D-267 were observable: `yield p` handed the consumer the promise itself (`Array.fromAsync` with a mapping
function multiplied promises into `NaN`), `return p` did too, and a rejected `await` rejected the consumer's promise
instead of reaching the generator's own `try`/`catch`.

- `yield e` in an async generator lowers to an await of `e` followed by the yield of the settled value
  (`AsyncGeneratorYield`); `return e` to an await of `e` followed by the return. Both awaits are ordinary suspensions,
  so a rejection is thrown at that point in the body.
- The await-resume callback flags a rejection with `GEN_THROW`, exactly as an async function's does (D-293), and drives
  on: the resume point raises it, and only an uncaught one rejects the result promise.
- Still a shortcut: `throw()` on a suspended generator does not resume a `catch`, as for sync generators.

## D-390

**A `JSON.parse` reviver is handed `{ source }`** (JSON.parse source text access): the third argument, a fresh object
whose `source` is the exact text of a primitive (`1.0`, `-0`, `"s"`), present only while the holder still has the value
parsing put there. A reviver that replaces or adds a value gets an empty context for it and for everything under it.

- `crisol_builtins::sources` walks the validated text once more and returns a `Source` tree shaped like the value; the
  runtime pairs it with the parsed graph into parse records (value + source + children). Both are built **only when a
  reviver is passed**, so a plain `JSON.parse` is unchanged in cost.
- A record applies while `SameValue(record.value, current)`: identity for objects, content for strings, exact bits for
  numbers (`-0` is not `0`). Every recorded value is rooted for the walk, so a string the reviver detaches can still be
  compared.

## D-391

**The global object inherits from `Object.prototype`, and `RegExp.prototype.source` escapes its pattern.**

- The global object's `[[Prototype]]` is implementation-defined; every host makes it `Object.prototype`, and code
  relies on it (`globalThis.hasOwnProperty(…)`, `this.toString()`, `Object.getPrototypeOf(this).isPrototypeOf(this)`).
  It was `null`. Set once the intrinsics exist (`settle_global_attributes`).
- `source` now applies `EscapeRegExpPattern`: `(?:)` for the empty pattern, `\/` for a `/` that is neither escaped nor
  in a class, and escapes for line terminators, so `eval("/" + re.source + "/")` is the same regular expression.
  Patterns from literals never need it, and the getter then returns the stored text without allocating.

## D-392

**`for-of` is lazy and closes its iterator; a generator's `return()` runs its `finally` blocks; a labelled jump runs every
`finally` it leaves.** `for-of` over anything but an array drained the iterator into an array before the first turn
(`crisol_iterate`, D-194): an endless generator never let the loop start, a generator's side effects all ran before the
body, and `break` never called `return()`.

- **Three operations instead of one.** `Op::IterateOpen` is `GetIterator`: an array is answered as itself (the D-194
  index walk, unchanged in cost: one runtime call and one element read per turn, length re-read each turn), a string as
  its code points, anything else as an iteration record holding the iterator and its `next`, read once.
  `Op::IterateStep` answers the next value or the hole marker when done. `Op::IterateClose` is `IteratorClose`.
- **Closed through the finally machinery (D-253).** The loop sits in the scaffolding a `try … finally` builds; its
  finally block closes the iterator when the body was running — `break`, a labelled jump out, `return`, a throw from the
  body or from binding the value — and not when the iterator finished or its own `next` threw. A throw keeps its
  exception whatever `return()` does; any other exit lets `return()`'s error, or a non-object result, replace it.
- **`return()` resumes the generator as a `return`.** The runtime flags the resume (`__genReturning`) and the `yield` it
  stopped at becomes `return v`, routed through every enclosing `finally`; a `finally` that yields suspends there. A
  generator not started or already finished completes with `v`, as before. The check is one property load per `yield`
  resume, none per `await`.
- **Labelled jumps cross every finally between them and their target.** `exit_loop` picked the finallys pushed at the
  current loop depth, which is right only for the innermost loop; `continue outer` from inside an inner loop's
  `try … finally` skipped it. It now crosses every finally pushed after the target loop was entered.
- Destructuring and `yield*` still drain through `Op::Iterate`.
## D-385

**Strict-mode stores throw instead of failing silently, at no cost to sloppy code.**

Status: Accepted

The lowering knew which code was strict (`"use strict"`, classes, modules) but no store carried it, and the runtime had
only the sloppy `[[Set]]`: in strict code a write to a primitive, to a frozen, non-writable, non-extensible or getter-only
property, to a pinned array `length`, or to an undeclared name all completed silently where the specification requires a
`TypeError` (`ReferenceError` for the name). test262 runs every `onlyStrict` case with `"use strict";` prepended, and many
of those assert exactly these errors.

- **What.** `Op::PropertyStore`, `Op::ComputedStore` and `Op::Delete` carry `strict: bool`, set from the lowering's
  `strict` at every user-level assignment: plain, compound, logical, `++`/`--` and destructuring targets. Internal stores
  (generator state, cells, class/prototype wiring, class fields, which define rather than set, and private fields, which are
  not properties) stay `false`. A strict assignment to a name that resolves to no binding lowers to the new
  `Op::GlobalStore`, which writes the global object's property when it exists and raises `ReferenceError` when it does not;
  compound, logical and update forms read it through `GlobalLoad` first. Strict code prints as `set.strict`,
  `delete.strict` and `set-global.strict` in an IR dump; sloppy code prints as before.
- **Where.** Codegen picks a separate symbol for each strict op — `crisol_property_store_strict`,
  `crisol_computed_store_strict`, `crisol_delete_strict`, `crisol_global_store_strict` — listed in `runtime_symbols()` and
  in the JIT's table. In the runtime the store bodies became `property_store::<STRICT>`, `computed_store::<STRICT>` and
  `symbol_property_store_with::<STRICT>`, and every silent refusal returns `refused::<STRICT>(…)`, which raises
  `TypeError` when strict. `store_element` reports `Refused` apart from `Stored`; a shrink stopped by a non-configurable
  element, a proxy `set` trap answering falsish and an inherited non-writable data property (`OrdinarySet` 2.a) refuse in
  strict code. A strict write to a primitive (`primitive_store_strict`) calls a setter found on the wrapper's prototype
  chain with the primitive as `this`, and otherwise raises; a string's own `length` and indices refuse first.
  `crisol_delete_strict` raises when `crisol_delete` answers `false`.
- **Why sloppy code pays nothing.** Strictness is known when the IR is built, so it chooses the symbol, not a run-time
  flag (no thread-local mode). The sloppy `#[no_mangle]` entry points are thin wrappers over the `::<false>` copies, where
  every `STRICT` test is a constant and `refused` is `undefined` with its message closure never built — the same machine
  code path the bodies had. Behaviour of sloppy code is unchanged, including its known gaps (an unresolved sloppy
  assignment still makes a local rather than a global; an inherited non-writable property is still shadowed).
## D-386

**Map and Set iterators are live objects over tombstoned backing arrays.**

Status: Accepted

D-232 snapshotted a collection into a fresh array and handed back an Array Iterator over it, so an entry added during a
walk was never seen, a deleted one still was, `clear()` then `add()` was missed, and `toString` said `[object Array
Iterator]`.

- **Tombstones.** `delete` writes `Value::EMPTY` (the hole marker, which no program value can be) into the entry's key slot
  — and its value slot, for a Map — and decrements `[[Size]]`; nothing shifts, so an index into the backing array keeps
  naming the same entry. Every walker skips `EMPTY` keys: `find_entry`, `forEach`, the set methods, `set_elements`, and the
  iterators. `size` is `[[Size]]`, never the array's length. Weak collections are never iterated and still shift.
- **Compaction with forwarding.** When a delete leaves more holes than live entries in an array of at least eight entries,
  the survivors move to a fresh backing array, `__entries` points at it, and the old array's one internal slot records a
  forward link to it. The old array's elements are then replaced by the ascending indices its live entries had, so the
  entries' storage is freed at once. A cursor holding `(old array, index)` moves lazily on its next step: the new index is
  `stride ×` the live entries before `index` (a binary search over those indices), hop after hop. `clear` forwards to a
  fresh empty array and empties the old one, so a part-way iterator lands at the start and sees whatever is added after.
  No registry: an old array lives exactly as long as an iterator or walk holds it. `LiveCursor`/`LIVE_CURSORS` are gone;
  `forEach` and the set methods' live walks hold `(array, index)` on the Rust stack and follow the same links, rooting the
  array across each callback.
- **Iterator objects.** `%MapIteratorPrototype%` and `%SetIteratorPrototype%` inherit `%Iterator.prototype%` and each carry
  their own `next` (length 0, non-enumerable) and a `[Symbol.toStringTag]` of `"Map Iterator"`/`"Set Iterator"`
  (non-writable, non-enumerable, configurable). An iterator is an object with four internal slots — a `false` marker
  (functions hold a number there, proxies `null`, promises `true`), the backing array, the next index, and the kind — and no
  properties. Exhaustion clears the array slot, as the specification forgets `[[IteratedObject]]`, so it stays done. `next`
  on anything but an iterator of its own kind is a `TypeError`.
- **Draining stays as it was.** Spread, destructuring, `Array.from`, `new Map(map)` and `for-of` still reach the iterator
  through the protocol; `step_cached_iterator` steps a built-in collection iterator in place (its `next` is the built-in
  one for the kind, so the result object it would make is unobservable). `for-of` itself still drains its iterable before
  the first turn, so liveness shows through a held iterator's `next` and through `forEach`, not yet through `for-of`.
- **Lookups.** `find_entry` scans under one heap borrow: a non-string key compares bits or numbers off the element slice,
  and a string key reads each candidate's text in place instead of copying both sides out per element.
- **Cost model.** Memory: a backing array grows to at most twice its live entries (plus eight) before compacting; it carries
  one internal slot; an iterator is one object with four internal slots; a forwarded array keeps one number per entry that
  was live when it moved, and only while something holds it. Speed: `delete` is O(find) plus amortised O(1) compaction,
  `clear` is O(1) plus one empty-array allocation when non-empty, an iterator step is amortised O(1), and a forward hop is
  O(log n) once.
- **Deferred.** A lazy `for-of` (stepping the iterator per turn, with `IteratorClose` on `break`/`return`/`throw`) is a
  separate lowering change; once it lands, a `for-of` over a Map or Set is live through these same iterators.

Measured (macOS arm64, the default profile, best of two, machine shared with other builds so ±20%): 3 000 `set`s and 30 000
numeric `get`s on a Map 0.79 s → 0.37 s; 6 000 string-key `get`s on a 1 500-entry Map 0.73 s → 0.13 s; `for (const [k, v] of
map)` over 3 000 entries ×100 5.0 s → 0.81 s (the drain no longer builds a snapshot and an Array Iterator); `[...map.keys()]`
×100 0.80 s → 0.50 s; 4 000 deletes then re-adds 0.41 s → 0.17 s; `Set.prototype.forEach` unchanged at 0.28 s; 200 000
set/delete pairs on a 1 000-entry Map 6.1 s → 2.7 s at peak RSS 41.7 MB → 43.5 MB, and 43.7 MB with a stale iterator held
throughout. A program's binary grows ~40 KB.

## D-393

**Array destructuring steps its iterator once per element and closes it.** `[a, b] = it` drained `it` into an array
first (`Op::Iterate`), so `const [first] = endless()` never finished, and an iterator left with values was never
closed.

- `destructure_iterable` serves binding patterns and assignment targets alike: `Op::IterateOpen`, then one
  `Op::IterateStep` per element (an elision still steps), a rest element gathering the remainder in a loop, and
  `Op::IterateClose` when the iterator was not run to the end — its error reported after a normal finish, suppressed
  when a default or nested pattern threw. `[[Done]]` is set before each step and cleared when it produced a value, so a
  throwing `next` and an exhausted iterator are both left unclosed, as the specification requires.
- An array is still walked by index (D-392's fast path), so `[a, b] = [1, 2]` reads two elements and closes nothing.
- **`yield*` shares `for-of`'s loop** (`iteration_loop` now takes the turn as a callback): `yield* inner` steps `inner`
  lazily and yields each value, and a `return()` on the delegating generator closes `inner` through the loop's finally.
  Recorded gaps: a sent value is not forwarded to `inner`, a `throw()` is raised at the delegating `yield` (closing
  `inner`) rather than forwarded, and the expression's value (the inner return value) is not produced.

## D-394

**`for await` closes its iterator, and an async generator's `return()` runs its `finally` blocks.**

- `iteration_loop` (D-392) takes its turn and its close as callbacks, so `for-of`, `yield*` and `for await` share one
  loop, one finalizer and one closing rule. `for await`'s turn awaits `next()` and then the value (for a sync iterable,
  `CreateAsyncFromSyncIterator`); its close calls `return()` through `crisol_iterate_close` — which now also accepts a
  bare iterator and hands back what `return()` answered — and awaits that. For a throw completion the await still
  happens, under a local handler that drops a rejection, so the loop's own exception continues.
- `%AsyncGeneratorPrototype%.return(v)` on a generator suspended at a `yield` resumes it with the returning flag D-392
  added, through the async driver, so its `finally` blocks run (awaiting, yielding or throwing as they would). Not
  started or finished, it settles `{ value: v, done: true }` as before.

## D-396

**`Date.prototype.toTemporalInstant` exists, minimally.** It answers an object whose `epochNanoseconds` is the time value
× 10⁶ as a BigInt, throwing a `TypeError` for a non-date and a `RangeError` for an invalid one, as `toISOString` does.
Temporal itself is not provided: no `Temporal` global and no `Temporal.Instant` prototype, so code that feature-tests
`globalThis.Temporal` finds it absent rather than half-present. The method costs one native entry.
## D-395

**A string can hold a lone UTF-16 surrogate: stored as WTF-8 in the cell's byte store, only when it has one.**

Status: Accepted

A string was Rust UTF-8 text, so `"\uD834"` became U+FFFD at the parser and every builder (`fromCharCode`, `slice` at a
pair's midpoint, `fromCodePoint`), `"\uD83D" + "\uDE00"` was two replacement characters, `JSON.stringify("\uD834")` printed
one instead of `"\ud834"`, `isWellFormed` was always true, and a non-Unicode pattern could not match half of a pair.

- **Representation: WTF-8, and only for the strings that need it.** A well-formed string is stored exactly as before, a
  `str` in the cell's `text`. A string with a lone surrogate keeps WTF-8 bytes (a surrogate is the three bytes `ED A0..BF
  xx`) in the cell's existing `bytes` field with `text` empty — no new field, no flag, no cell grows; "string cell with no
  `text`" *is* the flag. `Heap::with_wtf8` reads either kind; `with_text` still hands out `&str`.
- **Why not an escape into private-use code points.** Mapping U+D800+k to U+10F800+k would keep Rust `String`
  everywhere, but it collides with real text in that range, and the corpus has 454 String/RegExp/JSON files that use
  U+10F800–U+10FFFF — the generated property-escape tests build one string holding both the surrogates and that range,
  so `\p{Co}` and `\P{Script=Common}` would read the two as one character. WTF-8 has no collision at all.
- **Canonical form.** A surrogate pair is never two three-byte surrogates: every builder (`wtf8::push_code_point`,
  `wtf8::push` for concatenation, `from_utf16`) merges a trailing surrogate onto a leading one at the join, so WTF-8
  without a surrogate is UTF-8 and is stored as `text`. Equal code units are equal bytes: `===` (`Heap::same_string`,
  in place, no copies), `Map`/`Set` keys (`find_entry` compares stored bytes) and `SameValue` stay byte comparisons.
- **Helpers** (`crisol_builtins::wtf8`): `utf16_len`, `utf16_units`/`extend_units`, `from_utf16`, `push_code_point`,
  `push`, `cmp_utf16` (code-unit order: a byte compare of the common prefix, then one code point decoded), `to_lossy`,
  and the parser's escape (`to_escaped`/`from_escaped`). In the runtime, `Contents` (`Text(String)` | `Wtf8(Vec<u8>)`)
  is the faithful read; `contents_of`, `to_contents`, `argument_contents`/`argument_units`, `coercible_contents`/
  `coercible_units`, `string_units`, `new_string_units` and `new_string_wtf8` replace the ad-hoc `encode_utf16` /
  `from_utf16_lossy` pairs. `text_of` stays, documented as lossy (U+FFFD), for the paths that only need text.
- **Literals.** oxc escapes a literal with a lone surrogate (`lone_surrogates`: U+FFFD + four hex digits). The lowering
  emits `Constant::EscapedString`; codegen calls the same `crisol_create_string` with the length's top bit set, and the
  runtime decodes the escape. No new entry point for codegen or the JIT, one bit test for every other literal.
- **What is faithful.** `+`, template literals, `concat`, `join`, `repeat`, `length`, indexing, `charAt`/`charCodeAt`/
  `codePointAt`/`at`, `slice`/`substring`/`substr`, `indexOf`/`lastIndexOf`/`includes`/`startsWith`/`endsWith`,
  `padStart`/`padEnd`, `split` with a string separator, `trim*`, case mapping and `normalize` (per well-formed run),
  iteration and spread, `String()`/`new String()`, `fromCharCode`/`fromCodePoint`, `isWellFormed`/`toWellFormed`,
  `JSON.stringify` (`\uXXXX` lowercase), relational comparison and sort, `Map`/`Set` keys, and property keys.
  `encodeURI`/`encodeURIComponent`/`decodeURI`/`decodeURIComponent` are new, and a lone surrogate is a `URIError`.
- **Property keys.** Names are `str` through the shape tree and the `(pointer, length)` ABI, so a key with a lone
  surrogate is spelled U+FDD0 (a noncharacter reserved for internal use) followed by its escape, and `name_value` turns
  it back into the string wherever a name becomes a value (`Object.keys`, `for-in`, traps, `JSON`). Canonical, so equal
  strings name one property; it can be confused only with a real name beginning U+FDD0 that also contains U+FFFD
  followed by a surrogate's hex digits.
- **RegExp.** `JsRegExp::wants_units` sends a subject to `exec_units` (regress's `utf16` feature) when it holds a lone
  surrogate, or when the pattern is not Unicode-mode and the subject has a supplementary character — `/./.exec("𝌆")`
  is the leading surrogate alone, `find_from_ucs2`; Unicode mode uses `find_from_utf16`. Offsets are then code units and
  `Subject` builds the result from the units. Every other subject keeps the byte path. A non-Unicode pattern that itself
  names a supplementary character (`/𠮷/`, `/\uD842\uDFB7/`) keeps code-point matching (`find_from_utf16`, or the byte
  path): regress compiles it to one code point, which a unit-at-a-time matcher never meets.
- **Cost model.** Memory: none for well-formed strings (same cell, same `Box<str>`); an ill-formed string's bytes are
  the same length as the U+FFFD text it used to be. Speed: well-formed paths do what they did — concatenation is still
  `String + &str`, and `===` and `<` got cheaper (compared in place instead of copying both sides out). The checks added
  to hot paths are a `match` on `Contents` and, for `exec`, one byte scan for `>= 0xF0` on non-Unicode patterns. Only
  strings that hold a lone surrogate pay the WTF-8 path (a `has_surrogate` scan when one is built).
- **Deferred.** `replace`/`replaceAll` and `RegExp.prototype[Symbol.replace]`/`[Symbol.split]` still read their subject
  lossily (U+FFFD), as do `localeCompare`, `String.raw`'s substitutions and number/date formatting inputs; a class
  member or destructuring key spelled with a lone surrogate in source is not yet routed through the computed path.

Measured (macOS arm64, the default profile, best of five, same machine): a string micro-benchmark over ASCII text —
20 000 `s + "ab"` plus 200 000 `base + i` 224 → 218 ms; `charAt` every 7th unit of a 1 760-unit string ×200 538 → 340
ms; 100 000 `indexOf("lazy dog", k)` 726 → 698 ms; 3 000 `split(" ")` 137 → 135 ms; 300 000 `===` on fresh equal
strings 332 → 249 ms. test262 (local corpus, scripts built and run one by one): `built-ins/String` 1200 → 1208 of 1223,
`built-ins/JSON/stringify` 63 → 64 of 66, `built-ins/RegExp` outside `property-escapes/generated` 1211 → 1224 of 1410,
and a 39-file sample of `property-escapes/generated` 34 → 36; no case that passed before fails now.

**D-395 follow-up: the marked key spelling is injective.** A well-formed key beginning with U+FDD0 is itself escaped
with the marker (`well_formed_key_name`, in `key_of` and `key_name`), and every marked name decodes, so no real key can
alias one holding a lone surrogate. A string-literal key beginning with U+FDD0 takes the computed path in the frontend
(as one with a lone surrogate already did), so literal, computed and destructured access spell it the same way. Raw
paths that never meet such a key from source (JSON member names, built-in names) are unchanged.

## D-397

**Array `length` converts like `ArraySetLength`, and an inherited non-writable property refuses sloppy assignment.**

- `a.length = v` and `Object.defineProperty(a, "length", { value: v })` convert `v` with `ToUint32` and then `ToNumber`
  — two conversions, so an object's `valueOf` runs twice — and read the current length and its writability only
  after converting, so a conversion that froze the array is seen. The assignment converted with a non-coercing
  `ToNumber` (an object became `NaN`, a `RangeError`); a number still converts with no call.
- `OrdinarySet` step 2.a — a non-writable data property found up the chain refuses the write — now applies in sloppy
  code too, silently (D-385 had kept sloppy code shadowing it). Assigning `toString` on an object whose prototype
  froze it no longer creates an own property, as the specification's "override mistake" requires.

## D-399

**A sloppy function's `arguments` is mapped to its parameters (`CreateMappedArgumentsObject`), for the functions that can be mapped cheaply.**

- **Eligibility, decided in lowering** (`maps_arguments`). A function is mapped only if it is sloppy, a plain function
  (not an arrow, generator, async function, class member or class constructor), has a simple parameter list (identifiers
  only, no defaults, rest or patterns) of at least one parameter with no duplicate names and none named `arguments`, and
  its body names `arguments`, does not declare it, and holds no nested function, arrow or class and no direct `eval`
  call — so nothing can capture a parameter's slot. Every other function lowers exactly as before. Conservative on
  purpose: a sloppy function holding a closure, or one with duplicate parameter names, keeps the unmapped object.
- **Storage.** While index `i` is mapped, parameter `i`'s value *is* the `arguments` object's own data property `"i"` —
  the ordinary `[[Get]]`, `[[Set]]`, `[[GetOwnProperty]]` and enumeration need nothing new. The object is allocated
  with internal slots: slot 0 holds `EMPTY` (the mark — no other object kind puts it there), slot 1 the shape index the
  cached property slots were read under, and a pair per parameter: its value (`EMPTY` while mapped) and the property
  slot `"i"` occupies. An unmapped index, and every index at or past `argc` (never mapped), keeps its value in its pair.
  A changed shape (a property added, one revived after `delete`) re-reads the cached slots once.
- **Ops.** `Op::ParamGet { arguments, index }` and `Op::ParamSet { arguments, index, value }` (`crisol_param_get` /
  `crisol_param_set`); `index` is a constant. The frontend routes every `read`/`write` of a mapped function's parameter
  slot through them, against a private copy of the `arguments` object taken right after the prologue (so a sloppy
  `arguments = …` does not move the parameters). `Function::mapped_parameters` widens `crisol_create_arguments`'s last
  operand into a mode: 0 sloppy unmapped, 1 strict, `2 + n` mapped over `n` parameters. Neither op allocates, so
  neither is a safepoint.
- **Hooks** (§10.4.4.2/§10.4.4.5), taken only for an object carrying the mark: `ordinary_define_own_property` of a
  still-mapped index (every `defineProperty`/`Reflect.defineProperty`/`defineProperties`/`DefinePropertyOrThrow`
  route) runs the ordinary define, then an accessor descriptor unmaps with the value the parameter had and
  `writable: false` unmaps with the value now defined (a `writable: false` with no `value` keeps the mapped value);
  `crisol_delete` of a still-mapped index unmaps it with its last value when the delete succeeds; `Object.freeze`'s
  bulk path unmaps every index first (seal keeps the mapping, as it changes no writability). `[[Set]]` needs nothing.
- **Cost model.** An unmapped function's IR, prologue and code are unchanged (same `crisol_create_arguments` call with
  a constant). A mapped function pays one runtime call per parameter access — an internal-slot read, and while mapped a
  cached-slot read under one shape compare; no allocation, no key formatting. Every other object pays one internal-slot
  compare per ordinary define or (non-proxy) delete — the mark is checked before any key parsing.
- **Deferred.** Mapping for sloppy functions holding closures (their parameters would need cells that alias the
  object) and for duplicate parameter names (only the last occurrence maps). `eval` in such a function keeps it unmapped.

Measured: test262 (local corpus, scripts built and run one by one) — the 172 `built-ins` cases that write, delete or
define on `arguments` or are `Object/defineProperty|defineProperties|getOwnPropertyDescriptor` cases naming it: 166 →
172; all of `built-ins/Object/defineProperty`: 1123 → 1129 of 1131 (the two left
are not about `arguments`); no case that passed before fails now. A 3 000 000-iteration loop reading and writing a
parameter (default profile, three runs each, noisy machine): mapped 3.3–3.4 s against 4.0–4.1 s for the same function
unmapped before this change, and an unmapped twin 3.6–4.8 s against 4.0–4.2 s — the per-iteration `+` runtime calls
dominate, and the parameter call does not show.
## D-398

**`+`, `<` and unary `+` run `ToPrimitive` and can throw; a template substitution is its own IR operator.**

- `crisol_add` `ToPrimitive`s an Object operand with the **default** hint (`valueOf` first; a `Date` answers its
  string), left then right, and re-enters on the primitives; a symbol operand is a `TypeError`. It used to stringify an
  object string-hint-first and add one as `NaN`, so `"a" + {valueOf() {…}}` called `toString` and `1 + obj` was `NaN`.
  The call site already checked `+`'s result for the exception signal.
- **Template literals stop sharing `+`.** A substitution is `ToString` — the *string* hint, `toString` first — and
  `+` with a string on the left could not tell the two apart once `+` asked `valueOf` first. `BinaryOp::Concat`
  (`crisol_concat`) carries a substitution: a primitive goes straight to `crisol_add` (one allocation, as before), an
  object through `ToString`. The frontend checks its result unless the substitution is a proven string, so a throwing
  `toString` or a symbol now propagates instead of leaving a pending exception behind a `NaN`.
- `crisol_relational` takes `ToPrimitive(number)` with propagation and refuses a symbol; codegen hands its boxed answer
  on unchanged (it was re-boxed through an `icmp`), and the frontend checks it unless both operands are proven
  Numbers. Numeric comparisons stay an inline `fcmp` with no branch. `crisol_to_number` coerces an object or a symbol
  through the throwing `ToNumber`; its primitive path is unchanged.
- Cost: on the non-numeric paths, one tag compare per operand in `+` and one compare-and-branch after a non-numeric
  `<`. Deferred: `-`, `*`, `/` and the bitwise operators still read an object operand as `NaN`, and `==` still cannot
  propagate a throwing `ToPrimitive`.

**D-398 follow-up: every numeric operator converts objects, `~` exists, `==` can throw.** The arithmetic and bitwise
helpers run `ToPrimitive` (number hint) on an object operand, left before right, with a symbol a `TypeError`
(`numeric_operands`); two primitives pass after one kind check each. `~` had no code generation at all — any program
using it failed to compile — and is now `crisol_bit_not` (`ToInt32` complement, or `-x - 1` for a BigInt). `==`/`!=`
convert with the default hint through the throwing `ToPrimitive`, and an unproven comparison checks for the exception.
Every one of these operators carries a safepoint (`Op::can_collect`), since each can run user code or allocate.

## D-400

**Realms: `$262.createRealm()` builds a second set of intrinsics, a function runs in the realm that made it, and `GetPrototypeFromConstructor` falls back to `new.target`'s realm.**

- **Realm model.** A realm is a full set of intrinsics plus a global object, built by `Runtime::build_intrinsics` — the
  same sequence the program's own realm (realm 0) runs at start-up. `$262.createRealm()` builds realm N with the cells
  emptied and answers realm N's own `$262`, carrying `global` and `evalScript` (realm N's `%eval%`). Shared by every
  realm, as §6.1.5.1 and §20.4.2.2 require: the well-known symbols (a later realm reads them off realm 0's `%Symbol%`
  instead of making its own) and the `Symbol.for` registry, which was already one thread-local table. The heap, the
  shape tree and the microtask queue stay one per thread.
- **Intrinsic storage: the cells are swapped, not indexed.** The 38 intrinsic cells and the 11 typed-array prototype
  cells (`REALM_CELLS`, `RealmRecord`) always hold *the current realm's* intrinsics, and `REALMS` holds a record per
  realm. `enter_realm` saves the cells to the current realm's record and installs the target's: 49 copies each way.
  Rejected: a `RealmCell` reading `cells[CURRENT_REALM]` on every access. That puts a thread-local read on every `[]`,
  `{}` and thrown error of every program for a feature almost none use. With swapping, an intrinsic read is the
  single cell read it was, and the cost falls on the switch, which only a multi-realm program makes.
- **A function knows its realm.** A built-in made while realm N ≠ 0 is current gets a second internal slot holding N
  (`native_internals`, `stamp_realm`). Realm 0's built-ins keep exactly one slot, as before. A run-time-compiled
  function records the realm it was compiled in (`jit::REALMS`, filled only once a later realm compiles anything), so
  `new other.Function(…)` and `other.eval(…)` make functions of `other`. Build-time-compiled functions are realm 0's.
- **Current-realm switching.** `crisol_closure_code` resolves the callee of every call and construction (compiled code,
  `call_value`, `construct_with`). When the callee's realm is not the current one, it answers `cross_realm_call`. That
  body switches to the callee's realm, runs the callee, and switches back. A throw comes back as a returned signal, so
  the restore always runs. Built-ins therefore allocate with their own realm's prototypes and throw their own realm's
  errors, and a callback from the caller's realm runs in the caller's realm. A proxy has no realm and runs in its
  caller's realm, so a proxy invariant `TypeError` belongs to the realm that made the call; a trap's own call
  switches to the trap's realm as usual.
- **GetFunctionRealm** (`function_realm_now`): a function's recorded realm; for a bound function or a proxy, its target's
  realm, followed recursively; a `TypeError` for a revoked proxy; otherwise the current realm.
  `allocate_receiver_reading` serves every `new` and `Reflect.construct`, and now takes the constructor as well. When
  `new.target.prototype` is not an object, it links the receiver to `default_prototype_now(constructor, new.target)`:
  the constructor's `prototype` in `new.target`'s realm (the matching built-in is found there by native index), or
  that realm's `%Object.prototype%` for a compiled function. `Array` and `Function` build a fresh object instead of
  filling the receiver, so they re-link it (`relink_to_realm_of`). `ArraySpeciesCreate` implements step 6.c: another
  realm's `%Array%` counts as `undefined`, and its `@@species` is never read. The `ArrayCreate` fast paths
  (`is_realm_array_constructor`) take only the *current* realm's `%Array%`. Only an object is linked as a prototype
  now: `newTarget.prototype = ""` used to link the string cell.
- **GC.** The collector roots the current cells (`RealmRecord::capture`) and every record in `REALMS`
  (`other_realm_roots`). While realm N is being built, every other realm sits in its record and realm N's objects in
  the cells, so all of them are rooted on every allocation. Nothing allocates while `REALMS` is borrowed. The realm
  cases pass under `CRISOL_GC_STRESS=1` exactly as without it, including one that builds three realms over a 20 000-object
  live heap.
- **Cost model.** The realm machinery is reached only through `REALM_HOOKS`. The program's entry point installs it
  with `crisol_enable_realms()` only when the build sees a `createRealm` property read (`needs_realms`) or the program
  can compile source at run time. Without it, `$262.createRealm()` is a `TypeError` naming the reason, and dead
  stripping removes building, switching, `GetFunctionRealm` and the cross-realm fallbacks, as D-382 does for the JIT.
  Until a realm exists, `MULTI_REALM` (a process-wide `AtomicBool`) is false. A call or construction then pays one
  relaxed load and a branch that is never taken. Creating a built-in pays one more. The prototype fallback, the
  species check and the `Array` fast paths pay one each, and only on their rare paths. No intrinsic read changed. Once
  a realm exists, every call looks up the callee's realm (two internal-slot reads), and a cross-realm call adds two
  49-cell swaps.
- **Deferred.** `evalScript` is the realm's indirect `eval`, not ScriptEvaluation: a top-level `let` does not persist
  between calls. A primitive reaches the wrapper prototype of the realm that allocated its cell, so a string made in
  realm 0 reaches realm 0's `String.prototype` even when realm N code reads a property of it. With one realm, a
  receiver whose `new.target.prototype` is not an object stays unlinked unless the constructor's body supplies a
  default (unchanged; `Reflect.construct(Error, [], f)` with `f.prototype = null` still answers a null-prototype
  error). `Promise`'s run-time-ordered prototype read only recognises the current realm's `%Promise%`.

Measured: test262 (local corpus, scripts built and run one by one): the 101 `built-ins` files naming `createRealm` 0 → 100,
also 100 under `CRISOL_GC_STRESS=1`. The one left (`RegExp/prototype/Symbol.split/splitter-proto-from-ctor-realm`) needs a
sloppy `shared = this` in a `new Function` body to write the global, and run-time-compiled code makes a local there
in every realm. A 1003-file sample of `Array`, `Object`, `Promise`, `Proxy`, `Error`, `Reflect`, `Symbol`, `Boolean` and
`Map` gives 989 passing before and after, with no file changing state. A trivial program grows 2.5 KB of `__text`
(+0.1%, +9.6 KB on disk, debug-profile runtime); 1e6 `push`, `new Error`, `Object.keys` and `Math.max` run within noise
(12 alternating runs, median total 5.00 s before, 5.08 s after, minimum 4.82 s against 4.81 s), and start-up is unchanged.

## D-401

**Generator, async and async generator functions have their own prototypes and constructors.** Every closure inherited
`%Function.prototype%`, so `[object GeneratorFunction]` read `[object Function]` and `Object.getPrototypeOf(g).constructor`
was `Function`.

- `%GeneratorFunction.prototype%`, `%AsyncFunction.prototype%` and `%AsyncGeneratorFunction.prototype%` inherit
  `%Function.prototype%`, carry their tags, and are realm intrinsics (`REALM_CELLS`, D-400). The generator ones link to
  `%GeneratorPrototype%`/`%AsyncGeneratorPrototype%` through `prototype`/`constructor`. Their constructors
  (`GeneratorFunction` and siblings, reached only through `constructor`) compile through the run-time compiler like
  `Function`, and answer the same `EvalError` in a program that does not link it.
- The frontend records each generator/async function's kind; right after its closure is made, `Op::FunctionKind`
  (`crisol_function_kind`) sets the closure's `[[Prototype]]`, gives a generator's own `prototype` object a
  `%GeneratorPrototype%` parent and no `constructor`, and removes an async function's `prototype`. Plain functions emit
  nothing.
- `crisol_make_generator` takes the generator function itself (codegen passes the stub's incoming closure, kept on the
  stack map only in functions that make a generator) and links the generator to its `prototype` when that is an object
  (`OrdinaryCreateFromConstructor`), so `Object.getPrototypeOf(g()) === g.prototype`.

## D-402

**A string iterator inherits `%StringIteratorPrototype%`.** `"…"[Symbol.iterator]()` was an Array Iterator over the
code points (D-232), so it read `[object Array Iterator]` and shared `%ArrayIteratorPrototype%`. It is still walked
the same way, but is branded and inherits a realm intrinsic `%StringIteratorPrototype%` on `%Iterator.prototype%`,
with its own `next` (length 0, a `TypeError` for anything that is not a string iterator) and the `"String Iterator"`
tag. `for-of` and spread over a string keep their fast path.

## D-403

**A sloppy assignment to an undeclared name creates a global.** `PutValue` on an unresolvable reference in sloppy code
sets the global object's property, creating it; crisol made a hidden local of the assigning function instead (D-385
kept that for sloppy code), so `function f() { x = 5 } f(); x` threw and `new Function("shared = this")()` wrote
nothing visible. `Op::GlobalStore` now carries `strict`: strict code keeps D-385's `ReferenceError` for a missing
global, sloppy code calls `crisol_global_store`, a plain `[[Set]]` on the global object. Reads of the name were already
global loads, so they now see the write. An implicit global costs a property store, as the specification's model does;
declared variables are unaffected.


## D-404

**A primitive keeps no property a sloppy assignment gives it; `Reflect` and the primitive constructors follow the
specification.** `primitive_store::<STRICT>` serves every store gate: sloppy code drops the write (an inherited setter
still runs) where it used to box and store. `Reflect.set` goes through `set_with_receiver` (typed arrays keep their own
path), `Reflect.has` runs `ToPropertyKey`, `Reflect.apply` refuses a non-object argument list. `Symbol` and `BigInt`
throw on `new` and are no longer listed as non-constructors, so `Reflect.construct` and `class extends` see them as
constructors that refuse. A bound function passes a subclass `new.target` through. `Error`'s `cause` is configurable
and `Error.prototype.toString.length` is 0.

## D-406

**A script's top-level `var` and function declarations are properties of the global object, sharing the binding's
cell.** `this.x++` beside `var x` changed a property nothing read, `hasOwnProperty.call(this, "x")` was false, and
`Function("return x")` could not see `x`. Rather than routing every read of a top-level variable through the global
object (a property lookup per access), each binding stays a cell — the script's own reads and writes are unchanged — and
`Op::BindGlobal` installs an accessor on the global object whose getter and setter read and write that cell. The pair is
`[get, set, cell]`; the third element marks it, so `getOwnPropertyDescriptor` reports a writable data property
(enumerable, non-configurable, per `CreateGlobalVarBinding`/`CreateGlobalFunctionBinding`), `defineProperty` with a
writable data descriptor writes the cell, and `crisol_global_load` and the runtime's own global reads go straight to the
cell. A `var` naming an existing global takes its value. Gated on the program being able to reach its global object at
all (`this`, `globalThis`, `eval`, `Function`, `$262`), so a program that cannot observe the difference keeps plain
slots and pays nothing. `crisol_global_load` also answers properties the global object inherits and calls accessors
rather than returning their pair.
## D-405

**Sloppy `with (obj) body` is lowered; the body's identifiers ask the object first.** Any program containing `with` was
refused (`statement`), which failed every test262 case using it, including the nine `Proxy/has/*with*` ones.

- **Model.** An object environment record per statement. The object is `ToObject`ed on entry (`UnaryOp::ToObject`,
  `crisol_to_object`; `null`/`undefined` a `TypeError`) and kept in a hidden slot of the owning function (`" with0"`,
  `" with1"`, …, unique per lowering). `HasBinding` is one new op, `Op::WithHas { object, name }` →
  `crisol_with_has(object, name, length)`: `HasProperty` through `crisol_in` (so a proxy's `has` trap runs, and a revoked
  proxy throws), then `object[@@unscopables]`, whose truthy `name` hides the binding. It can run user code, so it is in
  `can_collect` and gets a safepoint, as `ToObject` does.
- **Lowering.** `Lowering::with_scopes` is a stack of active statements. Every identifier site — reads, `=`, compound,
  `++`/`--`, `&&=`/`||=`/`??=`, destructuring targets, a `var` initialiser or `for (var x in …)` step, `typeof x`,
  `delete x`, and `x()`/`x?.()` — asks `with_reference(name)`, which resolves the reference **once**: each applicable
  object innermost first, `WithHas` and a branch, leaving the object that has the name (or `undefined`) in a temporary.
  The use then branches on it: `PropertyLoad`/`PropertyStore`/`Delete` on the object, or the ordinary binding path
  (`identifier_value`, `assign_binding`, both factored out unchanged). The temporary is exactly the call's `this`. `x = v`
  and `var x = v` resolve before the right side runs, as the specification orders it.
- **Inner bindings bypass the object.** A name is inner to a `with` when a scope nested in the body owns it (a
  parameter, local or `arguments` of a nested function — captures excluded), or when the owning function binds it now to
  a slot it did not bind when the statement began (a block `let`/`const`/`class`/function in the body; `enter_lexical`
  gives a shadowing declaration a fresh slot). An inner binding stops the walk, so no `with` further out is asked
  either. A `var` is hoisted to the function before the statement, so it is outer and `with ({x: 1}) { var x = 2; }`
  writes `obj.x`; `collect_var_names_of` now descends into a `with` body.
- **Closures.** A function created in the body reaches the hidden slot by the ordinary capture machinery and emits the
  same check for its free names, so it sees the object when it runs later. The slot is never shared (no source name
  can spell it), so a closure copies the object at creation: each iteration of `for (…) with (objs[i]) fs.push(() => n)`
  keeps its own.
- **Cost.** With no `with` active, `with_reference` returns `None` after one empty-`Vec` check and emits nothing; the
  refactored read/assign paths emit the same instructions, so the IR of `with`-free code is unchanged (the snapshot
  corpus is untouched). Only an identifier that can resolve through a `with` pays: one `crisol_with_has` call per
  applicable object, a branch, and a temporary.
- **Approximations.** `GetBindingValue`/`SetMutableBinding` do not re-run `HasProperty` (a proxy's `has` trap runs once
  per reference, not twice), so a property deleted between resolution and use is read as `undefined` and written by
  `Set`, which matches sloppy semantics but not the strict `ReferenceError`. A destructuring or `for (… in/of …)` target
  is resolved at its write, after the value. Not routed through the object: a tagged template's tag (read through it,
  but called with `this` undefined), a callee named `eval`/`Function` that the build precompiles (D-383), and code a
  direct `eval` in the body compiles. `with` in strict code is refused at build (a note) rather than reported as a
  `SyntaxError`, since the parser leaves that early error to semantic analysis.


## D-407

**NamedEvaluation names anonymous functions and classes wherever the specification says.** Only `var`/`let`/`const`
initialisers and object-literal values named a function, and an anonymous class was called `"anonymous"`. A single
`named_value` lowers an anonymous function definition (function, generator, async function, arrow or class, through
parentheses) under the name it is being bound to — declarators, `=` and the logical assignments to an identifier,
destructuring defaults in bindings, parameters and assignment patterns, object-literal values (not the `__proto__:`
setter form) and named class fields. A class's name is set before its static members, which are now **defined**
rather than assigned — as are prototype methods and fields — so a `static name()` wins and a field does not run an
inherited setter. Free: the name is a constant the closure is created with.

## D-408

**Immutable bindings refuse assignment.** `const c = 1; c = 2` wrote. Each function records which of its slots are
immutable — a `const` (marked by `hoist`, so a closure lowered early sees it), a `for (const …)` head, a class
expression's own name — and an assignment, compound assignment, update or logical assignment that resolves to one
lowers to `UnaryOp::ThrowConstAssign`, a `TypeError`. A named function expression whose body mentions its own name now
binds it, in an environment between the enclosing scope and the function — a fresh cell the closure captures, gone
after the expression — so `var f = function g() { return g; }` and recursive function expressions work; a write to it
is ignored in sloppy code and a `TypeError` in strict code. Bodies that never mention their name pay nothing.

## D-409

**The temporal dead zone.** A `let`, `const` or `class` read or assigned before its declaration ran was `undefined`
(or the stale slot). `hoist` now writes the hole marker into each lexical binding and records it as uninitialised;
the declaration marks it initialised in lowering order. A use lowered while the binding is still uninitialised —
before the declaration, or inside a closure created before it (a hoisted function) — compares against the hole and
throws `UnaryOp::ThrowUninitialized`, a `ReferenceError`. Straight-line code after the declaration, which is nearly
all of it, emits no check.

## D-410

**Early errors are checked before lowering.** oxc's parser reports grammar errors but not the specification's static
semantics, so about 1,600 test262 cases that must be `SyntaxError`s compiled and ran. `early::early_errors` is that
pass, a visitor over the AST run on every unit — script, module, `eval` and `Function` source — before lowering, its
findings reported as parse errors. It encodes only rules whose failure is certain: lexically declared names unique and
disjoint from var-declared names (a `var` counted at every block it passes through), from parameters and from a catch
parameter, with Annex B's sloppy duplicate block functions and `var` over a simple catch parameter allowed; strict
code's `eval`/`arguments` bindings and assignments, future reserved words, `delete` of a name, legacy octal literals
and escapes, duplicate parameters (also for arrows, methods, generators, async functions and non-simple lists), and
`"use strict"` with non-simple parameters; function declarations as loop bodies, labelled or `if` branches outside
sloppy code; labels (duplicates, undefined targets, `continue` to a non-loop, unlabelled jumps outside what they
leave); `new.target` outside functions, `super.x` outside methods, `super()` outside derived constructors, `arguments`
in field initialisers; one plain constructor, no `static prototype`, no field called `constructor`, private names
declared once (getter/setter pairs excepted), never `#constructor`, never deleted, every reference declared by an
enclosing class. `eval` code is checked without refusing `new.target`/`super`, which its caller may allow. The lowering
also drops a dead-zone binding's hole store when no check reads it (D-409), so code without one lowers as before.

## D-414

**Generators and async functions have their own `arguments`.** A generator lowers as an outer stub plus a state-machine
body, and nothing bound `arguments` in either, so `function* g() { yield arguments.length }` threw
`arguments is not defined` (or, nested in a function, silently read that function's). When a non-arrow generator,
async function or async generator mentions `arguments`, the stub builds the arguments object in its prologue (the lazy
`bind_arguments` of ordinary functions, available to parameter defaults) and stores it on the generator object like a
parameter; the body declares `arguments` as a generator local, so reads, suspensions and arrows in the body all see it.
It is unmapped — the parameters live on the generator object — with `callee` callable in sloppy simple lists. Bodies
that never mention it are unchanged.

## D-413

**`%TypedArray%` exists.** Each typed-array constructor inherited from `Function.prototype` and carried its own `of`
and `from`, so `Object.getPrototypeOf(Int8Array)` — how test262's harness reaches `%TypedArray%` — was
`Function.prototype`, and every case reading `TypedArray.prototype.<method>` failed on `undefined`. `%TypedArray%` is
now an abstract constructor (a `TypeError` when called or constructed) named `TypedArray`, length 0, with
`prototype` (the shared `%TypedArray%.prototype`, which links back through `constructor`), `of`, `from` and
`get [Symbol.species]`; the nine constructors inherit from it. It is linked after the pass that gives every global
function `Function.prototype`, which would otherwise undo it.

## D-418

**Annex B: block-level functions in sloppy code, and the legacy built-ins.** B.3.3: a plain function declared in a
sloppy block (or `if` branch, `switch` case, loop body, `try` part) also creates a `var` of its name in the enclosing
function, script or `eval` — `undefined` until the declaration is evaluated, which copies the block's function into
it — unless a parameter or an enclosing `let`/`const`/`class`/catch parameter of the name would make that `var` an
early error. `annexb_functions` finds them (with their offsets), `hoist_annexb` declares the `var`s beside the
function's own (global bindings at a script's top level, D-406; from the global's current value, set rather than
defined, in a top-level sloppy `eval`), and the declaration's statement copies the value. Block function declarations
are now lexical in their block, so the block binding and the `var` are distinct; a function as an `if` branch is
block-wrapped (B.3.4). Built-ins: the thirteen String HTML methods (`CreateHTML`), `trimLeft`/`trimRight` and
`toGMTString` as the same objects as `trimStart`/`trimEnd`/`toUTCString`, `escape`/`unescape`, `getYear`/`setYear`.
Also here: class fields and methods defined on a proxy, a non-extensible object or over a non-configurable property go
through `CreateDataPropertyOrThrow` (traps and `TypeError`s); `eval` code does not refuse private names its caller's
class declares; a `Function`-constructor function has no binding of its own `anonymous` name; a parenthesized
assignment target names nothing.
## D-411

**Dynamic `import()`, module top-level `await` and `import.meta`, ahead of time.** `import(x)` was refused
outright and a module body that awaited was refused at its `await`.

- **Discovery.** The module graph (D-294) now also follows every string-literal (or substitution-free
  template) `import()` specifier, and — in a unit with a *computed* `import()` — the `import('…')` hints its
  comments spell (`import(`, `import.source(` or `import.defer(` followed by a quoted string; test262 writes
  `// import('./x_FIXTURE.js')` above exactly such calls). Only a specifier
  that resolves to an existing file joins the graph. A module reached from the entry by static edges is
  *eager*; one only `import()` reaches is *lazy*: compiled in, never run by the startup driver. A lazy module
  that cannot load — unreadable, does not parse, fails an early error, names a static import that does not
  resolve — still builds, to an init that throws the `SyntaxError`/`TypeError` its `import()` rejects with;
  an eager one fails the build exactly as before.
- **Zero cost when unused.** A program none of whose units calls `import()` or awaits at top level builds
  the old driver, with the same module indices and the same IR; a script without `import()` takes the old
  `lower` path untouched (the snapshot corpus is unchanged).
- **The dynamic driver.** Otherwise the driver also stores, on the hidden registry, every init, each
  module's static dependency list, which modules await, and for each unit that calls `import()` a table of
  the specifier strings it can resolve (static, literal and hinted) and their modules. The run-time half is
  a small JavaScript factory (`lower/dynamic.rs`, `RUNTIME`) lowered with the program and called with the
  registry before any user code, so the globals it reads (`TypeError`, `SyntaxError`, `Object.entries`)
  are the intrinsics. It installs `run(i)` — evaluate a module after its static dependencies, once (state
  per module: evaluating, evaluated, errored with the error kept and rethrown, or pending with its
  promise), synchronously when nothing awaits and through an async continuation that awaits the pending
  dependencies and then the module's own promise when something does — and `import(from, specifier,
  options, phase)`, an async function: `ToString` (a throw rejects), the import-attributes checks
  (non-object options or `with`, a non-string value → `TypeError`; any key but `type` → `SyntaxError`), the
  table lookup, an `await` so evaluation happens in a job, `run`, and the namespace as the result — a new
  promise every call, resolved (not fulfilled) with the namespace, so a namespace exporting `then` is
  adopted as the specification says. Not in the table → `TypeError`. `import.source` rejects with a
  `SyntaxError` (a source text module has no source phase); `import.defer` evaluates like `import()`.
  A module entry is then evaluated by `run(0)`, so a module the importer itself is (`eval-self-once`) or
  already statically imported is not re-run and `import()` of it answers the very exports object a static
  `import * as` binds. In this driver the exports objects are null-prototype with a non-writable `@@toStringTag` of
  `"Module"`, as a namespace is.
- **Scripts.** `build` sends a script whose text contains an `import()` to `lower_script_graph`: function 0
  is still the script — sloppy unless it says otherwise, `this` the global object, D-406's global bindings
  — preceded by the dynamic driver; every module it reaches is lazy, and the script is importer number
  `n` in the tables. The test262 runner writes such a script beside its test, as it does a module case, so
  its relative specifiers resolve to the fixtures.
- **Top-level `await`.** A module whose top level awaits (`await`, `for await`, outside any function) lowers
  its body through the async-function machinery (`lower_generator_body_with`, the body generalised from a
  function's statements to any contents): the init makes the async body's closure — which captures the
  registry like any nested function — calls it and answers its promise; exports are snapshot at the body's
  end. `run` awaits that promise before evaluating dependents; a sibling with no `await` still runs
  without waiting. When the startup graph awaits, the driver returns the entry's evaluation promise and the
  C entry calls `crisol_entry_settled` after draining the queue, which turns a rejected promise into the
  uncaught-exception exit — referenced only by such programs. A module without `await` keeps the
  synchronous init.
- **`import.meta`** is an object the init of a module that reads it makes first: null-prototype, in a hidden
  slot nested functions capture, the same object every time.
- **Linking.** The graph is now linked at build time: every named import and indirect export must
  resolve through the specification's `ResolveExport` (local exports, `export … from`, `export *` with its
  ambiguity rule and cycle guard). A failure is a `SyntaxError` problem of the importing module — a build
  error when the entry needs it (the runner credits `negative: resolution`), a rejection when only
  `import()` reaches it.
- **Early errors in module code.** A module's top-level function declarations, imported names and
  exported declarations are lexical (`early::declare_module_top_level`), so `var f; function f() {}` or
  `import { x } …; var x` is the `SyntaxError` it is (a lazy module with one rejects its `import()`).
- **Small fixes the tests surfaced.** `export default function f` binds `f` in the module; an anonymous
  `export default` function or class is named `default`; an `await`/`yield` that is the whole condition of
  `if`/`while`/`do`/`for`, a `for` head's init or update, or a unary operator's operand lowers through the
  suspending path (these positions have nothing else live; code without such an operand lowers exactly as
  before). The test262 runner names its beside-the-test temp files with the process id, so sharded runs
  do not collide.
- **Approximations.** Exports remain snapshots (D-294), so a binding a module changes after it finished
  (`imported-self-update`) is not seen live through the namespace; namespace objects are otherwise
  ordinary objects (extensible, their exports writable and configurable, keys in export order not sorted); cycles through an awaiting module
  are evaluated as a DFS without the specification's strongly-connected-component bookkeeping; the
  number of microtask ticks an `import()` or a top-level `await` takes is not the specification's;
  `import()` inside source handed to `eval` at run time is still refused; JSON modules are not supported.
## D-415

**Typed arrays follow their constructor protocol; `SharedArrayBuffer`, `Atomics` and `Uint8Array` base64/hex
exist.** Status: Accepted.

- **Construction.** The eleven constructors, `ArrayBuffer` and `DataView` throw without `new`, and initialise the
  receiver `new` allocated from `new.target.prototype` in place (the D-372 `constructed_receiver` pattern), so a
  subclass instance is a real view and `Reflect.construct(Int8Array, [], F)` takes `F.prototype`. A typed array's
  first argument is dispatched as the specification does: typed array (byte copy when the kinds match, `TypeError` on
  a BigInt/Number mix), `ArrayBuffer` or `SharedArrayBuffer`, an iterable through `GetMethod(@@iterator)` (an array
  with the intrinsic `values` and `next` is copied directly, after `IteratorToList`, without an iterator), an
  array-like, or a length.
- **`%TypedArray%.from`/`of`** construct through `this` (`TypedArrayCreateFromConstructor`, validating the result
  and its length), so `X.from([1]) instanceof X`; `from` accepts array-likes. `map`, `filter`, `slice` and
  `subarray` go through `TypedArraySpeciesCreate`; an intrinsic species (any kind) is built directly, with no
  `Construct`, which nothing can observe. The kind is recognised from the built-in index in the function's
  internal slot, not from a stamped property, so the old `__taCtorKind` stamp is gone.
- **Own methods instead of `Array.prototype` aliases.** `at`, `copyWithin`, `entries`, `every`, `fill`, `find*`,
  `forEach`, `includes`, `indexOf`, `join`, `keys`, `lastIndexOf`, `reduce*`, `reverse`, `some`,
  `toLocaleString` and `values` are typed-array natives (new `TYPED_NATIVES` entries from `TA_AT`), which validate
  the receiver, read the live length and treat a detached or shrunk buffer as the algorithms say. `toString` stays
  the very `Array.prototype.toString`, as specified. The getters get `get <name>` names and length 0.
- **Integer-indexed exotic behaviour** extends from digit-leading keys to every canonical numeric string (`-0`,
  `1.5`, `-1`, `Infinity`): `[[Get]]` answers `undefined` without the prototype, `[[Set]]` coerces then drops,
  `[[HasProperty]]`/`[[Delete]]`/`[[GetOwnProperty]]` answer from the live length, and `"01"` is an ordinary key.
  Own keys list the indices, and the view/buffer bookkeeping slots join `INTERNAL_PROPERTIES`.
- **`SharedArrayBuffer`** is the same byte store under its own brand (`ArrayBuffer.prototype` rejects it and the
  other way about), growable via `maxByteLength`, never detached, only grown; `slice` and `ArrayBuffer.prototype.slice`
  use `SpeciesConstructor`. Its prototype is a realm cell (43 now).
- **`Atomics`** — one agent per process, so plain reads and writes are sequentially consistent. The
  read-modify-write ops work on the element's raw bits (BigInt kinds included); `[[CanBlock]]` is true, so `wait`
  sleeps out a finite timeout ("timed-out") or never returns, since nothing can notify it; `waitAsync` keeps a
  rooted waiter list that `notify` settles with `"ok"` and that the end-of-program microtask drain times out (it
  sleeps until the next deadline once the queue is empty). Tests that need `$262.agent` (other agents) remain
  out of reach, as do the `CanBlockIsFalse` ones.
- **`Uint8Array.fromBase64`/`fromHex` and `toBase64`/`toHex`/`setFromBase64`/`setFromHex`** follow
  `FromBase64`/`FromHex`, including the partial write before a `SyntaxError`.

New code lives in `runtime/abi/src/typed.rs`, `atomics.rs` and `base64.rs`, child modules of the crate root. Small
shared fixes: `ToBigInt` propagates a throwing `ToPrimitive` instead of replacing it with a `TypeError`, `ToIndex`
rejects a BigInt, a Number typed array's element store uses `ToNumber` (a BigInt is a `TypeError`), and
`%TypedArray%` answers `IsConstructor`. Not done: `Float16Array`/`getFloat16`, immutable `ArrayBuffer`s, the
`[[Set]]` receiver cases with a typed array on a prototype chain, and argument-before-`new.target.prototype`
ordering (crisol reads the prototype when it allocates the receiver).
## D-417

**Private names are real: one unforgeable key per class evaluation, brand-checked, invisible to reflection.**
D-274 stored `#x` as the string property `"#x"`, so `obj["#x"]` forged access, `hasOwnProperty`/`ownKeys`/`for-in`
saw it, two classes (or two evaluations of one class expression) shared one `#x`, and nothing was brand-checked.

*The key.* Evaluating a class makes a fresh **private name** for each private field (`UnaryOp::PrivateName`, a
bare heap cell tagged as a symbol) and keeps it in a hidden binding of the enclosing scope (` #x@<n>`, numbered per
class so a nested class never shadows an outer one's). Elements live on the object as ordinary slots keyed by
`PropertyKey::private(cell)` — a symbol key with bit 62 set, so it compares and hashes by the cell, equals no
symbol key, and costs no allocation (a shared `"#"` text). No program value converts to such a key; only the private
operations build one, and `own_symbol_keys` — the one place a reflection path lists symbol-keyed properties — skips
it, which covers `getOwnPropertySymbols`, `Reflect.ownKeys`, `Object.assign`/spread, `freeze`, and proxy
invariants. Like any symbol key, the cell is pinned once a shape names it (D-192), so a class evaluated in a loop
leaves one small cell and one shape branch per evaluation that adds elements.

*The operations* bypass proxies and the prototype chain: `BinaryOp::PrivateGet` (`PrivateGet`, a `TypeError` when
absent), `Op::PrivateStore` (`PrivateSet`, or with `add` `PrivateFieldAdd` — a `TypeError` when already present or,
per the `nonextensible-applies-to-private` change test262 carries, when the object is not extensible) and
`BinaryOp::PrivateIn` (`#x in o`, a `TypeError` for a primitive). A private field on a frozen object stays writable,
since freezing reaches only visible keys.

*Methods and accessors are not copied per instance.* Each class gets at most two more private names, an instance
and a static **brand**; the constructor adds the instance brand before its first field (`FieldKey::Brand`, where
the specification runs `PrivateMethodOrAccessorAdd`), the static initialiser adds the static one to the class. A
private method's closure (and an accessor's getter/setter) sits in a hidden **cell** the class scope owns — a cell
because a sibling lowered earlier captures it — so `this.#m()` is a brand check plus a cell read and a call,
`this.#g` the brand check and a getter call; assigning a method, a getter-only accessor, or reading a setter-only one
is a `TypeError` (`UnaryOp::ThrowTypeError`). Private names resolve lexically through a stack of class scopes in the
lowering; a direct `eval` inside a class is early-checked and lowered with the enclosing classes' names.

*Static elements run in a static initialiser.* Static fields and `static {}` blocks (refused before) run, in source
order, in one synthetic method called with the class as `this` — so `static y = this.#x`, `static f = () => this`
and a block's `this` are the class — after the class's inner name is bound (it was written only after the statics,
so `static z = C.#x` hit the dead zone). The escape pass walks static fields and blocks one level deep, as instance
initialisers already were (D-272). `super.x` inside a static element still reads the parent's prototype rather than
the parent class, the same gap static methods have.
## D-412

**The rest of the iterator surface, `next` read once, and helpers that refuse re-entry.**

Status: Accepted

`built-ins/Iterator` hung or failed on half its cases. Three causes, all fixed here. *Missing methods:*
`Iterator.prototype.includes`/`join`/`chunks`/`windows`, `Iterator.concat`/`zip`/`zipKeyed` and
`%Iterator.prototype%[Symbol.dispose]` now exist, each following its specification steps — argument validation in
order, a validation failure closing the receiver (`IteratorClose` with the error, which wins over anything `return`
does), no coercion where the proposal forbids it (`includes`' `skippedElements`, the `chunks`/`windows` sizes,
`windows`' `undersized`, `zip`'s `mode`). *`next` re-read each step:* every helper and eager method now runs
`GetIteratorDirect` once and steps the cached function (`iterator_step_value`/`iterator_step_record`, a hidden
`__ihNext` slot on a lazy helper), so a `next` getter that answers a fresh closure no longer loops forever.
*Re-entrancy:* a helper's `__ihState` slot records the generator state (start / suspended / running / done); a
`next` or `return` while it runs is a `TypeError` instead of unbounded recursion, and `return` before the first step
closes the underlying iterators without resuming (none for `concat`), at a yield closes whatever the closure holds
open (a `flatMap`'s inner first, then the outer), and is inert once done. `IteratorClose` comes in its two forms:
`close_on_throw` saves the pending exception, runs `return` discarding everything, and rethrows; `close_normal`
surfaces `return`'s throw and a non-object answer. `zip`'s open iterators are the non-`null` entries of an engine
array, so `IteratorCloseAll` is a reverse walk; `zipKeyed` results are null-prototype objects over the own enumerable
keys (proxy traps honoured). `chunks`/`windows` clear their source slot when it runs dry, so `return` at the final
short chunk does not close an exhausted iterator; `windows` keeps a ring buffer and copies it per window.
`Iterator.from` now wraps in a real `%WrapForValidIteratorPrototype%` (a new realm cell) whose `next`/`return`
forward the wrapped iterator's results unchanged — retiring D-306's reuse of the helper prototype.
`Iterator.prototype.constructor` and `[Symbol.toStringTag]` are the specification's get/set accessors whose setter is
`SetterThatIgnoresPrototypeProperties` (retiring D-308's get-only deviation; `%Iterator%` is a second new realm cell
so the getter ignores a reassigned global), `%IteratorHelperPrototype%[Symbol.toStringTag]` is the data property, and
`Iterator.prototype` is non-writable. New natives are appended to `ITERATOR_PROTOTYPE_NATIVES` and
`ITERATOR_STATIC_NATIVES`; every base is `.len()`-computed, so later tables shift consistently. Confirmed by acceptance
(`iterator_helpers_cover_the_full_surface`) under GC stress, and by test262 `built-ins/Iterator`.

## D-424

**Temporal and Intl come from crates, linked only into programs that use them; a from-scratch implementation is
future scope.** Temporal (~6,500 test262 cases) and Intl (~3,300) are each a large subsystem with data (time zones,
calendars, locales). For now they are implemented by binding mature Rust crates — `temporal_rs` (with its ICU4X
calendar dependencies) for Temporal, ICU4X for Intl — behind runtime-archive cargo features reached only through an
`enable` entry point the program's entry calls when the program can reach `Temporal`/`Intl` (the D-382 mechanism the
run-time compiler uses), so every other program dead-strips them and pays nothing in size or start-up. Compiled-in data
is trimmed to what the bindings need.

**Future scope:** replace both with crisol's own implementations — no external dependency, data shaped for size —
once conformance is otherwise complete; the bindings are written against narrow internal interfaces so the swap does
not touch the JavaScript-facing layer.

## D-421

**D-412 verified; symbol keys on number/boolean primitives, `[Symbol.asyncDispose]`, and async-generator receiver/return fixes.**

Status: Accepted

Measured first: with D-412 in place `built-ins/Iterator` is 649/654 (no hangs; the earlier `get-next-method-only-once`,
`this-plain-iterator` and generator-running cases pass). Of the five left, two (`from/iterable-primitives`,
`flatMap/iterable-primitives-are-not-flattened`) were `(5)[Symbol.iterator]` answering `undefined`: a number or
boolean has no cell, so `symbol_property_load` gave up and the primitive branch of `crisol_computed_load` sent the
symbol down the *text* path under its description. Both now start the walk at `%Number.prototype%` /
`%Boolean.prototype%` with the primitive as the getter's receiver. `proto-from-ctor-realm` fell back through
`relink_to_realm_of`, which did not land on the other realm's `Iterator.prototype`; the `Iterator` constructor now uses
`default_prototype` (the other realm's `Iterator`'s `prototype`), as the collection constructors do.

`%AsyncIteratorPrototype%[Symbol.asyncDispose]` exists: `GetMethod(this, "return")`, call it, `PromiseResolve` the
answer and resolve `undefined` when it fulfils; every abrupt step rejects. `[Symbol.asyncIterator]` there carries
its `name`/`length`. `%AsyncGeneratorPrototype%.next`/`return`/`throw` have `length` 1 and answer a rejected promise
(not a throw) for a bad receiver; `return` on a not-started or finished generator follows
`AsyncGeneratorAwaitReturn` — `PromiseResolve(%Promise%, value)` (a throwing `constructor` getter rejects) and the
fulfilment answers `{ value, done: true }`. New natives are appended to `ASYNC_ITERATOR_INTERNAL_NATIVES`.

Not fixed, recorded: the two `zip`/`zipKeyed` `get-iterator-flattenable-abrupt-completion` cases fail on a frontend
scoping bug, not on `zip`: a top-level `var` whose name is also a closure-captured local of another function reads
`undefined` from a closure (`function mk(){var log=[];var o={f(){log}};return{log}} var {log}=mk();
(function(){typeof log})()` → `"undefined"`). `AsyncFromSyncIteratorPrototype` and the remaining
`AsyncGeneratorPrototype` failures need `yield*` delegation that forwards `next`/`throw`/`return` (and
`CreateAsyncFromSyncIterator` around a sync source) plus a real async-generator request queue — `yield*` is lowered as
a `for-of` loop (D-262/D-393), a frontend change.

## D-419

**Explicit resource management: `SuppressedError`, `DisposableStack`, `AsyncDisposableStack`, `using` and
`await using`.**

*One resource stack serves all four.* A scope's `[[DisposeCapability]]` and a stack object's are the same thing:
a JavaScript array of `(value, method, flags)` triples (`runtime/abi/src/disposable.rs`), appended in declaration
order and disposed from the end. The flags carry the hint (`async-dispose`), `adopt`'s calling shape (the value is
the argument, `this` is `undefined` — so `adopt` makes no closure) and `await using`'s `[Symbol.dispose]` fallback
(the result is ignored and `undefined` awaited, as the specification's wrapper closure does). Errors fold as they
happen: each later disposal error becomes `SuppressedError(error, previous)`, built directly (prototype from the
global constructor, as `raise` does for every error kind).

*`using` lowers onto the `try … finally` scaffolding* (D-253). A statement list that directly declares a `using`
— a block, a `try`/`catch`/`finally` body, a function or generator body, a module body, a switch's case block, a
`for (using …;;)` head, and each turn of a `for (using … of …)` (inside the loop's targets, so `break`/`continue`
dispose the turn) — is a *disposal scope*: a temporary holding the stack (`undefined` until the first resource, so
a scope whose `using` never runs allocates nothing), a finalizer, and a throw landing. Every exit routes through
the finally, which calls `BinaryOp::Dispose(stack, error-or-hole)` and replays the completion; a disposal error
propagates instead, replacing it. Each declaration is `BinaryOp::UsingAdd`/`AwaitUsingAdd(stack, value)` before the
binding is initialized (a `TypeError` for a non-object or a missing/non-callable method; a nullish `using` is
skipped, a nullish `await using` recorded); `using` bindings are immutable like `const`. **Lists without a `using`
lower exactly as before** — the check is a scan of the list's own statements, and the IR snapshot is unchanged.
The finally calls the dispose op twice, once per completion kind, rather than passing the hole through a slot: a
slot of a suspended body lives on its generator object, where the hole marker reads back as `undefined`.

*The async disposal is a resumable loop in the runtime.* `BinaryOp::DisposeAsync` runs `DisposeResources` over a
state array (stack, resources left, error, `needsAwait`, `hasAwaited`, promise); an `await` is a reaction pair on
`PromiseResolve(%Promise%, result)` that records a rejection and resumes the loop. It answers the hole marker when
it finished without awaiting (no tick — `await-using-does-not-imply-await-if-not-evaluated`), throwing any error,
or the promise the compiled scope awaits. `AsyncDisposableStack.prototype.disposeAsync` runs the same loop on its
own promise, rejecting rather than throwing. Deviation: the compiled scope's `await` of that promise adds one tick
after the last disposal settles; ordering between disposals is exact.

*No new realm cell.* The constructors reach their prototypes through `new.target`; `move` needs
`%DisposableStack.prototype%` whatever the global says, so each realm's `move` function carries its prototype in an
internal slot. The natives are a table appended after `COLLECTION_GETTER_NATIVES`; the hidden slots are listed in
`INTERNAL_PROPERTIES`. A module whose top level declares an `await using` is lowered as a top-level-await module.

*`for-of` heads.* Two gaps the `using` heads exposed, fixed for every declaration kind: a head declaration with an
initializer (`for (let x = 1 of …)`) is an early `SyntaxError`, and the iterated expression is evaluated with the
head's lexical names in their dead zone (`TDZnames`), so `for (let x of [x])` is a `ReferenceError`. The dead zone
is entered only when the expression names one of them, so every other loop lowers exactly as before.

*A proxy `new.target`'s fallback prototype.* When `new.target` is a proxy whose `prototype` is not an object,
`GetPrototypeFromConstructor` falls back to the constructor's intrinsic default. With one realm the receiver used to
inherit `%Object.prototype%` there (the constructor body only repairs an unlinked receiver); a built-in now takes its
own `prototype`, as `Reflect.construct(SuppressedError, [], proxy)` requires.

## D-423

**Class areas after D-417: `yield*` is the specification's loop, and the general gaps the class suites exposed.** The
predecessor's D-417 (real private names) was verified, then the remaining `language/{statements,expressions}/class`
failures were fixed by group. Most were not class-specific — the class directories replicate the generator,
destructuring and eval suites per method kind — so the fixes are general.

*`yield*`* (`lower_yield_delegate`) was a `for-of` that yielded each value. It is now the delegation loop: `GetIterator`
(in an async generator `[Symbol.asyncIterator]`, else a sync iterator with the effect of
`CreateAsyncFromSyncIterator` — results not awaited, values awaited), `next` read once, each resumption forwarded —
`next(v)`, `throw(e)` to the inner `throw` (or the iterator closed and a `TypeError`), `return(v)` to the inner
`return` (or the generator returns `v`) — every inner result required to be an object, and the `done` result's value
is the expression's (or, under a forwarded `return`, the generator's). Its suspension (`delegate_suspend`) reads the
throw/return flags itself rather than raising on the spot as `yield_value` does. All loop state lives in generator
locals, so `v = yield* g` and `return yield* g` work wherever a plain `yield` does. Recorded shortcut: a sync generator
yields the inner result's `value` rather than passing the result object through. `%AsyncGeneratorPrototype%.throw`
now resumes a generator suspended at a `yield` (the body's `catch`, or a delegating `yield*`, sees it), and `await`
of a non-promise goes through `resolve_promise`, so a thenable is adopted (its `then` called in a job).

*Generators elsewhere.* A `yield`/`await` operand may itself suspend (`yield await v`); an expression statement and a
comma expression are suspension-safe positions; `o[yield]` spills `o`; inside a generator a class definition holds what
it keeps live across members (prototype, parent, static members awaiting the constructor) in generator locals
(`Held`, free elsewhere), so `[yield]` computed keys and `extends (yield)` work. `yield`/`await` in a parameter list is
an early `SyntaxError`.

*Functions.* A nested function binds its own `arguments` (`arguments_bound`): an enclosing function's lazily bound
`arguments` used to resolve from inside it. Parameters bound by a default or a pattern start in the dead zone
(`enter_parameter_tdz`), so `(x = x)` is a `ReferenceError` rather than the outer `x`; the escape pass counts such
parameters as assigned and walks defaults one function deep, so a closure in an earlier default sees the later value.
`{}`/`{...r}` patterns apply `RequireObjectCoercible`. A derived constructor's `return v` is checked at the function's
exit, after every `finally`, outside its handlers: an object, `undefined` (the `this` binding), else `TypeError`.

*Iteration.* `crisol_iterate_open`'s array fast path is taken only while it is unobservable
(`default_array_iteration`): an ordinary array inheriting `%Array.prototype%`, whose `[Symbol.iterator]` is still
`%Array.prototype.values%`, with `%ArrayIteratorPrototype%.next` (a new realm cell) unchanged. One shape lookup per loop
start, none per element.

*Eval.* An indirect `eval` is checked as global code (`super`, `new.target`, private names refused); a direct one with
its caller's permissions (`EvalPermits`): `super()` only in a derived constructor's own body, and neither `super()`
nor `arguments` in a field initialiser.

*Private names scale.* D-417 gave each private name its own hidden binding, made by its own call and captured by
every function using it, so a class with ~6,000 private fields (test262's `start-unicode-*-class` cases) took
minutes to compile and failed to link on Linux. A class evaluation now makes all its private names — one per field,
plus the brands — in one call, `crisol_private_names(count)` (`UnaryOp::PrivateNames`), into an engine array held in
one hidden binding (` private-names@<n>`, spelled without `#` so no private member's cell name — ` #x@<n>` — can
collide with it). A use reads that binding and indexes it (`ComputedLoad` with a constant index): one capture per
class rather than one per name, at the price of one element load per private access. Private method and accessor
cells are still one binding each.

*Fields define or throw.* A field's definition is `CreateDataPropertyOrThrow`: the runtime already refused a frozen
receiver, a non-configurable existing property (`static ['prototype'] = v`) and a proxy's `defineProperty` trap
(D-407), but the lowering emitted the define as an effect and dropped the refusal. It now propagates it. A computed
field key is `ToPropertyKey`'d once at definition by `UnaryOp::ToPropertyKey` (`crisol_to_property_key`) — the
string hint, a symbol kept — where `"" + key` took the default hint and refused a symbol from `@@toPrimitive`.
In a base class the instance fields now run before the constructor's parameters are bound
(`InitializeInstanceElements` precedes the body's evaluation, defaults included), so `constructor(o = this.#x)`
sees the field. An initialiser that names an outer binding a parameter shadows captured it under that name before
the parameter existed; the parameter names are then dropped from the scope's map so each parameter gets its own
slot and the capture keeps its own — the initialiser sees the outer binding, as its scope says it should.

*`new.target` in a direct eval.* The parser refuses `new.target` at a script's top level, so eval code naming it
never parsed. A direct eval whose caller has a `new.target` (a non-arrow function, a field initialiser, an arrow
inside either — `Unit::DirectEval { new_target }`) is parsed as CommonJS, which allows it, and the one other thing
CommonJS allows — a `return` outside any function — is refused by a scan of the top level. A field initialiser's
`new.target` reads `undefined`.

*The async-generator request queue.* `%AsyncGeneratorPrototype%.next`/`return`/`throw` enqueue a request
(`AsyncGeneratorEnqueue`): an engine array of `(kind, value, promise)` triples on the generator (`__genQueue`), and
a busy flag (`__genBusy`) held from a request's start until its promise settles, awaits included, so
`g.next(); g.next(v)` resume the body in order, `v` arriving at the `yield` the first reached. When a request
settles — synchronously, or in an await's continuation — the next starts. `return(v)` on a finished or unstarted
generator is main's `AsyncGeneratorAwaitReturn` (D-421) with the generator kept busy until the awaited value
settles (the resume callback carries `__asyncGenAwaitReturn`; `answer_done_result` is gone). `return(v)` at a
`yield` awaits `v` first (`AsyncGeneratorYield`'s return resumption): its fulfilment resumes the body as a `return`,
its rejection — or `PromiseResolve`'s own throw — is raised at the `yield`, where the body's `catch` sees it
(`__asyncGenReturning`).

*Private references elsewhere.* `o.#x &&= v` / `||=` / `??=` is lowered (`LogicalTarget::Private`): `PrivateGet`,
the branch, `PrivateSet` — a method or getter-only accessor refused by the set as for `=`. A logical assignment's member
target (`o.p`, `o[k]`, `o.#x`) now keeps its receiver and key across a suspending right side (`o.#x ??= yield v`),
spilled to generator locals as compound assignment does (D-289). `#x in (yield)` / `#x in await v` lower the right side
as a suspension-safe value; nothing is live before it.

*Static elements.* A static element's home object is the constructor, so its `super` is the constructor's
`[[Prototype]]` — the parent — not the parent's `prototype`. The static initialiser binds its own ` superproto` to
` super` when a static field or block names `super`; a static method (named, computed or private) that names `super`
in a derived class is lowered and closed over while the class scope's ` superproto` names a slot holding the parent
(`enter_static_home`), so the method and anything nested capture that. A `static {}` block is a var scope of its own:
its `var`s are entered like lexical names and dropped when it ends, so a later block sees the outer binding. `await` in
a static block (not inside a nested function) is an early `SyntaxError`. `static ['prototype']() {}` — computed, so
the early error does not see it — throws a `TypeError` where it is defined, the constructor's `prototype` being
non-configurable from the class's creation (crisol locks it only after the members, so the check is explicit: a
constant key at compile time, a `=== "prototype"` test for a computed one). `"k" in "str"` is a `TypeError`: a string
has a heap handle but is not an object.

Remaining, and why: the derived-constructor `this` dead zone (`this`/return before `super()`, a second `super()` —
`this` is still allocated up front, D-243; `privatefieldset-evaluation-order-1`, `fields-run-once-on-double-super`);
`super` otherwise resolves through a fixed ` superproto`, not `[[HomeObject]]`, so object-literal methods see the
wrong base, `class extends null` statics see `null`, and `super.x = v` is refused
(`super-access-from-arrow-func-on-field`); decorators and `accessor` (not implemented; `grammar-field-accessor`).

## D-420

**ES modules are instantiated before they evaluate: live bindings through namespace proxies, `ResolveExport` at build
time, each init evaluating its own dependencies; JSON/text modules and `import defer`.**

Status: Accepted

Every module program now builds through the D-411 driver (the separate snapshot driver of D-294 is gone). Each
module's registry slot holds its **namespace**, a `Proxy` over a non-extensible null-prototype target (names sorted
by UTF-16 code units, `@@toStringTag` `"Module"`); a property read goes through the namespace table — for each export
the module that owns the binding and its name there, found by the specification's `ResolveExport` run over the graph
at build time (indirect re-exports, `export *` with `default` excluded, cycles, ambiguity). A name that resolves
ambiguous or nowhere is left off the namespace; an import or indirect export of one is a link `SyntaxError`, a build
failure for a module the entry needs and a rejection for one only `import()` reaches. A local export is read through a
getter closed over the binding's cell (`() => x`), so bindings are **live** and one in its dead zone throws a
`ReferenceError` — through `typeof`, `for-in` (a proxy trap's throw now propagates out of `crisol_enumerate`) and
the namespace's `[[GetOwnProperty]]` alike. `export default function f`/`class C` export the binding `f`/`C` live.

Instantiation precedes evaluation: an init first hoists (exported `var` to `undefined`, `let`/`const`/`class` into
their dead zone, every function — exported and default ones included — made before any statement), registers its
getters, and only then evaluates its dependencies (`R.deps`), in source order of their first eager request; so a
dependency that imports it back sees its functions and finds its other bindings uninitialised. A module whose
dependency awaits lowers as an async body and awaits only a dependency still pending; one that never had to wait marks
itself done (`R.done`) and counts as evaluated synchronously. A module that reaches one still on the evaluation stack
joins that module's cycle (`[[CycleRoot]]`): importing a cycle member waits for, or rethrows the error of, the root.

`await v` is `PromiseResolve(%Promise%, v)`, so a thenable is adopted (its `then` called in a job); a primitive keeps
the direct path. Import bindings are immutable — assigning one is a `TypeError` — and a parameter or local of the same
name shadows the import.

Requests are keyed by specifier **and** `type` attribute: `with { type: 'json' }` compiles the file (checked to be
JSON at build time; invalid is a load `SyntaxError`) as `export default JSON.parse("…")`, `type: 'text'` as
`export default "…"`; another type fails to load. An `import()` whose options are literal names its type the same way;
one with options the build cannot read also compiles a `.json` specifier as JSON. `import defer * as ns` binds the
deferred namespace (`@@toStringTag` `"Deferred Module"`, `then` hidden), which evaluates the module synchronously on
first property use — a `TypeError` while it, or an asynchronous dependency, is still evaluating — and the importer
first evaluates the deferred module's asynchronous transitive dependencies. Early errors added: an `import`/`export`
not at a module's top level; `export { x }` of a name the module does not declare.

The test262 runner writes a module case under its own file name into a private directory beside copies of the
siblings it names (transitively), so a fixture that imports the case back reaches the harnessed entry, and nothing is
written into the checkout. A sibling that is itself a test (not a `_FIXTURE`) is written assembled with its own
harness, as the global script a test262 host runs ahead of every module would give it.

**An `await` (or `yield`) in a binding pattern's default** — `export var { x = await y } = {}`, a `catch ({ x = await
y })` parameter — suspends: the object pattern parks its source object in a slot when one of its defaults may
suspend and reads it back for each property and the rest copy, the default takes the suspending path, and an array
pattern's iterator record and `[[Done]]` already live in slots. Nothing else of the pattern is a compiler temporary
across the suspension; a pattern without such a default lowers exactly as before. An operand evaluated first in
its construct takes the suspending path the same way — a member expression's object (`(await p).value`) and a
destructuring declaration's initialiser (`const { ns } = await import(…)`).

A deferred namespace's asynchronous transitive dependencies include a module already evaluated as a member of a
cycle whose root is still awaiting: the importer waits for that root before it evaluates, so touching the deferred
namespace evaluates it synchronously instead of finding its dependency mid-cycle.

Not done: `import source` (source phase — no source-phase module records, no `$262.AbstractModuleSource`),
`type: 'bytes'` (needs immutable `ArrayBuffer`), `import()` inside `eval` code (the run-time compiler has no module
table), and `super` property assignment in a constructor (refused elsewhere).

## D-422

**Typed arrays and buffers close their gaps, and `$262.agent` runs real agents on threads.**

Status: Accepted

*Immutable `ArrayBuffer`s* (the `immutable-arraybuffer` proposal): `transferToImmutable`, `sliceToImmutable` and the
`immutable` getter. An immutable buffer carries a hidden mark; every write path — element stores (strict code throws
on a present element), `[[DefineOwnProperty]]` (only a same-value, non-writable redefinition succeeds), the writing
`%TypedArray%.prototype` methods, `DataView` setters, `Atomics` writes, `setFromBase64`/`setFromHex`, and a species
or constructor result that the caller writes — refuses it before reading an argument. The checks sit behind a
per-agent "an immutable buffer exists" flag, so a program without one pays a single thread-local load.

*Specification order of `new.target.prototype`.* `ArrayBuffer`, `SharedArrayBuffer`, `DataView` and the typed-array
constructors read the prototype *after* their argument checks (`AllocateArrayBuffer` compares length with the maximum
first; `AllocateTypedArray` reads it after `ToIndex`). `new` allocates their receiver unlinked and the constructor links
it at the specified step (`link_receiver_prototype`); a throwing `prototype` getter is observed in the right order.

*A typed array on a prototype chain owns its numeric keys.* An ordinary `[[Set]]` that reaches a typed array before
any holder of the key defers to it: an index it does not cover is a successful no-op with nothing coerced and no
setter further up called; a valid one defines on the receiver. The chain-walk check runs only once the agent has made
a typed array, so array appends in a program without one walk exactly as before.

*`DataView` binary16 and `Math.f16round`.* `getFloat16`/`setFloat16` and `Math.f16round` round a double straight to
binary16 (ties to even, never through `f32`, which would round twice). `Float16Array` is not built.

*Agents.* test262's `$262.agent` is implemented for real rather than refused: `start(source)` spawns a thread (64 MB
reserved stack) whose thread-local runtime compiles `source` with the run-time compiler (D-381) and runs it, then waits
for a `broadcast`, calls its `receiveBroadcast` function with a `SharedArrayBuffer` of its own over the same memory,
and drains its jobs. `report`/`getReport` pass text through a process-wide queue; `sleep`, `monotonicNow` (one origin
for every agent) and `leaving` complete the interface. The build links the compiler only when the program reads
`start` off something it read as `agent` (`starts_agents`, beside the D-382 scan), so no other program grows.
`start` and `broadcast` reach the thread and hand-off machinery only through a hook table that
`crisol_enable_dynamic_code` installs (an agent's script needs the compiler anyway), so a program the build did not see
start an agent dead-strips it; one that reaches `start` by a computed key gets a `TypeError` naming `--dynamic-code`, and
`broadcast` with no agent possible is a checked no-op. The single-agent costs are emptiness checks: the heap consults its
shared-store side table only for an object with no inline bytes (and on sweep only when the table is non-empty), and the
microtask drain looks at the asynchronous-waiter list only when it is non-empty.

- **Shared memory lives outside every heap.** A heap is per-thread, so a `SharedArrayBuffer` that is broadcast, waited
  on or notified has its bytes moved into a reference-counted `crisol_gc::SharedBytes` (allocated at the maximum byte
  length, so growing never moves it) that each agent's heap keeps beside the object in a slot-keyed side table, freed
  when the object is swept. Plain reads and writes are relaxed byte-wise atomics (a race reads some written byte, as
  the memory model allows, rather than being Rust UB); `Atomics` operations are sequentially consistent element-wide
  `fetch_update`s. A buffer never shared keeps its inline byte store, and the side table is consulted only when
  non-empty.
- **One waiter list for the process.** `Atomics.wait`/`waitAsync`/`notify` share a mutex-guarded list in arrival order
  (the specification's critical section), keyed by store identity and byte index, with a condition variable. A
  synchronous waiter sleeps until marked notified or timed out; an asynchronous one is an entry plus a promise in its
  agent's thread-local list, settled from that agent's microtask drain (a `notify` in the same agent settles at once,
  as before). An empty drain with pending asynchronous waiters blocks until one is notified or due, and gives up only
  when none has a timeout and no other agent is left to notify it.
- **`[[CanBlock]]`.** Started agents may block; the main one may unless the host sets `CRISOL_CAN_BLOCK=0`, which the
  test262 runner does for `CanBlockIsFalse` cases.
- **The microtask runaway bound is lifted once an agent was started** — test262's `setTimeout` stand-in polls another
  agent's report with a reaction chain for as long as that agent takes.

Measured (test262, `CRISOL_TEST262_SCOPE=all`, filtered by directory, verified after the gating above):
`built-ins/Atomics` 389/389 (from 280 before the agents), `ArrayBuffer` 221/221, `SharedArrayBuffer` 104/104, `DataView`
561/561, `TypedArrayConstructors` 738/739, `TypedArray` 1438/1446. Not fixed, recorded: the one
`TypedArrayConstructors` failure is `annexB/…/from/iterator-method-emulates-undefined.js`, which needs `$262.IsHTMLDDA`
(not implemented anywhere in the runtime). The eight `TypedArray` failures (`*/BigInt/callbackfn-set-value-during-*`
for `filter`, `reduce`, `reduceRight`, `forEach`, `every`, `some`, `map`, and `fill/BigInt/fill-values-conversion-once`)
are not typed-array bugs: each steps a BigInt with `++`, which still lowers to `x + 1` (the D-275 gap) and throws
"Cannot mix BigInt and other types". The fix belongs in the frontend/codegen (`ToNumeric` then a BigInt-aware step, with
a number fast path so a counter does not get slower), not here.

## D-427

**`++` and `--` are `ToNumeric` then a step of the operand's own kind.**

Status: Accepted

Until now an update expression lowered to `x + 1` (the D-275 gap): a BigInt counter threw "Cannot mix BigInt and other
types", `x++` on `"5"` answered the string rather than `5`, and a plain variable's step was not checked for the
exception signal, so a throwing `valueOf` stored the signal into the variable. Three internal unary operators replace
it: `ToNumeric`, `Increment` and `Decrement` (`crisol_to_numeric`, `crisol_increment`, `crisol_decrement`). The step
converts once and adds one of the matching kind (`Number::add` or `BigInt::add`).

*The cost stays where it was.* A prefix update is one operation — on a value the IR proved a number, a single `fadd`;
otherwise one runtime call, as `+ 1` was. A postfix update needs the converted old value as its answer, so it is
`ToNumeric` (the identity on a known number) then the step; but when nothing reads the answer — an expression statement
`i++;` outside run-time code's completion value, or a `for` loop's update clause — it is lowered as the prefix form,
so the common counter pays nothing extra. Every form now checks the first operation for the exception signal.

Measured: `language/expressions/{postfix,prefix}-{increment,decrement}` 134/142. Not fixed: `base[key]++` with an
object key runs its `toString` twice (once for the load, once for the store — the `*_A6_T3` cases; `a[k] op= v`
shares it); converting the key once needs an extra call on every untyped `a[i]++`, so it waits for an inline
type-tag check in codegen. And a strict-mode `x++` whose `with`-object binding a getter deletes mid-update should
be a `ReferenceError` at the store (`*-calls-putvalue-lhs-newvalue-`).

## D-426

**`Intl` binds ICU4X 2.4 behind the runtime archive's `intl` feature, linked only into programs that can reach it.**

Status: Accepted

D-424 decided Intl comes from crates for now. This is how.

- **Link on use (the D-382 mechanism).** `crisol_enable_intl()` (`#[no_mangle]`) installs an `IntlHooks` table — the
  `Intl` natives, which of them are constructors, and an `install` function — and is the only code that names
  `runtime/abi/src/intl/`. The build calls it first in the generated `main` when the lowered IR reads the global `Intl`
  or a property named `toLocaleString`, `toLocaleDateString`, `toLocaleTimeString`, `localeCompare`,
  `toLocaleUpperCase` or `toLocaleLowerCase` (or the program can compile source at run time). `build_intrinsics` runs
  the hook's `install` last, so every realm gets `Intl`, and it replaces those locale-sensitive methods on the
  language's prototypes. Every other program dead-strips ICU4X and its data.
- **Its own index space.** The `Intl` natives live at `INTL_NATIVES_BASE` (2^20) in the built-in index space, resolved
  through the hook table by `closure_code`/`is_constructor`, so no static table names them and adding a built-in
  elsewhere moves nothing.
- **Internal slots off the object.** An `Intl` object's slots are a Rust record in a thread-local map keyed by its
  `GcRef` (which carries a generation), so a brand cannot be forged with `defineProperty`; only the cached bound
  `format`/`compare` function and its target are hidden properties (`INTL_BOUND`/`INTL_TARGET`, in
  `INTERNAL_PROPERTIES`).
- **Two layers.** `intl/{locale,number,datetime,collator,misc}.rs` are the ECMA-402 layer — option reading in the
  specification's order (`GetOption`, `CoerceOptionsToObject`/`GetOptionsObject`, `ResolveLocale` with the lookup
  matcher, `SetNumberFormatDigitOptions`), and ECMA-402's rounding (`ToRawPrecision`/`ToRawFixed`, every rounding
  mode, priority and increment) on an exact `BigUint` decimal. `intl/icu*.rs` is the narrow backend over plain Rust
  values: locale validation/canonicalization/likely subtags (`icu_locale`), decimal symbols and grouping
  (`icu_decimal`), plural rules (`icu_plurals`), collation (`icu_collator`), case mapping (`icu_casemap`), segmentation
  (`icu_segmenter`, dictionary model, no LSTM), list patterns (`icu_list`), week data (`icu_calendar`) and IANA zones
  (`icu_time`). A from-scratch implementation replaces the backend only.
- **Versions.** ICU4X 2.4 throughout, which satisfies `temporal_rs` 0.2.6's `icu_calendar ^2.2.1` /
  `icu_locale_core ^2.1`, so D-425 shares one ICU4X build. (The workspace's `icu_normalizer` moved 2.2 → 2.4 with it.)
- **Data.** ICU4X's full compiled data, trimmed by the linker to the markers the bindings load; no per-locale datagen
  step. Affix patterns that ICU4X keeps in `icu_experimental` (currency, percent, unit, compact, relative time, display
  names) are small hand-written tables for en/de/ja/ko/zh with English as the fallback, and the date patterns are
  CLDR's English ones; a datagen-trimmed `icu_experimental`/`icu_datetime` is the path to more locales.

Measured (debug, macOS arm64): hello world 7,289,704 B before → 7,300,872 B with the feature compiled in but not
enabled (+11 KB, 0.15%, from feature unification of shared ICU4X/zerovec crates; 7,289,896 B with the feature off);
a program using `Intl.NumberFormat` 13.6 MB.

test262 intl402 (excluding Temporal, 1,305 cases): 23 → 1,211 passing. Remaining: cross-realm
`proto-from-ctor-realm` (each constructor); DateTimeFormat's Temporal-object cases (65, Temporal is D-425) and
non-Gregorian calendars/related years; named time zones format as UTC (no offset rules bound); range collapsing in
`formatRange`; locale data outside the hand-written tables (pl relative time, en-IN compact, `zh` NaN aside);
`gv` plural categories through compact notation; `und-150` likely subtags.

## D-425

**`Temporal` binds `temporal_rs` behind a link-on-use gate (D-424 carried out).**

Status: Accepted

*The gate is D-382's.* `runtime/abi/src/temporal/` is compiled under the `temporal` cargo feature (on by default,
like `jit`) and is named from exactly one place: `crisol_enable_temporal()` installs a `TemporalHooks` table — the
natives, which of them are constructors, and the realm builder — into a `OnceLock`. The build calls it from the C entry point, before anything builds the runtime, only when
`needs_temporal` finds a read of the global `Temporal`, a property of that name (`globalThis.Temporal`) or a
`toTemporalInstant` property in the lowered IR — or when the program can compile source at run time. Every other
program leaves `temporal_rs`, ICU4X's calendars and the time-zone database to `-dead_strip`/`--gc-sections`. The
natives occupy the native index space after `DISPOSABLE_NATIVES`; `crisol_closure_code` and `is_constructor` consult
the hook for that range, and `build_intrinsics` runs the builder last, so `createRealm` realms get their own
`Temporal`. **The always-linked side is three hook reads and nothing else**: the eight prototypes (needed by every
method that makes a result) are held in one cell's internal slots hung off the realm's global object under the hidden
`[[TemporalData]]` name — rooted with the realm, with no realm cell, `RealmRecord` field or thread-local of their own —
and `Date.prototype.toTemporalInstant` is not hooked in `Date`: the builder replaces the method with one answering a
real `Temporal.Instant` (the build counts a `toTemporalInstant` read as reaching `Temporal`).

*A narrow interface.* `temporal/backend.rs` is the only file that names the engine: it re-exports the value types and
option enums the JavaScript layer uses and owns the encoding of each value as numbers. Everything else —
`RequireInternalSlot`, property bags (`fields.rs`, `PrepareCalendarFields` reading fields alphabetically and
converting each on read), options (`support.rs`, each `Get` in the order its operation performs it), the
`ToTemporal*` conversions, constructors and prototypes — is crisol's. A from-scratch engine replaces `backend.rs`.

*State is a cell of numbers.* A `Temporal` object is an ordinary object with one hidden property, `[[TemporalData]]`
(listed in `INTERNAL_PROPERTIES`), holding a cell of internal slots: a `false` marker (never callable), the kind, and
the kind's fields as doubles — ISO date fields and a calendar index; time fields; epoch nanoseconds and 128-bit
duration fields split into two exact halves; a time zone as a tag and its provider ids or offset minutes. No strings
and no heap references, so there is nothing to trace, and a subclass instance whose receiver `new` allocated carries
the same cell. Each method decodes, calls the engine, and encodes the result.

*Data.* `temporal_rs`'s `compiled_data` (no `sys`): the IANA database embedded through `jiff-tzdb`, ICU4X calendar
data for the sixteen calendars. `Temporal.Now` reads `SystemTime` and takes the system time zone from `TZ`, else
`UTC`. `Duration` fields stay float64-representable
(`temporal_rs`'s `float64_representable_durations`), as the specification's `CreateTemporalDuration` makes them.

Measured (release, macOS arm64, hello world built against the runtime archive of the commit this lands on, with
`Intl` already merged): 2,820,136 → 2,820,136 bytes — no growth. The code that differs is about 200 bytes across
`closure_code`, `is_constructor` and `build_intrinsics` (the three hook reads), absorbed by layout; no `temporal_rs`
symbol is linked. A program using `Temporal` is 3,858,912 bytes: the whole of `Temporal` with its calendar and
time-zone data costs about 1.0 MB, only in programs that use it (debug: about 2.4 MB). An earlier layout with eight
realm cells and a `Date` hook grew debug hello world by 4.9 KB. The two subsystems share one ICU4X 2.4 build; the
`Temporal` natives sit at a fixed index base (2^21) past `Intl`'s (2^20), so neither moves when built-ins are added.

*With `Intl` (D-426).* `Intl.DateTimeFormat`'s `format`, `formatToParts`, `formatRange` and `formatRangeToParts`
take `Temporal` values through one more hook field (`formattable`: a kind, a time value — a plain type's wall-clock
read as UTC — its calendar, and a `ZonedDateTime`'s zone and offset). The value's type keeps the format's components
that apply to it, or takes its own defaults when the format named none (or named only `era`/`timeZoneName`); a style
drops what the type lacks (a `PlainYearMonth`'s day); a format naming only components the type lacks, a
`ZonedDateTime` passed to `format`, or a mismatched calendar throw as ECMA-402 says. Each type's `toLocaleString` makes a
format from its arguments and applies it (a `ZonedDateTime` in its own zone, refusing a `timeZone` option), through
an `IntlHooks` field, and falls back to `toString()` in a program without `Intl`. The bare `islamic` calendar is a
`RangeError` in `Temporal` (it is a `DateTimeFormat` fallback only).

test262 (local, per directory). `built-ins/Temporal`: Duration 540/540, Instant 467/467, Now 66/66, PlainDate
652/652, PlainDateTime 773/773, PlainMonthDay 199/199, PlainTime 493/493, PlainYearMonth 509/509, ZonedDateTime
901/901, toStringTag and the namespace's own cases 5/5. `intl402/Temporal`: Duration 20/21, Instant 16/17, Now 3/3,
PlainDate 492/493 (after the `islamic` fix; 491 before), PlainDateTime 482/483, PlainMonthDay 89/90, PlainTime 12/12,
PlainYearMonth 326/327, ZonedDateTime 581/583. What remains is `Intl`'s: the Hijri calendars' month names
(`dateStyle: long` → "Ramadan"), long time-zone names, and `Duration.prototype.toLocaleString` through
`Intl.DurationFormat`. `intl402/DateTimeFormat/prototype/{format,formatToParts,formatRange,formatRangeToParts}`:
40/43, 28/38, 28/32, 29/36; the `Temporal` cases left there need named-zone offsets, range collapsing and non-Gregorian
calendars in `DateTimeFormat` itself.

## D-428

**`$262.IsHTMLDDA` exists, and decorators are refused rather than dropped.**

Status: Accepted

*IsHTMLDDA.* Annex B's [[IsHTMLDDA]] object (`document.all`'s legacy behaviour) is `$262.IsHTMLDDA`: a native
function answering `null`, whose bits the runtime records in a thread-local when `$262` is built (the heap does not
move objects and `$262` keeps it alive). Three operations consult it, each only on the path that already reached an
object, so no number, string or boolean pays: `typeof` answers `"undefined"`, `ToBoolean` answers `false`, and `==`
equates it with `null` and `undefined`. `??` and `?.` must *not* treat it as nullish, and they tested with `== null`;
they now use `UnaryOp::IsNullish`, which code generation inlines as two bit compares — cheaper than the
`crisol_loose_equal` call it replaces. Only the main realm's object is marked; a `createRealm` realm's `IsHTMLDDA` is an
ordinary function.

*Decorators.* `@dec` on a class or one of its elements compiled with the decorator silently ignored — a different class
than the program asked for. The class lowering now notes it as unsupported, so the build refuses. The refusal
acceptance case, whose `static {}` block is supported since D-423, names an `accessor` field instead.

*Class heritage.* `class C extends X` never checked `X`: `extends 5`, `extends {}`, a non-constructor function and a
superclass whose `prototype` is a primitive all built a class. `UnaryOp::ClassHeritage` (`crisol_class_heritage`) now
runs `ClassDefinitionEvaluation`'s step before any member: `null` gives a `null` prototype parent, a non-constructor is
a `TypeError`, and otherwise `superclass.prototype` is read (its getter may throw) and must be an object or `null`.

*Non-constructors.* Every compiled closure was constructible and every one got an eager `prototype` object, so `new`
on an arrow, a method, an accessor, a generator or an async function built an object. `Op::Closure` now carries
`constructor`; the frontend clears it for arrows, class and object-literal methods and accessors, generators and async
functions, and the flag rides in `crisol_create_closure`'s capture count (bit 32), so marking costs no call. The
runtime records it in the closure's second internal (captures now start at the third) and `is_constructor` reads it,
which `new`, `Reflect.construct`, `extends` and `bind` all consult. A non-constructor is made **without** a `prototype`
object — the specification's shape, and one allocation fewer for every arrow closure; a generator's `prototype` is
made by its kind stamp instead (inheriting `%GeneratorPrototype%`, no `constructor`).

## D-434

**`Intl` reads more of ICU4X's data: likely subtags, relative time, numbering systems, calendars and time zones.**

Status: Accepted

D-426 bound the narrow ICU4X backend and wrote by hand what ICU4X keeps elsewhere. This closes most of what
`intl402` still failed on, each through ICU4X's data or the specification's algorithm on top of it, with no
case-specific branches.

- **Realms.** `Intl`'s prototypes are recorded per realm. A constructor whose `new.target.prototype` is not an
  object takes `new.target`'s realm's prototype (`GetPrototypeFromConstructor`): `default_prototype_now`, the realm
  hook that finds a built-in's counterpart among the other realm's globals, asks one more `IntlHooks` field,
  `prototype_in_realm`, for the `Intl` constructors, which are not globals. It is read only on the realm path, so
  a program without `createRealm` links nothing new. The legacy `[[FallbackSymbol]]` unwrap asks a proxy's
  `getPrototypeOf` trap (`OrdinaryHasInstance`) and its `Get` goes through the proxy.
- **`Intl.Locale`.** The tag is canonicalized before the options apply and again after (`und-Armn-SU` with
  `language: "ru"` is `ru-Armn-AM`; `cel-gaulish` is `xtg` before `language: "fr"` replaces it). ICU4X's `Language`
  holds two or three letters; a five-to-eight-letter language (`posix`, `abcdefgh`) stands in as the private-use
  `qaa` while ICU4X handles the tag and is put back after — neither has alias or likely-subtags data. Add Likely
  Subtags falls back to `und` → `en-Latn-US` for what is still missing when the language is `und` (`und-150` →
  `en-Latn-150`), which ICU4X's expander leaves alone; Remove Likely Subtags is UTS #35's trial of language,
  language-region, language-script against that maximization. `getTextInfo` reads CLDR's script metadata through
  `LocaleDirectionality` (no `direction` for `Zyyy`, `Brai`, an unregistered code or a script likely subtags cannot
  supply); `getNumberingSystems` is the locale's default system — the one ICU4X's decimal data writes zero in
  (`ar` → `latn`, `ar-SA` → `arab`) — then its script's native one; `getHourCycles` reads the locale's own `hm` time
  pattern, so `fr-CA` and `en-CA` differ, and the region table for an `und` locale.
- **Numbers.** Every simple numbering system's digits (ECMA-402 Table 30) are mapped after ICU4X formats, whose
  data carries only some; a Latin separator under `arab`/`arabext` becomes CLDR root's `٫`/`٬`. `formatRange`
  collapses as ICU's `auto` does: shared affixes longer than one code point are shown once (`+$2.90–3.10`,
  `3 - 5 €`), a one-code-point affix is repeated with spaces around the dash (`$3 – $5`). `PluralRules` with compact
  notation chooses with CLDR's `c` operand (`1.5c6` is `many` in French). Indian English counts in lakhs and crores.
- **Relative time** comes from ICU4X's CLDR patterns for every locale (`za 1000 sekund`); the number inside is still
  `Intl.NumberFormat`'s, and `numeric: "auto"` words come from the same data.
- **`Intl.DurationFormat`** sums the sub-second fields on their exact values (a double's binary expansion, not its
  shortest digits), shows a zero minute between a shown hour and shown seconds, reads a `Temporal.Duration` from its
  slots (one more `TemporalHooks` field) rather than its getters, and parses an ISO 8601 duration string with
  `temporal_rs` when it is compiled in. `Temporal.Duration.prototype.toLocaleString` formats through it.
- **`Intl.DateTimeFormat`.** A named zone's offset at each instant comes from the time-zone database `Temporal`
  carries (`temporal_rs`, linked into a program that uses `Intl`; without the `temporal` feature named zones stay
  UTC), and its `timeZoneName` from ICU4X's zone names (`Pacific Daylight Time`, `PDT`, `PT`, `India Standard
  Time`). A calendar other than the Gregorian one writes its date fields through an ICU4X pattern in that calendar
  (`intl/icu_date.rs`): era names (`AH`, `B.R.O.C.`, `Heisei`), month names (`Ramadan`, `Adar II`), leap months
  (`4bis`), and for the lunisolar calendars the related Gregorian year and the cyclic year's name. The layout stays
  the English one D-426 wrote — the era is added beside the year where CLDR's patterns for such a calendar show it,
  and a Hebrew month is never numeric (CLDR-15510). `formatRange` shares what CLDR's English interval formats share:
  a differing day repeats day and weekday (`Jan 3 – 5, 2019`), a differing month the month too, a differing year,
  a numeric date or a date beside a time everything; a differing time repeats the time but not the date, a shared
  day period or the zone. Both ends are converted (`ToDateTimeFormattable`) before their kinds are compared.

*What it costs.* Nothing outside `Intl`: the new code is reached through the hook tables only, and the release
hello world is the same size: 2,820,424 → 2,820,424 bytes (release, macOS arm64, against 196afef). A first cut
called the proxy-trap helper from `Intl` directly; the second call site stopped it being inlined in the always-linked
runtime and cost 320 bytes, so `Intl` goes through `Object.getPrototypeOf`'s native instead. A program using `Intl`
grows by the ICU4X date-name, zone-name and relative-time data and `temporal_rs`'s zone database.

Measured (test262 `intl402` outside `Temporal`, local, current checkout): 1,325/1,333. The 84 cases CI failed on at
196afef (including `intl402/Temporal`): 79 now pass.

*Not done.* Locale-specific date layouts — German `Sa., 24. Dezember`, Chinese `2019己亥年` — need CLDR's
per-locale skeleton matching with field widths adjusted, which ICU4X 2.4's semantic field sets do not do (its field
bag widens `EEE` to `Samstag`); `usage: "search"` collation (ICU4X's compiled data has no `search` tailorings); and
`gv`'s plural rules (not in ICU4X's compiled plural data).

## D-432

**A `yield`/`await` anywhere in an expression; reference evaluation order; completion values; `instanceof`.**

Status: Accepted

*Suspension spills.* A generator (or async) body is re-entered through a dispatch on its stored state, so a
temporary computed before a `yield` and used after it is an SSA value whose definition no longer dominates its use.
Rather than spilling by hand in each construct (D-276, D-281, D-289), `lower/suspend.rs` runs once per generator body
in `finish`: lowered as if each `yield` fell through, the body is well-formed SSA, so every use its definition does
not dominate on the real edges is a use across a suspension. Each such value is stored on the generator object right
after its definition (under `$v<n>`; a call result checked by `propagate` is stored at the start of the normal
continuation, so the exception signal is never written) and read back in every block that uses it undominated. A
body with nothing live across a suspension is unchanged, and the hand-written spills stay valid. `yield`, `yield*`
and `await` in any expression position now lower instead of being refused. `switch` keeps its discriminant in the
temporary through `write`/`read`, so a `case (yield):` survives. The verifier's dominator sets gave an unreachable
block with no predecessors only itself, which made a join it jumps into (a `catch` whose `try` cannot throw) lose its
dominators — a false "malformed IR"; such a block now keeps the full set.

*Destructuring with a suspending element* routes a `return` resumption through a finalizer of its own, closing the
iterator (reporting `return()`'s error or non-object result) unless it is done. A sync `yield*` hands the inner
result object through untouched (`GEN_YIELD_RAW_SIGNAL`, 2), so its `value` is read only once the inner iterator
is done.

*References before values.* `a()[b()] = c()` evaluates the member's object and key before the right side, and a
destructuring element's or rest element's member target is evaluated before its iterator step or property read; a
renamed property's computed key is converted (`ToPropertyKey`) before the target. Object patterns evaluate each
computed key once and reuse it for the rest copy. A key that is read and written (`o[k] op= v`, `o[k]++`,
`o[k] ??= v`) is converted once by `UnaryOp::ToKey` (`crisol_to_key`): an object goes through `ToPropertyKey`, any
other value is kept as it is — a number index stays a number and takes the indexed path — and a key typed Number or
String emits nothing.

*Object spread* (`ObjectExtend`) is `CopyDataProperties`: `[[OwnPropertyKeys]]` order, symbols included, each
property defined rather than assigned.

*Strict references through `with`.* In strict code an object environment's binding is checked again (`in`) before
the read or write, and a vanished one throws `UnaryOp::ThrowReferenceError`; sloppy code is unchanged.

*`delete name`* is `false` for a declared binding (not read) and deletes the global object's property for an
unresolvable one; parentheses around a `delete`/`typeof` operand keep its reference, and so do they around a callee:
`(o.m)()` and `(a?.b)()` pass the receiver. Compound, logical and update assignment check the dead zone.

*Completion values* (run-time code only, where something reads them): `if`, the loops, `switch`, `try`, `catch` and
`with` reset the tracked completion to `undefined` as they start, which is `UpdateEmpty(C, undefined)`; a finally
that completes normally restores the value the `try` or `catch` produced.

*`instanceof`* is `InstanceofOperator`: a non-object right side is a `TypeError`, `@@hasInstance` decides when
present (must be callable; answer through `ToBoolean`), else the right side must be callable and
`OrdinaryHasInstance` runs — a bound function defers to its target, `prototype` is read with `Get` and must be an
object. A `for-in` head's expression sees its lexical names in their dead zone.

*Tagged templates* get one frozen site object per site and realm (`UnaryOp::TemplateCached`,
`BinaryOp::TemplateObject`; a runtime registry rooted for the collector), with `raw` non-enumerable, non-writable and
non-configurable. Only the first evaluation builds the arrays. Sites are numbered process-wide; code compiled at run
time numbers from 2^30 (`begin_run_time_compilation`), so an `eval` site never meets one of the program's.

## D-430

**Derived constructors bind `this` through `super()`; `super` references go through `[[HomeObject]]`; the class's
inner name is its own immutable binding; auto-accessors; the constructor is made before the members.**

Status: Accepted

*The derived `this` (supersedes D-243's simplification).* Crisol still allocates the receiver from
`new.target.prototype` before a constructor runs and keeps it in the ordinary `this` slot, which is what `super(...)`
hands the parent. What the program sees as `this` in a derived constructor is a second hidden binding (` dthis`) that
holds the hole marker until `super(...)` returns: a read before then, `super.x` before then, a `return` (or running off
the end) without it and a non-object non-`undefined` return each throw as `[[Construct]]` would — the return checks with
the handlers cleared, after every `finally`, so no `catch` in the body sees them — and a second `super()` is a
`ReferenceError` once the parent has run. The binding is a cell only when the constructor holds an arrow (the one way
another function reaches it), so a plain derived constructor pays a slot and a compare. `crisol_throw_uninitialized`
takes a whole message when its operand holds a space, which no binding name can.

*`super` through the home object.* ` super`/` superproto` (fixed values captured at definition) are gone. A method
that can name `super` (or holds a direct `eval`, which might) captures ` home` — the prototype for an instance member
and the constructor, the constructor for a static member or static initialiser, the literal for an object literal's
methods and accessors — always a cell, pointed at per member so computed keys still see the enclosing method's. Each
reference asks `UnaryOp::SuperBase` (`[[GetPrototypeOf]]` of the home object) when it is made, in the specification's
order (`this`, key expression, base, then `ToPropertyKey` inside the access), and reads or writes with
`Op::SuperLoad`/`Op::SuperStore` (`crisol_super_load`/`_store`/`_store_strict`): `[[Get]]`/`[[Set]]` on the base with
the current `this` as receiver, so a parent getter sees the instance and `super.x = v` lands on `this`. Every form
lowers: reads, calls, `=`, compound and logical assignment, `++`/`--` (key converted once), destructuring and
`for-in/of` targets, optional chains, and `delete super.x` (the reference is made, then a `ReferenceError`).
`super(...)` asks the constructor's *current* `[[Prototype]]` (` class`, the constructor cell) before its arguments and
checks it is a constructor after them (`UnaryOp::SuperConstructor`). `class extends null` leaves the constructor
inheriting `Function.prototype`. A class constructor called without `new` is a `TypeError` (explicit and implicit
constructors check `new.target` first).

*Class scope.* A named class's own name is a fresh immutable binding of the class scope — in its dead zone through the
heritage and computed keys (marked initialised while member bodies are lowered, which cannot run before the class
exists, so they pay no check), a `TypeError` to assign, and independent of a declaration's outer binding, which is
written separately once the class exists.

*Definition order.* The constructor closure is made before any member is evaluated, as `ClassDefinitionEvaluation`
makes it: its instance fields are collected from the source first (a computed field key reaches it through a cell the
member loop fills in source order). So `C.prototype.constructor` is the prototype's first property (a computed
`['constructor']()` then replaces it), and static methods, accessors and computed members are installed in source
order. A constructor closure's own `prototype` object is made by `crisol_name_closure`, after `length` and `name`,
rather than eagerly in `crisol_create_closure` — the `length, name, prototype` key order of every function.

*Auto-accessors.* `accessor x = v` (named, computed, private, static) lowers to a hidden private storage field
initialised among the fields, plus a synthesised getter/setter pair (`PrivateGet`/`PrivateSet` on `this`) defined on
the prototype or the constructor; `accessor #x` fills the private accessor's cells. Decorators stay refused (D-428):
their semantics (context objects, `addInitializer`, metadata) are not implemented.

*Smaller.* Object literals: a computed key is `ToPropertyKey`ed before its value runs; `__proto__: v` is
`[[SetPrototypeOf]]` (not the inherited setter) and names nothing; two of them are an early `SyntaxError`; an anonymous
class under a computed key is named from it; `(function () {})` is still an anonymous definition. Object spread is
`CopyDataProperties` (own keys in `[[OwnPropertyKeys]]` order, symbols included, enumerability from
`[[GetOwnProperty]]`, defined not assigned). A body `var` that is not a parameter is a fresh binding even when a
parameter default captured an outer one of the same name. A throwing `@@iterator` getter propagates its own error from
spread.

Remaining: decorators; `Function.prototype.caller`/`arguments` poison accessors (`restricted-properties`); class
`toString` source text; object rest's excluded keys still go through `[[GetOwnProperty]]`; sloppy direct `eval`'s
var-scope conflicts; async-arrow `this` captured before `super()`.

## D-433

**Built-ins: ShadowRealm, legacy RegExp statics, hashed weak collections, `Math.sumPrecise`, straight-line eval.**

*ShadowRealm* (`runtime/abi/src/shadow_realm.rs`). A shadow realm is the D-400 realm `$262.createRealm()` builds
(`Runtime::build_realm_with` is the shared builder now), held by the `ShadowRealm` object as its realm number in a
hidden internal slot. `evaluate` switches to that realm, compiles and runs the text through the run-time compiler, and
switches back: a parse refusal is the caller's `SyntaxError`, a throw while it runs the caller's `TypeError`, and the
completion crosses through `GetWrappedValue` — a primitive as it is, a callable as a fresh *wrapped function* (a
native carrying `[[WrappedTargetFunction]]`, made in the caller's realm, `length`/`name` copied by
`CopyNameAndLength`), any other object a `TypeError`. A wrapped function's call wraps its receiver and arguments into
the target's realm and the result back into its own; a call switches realms by itself (D-400), so the wrapper runs in
its own realm. **Linked on use:** the natives are reached only through `SHADOW_REALM_HOOKS`, installed by
`crisol_enable_shadow_realm`, which the entry point calls only when the program names `ShadowRealm` (a global, a
property or the string — `verifyProperty(this, "ShadowRealm")`) or can compile code at run time; naming it also
turns on the realm machinery and the run-time compiler `evaluate` needs. A hello-world links none of it.
`importValue` checks its arguments and returns a promise that rejects: a module graph is compiled and linked ahead of
time against the program's realm, and loading one into another realm is not supported. A property read on a symbol
primitive goes through the *current* realm's `Symbol.prototype` once a second realm exists (a symbol's cell links
the prototype of the realm that made it).

*Legacy RegExp features* (`legacy_regexp.rs`, Annex B / the legacy-regexp proposal). `RegExp.$1`–`$9`,
`input`/`$_` (with setter), `lastMatch`/`$&`, `lastParen`/`$+`, `leftContext`/`` $` ``, `rightContext`/`$'` are
accessors on `%RegExp%` whose `SameValue(%RegExp%, this)` check reads `%RegExp%` from a hidden slot on
`%RegExp.prototype%`. **The state lives in Rust**, per realm: a successful `exec`/`test` (every RegExp method reaches
matching through them) moves the subject text it already owns and the match offsets into the record, and a getter
slices its string only when read — nothing to root, and a program that never reads the statics pays a move per match.
A RegExp whose `new.target` was not `%RegExp%` (a subclass, `Reflect.construct`) carries
`[[LegacyFeaturesDisabled]]`, and one outside the first realm its realm number; their matches invalidate the statics
(getters then throw). `RegExp.prototype.compile` reinitializes the matcher slots in place and resets `lastIndex` with
a throwing `Set`, refusing a cross-realm or legacy-disabled receiver.

*Weak collections.* `WeakMap`/`WeakSet` were linear scans of their backing array, so 10⁵ entries took 10¹⁰ steps
(`regress-1507322-deep-weakmap`). The backing array is now an open-addressing hash table — two header slots (live and
occupied counts), then `key[, value]` buckets, `EMPTY` free and `undefined` a tombstone (no weak key can be either),
hashed on the key's bits: the collector never moves a cell, so a value's bits are a stable identity hash. Kept at most
¾ full, rebuilt from the live entries when it fills (larger when they fill half). Still a heap array, so still traced
with no side registry. `WeakMap.prototype.getOrInsert`/`getOrInsertComputed`, the four constructors' `new` checks,
arities and `@@toStringTag`s were added. `$262.gc()` forces a collection (a native call is a safepoint).

*Numbers.* `isNaN`/`isFinite`/`parseInt`/`parseFloat` coerce through `ToPrimitive` and propagate throws;
`parseFloat` scans a `StrDecimalLiteral` (only `Infinity` spelled so — Rust's `inf`/`nan` were accepted, and
re-parsing shrinking prefixes cut multi-byte characters); `parseInt` takes `ToInt32(radix)` and rounds once (decimal
through the float parser, long non-decimal runs through a big integer). Every `Math` function coerces its operands in
order with throws propagated (numbers take a no-allocation fast path); `round` no longer adds `0.5` (which rounded
`0.49999999999999994` and odd integers past 2⁵² wrongly); `pow`/`**` follow `Number::exponentiate` for `NaN`
exponents and `±1 ** ±∞`; `hypot` coerces everything first, lets `∞` beat `NaN`, and rescales only on
overflow/underflow. `Math.sumPrecise` sums **exactly**: every finite double is an integer multiple of 2⁻¹⁰⁷⁴, so the
sum is a big integer of that unit rounded once (ties to even) — no compensated-summation error analysis, no
intermediate overflow.

*Straight-line eval.* A run-time program that is only literals, its completion slot and regular-expression literals
(`eval("/*…*/")`, `eval("/x/")`) is walked directly instead of being compiled: a Cranelift module per eval dominated
test262's per-code-point lexer loops (65 536 evals; 0.3–0.8 ms each → ~10 µs). It lives in the `jit` module, so it is
linked only with the run-time compiler, and anything else in the IR goes to the compiler before anything has run.

*Smaller.* A generator records its *executing* state, so a re-entrant `next`/`return`/`throw` is a `TypeError`;
`%ArrayIteratorPrototype%.next` and `%RegExpStringIteratorPrototype%.next` require their own slots, and the latter's
empty-match step uses a throwing `ToLength`/`Set`; `BigInt(x)` and `BigInt.prototype.toString(radix)` propagate
coercion throws.

*Link-on-use extensions (follow-up).* A built-in in the static native tables is referenced from
`crisol_closure_code`, so it is in every binary; the first cut of this entry grew a release hello world by 38 KB.
Everything new that a hello world does not use is now an *extension* (`runtime/abi/src/extensions.rs`): a slot in
`EXTENSIONS` (natives, constructors, installer) filled by an enable function the entry point calls only when the
build sees the program name it — `ShadowRealm`; the legacy RegExp names (`$1`–`$9`, `"$"`, `input`, `$_`,
`lastMatch`, …, `compile`); `sumPrecise`; `WeakMap`/`WeakSet`/`WeakRef`/`FinalizationRegistry` (the weak
collections' *methods*, the hash table behind them and `getOrInsert*` — the constructors and empty prototypes stay);
`AbstractModuleSource`; `gc` — as a global, a property or a string, or when it can compile code at run time.
Extension `slot`'s natives sit at `(1 << 22) + slot·4096`, one range check in `crisol_closure_code`. The legacy
statics reach ordinary RegExp code through `LEGACY_REGEXP_HOOKS` (record a match, mark a new RegExp), so without them
`exec`/`test` pay one empty `OnceLock` load. Shared-path fixes were rewritten small (one allocation-free
`math_operand` instead of per-arity copies; `parseInt` digit folding as before). Measured with the runtime archive at
the same path (the debug map records it): release hello world 2,819,800 bytes at 196afef, 2,819,496 now; every
segment's page count is unchanged.

*`CreateAsyncFromSyncIterator`.* `for await` over a sync iterable awaited each value inline and an async generator's
`yield*` emulated the wrapper with a flag, so a rejected value never closed the sync iterator and a poisoned
`then`/`constructor` never reached it. `UnaryOp::AsyncFromSyncIterator` (`crisol_async_from_sync_iterator`) now wraps
a sync iterator the moment `Symbol.iterator` was the fallback: an object with `next`/`return`/`throw` natives that run
`AsyncFromSyncIteratorContinuation` (shared with `Array.fromAsync`), closing on rejection for `next`/`throw`. `for
await` no longer awaits the value itself — spec-exact for genuine async iterators, whose values are not awaited. The
wrapper's natives register themselves as an extension on the first wrap, so only programs that wrap link them.

*Spec ordering.* `RegExpBuiltinExec` reads and coerces `lastIndex` before it reads the matcher (a recompiling `valueOf`
is seen); `RegExp(…)` reads `newTarget.prototype` after the pattern (`RegExp` joined the deferred-receiver
constructors); `@@split` coerces its limit after building the species copy; `Set` of a non-numeric key on a typed
array takes the ordinary path (`Uint8Array.from = Array.from; Uint8Array.from([])` throws on the getter-only `length`).
`Array.prototype.fill` writes raw over an ordinary array's holes when nothing up its chain has an index (92 ms → 1 ms for
10⁴ holes).

## D-431

**Functions carry their source text; `Function.prototype` is a function; a sloppy eval's globals are deletable
bindings declared up front; `var arguments` from an eval in a parameter list is a `SyntaxError`.**

Status: Accepted

*`Function.prototype.toString`.* It did not exist — `"" + f` fell through to `Object.prototype.toString`'s
`[object Function]`. Each IR `Function` now has `source: Option<SourceText>`, a byte range of an `Arc<str>` holding
its unit's whole source, stamped by the frontend from the syntax node that defines it: the `function`/`async
function`/generator node for declarations and expressions, the arrow node, the whole property for an object
literal's method or accessor (`get /* a */ f() {}`), the `MethodDefinition` without its `static` prefix (and the
trivia after it) for a class member, and the whole `class` for a constructor, explicit or implicit. Callers hand
the range over in `pending_source`, which `lower_function`/`lower_generator` take before lowering anything nested.
An inline direct eval swaps in its own text while it is lowered; each module, eval unit and `new Function` unit
has its own. The backend writes one table, `crisol_function_sources`: a row per `FunctionId` (`offset << 32 |
length`, all ones for none) followed by each distinct source text **once** — nested functions are ranges of the
same text, so the cost is the program's source plus eight bytes per function, not quadratic in nesting. The entry
point registers it (`crisol_register_function_sources`); run-time-compiled units record theirs in a per-thread
map keyed by function index. `toString` answers that text for a compiled closure, and for everything else — a
built-in, a bound function, a callable proxy — `function <name>() { [native code] }`, the name kept only when it
is writable there (an identifier name, `[Symbol.x]`, either after `get `/`set `), so `bound f` becomes
`function () { [native code] }`. A non-callable receiver is a `TypeError`.

*`%Function.prototype%`.* It was an ordinary object. It is now a built-in function (an anonymous native answering
`undefined`, not a constructor) with `length` 0 and `name` "", so `typeof` is `"function"` and
`Object.prototype.toString` says `[object Function]`; it gains `caller`/`arguments` accessors whose getter and
setter are `%ThrowTypeError%` (`AddRestrictedFunctionProperties`). `call`, `apply` and `bind` check
`IsCallable(this)` first. `bind` reads `length` only when the target has it as an own property, keeps `Infinity`,
and lets a throwing `length`/`name` getter propagate.

*Sloppy eval at global scope.* An indirect sloppy eval kept its `var`s in slots and published them to the global
object when it completed, and defined its functions as plain data properties; nothing existed on the global while
it ran, a throw published nothing, Annex B block functions were never declared, and nothing was deletable. It now
does `EvalDeclarationInstantiation`: every function and `var` name is checked first (`CanDeclareGlobalFunction`,
`CanDeclareGlobalVar` — a `TypeError` that leaves no binding behind; Annex B names are not checked, only skipped),
then each name gets a cell with an accessor over it on the global object — D-406's script bindings, but configurable
— **before** anything is hoisted. A name the global already binds to a cell (a script's `var`, an earlier eval's)
hands that cell back and the eval adopts it, so both name one variable. `Op::BindGlobal` gained `eval`, lowered to
the same `crisol_bind_global_var`/`crisol_bind_global_function` with bit 62 of the name length set — no new
helper, so a program without eval imports exactly what it did; a non-object `cell` operand is the check pass. A direct eval at a script's top level does the same for the names the script does not already bind.

*Eval in parameters.* A sloppy direct eval evaluated in a parameter list whose code declares `arguments` (a `var`
or a top-level function) is a `SyntaxError` when the call runs, if the function has an `arguments` binding there:
every ordinary function, or an arrow with a parameter of that name. The lowering knows it is in a parameter list
(`in_parameters`, the function index and those two facts).

*Smaller pieces.* `Function.prototype[Symbol.hasInstance]` exists (`OrdinaryHasInstance`: a bound function asks its
target, a non-object `prototype` is a `TypeError`, proxies answer their `getPrototypeOf` trap); the `instanceof`
operator itself is unchanged here. A direct `eval` whose argument is a `+` of string literals (`eval('a' + 'b')`) is
folded and lowered inline like a single literal — escape analysis folds it the same way — instead of falling to the
run-time compiler, which treats every eval as indirect. A simple catch parameter no longer stops Annex B hoisting of
a function declared in the catch block (B.3.5); a destructuring one still does.

*The legacy `caller`/`arguments` extension.* With the poisoned accessors on `Function.prototype`, a sloppy function
inherited them and `sloppyFn.caller` threw — conformant, but the test262 cases tagged `features: [caller]` read a
sloppy function's `caller` and expect the extension engines provide. Strictness is known when the closure is made:
`Op::Closure` carries `sloppy` (a non-strict ordinary, constructible `function`), which rides in
`crisol_create_closure`'s capture count as bit 33 beside D-428's non-constructor bit 32, and the runtime records it as
kind 2 in the closure's kind slot — no extra call, no extra slot. `%ThrowTypeError%`, reached as those accessors with a
receiver of that kind, answers `undefined` for a read (no caller is ever reported — test262's own feature check, `f.caller === undefined`, reads that as "not supported") and ignores a write; for every other
receiver — strict functions, arrows, methods, classes, generators, `Function.prototype` itself, arguments objects — it
throws. That gives the extension's observable behaviour without the two own properties per sloppy closure engines
allocate; `Object.getOwnPropertyDescriptor(sloppyFn, "caller")` is `undefined`, which the specification permits.

*The source table is linked on use.* The backend writes `crisol_function_sources`, and the entry point declares and
registers it, only when the program wrote at least one function (a range is recorded for it). No narrower rule is
sound: any string conversion of a function value — `"" + f`, a template, `String(f)`, `[f].join()`, a property key —
reaches `Function.prototype.toString` without the program naming it, and the frontend cannot follow function values
that far. A program with no functions of its own, such as a hello world, emits no table and an entry point identical
to before, so its object file is unchanged; `toString` itself is a few hundred bytes in the always-linked natives table,
like every other built-in method.

*Var over lexical.* A sloppy direct eval whose `var` (or top-level function) would hoist over a `let`, `const`, class
or block function between it and its function is a `SyntaxError` when it runs (step 3.d). The lowering keeps a stack
of the lexical environments it has open (`enter_lexical`/`leave_lexical` push and pop it; a catch clause's parameters
are marked as not blocking, B.3.4) and each function body's or script's top-level lexical names, and the inline eval
checks its var names against the current function's entries at build time.

*Also.* `import`/`export` in eval code or a dynamic function's text is the `SyntaxError` it is in a Script (it used to
fall to the run-time compiler and surface as an `EvalError`). `f.apply(t, "1,2")` — a non-object argument list,
strings included — is a `TypeError`; `"" instanceof String` is `false` (a string is a heap value but not an object).
The program's own `$262` carries `global` and `evalScript` (its `eval`), as a created realm's always did.

Remaining in this area: a script's `let` is still invisible to an *indirect* eval's var check (the runtime keeps no
global lexical environment); an arrow body's `var` that shadows an eval-in-parameters `var` shares its slot; a global
binding an eval made is a cell behind an accessor, so deleting the property and re-defining it (as
`verifyProperty(…, { restore: true })` does) detaches the eval's code from it; a class constructor called without
`new` does not throw.

## D-436

**Decorators: the class lowers as before, and one call to a decorator runtime written in JavaScript applies them.**

Status: Accepted (supersedes D-428's refusal of decorators)

*Where they are evaluated.* A class's decorators are evaluated before anything else of the class — outside its scope,
before its name is bound and before its heritage; each element's just before its key, interleaved with the computed
keys in source order. `@a.b` and `@a.#b` keep `a` as the receiver the decorator is called with (as a method call
would, parentheses kept); `@f`, `@f(x)` and `@(e)` are called with `undefined`. Each list becomes a
`[receiver, decorator, …]` array, held across a `yield` in a generator as the class's other live values are (D-423).

*How they are applied.* The class is lowered exactly as an undecorated one — constructor first, members defined, keys
computed, members hidden (D-430) — and the lowering keeps what each decorated element made: its closure(s), its key,
and for a private element `get`/`set`/`has` closures lowered inside the class (`PrivateGet`, `PrivateSet`, `#x in o`),
which become `context.access`. Then one call hands everything to the *decorator runtime*
(`compiler/frontend/src/lower/decorators.rs`, `HELPER`), which follows the proposal as Babel's `2023-11` and
TypeScript's emit implement it: static methods/getters/setters/auto-accessors, then instance ones, then static fields,
then instance fields, each element's decorators last-to-first, the class's last; a fresh context object per call
(`kind`, `access` {`get`, `set`, `has`}, `static`, `private`, `name` — `#x` for a private one — `addInitializer`,
`metadata`; a class's: `kind`, `name`, `addInitializer`, `metadata`); `addInitializer` a `TypeError` once that
decoration has finished or for a non-callable; a method/getter/setter result callable or `undefined`, a field result
callable or `undefined` (an initialiser), an auto-accessor result an object whose `get`/`set`/`init` are each callable or
`undefined`, a class result callable or `undefined` — anything else a `TypeError`. A replaced public member is redefined
with `Object.defineProperty` (its attributes kept); a replaced private one is written into the private name's method,
getter or setter cell. The metadata object inherits from the superclass's `[Symbol.metadata]` (none for `extends null`
or a base class) and is defined on the final class, enumerable and configurable. The runtime answers one array kept in a
hidden cell of the class scope: the final class, the class's, the static methods' and the instance methods' extra
initialisers, and per element its initialiser runner, its extra-initialiser runner and its final function(s).

*Initialisers.* A decorated field — named, computed, private, or an auto-accessor's storage — is defined through a new
`FieldKey::Decorated`: its value passes through the decorators' initialisers (outermost first, as both reference
implementations order them), the field is defined, and its own `addInitializer` functions run. The instance methods'
extra initialisers (`FieldKey::DecoratorExtras`) run on each instance after the brand and before the first field; the
static ones first in the static initialiser, with the original class as `this`; the class's after every static element,
with the final class. The class binding, a declaration's outer binding and the expression's value are the final class;
static elements still see the original as `this`. The array is published into its cell before the class decorators run,
so a class decorator constructing the class gets its fields initialised; a field defined before the array exists (only
possible from code that reaches the class mid-decoration) skips the runners.

*Why JavaScript, lowered with the program.* As with the module runtime (D-411): the algorithm is mostly ordinary
object manipulation and calls into user code, which the compiler already lowers correctly, and no IR operation, runtime
function or `jit.rs` symbol was added — so the runtime is untouched and a program without decorators compiles to the
same code. Measured: the release hello world is byte-identical, 2,820,760 → 2,820,760 bytes (macOS arm64, same runtime
archive, against 6f755b8). The helper is lowered once per unit, the first time a decorated class needs it, in a scope of
its own (its free names are globals whatever the program declares around the class), and each decorated class
evaluation calls its factory. Recorded shortcuts: the factory reads `TypeError`, `Object.defineProperty`,
`Object.create`, `Reflect.apply` and `Symbol` when the class is evaluated, so a program that replaced one first is seen
by it; `Symbol.metadata` is defined (non-writable, non-configurable) by the first decorated class evaluation when the
realm has none — the always-linked runtime does not define it, so a program without decorators sees `undefined`; Babel's
duplicate-name check is not made, and a public method decorated and then redefined by a later element of the same name
has the decorated function written over the later one.

Measured (test262, local): the 27 files with `features: [decorators]` — 3 passed and 23 refused at 196afef — now 26
pass. `staging/decorators/public-auto-accessor.js` still fails: a direct `eval` inside an arrow does not see the
enclosing `let` class binding (`ReferenceError`), which is not a decorator question. `language/*/class` samples and the
`accessor` filter are unchanged. Also seen, not decorator-related and left: a `const C = class { … }` in a generator,
whose static method names `C` after a `yield` in the class body, reads `C` in its dead zone.
## D-435

**A generator's state lives in engine-owned storage; deep recursion is a catchable `RangeError`.**

Status: Accepted

*The generator frame (supersedes the hidden-property storage of D-246/D-291/D-432).* A generator kept its resume
state, the caller's `this`, its locals (`$g_…`), its suspension spills (`$v…`, D-432) and the driver's flags as
own properties of the generator object itself — non-enumerable, but listed by `Object.getOwnPropertyNames`, and
writable, deletable and freezable by the program (`Object.freeze(gen)` stopped it resuming). Now
`crisol_make_generator` makes two objects: the **generator object** the program holds — no own properties, its
prototype `g.prototype` — with eight internal slots (zero holds the new `Value::GENERATOR_MARKER` singleton, which
no other object kind uses; then the frame, the body closure, *done*, *executing*, *async*, the async request queue,
*busy*), and the **frame**, a plain object with no prototype that is the body's `this`. Every key the body reads
and writes by name (`__genState`, `__genSent`, `__genThrow`, `__genReturning`, `__genYielded`, `__genReturn`,
`__genThis`, `__genAwaiting`, locals, spills) is a frame property; the frontend did not change how it addresses
them, only what `this` is. Nothing hands the frame to the program: the outer stub stores the parameters on it
through the new `UnaryOp::GeneratorFrame` (`crisol_generator_frame`, emitted only when there are parameters), the
driver calls the body with it, and `this` in the body reads `__genThis`. An arrow inside a generator body that read
`this` used to get the raw `this` slot it captured — the generator object, now the frame; `this_value` now asks
which function owns the `this` binding and reads `__genThis` when that is a generator body. Spill reloads stay
untyped. The collector traces it all through internal slots and properties as before.

The driver reads the frame by a direct shape lookup (`frame_get`) instead of the general property path, and writes
it with `define` instead of `define_hidden` (no attribute map per frame). A 2,000,000-step `for-of` over a counting
generator went from 15.0–35.6 s to 10.6–24.8 s over interleaved runs on a loaded machine (about a third faster).

*Internal slots are unforgeable (supersedes `define_hidden`/`INTERNAL_PROPERTIES` as slot storage).* The
generator's flags were one case of a general hole: every built-in kept its internal slots as string-keyed
properties (`__target`, `__mapData`, `__time`, `[[IntlTarget]]`, … — 126 of them), hidden from reflection by a
name list but readable by name, so a program could forge them: `Map.prototype.get.call({ __mapData: true,
__entries: [] })` passed the brand check, `Date.prototype.getTime.call({ __time: 5 })` answered 5, and a plain
object could carry any slot the runtime then trusted. A slot is now a `Slot` (a `&'static str` newtype) stored
under `PropertyKey::internal(name)`: a private-flagged key with its own bit (`INTERNAL`, 1 << 61, beside
`PRIVATE`) over a 47-bit hash of the name, equal only to the internal key of the same name — never to any string
(its own spelling included), symbol or private name — so no program value converts to one. Every reflection path
already skips private keys, so the name list (`INTERNAL_PROPERTIES`, `is_internal_property`) is gone, and an
ordinary property a program names `__time` or `[[IntlTarget]]` is now just that — listed, writable, and never read
as state. Reads go through `slot_of`/`own_slot`/`has_slot`/`slot_text`/`slot_number`: the object's *own* slot
only (an internal slot is not inherited — reading one up the chain was a second forgery route, an object whose
prototype is a `Map`), never a getter or a proxy trap. Writes go through `Runtime::define_slot`. The `&str`
helpers (`property_of`, `define_hidden`, `own_property`) still address ordinary properties, and the type system
keeps a `Slot` out of them; `runtime/abi/tests/slots.rs` checks the source for a `const X: &str = "__…"`/`"[[…"`
— a slot added (or merged in) as a string — so the convention cannot quietly regress. Ordinary property access is
untouched: compiled loads and stores go through `crisol_property_load`/`_store` and key comparison exactly as
before (an internal key differs only in a bit of the field symbols already compare on), and a slot lookup costs
what the string lookup it replaces did. The generator frame's keys stay strings: the frame is never reachable.

*`GeneratorValidate`.* The *executing* slot is set around each resume, so `next`/`return`/`throw` on a running
generator is a `TypeError` (it recursed until the process died — `GeneratorPrototype/*/from-state-executing.js`), and
the sync methods refuse an async generator.

*The stack limit.* Each thread computes, when its runtime is made, the lowest address its stack reaches from the
OS — `pthread_get_stackaddr_np`/`pthread_get_stacksize_np` (macOS), `pthread_getattr_np` (Linux glibc),
`GetCurrentThreadStackLimits` (Windows); elsewhere nothing is checked — and sets a limit a hundred-and-twenty-eighth of the
stack above it (between 32 KiB and 256 KiB — 64 KiB of a main thread's 8 MiB), the room native code between two
checks, the throw and a collection run in. The margin is depth the program loses, so it is kept small: it was an
eighth at first (1 MiB of 8), which made `tco-*` cases that recurse 100,000 frames throw where they had run; the
collector's marking is iterative and its frame walk heap-allocated, so neither needs it. And the program no longer runs on the
process's main thread, whose stack is whatever the shell's limit gives (8 MiB, usually): the C entry point runs it on
a thread made with a 64 MiB stack (`PROGRAM_STACK`, reserved rather than committed — the agents' `AGENT_STACK`), and
falls back to the main thread if that thread cannot be made; Windows keeps the main thread. A 96-byte frame
(`tco-lhs-body.js`'s function on aarch64) recursed about 87,000 deep in 8 MiB; it now reaches 100,000 with room
to spare (a minimal recursion reaches about 835,000 before the `RangeError`). A deeper stack exposed one native recursion
whose cost is not linear: `JSON.stringify` roots, at each level, everything the levels above hold, so its roots grow
with the square of the depth — a 300,000-deep array exhausted memory before the stack. It is a `RangeError` past
4,096 levels (`JSON_DEPTH_LIMIT`).
Every compiled function's prologue, right after Cranelift's frame setup, loads the limit, compares the stack
pointer with it and branches to a cold block that calls `crisol_stack_overflow` (a `RangeError`, "Maximum call stack
size exceeded") and returns its exception signal, so the caller propagates it like any throw. Nothing is live there,
so the call has no stack-map row and the frame walk (D-144, D-371) is unaffected. Ahead-of-time code runs only on the
main thread and reads the exported `crisol_stack_limit` (`STACK_LIMIT`), set by `crisol_register_stack_maps` before
the program runs; the JIT is per thread, so for run-time code (eval, `Function`, agents) the same symbol is resolved
to the compiling thread's own cell. A limit of zero — a thread nobody set up — never trips.

The runtime's own recursion that the program controls the depth of asks `stack::exhausted()` (the address of a
local against the thread's limit): `call_value` (every callback, getter, trap, bound target and generator resume the
runtime makes — so `toString`/`join` chains and generators resuming generators are bounded), `proxy_trap` (every
proxy operation, including trap-less forwarding through a chain of proxies), `IsArray` through proxies,
`OrdinaryHasInstance` through bound functions, and `JSON.stringify`'s serializer. `fib(30)` measured 1270–1544 ms
after against 1287–1494 ms before (no measurable change; the machine was loaded). Release builds, interleaved: `fib(30)` 497–539
ms after against 472–572 ms before; a 1,000,000-step generator loop 3.28–3.37 s against 4.04–4.08 s. A release
hello-world binary is 2,822,664 bytes against 2,820,824 (+1,840, the stack module and slot helpers in the runtime;
its `__text` is 6.6 KB *smaller*, the slot reads having replaced string-keyed loads); each compiled function grows by
the guard's load, compare, branch and cold call.

Remaining: `JSON.parse` of very deeply nested text recurses in `crisol_builtins::parse` and in dropping the tree,
outside the guard; the collector's marking of a deep ephemeron chain (`regress-1507322-deep-weakmap.js`) is not a
stack-limit matter.

*On `integrate-r2`.* ShadowRealm's `SHADOW_REALM_SLOT`/`WRAPPED_TARGET` (D-433) — so
`ShadowRealm.prototype.evaluate.call({ __shadowRealm: 0 }, "1")` is a `TypeError` — the legacy `RegExp` slots
(`[[LegacyFeaturesDisabled]]`, `[[RegExpRealm]]`, `[[RegExpConstructor]]`) and the async-from-sync iterator's
`[[SyncIterator]]`/`[[SyncNextMethod]]` are `Slot`s too; D-433's generator *executing* flag is the frame-era
`GEN_SLOT_RUNNING`. Two collector faults surfaced once deep recursion became survivable: the frame walk stopped at
1024 frames (`FRAME_LIMIT`), so a collection under a deeper recursion — the `RangeError`'s own allocation, say —
never reached the outer frames and freed what they held; it now walks to the thread's stack top
(`stack::stack_top`, recorded with the limit) with a bound of 2^22 frames. And `crisol_make_generator` roots the
generator function and its `prototype` across its two allocations: an immediately-called generator expression is
held by nothing else, and its generator inherited a freed object (no `next`) under GC stress. Collecting on every
allocation under a deep recursion that allocates per level is now quadratic in the depth, as the walk is honest. The walk
also looked each frame up by scanning the whole stack-map table (`live_at`), so a collection 100,000 frames down
cost frames × rows and a `RangeError` there seemed to hang; the registered table is now indexed by return address
and searched (`StackMaps::new`).

## D-437

**Leftovers: per-iteration and forward captures, `for-in` over a mutated object, sparse `length` truncation,
source-phase imports, RegExp patterns with lone surrogates.**

Status: Accepted

*Captures.* Closures copy a captured binding unless escape analysis (`escape.rs`) gives it a cell, which it did only
for names assigned somewhere, `var`s with initialisers, and `let`/`const` beside a function declaration. A closure made
**before a `let`/`const` is initialised** copied the dead slot for ever — `let o = { m() { return o; } }`, or any
closure earlier in the same scope (`staging/sm/Array/from-iterator-close`: "Cannot access 'iterable' before
initialization"). The pass now counts closures entered (functions, arrows, field initialisers, static blocks) and the
count at the start of each lexical scope (statement list, `for` head, and a `switch`'s cases as *one* scope); a
`let`/`const` whose declaration ends after a closure in its scope is counted as assigned. Still by name and still
over-approximate; a declaration with no closure before it is copied exactly as before.

*Per-iteration bindings.* A `for-in`/`for-of` head whose name shadowed an outer *shared* binding (any test262 case:
the harness's function declarations make every script-level `let` shared) got its cell at block entry, marked
`predeclared` so the first `bind` filled it — but that `bind` is emitted once, in the loop body, so every iteration
wrote the one cell and every closure saw the last value. Loop heads now enter their scope through `enter_loop_head`,
which makes no entry cell: each iteration's `bind` makes its own (`CreatePerIterationEnvironment`). A `for (let …;;)`
whose head itself makes a closure (`escape::makes_closure`) also renews its cells before the first test, so a closure
in the initialiser keeps the head's binding; other heads skip it. Uncaptured loop variables have no cell and pay
nothing.

*`for-in` deletion.* Names are still gathered up front; each step now asks `BinaryOp::EnumerateLive`
(`crisol_enumerate_live`, in `jit.rs`'s table) whether the name is still a property of the object (own or inherited)
and skips it if not — "a property deleted before it is visited is not visited" (S12.6.4_A7_T2, `splice`/`shift`/
`unshift`/`length =` during enumeration). A proxy anywhere on the chain answers `true` without a trap (the
implementation-defined latitude; trap logs unchanged), as does a primitive subject. One ordinary `[[HasProperty]]` per
visited name.

*Sparse `length` truncation.* Elements past the dense part are index-named slots with a recorded logical length
(D-329). Shrinking `length` below it now deletes those slots from the top down and stops above the first
non-configurable one, leaving the dense part untouched when the floor is above it — `[0,…]` with a non-configurable
`a[27182818]` reads 27182819 after `a.length = 1` (and a strict assignment throws). The record is a `Slot` (D-435), so
`getOwnPropertyNames` does not list it.

*Source-phase imports.* `import source x from 'm'` is an import of the export name `"\0source"` — the specification's
`[[BindingName]]: source`, a name no source binding can spell — so `export { x }` re-exports resolve to the same module
and name everywhere (`namespace-unambiguous-if-import-source-and-export`), and a source text module, which never
exports it, fails linking with the `SyntaxError` `GetModuleSource` throws. The host specifier `'<module source>'`
resolves to a file-less synthetic module (type `"\0module-source"`) exporting an object whose prototype's prototype is
`$262.AbstractModuleSource.prototype` under that name; `import.source('<module source>')` evaluates it and answers the
export, any other target still rejects with a `SyntaxError`. Only a program naming `'<module source>'` compiles that
module, so `%AbstractModuleSource%` stays linked on use.

*Lone surrogates in patterns.* A pattern travels as **pattern text**: well-formed text as itself, and text with a lone
surrogate (or a real U+FFFD) in the parser's escape (`wtf8::to_escaped`, injective). `[[OriginalSource]]` holds the
faithful string (`pattern_value`); the constructor, `compile`, `RegExpCreate`, the matcher cache, the `source` getter
and `toString` read it back with `pattern_of`/`pattern_argument`/`pattern_property`; the engine compiles
`engine_pattern`'s spelling, each escaped unit as `\uHHHH` (`\u{HHHH}` in Unicode mode, so it never pairs with a
neighbour). `eval` of a string with a lone surrogate hands the escaped text to `jit::eval_escaped` (a second hook in
`DynamicCode`), whose lowering (`escaped_source`) decodes U+FFFD escapes in string, directive, template and regexp
literals; a regexp literal carries `CreateRegExp { escaped }`, set as the length's top bit like an escaped string
literal (D-395). Well-formed patterns and sources take the paths they took before.

*`RegExp(pattern, flags)` ordering.* D-433's follow-up (`P`/`F` read before `RegExpAlloc`, converted after) is kept
as is; `P` is now read from `[[OriginalSource]]` and converted as pattern text, so a lone surrogate survives the copy.

*The engine pattern, linked on use.* `crisol_builtins::engine_pattern` turns pattern text into what regress compiles,
in one pass that returns `None` for every pattern with neither a U+FFFD nor a `\u{`: an escaped unit becomes `\uHHHH`
(`\u{HHHH}` in Unicode mode, so it never pairs with a neighbour), and a backslash before it is dropped; in Unicode mode
an empty group goes between a `\uHHHH` lead and a following `\u{` or escaped unit, which regress otherwise mis-parses
as a broken pair ("Invalid quantifier"; the frontend's literal check applies the same rule, `separate_lead_escape`);
outside Unicode mode `\u{41}` is the identity escape `u` and a quantifier (Annex B), so the backslash is dropped except
in a group name (`unicode-braced` passes). `JsRegExp::new` calls it through `PATTERN_REWRITE`, filled by
`crisol_enable_regexp_rewrite` — an extension (D-433) enabled by a regular-expression literal, a run-time compiler, or
the names `RegExp`/`match`/`matchAll`/`search`/`compile` — so a hello world does not link it. A non-Unicode pattern's
supplementary-character check reads the engine spelling, so an escaped lead and a raw trail still match `🐸` as units.
A direct `eval` of a literal holding a lone surrogate is lowered inline in the escape too.

*Size.* Release hello world, both linked from the same archive path: 2,841,288 bytes at deccec6, 2,841,224 now; every
segment's page count is unchanged (`__TEXT` 2,211,840). The pattern helpers are forced inline and `@@split`'s body
renamed shorter so the symbol table does not grow.

*Run-time direct eval.* `eval(code)` with computed text, `eval` being the unshadowed global, used to reach the global
`eval` — an indirect eval, blind to the caller's locals (`staging/sm/Array/species.js`, the decorators'
`assertThrowsTypeError = (code) => … eval(code)`). The call now builds `[environment, this]`: a null-prototype object
with a getter and a setter over every visible binding — lowered from generated source, so they are ordinary closures
(a dead zone throws, a `const` refuses the write) — and the caller's `this`. `crisol_precompiled_dynamic` kind 3
(sloppy caller) / 4 (strict) runs `jit::eval_direct` while `eval` is the built-in, else calls the replacement with the
arguments. `lower_eval_direct` gives function 0 the environment as its one parameter and pushes it as a `with`
scope (D-405's resolution, no strict-mode restriction), so the code's free names ask it first, then the globals; its
own declarations shadow it. Escape analysis shares every declared name of a program with such a call, so the
accessors see the bindings themselves; other programs are unchanged. From sloppy global code (kind 5) the eval's
`var`s and functions are global bindings, made by D-431's `EvalDeclarationInstantiation` path (`publish_vars`), as an
indirect eval's are; its functions' `[[SourceText]]` is its own text, and the accessors are stamped from the generated
text, never the caller's. Not modelled: from a function, the eval's `var`s and functions stay its own instead of
joining the caller's variable environment, and `new.target`/`super`/`arguments` inside it are those of global code. Generator class (`const C = class { static m() { return C; } [yield] … }`): fixed by the
forward-capture rule above — `C` is a cell, so the method reads it after resumption.

*Not done.* `ignoreCase` across Latin-1 (`Μ`/`\xB5`), back-references and classes over lone surrogates in
Unicode mode (`unicode-back-reference`, `unicode-class-*`, `unicode-ignoreCase-escape`, `unicode-raw`) are the regress
engine's matching. `split-trace` now gets past its trace (`@@split`/`@@matchAll` look up the species before
`flags`) and stops at `@@split` reading a lone-surrogate subject lossily (D-395's deferred list).

*Merge (integrate-r2).* A computed-text `eval(x)` evaluates the callee and the arguments first and asks
`UnaryOp::IsIntrinsicEval` (`crisol_is_intrinsic_eval`) whether the callee is `%eval%`; only then does it
build the accessor object over the caller's bindings and run the direct eval. Anything else — `eval = f`,
the `tco-non-eval-*` cases — is an ordinary compiled call, with no allocation and no runtime frame between
caller and callee, so a 100,000-deep recursion through a rebound `eval` fits the stack again. Inside `with`
the call takes the ordinary path, which resolves `eval` through the object (`tco-non-eval-with`); a `with`
body whose `eval` reaches `%eval%` therefore runs it indirectly — the one direct-eval case left out.

## D-439

**Native recursion the program controls is guarded or gone; a program has a memory limit and its heap
collects on its own; JSON's methods, `bind` and `Function.prototype[@@hasInstance]` are linked on use.**

Status: Accepted

*`JSON.parse` without recursion.* `crisol_builtins::parse`/`sources` are one grammar (`parse_tree`,
generic over the tree it builds) driven by an explicit stack of open containers, so a document's
depth costs heap, not native frames; `Json` and `Source` drop through a worklist (the derived drop
recursed once per level). The runtime builds the heap value iteratively too (`from_json`: every
container is stored into its parent the moment it is made, so only the root is rooted), and the
reviver's parse records are an arena (`ParseRecords`, node 0 the root) instead of a tree. The reviver
walk itself (`internalize_json`) recurses with the document and calls user code at every level, so
it asks the D-435 guard first: a document deeper than the stack is a `RangeError` there. Measured: a
1,000,000-deep `[[[…]]]` and `{"a":{"a":…}}` parse (they crashed); with a reviver, `RangeError`.

*Other recursion.* `FlattenIntoArray` (`flat(Infinity)`) asks the guard per level; `is_callable`
(proxy chains — `typeof`) and `is_constructor` (proxy and bound chains) are loops. Checked and
already bounded: `join`/`toString` cycles and deep nesting, `@@toStringTag` getters, sort
comparators, `String.raw`, proxy forwarding and `IsArray` (all through `call_value`/`proxy_trap`,
D-435); a RegExp nested past 256 groups is regress's `SyntaxError`. There is no structured clone.
A chain of 10⁵ bound functions is not a stack question but a memory one: each `name` is the
previous with `"bound "` before it, so the chain's names are quadratic (strings are flat).

*Deep ephemeron chains.* `regress-1507322-deep-weakmap.js` passes since D-433's hashed weak tables
(CI at 5cdc00c and ef9e4ec). Weak collections hold strongly (D-255), so there is no ephemeron
marking to make iterative; the marker is a worklist already.

*The memory limit (`crisol_gc::memory`).* A compiled program had no ceiling, and its heap never
collected unless `CRISOL_GC_STRESS` or `$262.gc()` asked: three test programs reached 10–21 GB
resident within a second and took the machine down. The runtime archive's `#[global_allocator]` is
now the system allocator counted in one relaxed atomic; past the limit — the smaller of 4 GiB and
half the physical memory, or `CRISOL_MAX_MEMORY` MiB — the program writes `crisol: out of memory
(heap limit N MiB)` and exits 75 (`OUT_OF_MEMORY_EXIT`). Agents share the one count. The limit is set
when the program starts (`crisol_register_stack_maps`); before that, and in every other process
linking the crate, nothing is limited and nothing collects on its own. The heap collects before an
allocation when the bytes in use pass a trigger (twice what survived, at least 64 MiB, at most ⅞ of
the limit) or when its cell table would grow past twice the surviving cells (at least 65,536): cells
are fat records and the table never shrinks, so a byte trigger alone let a loop of empty objects
spend 256 MiB on cells. A 3,000,000-iteration loop of small objects went from 1.2 GB resident to
16 MB (and ran faster); hello world is 3.4 MB resident — the 64 MiB program stack (D-435) is
reserved, not committed. The acceptance tests and the test262 runner run every program under
`CRISOL_MAX_MEMORY=1536`; the exit code is a crash there.

*What ran away.* `regress-563221.js` evals a function of 10,000 statements. The IR verifier's
dominators were a full set per block — n² entries, 1.5 GB — and are now Cooper–Harvey–Kennedy
immediate dominators with a depth-first numbering of their tree (a query is two compares). The
case still exceeds 1.5 GB: the direct eval puts its code in a `with` scope (D-437), each reference
there takes two fresh temporaries and eight blocks, and every IR slot is a Cranelift variable whose
per-block table is sized to the last block that uses it — quadratic in the body. The same body
outside `with` compiles in 245 MB, inside a `with` in 2 GB. Recorded, not fixed: it wants the
`with` reference lowered through block parameters (or temporaries reused), which touches every
reference form.

*`dst-offset-caching-*`.* Local time is UTC here (`getTimezoneOffset` is 0), so there is no offset
to cache; the cases are slow because every `new Date`/`setTime`/`getTimezoneOffset` walked the
global object's and `Date.prototype`'s shapes to the root. `Shapes::lookup` now memoises lookups on
shapes of more than eight properties in a 1,024-entry direct-mapped table (`(shape, key) → slot`,
absent answers included — a shape never changes, so nothing goes stale).
In release, `dst-offset-caching-2-of-8` runs in 5.5 s against 6.6–6.8 s at 196afef. The rest of its
time is spread over property-key allocation and `malloc`, not one hot spot.

*Link on use: `JSON`'s methods, `bind`, `Function.prototype[@@hasInstance]`.* D-433's extensions gain
three slots. `crisol_enable_json` installs `parse`/`stringify`/`rawJSON`/`isRawJSON` on the `JSON`
object, which is always built (empty, with its `@@toStringTag`) — so the parser, the serializer,
the reviver walk and `RAW_JSON` leave every program that does not use them. `crisol_enable_function_bind`
installs `bind`; calling, constructing and `instanceof` through a bound function stay linked, since only
`bind` makes one. `crisol_enable_has_instance` installs `Function.prototype[@@hasInstance]`; without it
`instanceof` finds no method on a function and runs `OrdinaryHasInstance` itself — the algorithm the
method runs — so only the property's existence differs, and without the call through `call_value`
`instanceof` is cheaper. **The rule, and why it is sound.** A built-in method is reached through
its name: a property read, a global read, or a string the program holds — the name `names_any`
already finds, with D-433. JSON's methods sit on `JSON`, so `JSON` or any of the four names links
them; `bind` links `bind`; `Symbol.hasInstance` (a read of `hasInstance`) links the last. The other
way to get a method without spelling it is to list the own keys of the object it sits on. These
methods are non-enumerable, so only `getOwnPropertyNames`, `getOwnPropertySymbols`,
`getOwnPropertyDescriptors` and `Reflect.ownKeys` list them, and naming any of those links all three
extensions (`LISTS_OWN_KEYS`). A program that can compile code at run time links everything, as
before. What stays out of reach, as with D-433's members, is a key put together at run time from
pieces (`JSON[["pa", "rse"].join("")]`), which nothing short of linking everything can follow. The
acceptance test `json_bind_and_has_instance_are_linked_on_use` pins each rule, and checks a program
that reaches `JSON` and `bind` by such pieces: it sees an empty `[object JSON]` and no `bind`, and
`instanceof` still answers.

*Size.* Release hello world (`print("Hello, world!")`), each built with its own toolchain from one
archive path: 196afef 2,819,704 bytes; ef9e4ec 2,843,272 (+23,568: `__text` +15.3 KB, one more
`__TEXT` page, and +7.2 KB of `__LINKEDIT` symbols); now **2,817,528** (−2,176 against 196afef),
with `__TEXT` back at 2,195,456 (`__text` 1,703,824 against 1,706,928). Per item, by symbol size:
- JSON on use: about −45 KB. The parser and its `Parser::*` (−9.1 KB), `internalize_json` (−8.2),
  the serializer (`JsonSerializer::*`, `json_stringify`: −14), `json_parse`/`rawJSON`/`isRawJSON`
  (−6.7), quoting (−2.7), records, `from_json`, the drop glue and `__const` key text (−5.6).
- `bind` on use: −2.9 KB to −3.6 KB (`function_bind`).
- `@@hasInstance` on use: −0.6 KB and its installer.
- `NativeFunction` names checked as ASCII identifiers, not through `char::is_alphabetic`/
  `is_alphanumeric`: −5.6 KB of Unicode tables. Every built-in's `[[InitialName]]` is ASCII, so a
  name the program made non-ASCII is left out, which is still valid `NativeFunction` text.
- The stack-map index sorted by a small heapsort of `(address, row)` (unique keys) instead of the
  monomorphised stable sort: −4.4 KB.
- Paid for: the counting allocator and `memory::configure`/`out_of_memory` (+2–3 KB), the shape memo
  (+0.8 KB), the iterative JSON pieces (now link-on-use).

*Speed and memory* (release, 196afef → now, five interleaved runs each, best/median):
`fib(30)` 0.83/0.84 s → 0.83/0.85 s, 3.2 → 3.3 MB; a 2,000,000-step object loop 2.44/4.07 s →
2.51/3.90 s, 356 → 16 MB; a 300,000-step string-building loop 70.9/95.1 s → 9.7/10.0 s, 2,436 →
300 MB; a 1,000,000-step generator loop 3.75/3.97 s → 3.25/3.58 s, 356 → 16 MB; hello world 3.0 MB
either way. The counting allocator does not show in `fib`. The speed-ups are the collector: a heap
that never collected kept every dead object, and walked them all.

*The compiler's own memory.* One `rustc` for `crisol-abi` (about 42,000 lines in `lib.rs`) peaks at
1.86 GB in the dev profile and 1.54 GB in release (`/usr/bin/time -l`). The host's memory was used up by
test programs, not by builds. Splitting `lib.rs` was not tried; with three build jobs it is not
what fills a 16 GB machine.

Measured (test262, local, this branch): `built-ins/JSON`, `built-ins/WeakMap`, `built-ins/Function`,
`staging/sm/JSON`, `Array/prototype/flat*`, `dst-offset-caching-*`, `extensions/recursion.js` and
`deep-weakmap`: 908 of 914 pass. The six failures are cross-realm `Construct`/`proto-from-ctor-realm`
cases and two `toString` cases that need run-time compilation, none of them in code this entry touched.
## D-438

**Eval and dynamic code: a run-time direct eval's `var`s join the caller's variable environment, `eval`
inside `with` is direct, a global lexical environment, eval globals through the global object, decorator
intrinsics captured at startup, `ShadowRealm.prototype.importValue` loads modules.**

Status: Accepted

*Eval `var`s in a function (EvalDeclarationInstantiation).* A sloppy function whose own body (not a
nested function's) calls `eval` with text that is not a literal gets an **eval-variables object** on
entry to its body: null-prototype, held in a hidden slot, and a *declarative* `with` scope (D-405) over
the body — every name the function does not bind itself asks it first, so the body, its closures and
later evals see what an eval declared, and `delete` removes it. The call site hands over `[make
environment, this, variables, own, blocked, names, with…]`: the caller's variable-environment names
(parameters, `var`s, functions, `arguments`) and the lexical names between the call and the function
(`blocked`). The run-time lowering (`lower_eval_direct`, `DirectEval`) checks the eval's `var`/function
names against `blocked` — a `SyntaxError` before anything runs (step 3) — makes an own name an
assignment through the environment's setter, and a new one a configurable property of the
eval-variables object, defined (`CreateMutableBinding`) before the code runs. Function 0 declares no
slot for those names (`Lowering::dynamic_vars`); hoisting skips them and stores functions through
`dynamic_store`, Annex B block functions likewise. Functions without such a call are unchanged.

*Eval inside `with`.* `eval(x)` in a `with` body resolves `eval` through the objects; when that finds
`%eval%` it is a direct eval whose code asks the `with` objects (handed over innermost first, pushed as
ordinary `with` scopes) after the caller's bindings; otherwise an ordinary call with the object that had
`eval` as `this`. A declarative scope (the environment object, the eval-variables object, the global
lexical environment) passes `undefined` as a call's `this` — the environment object no longer becomes
`this` of a caller function called from eval code.

*The global lexical environment.* `GlobalDeclarationInstantiation` has a run-time half now: an object
of accessors per realm, in an internal slot of the realm's global object (`runtime/abi/src/
global_lexical.rs`). A script that names `eval`, `Function` or `evalScript` registers its top-level
`let`/`const`/`class` there at start-up (`crisol_precompiled_dynamic` kind 6: each name checked — already
declared, or a non-configurable global property, is a `SyntaxError` — then the generated getter/setter
pair copied in, non-configurable), so indirect `eval`, `Function` and every run-time unit, which take the
object as a parameter and ask it declaratively after every other scope, see them (TDZ and `const`
included). A sloppy indirect eval's or a script's `var`/function of a lexical name is a `SyntaxError`
before anything runs. `$262.evalScript(src)` called on the realm's `%eval%` (kind 8) runs a **Script**
(`lower_script`): its lexical declarations join the environment, its `var`s are non-configurable
global bindings. A script that names `evalScript` asks the environment for its free names (kind 7), so
a later script's `let` is visible to it. `let undefined`/`NaN`/`Infinity` at a script's top level is the
start-up `SyntaxError` statically. A `Function("…")` whose literal text names one of the script's
top-level lexical names is left to the run-time compiler, which gives it the environment.
Programs that name none of `eval`/`Function`/`evalScript` are lowered exactly as before.

*Eval globals through the global object.* A sloppy eval's global `var`s and functions are still made by
D-431's `BindGlobal` (cell and accessor, deletable), but the eval code reaches them through the global
object, as its object environment record does, instead of through the cell: `verifyProperty(…, {
restore: true })`, which deletes the property and defines a data property in its place, no longer
detaches the eval's code from it.

*Decorator intrinsics.* A unit with a decorator reads `TypeError`, `Object.defineProperty`,
`Object.create`, `Reflect.apply` and `Symbol` into a hidden binding when it starts — before any of its
code — and every decorated class passes them to the decorator runtime's factory, so a program replacing
those globals no longer affects decorators (D-436's recorded shortcut). No runtime change.

*`ShadowRealm.prototype.importValue`.* The specifier is resolved against the program's source directory
(registered by the entry point of a program that names `ShadowRealm`,
`crisol_shadow_realm_module_base`), and the module graph is compiled by the run-time compiler
(`lower_module_namespace`: the D-411 driver answering `[evaluation, namespace]`) and evaluated **in the
shadow realm**; the export crosses back through `GetWrappedValue`. A module that cannot be found or
parsed, throws, awaits at top level, or lacks the export rejects with the caller's `TypeError`.

*Cost.* The environment object of a run-time direct eval is made by a function the runtime calls only
when the text needs compiling (literal-only text — a lexer loop over every code point — allocates one
closure). A declarative scope whose names are known when the code is compiled (the environment, the
global lexical environment) is asked only for those names: a branch per free name made a function of
ten thousand global reads (`regress-563221`) run out of memory. (The IR verifier's quadratic
dominators, the other half of that case, are D-439's.)

*Measured (test262, local, the eval/global-code/`Function`/ShadowRealm/decorators/`eval` directories,
1,603 files).* Before (ef9e4ec): 1,563 pass, 38 fail, 2 refused. After: 1,586 pass, 15 fail, 2 refused,
no case that passed before fails. Fixed: every `language/global-code/script-decl-*` case and
`decl-lex-restricted-global`, `script-decl-lex-collision`, `script-decl-lex-no-collision`, indirect
`lex-env-heritage` and `var-env-global-lex-non-strict`, the eight Annex B indirect
`…-existing-non-enumerable-global-init` cases, `importValue/import-value`. Also: `staging/sm/regress/
regress-554955-1`–`4` (a computed eval's `var b` inside a function joins it), `regress-563221` (ten
thousand statements of eval code: out of memory → 161 MB), `language/comments/S7.4_A5`/`A6` (65,536
evals of literal-only text: 0.44–0.59 s).

*Size.* Release hello world, both linked from the same archive path: 2,817,960 bytes at a2b99d7,
2,817,960 now. A first cut was 2,080 bytes larger: the frontend's new `Vec<(usize, String)>` made thin
LTO resolve the runtime's own growth of that vector type to the frontend's instance, which brought a
second `finish_grow` and a dozen merged symbol names into every program; the frontend's record is a
type of its own now.

*Remaining.* An eval of **literal** text in a function is still lowered inline (D-387), so its `var`s
are slots of the caller and `delete` of one is `false` (`var-env-func-init-local-new-delete`,
`var-env-var-init-local-new-delete`). An eval nested in run-time eval code from a function declares its
`var`s globally (the inner call is lowered as global code). A `Function` or eval-created function
compiled before a later `$262.evalScript` declares a `let` does not see it (the global lexical
environment's names are fixed when run-time code is compiled). `super` in direct eval, cross-realm
`Function` construction and the `AsyncFunction`/`AsyncGenerator` `toString` cases are unrelated and
unchanged. A module that awaits at top level cannot be imported into a shadow realm. Run-time code
units are compiled per call as before.

*Follow-up: a parenthesized target.* Every name that an eval-variables object or the global object
answers in run-time eval code reaches it through the `with`-reference path of plain `=`, and that
path skipped the span check that keeps `(x) = function () {}` from naming the function (it is not
an identifier reference for NamedEvaluation): `staging/sm/Function/function-name-assignment` failed
on `(inParen) = …`. The check is made there now, and in a logical assignment, where it was missing
all along (`(a) ??= function () {}`, `staging/sm/expressions/short-circuit-compound-assignment-anon-fns`).
Both pass now; the eval/global-code/`Function`/assignment slices (2,483 files) have no new failure, and
the release hello world is unchanged, 2,801,016 → 2,801,016 bytes (same archive path, against cd3873d).

## D-440

**RegExp: a patched `regress`, so patterns mean what the specification says over WTF-16.**

Status: Accepted

The RegExp failures D-437 left (`ignoreCase` across Latin-1, back-references and classes over lone surrogates in
Unicode mode, `unicode-raw`/`unicode-lead-trail`, `split-trace`) were the engine's, not the runtime's. Option (a) of
the plan — fix `regress` rather than write a matcher — held: every fix is local to the parser, the case tables or one
input adapter, and the matcher itself is unchanged.

*Vendored.* `regress` 0.12.0 is copied into `vendor/regress` (MIT/Apache-2.0, licences kept) and the workspace
dependency points at it. It is excluded from the workspace and carries its own empty `[workspace]`, so the gates
(`fmt`/`clippy`/`doc`/`test --workspace`) cover crisol's crates only and cargo never mistakes it for a member of an
enclosing workspace; its own `rustfmt.toml` keeps upstream's formatting. Each change is marked `crisol:` in the
source, so a later upstream bump can be re-applied by grepping for it:

- **A non-Unicode pattern is code units** (`Regex::with_flags`): a supplementary character is two units, so
  `/🐸?/` makes the trail optional and `[🐸]` is a class of two surrogates. `\uLEAD\uTRAIL` pairs and
  `\u{…}` is an escape only under `[+UnicodeMode]` (Unicode mode, or a group name); outside it `\u{2}` is `u{2}`
  (Annex B). A lead whose `\u` trail fails to parse no longer swallows the second `\u` (the old "Invalid quantifier"
  on `\uD83D\u{DC38}`). A group name reads a raw lead+trail as its pair.
- **`Canonicalize` outside Unicode mode** is the simple uppercase *with* the rule that a character at or above
  U+0080 never maps into ASCII: `ſ`/`ı`/`K`-sign stay themselves (`/ſ/i` no longer matches `s`). Literals use
  it through `unfold_uppercase_char`, back-references through `fold`, and **classes** through the new
  `add_icase_code_points_legacy` — a class used the Unicode simple-folding closure in every mode, which paired `ſ`
  with `s` and `K` with `k` in `/[…]/i`. The closure walks `TO_UPPERCASE` twice, skipping ranges that touch neither
  the set nor its image.
- **`\w`/`\W` under Unicode `i`** include what folds into them (`ſ`, `K`) inside a class too — `[^\W]/iu` matches
  `ſ` — as they already did standalone; the same in a `v`-mode class.
- **A Unicode-mode back-reference over UTF-16** compares units as before but fails when the compared range ends on a
  lead whose trail follows (or starts on a trail whose lead precedes): the input is code points, so half a pair is
  never a match (`unicode-back-reference`).

*The runtime side.* `JsRegExp::new` passes `unicode` for `v` too (it is a Unicode mode: code points, simple case
folding). `engine_pattern` (still linked on use through `PATTERN_REWRITE`) shrinks to a decoder: pattern text with
D-437's lone-surrogate escape becomes code points (Unicode mode) or code units, handed to `Regex::from_unicode`;
everything D-437 rewrote in the text — `\u{` outside Unicode mode, an empty group between a lead escape and a braced
one, dropping a backslash before an escaped unit — is now the parser's job, so a raw lone surrogate after an escaped
lead (`[\uD83D` + raw `\uDC38` + `]`, Unicode mode) is two lone surrogates, not a pair. The `astral` flag (D-395's
"non-Unicode pattern naming a supplementary character keeps code-point matching") is gone: such a pattern is units
now, so every non-Unicode pattern matches a subject with a supplementary character over `find_from_ucs2`.
`@@split` reads its subject with `argument_contents` and cuts it as WTF-16 (`new_string_units` over the unit
slices, `advance_unit_index`), so a lone surrogate survives into the pieces and the species `exec` sees the
faithful string; the global `@@match` empty-match advance reads units too. `subject_text`,
`byte_offset_of_code_unit` and `advance_string_index` — the lossy paths — are deleted.

*Results* (local test262, this tree with D-439's auto-collection): `built-ins/RegExp` 1879/1879 (property-escapes
613/613), `String.prototype.{match,matchAll,replace,replaceAll,search,split}` 51/25/55/45/43/120 all passing,
`annexB/built-ins/RegExp` 62/62 (was 59/61), `language/literals/regexp` 240/240 (was 231/235), `staging/sm/RegExp`
91/91 (was 79/90 at 5cdc00c; `ignoreCase-non-latin1-to-latin1`, `unicode-back-reference`, `unicode-class-*`,
`unicode-ignoreCase-escape`, `unicode-raw`, `unicode-lead-trail`, `constructor-regexp`, `constructor-ordering-2`,
`split-trace` now pass).

*Cost.* Release, macOS arm64, both runtimes linked from the same archive path by the same CLI: hello world
2,818,072 bytes at b103561, 2,799,768 now (`__TEXT` 2,195,456 → 2,179,072; the deleted lossy helpers more than pay
for the decoder). Matching (measured on ef9e4ec + D-439's memory commits), alternating before/after binaries: a literal search over 120 KB ×1000 420 → 420 ms; `/\w+/g` 20,003 matches 7.45 →
7.55 s; backtracking (`/^(a|aa)+$/` on 22 `a`s + an e-mail scan) 6.89 → 6.91 s; `replace` with groups 7.92 → 7.92 s;
`/…/i` search 21 → 21 ms — within noise. Compiling 2,000 distinct `/[a-zà-ÿ]+N/i` patterns: median ~17.5 → ~20 ms
(the class closure; matching is unaffected). Not addressed: `/\w+/g` over 120 KB taking seconds is the global
`@@match` loop's per-`exec` cost, before and after alike.

## D-441

**`Intl` adds the CLDR/ICU data ICU4X 2.4's compiled data leaves out, as small generated tables, and lays out
dates by LDML skeleton matching.**

Status: Accepted

D-434 left three `intl402` gaps that needed data ICU4X's compiled data does not carry. Each is now generated
from the sources ICU4X 2.4's own data comes from (CLDR 49.0.0 JSON, ICU 79.1rc's `icu4x-icuexportdata`) by
`tools/intl-datagen` — a standalone crate outside the workspace, run by hand, whose output is checked in under
`runtime/abi/src/intl/data/` (then `cargo fmt`). Each table is read only by the ICU4X backend (`intl/icu_*.rs`)
of the constructor that needs it, so like the rest of `Intl` it is linked only into a program that can reach
`Intl` (D-426); within `Intl` the hook table names every native, so an `Intl` program carries all three.

- **Plural rules** (`data/plurals.rs`). For every CLDR locale, the generator compares CLDR's rules with what
  ICU4X's baked provider answers *after its own fallback* (it leaves out a locale whose rules equal its
  parent's), and keeps only the ones that differ: 71 cardinal (`gv`, `kw`, `haw`, `se`, `yi`, …)
  and 4 ordinal, each rule as the bytes of ICU4X's runtime `VarZeroVec<RelationULE>`. `plural_rules` serves a
  matching language through a one-locale `DataProvider` (`try_new_*_unstable`); everything else is unchanged.
- **German `search` collation** (`data/collation.rs`). `usage: "search"` now asks for the locale's `co=search`
  collation (the `collation` option itself still may not name it); a locale without one sorts as before. ICU4X's
  compiled data has no `search` tailorings, so `de`'s (`&AE<<ä<<<Ä &OE<<ö<<<Ö &UE<<ü<<<Ü` over root's
  `search` rules) is converted from ICU's export exactly as ICU4X's datagen would (the trie rebuilt as a small
  trie without Hangul syllables, the tailored bit set) and kept as little-endian byte strings; `GermanSearch`
  serves it for `CollationTailoringV1`/`CollationMetadataV1` and delegates every other marker to the baked data.
- **Date layouts** (`data/date_patterns.rs`). For `de`, `es`, `fr`, `it`, `ja`, `ko`, `pt`, `ru`, `zh`,
  `zh-Hant` (Gregorian) and `zh`/`chinese`, `ko`/`dangi`: CLDR's `availableFormats` limited to date fields,
  `dateFormats` and the date-time glue (plain and `atTime`). `icu::cldr_date_pattern` does UTS #35's skeleton
  matching as ICU's `DateTimePatternGenerator` does for date fields — a skeleton must have exactly the
  requested fields; the smallest distance wins (`0x100` for text against number, else the width difference);
  the pattern's fields then take the requested width unless the skeleton already had it or the pattern writes
  the field as text where the skeleton has a number (or the reverse), keeping the pattern's letter (`L`, `c`,
  `r`, `U`). ICU4X writes the pattern (`FixedCalendarDateTimeNames`, Gregorian added beside D-434's calendars).
  `dateStyle` uses `dateFormats`; a date joined to a time uses the glue (`atTime` for `dateStyle`, else by
  month width). So `{weekday: "short", day: "numeric", month: "long"}` in German is `Sa., 24. Dezember`, and
  `{year: "numeric"}` in `zh-u-ca-chinese` is `2019己亥年` (`relatedYear`, `yearName`, `literal`). English and
  every other locale keep D-426's layout; a request no skeleton has falls back to it too.

*Zones.* `temporal_rs` compares zones by primary identifier from a normalizer whose links follow a newer tzdb
than the TZif rules it resolves an identifier to: `EST5EDT` (`CST6CDT`, `MST7MDT`, `PST8PDT`) equals
`America/New_York` but kept federal-only rules, so two equal zones disagreed on 1966 offsets. A stored zone
(`encode_time_zone`) and `Intl.DateTimeFormat`'s zone now keep their identifier but take the primary
identifier's rules (`with_primary_rules`); a zone that is its own primary is unchanged.

*Islamic.* test262 (2e72a642e5, 2026-12-08) now also asks that an ISO string annotated `[u-ca=islamic]` be a
`RangeError` in `PlainDate`/`PlainDateTime`/`PlainMonthDay`/`ZonedDateTime.from`; the bare-`islamic` check that
guarded calendar identifiers runs on those strings too (and on `PlainYearMonth`'s).

*Runner.* The test262 metadata parser read only flow sequences (`flags: [onlyStrict]`); 377 cases (360 of
them in `staging/sm`) write YAML block lists (`flags:` then `  - onlyStrict`), so they ran sloppy and without
their includes. Block lists are read now: of those 377, 12 more pass (both `toLocaleString` staging cases
among them) and none that passed fails.

*What it costs.* Release, macOS arm64, every program linked from the same archive path, against b103561:
the hello world is unchanged, 2,817,592 → 2,817,592 bytes. A program using `Intl` grows by 139,296 bytes
(12,726,568 → 12,865,864, +1.1%) whichever constructor it names — `Intl.NumberFormat`, `PluralRules("gv")`
and `DateTimeFormat("de")` alike, since the hook table links every native: the three tables, the skeleton
matcher and the Gregorian ICU4X pattern formatter with its German/… name data. (`Collator("de", {usage:
"search"})` measures 12,867,400 against 12,744,600 — its baseline program already linked more.) The
generated sources are 12 KB (plurals), 15 KB (collation) and 21 KB (date patterns).

*Verified.* `intl402` (all of it, in parts), every `toLocaleString` case and `built-ins/Temporal`'s
`ZonedDateTime`/`Now`/`toZonedDateTimeISO` against CI's ef9e4ec run: 4,459 pass, none that passed fails; the
eight `intl402`/`toLocaleString` cases CI failed on at ef9e4ec pass, as do the newer test262's three EST5EDT
cases and five `from/islamic.js` cases. The commit recorded as "WIP … (unverified, session ended)" holds the
primary-zone rules and the runner's block-list parsing, both verified here.

*Not done.* `formatRange` collapses with D-434's English rules for the CLDR-laid-out locales too (`24 – 26.
Dezember`, where ICU's interval formats give `24.–26. Dezember`); time fields keep D-426's layout; `zh`
Chinese-calendar day numbers are Arabic (CLDR's `d=hanidays` override is not applied).

## D-442

**Temporal's ISO 8601 strings follow the specification's grammar: a patched `ixdtf`.**

Status: Accepted

test262 1a046d094f (2026-12-09, "Temporal: Expand coverage of string parsing") added invalid strings
that 21 cases now try; CI (which clones test262 `main`) failed them. Every one was `ixdtf` 0.6.7 — the
parser `temporal_rs` uses — being looser than the grammar, not crisol's binding:

- **IANA names.** `TimeZoneIANAName` is components joined by `/`, each a `TZLeadingChar` (letter, `.`,
  `_`) then `TZChar`s. `ixdtf` checked the first character of the name but only a `TZChar` after each
  `/`, so `[Bad/IANA/00]` was a time zone annotation and `2025-01-01[Bad/IANA/00]` a valid date (the
  annotation is otherwise ignored for plain types, so nothing else rejected it). `[?]`, the other new case, was
  already rejected (`?` is neither a `TZLeadingChar` nor a sign).
- **The time ambiguity rule.** "It is a Syntax Error if `ParseText(Time DateTimeUTCOffset[~Z],
  DateSpecMonthDay)` (or `DateSpecYearMonth`) is a Parse Node" matches the *whole* text of the time
  and its offset. `ixdtf` asked whether a month-day or year-month parsed a *prefix*, so `120000`
  (12:00:00; `1200` is a month-day prefix) and `2020-0101` (20:20 at `-01:01`; `2020-01` is a
  year-month prefix) threw "Time is ambiguous with MonthDay/YearMonth". The parse must now end where
  the time ended. (`1208-10` is now ambiguous with *YearMonth* — the whole text is one — where it was
  reported as MonthDay; both are the same `RangeError`.)
- **`DateDay`** is `01`–`31`; `ixdtf` read any two digits, so `1200` was the month-day 12-00 and, as a
  time, ambiguous. `parse_date_day` rejects 0 and anything over 31 (a date's day was range-checked
  later anyway, so only the ambiguity check and `PlainMonthDay` see a difference — and both already
  ended in a `RangeError` for a day of 0).
- **Duration parts** appear at most once, in order: `P1M2M` was accepted (the order check compared
  `>` where it needs `>=`), the second value replacing the first. Same for the time parts.

*Vendored, not worked around.* A pre-check in the runtime would be a second grammar beside the
first; the fix belongs to the parser, and each is a line or two. `ixdtf` 0.6.7 is copied into
`vendor/ixdtf` (Unicode-3.0, `LICENSE` and `README.md` kept) and the workspace names it in
`[patch.crates-io]` — `temporal_rs` depends on it, not crisol. Like `vendor/regress` (D-440) it is
outside the workspace (`exclude = ["vendor"]`, its own empty `[workspace]`), so the gates cover
crisol's crates only; each change is marked `crisol:` for a later upstream bump. Its own unit tests
(45 + 23 doc tests) pass with the new strings added (`cargo test` inside `vendor/ixdtf`).
Only `temporal_rs` uses `ixdtf`, and `temporal_rs` is linked only into a program that can reach
`Temporal` (D-425): nothing else changes, and `temporal_is_linked_only_when_named` still holds. The
acceptance test `temporal_strings_follow_the_iso_grammar` pins each rule.

*Size.* Release, macOS arm64, both linked from one archive path (`$TMPDIR/target-rel/release`) under
the release lock, against 4f954bd: hello world 2,800,600 → 2,800,584 bytes (−16); a program using
`PlainDate`/`PlainTime`/`Duration`/`ZonedDateTime.from` strings 3,821,160 → 3,821,160 (the checks are
a compare or two each).

*Measured (test262 at 1a046d094f, local, debug runtime).* `built-ins/Temporal` and `intl402/Temporal`,
6,692 cases: after, 6,691 pass; the one failure, `PlainMonthDay/from/iso-year-used-only-for-overflow`,
failed before too (an ISO year of 10¹⁵ checked for leap-ness — unrelated). Before (4f954bd), the run
covered 3,186 of the 6,692 before it was interrupted, and failed 16 of them: that case and 15 of the
21 above. All 21 pass after, each also run on its own. No case fails after that passed before: the
only failure after is the one that failed before.

## D-443

**Three test262 cases that flipped between PASS and CRASH were slow, not flaky: a quadratic stack map
and a slow named-property path. Both are fixed; the 10-second limit stays.**

Status: Accepted

`built-ins/decodeURI/S15.1.3.1_A2.5_T1.js`, `decodeURIComponent/S15.1.3.2_A2.5_T1.js` and
`language/identifiers/start-unicode-10.0.0.js` sat at CI's 10-second case limit (a timeout reports
as CRASH). Profiled locally with CI's profile (`dev`: opt-level 1, `cargo build -p crisol-abi` then
the runner), compile and run timed apart:

- **`start-unicode-*`: a stack map quadratic in the number of top-level `var`s (the compiler).** The
  file is 7,800 `var <identifier>;` lines. `GlobalDeclarationInstantiation` (D-406) hoisted every
  `var`, making its cell, and only afterwards bound each cell to the global object. Each cell stayed
  live in its slot — a stack-map root, since every slot is declared to need one — across every
  allocation and binding in between: N cells × 2N safepoints. `start-unicode-10.0.0.js` (and its
  `-escaped` twin) compiled to a **2,235,889,904-byte object file**; the local link did not finish in
  100 minutes. Now a top-level `var` that no function mentions (over-approximate: any identifier
  reference inside any function, arrow or class anywhere; a mention of `eval` keeps every cell eager;
  Annex B names stay eager) gets its cell in the binding loop, right before its `BindGlobal`. Making a
  cell is unobservable, only a closure made by the hoist could capture one before the loop, and the
  binding order — functions, then `var`s, in source order — is unchanged. The IR corpus is unchanged
  (it lowers without `script_globals`).
- **…and a shape walk per new global (the runtime).** Binding 7,800 globals asked `Shapes::lookup` for
  a key the global object did not have yet, on a shape just made: the D-439 memo cannot help, and the
  walk visits every property — quadratic again. A shape with 32 or more properties now answers from
  a **chain table** (`ChainIndex`): slots are handed out in order along a chain, so one map serves
  every shape on it (a shape's properties are exactly the entries whose slot is below its count). A
  child of the table's tip extends it; a branch builds its own. Memory is one entry per property per
  branch. It maps each key to the shape that added it (whose `added` holds the slot) — the same
  `HashMap<PropertyKey, ShapeId>` as `transitions`, so no second hash-table instantiation is linked.
- **`decodeURI`'s loop: ~1M iterations through the generic paths (the runtime).** Its top-level
  `var`s are cells (D-406), and the harness's `n`/`hex` are too (the escape analysis matches by name):
  every read and write was a named load/store of `value`, which copied the key into a `String`,
  allocated an `Arc<str>` for a `PropertyKey`, ruled out lengths, indices and typed arrays, and walked
  the shape. Now:
  - `key_text` borrows the key instead of copying it into a `String`.
  - **Named load/store fast paths** (`own_data`): a cache in the runtime, by the key's address and
    the receiver's shape, of where the key is in that shape (or that it is not). A hit on an own data
    property reads or writes the slot (a write only if writable); a key the receiver lacks, on an
    extensible receiver whose whole prototype chain lacks it too (no proxy, no exotic shape), is added
    with the same `Shapes::add` + `transition` the general path ends in. Deletion, attributes and the
    proxy marker are read from the object on every hit; `length`, digit-leading keys and typed-array
    numeric keys never take the fast path.
  - `str[number]` on a primitive string reads the code unit (it was spelled as text, keyed and parsed
    back); two well-formed strings concatenate in one buffer without rooting; `decodeURI` and
    `decodeURIComponent` decode the string as stored (UTF-8, or WTF-8 with a lone surrogate, which
    passes through) straight into the result's bytes, replacing the UTF-16 round trip — one decoder,
    the same rules.
  - The tiny `Value`, `GcRef`, `PropertyKey` and `ShapeId` accessors are `#[inline]`: at opt-level 1
    `Value::kind` alone was the top self-time entry, called across a crate boundary. (They shrink the
    release runtime too — gated to debug builds, the hello world grew 17 KB.)

  A per-thread interning table in `PropertyKey::new` was tried and dropped: once the fast paths skip
  making a key on a hit it bought little, and its thread-local cost 17 KB of release hello world.

*Measured* (macOS arm64, debug runtime as CI builds it; the machine was shared, so CPU time —
repeated runs back to back — is the steadier figure; wall times are from the runner):

| case | before | after |
|---|---|---|
| `decodeURI/S15.1.3.1_A2.5_T1.js` | 12.2–13.1 s CPU (20.1 s wall under load) | 3.4–4.0 s CPU (3.6 s wall) |
| `decodeURIComponent/S15.1.3.2_A2.5_T1.js` | 12.6–13.0 s CPU (20.2 s wall) | 3.6–4.1 s CPU (3.6 s wall) |
| `identifiers/start-unicode-10.0.0.js` | 2.2 GB object, link > 100 min | build 0.9 s, run 1.0–1.2 s |
| `identifiers/start-unicode-10.0.0-escaped.js` | same | build 0.9 s, run 1.0–1.4 s |

The rest of the family, after: the other `S15.1.3.*_A2.*` cases (`decodeURI*`, `encodeURI*`) run
0.7–1.3 s (the `A2.4`s were 1.9–2.0 s, the encode `A2.3`s 2.6–2.8 s); every `start-unicode-*` builds
in ≤ 2.6 s and runs in ≤ 1.7 s; every `part-unicode-*` builds and runs in ~0.3–1.2 s, as before. A
trivial case's run is ~0.8 s of process start on this machine. All 143 of the family pass. The
decode cases are 3.3× faster; CI ran them at about 10 s, so they should land near 3 s there — under
the limit with room, though not by as much as hoped (see *Not done*).

*Verified.* test262 slices `built-ins/decodeURI`, `decodeURIComponent`, `encodeURI*` and
`language/identifiers` on the final tree: 441 of 441 pass. On the tree before the last two size
changes, also `language/global-code`, `language/statements/variable`, `Object/freeze`,
`Object/preventExtensions`, `Proxy/get`, `Proxy/set`: 950 pass, 2 fail, 2 refused —
`global-code/return.js` (top-level `return` accepted), `global-code/export.js`/`import.js` (refused),
and staging's `preventExtensions-variable-length-typed-arrays.js` (`preventExtensions` of a resizable
view), none touching this change. Acceptance tests `top_level_vars_bind_without_a_quadratic_stack_map`
(3,000 `var`s build to a small program), `named_access_fast_paths_keep_every_rule` and
`string_fast_paths_keep_their_edge_cases` among 118 run (globals, proxies, closures, cells, getters
and setters, freezing, strings), and a shape test of a long chain with a branch.

*Size.* Release hello world (`print("Hello, world!")`), macOS arm64, both linked from one archive path
(`$TMPDIR/target-rel/release`) under the release lock, against bfe2f62: 2,800,312 → 2,784,824 bytes
(−15,488). With the interning table it was +1,472; the `#[inline]` hints and the chain table's reuse
of the `transitions` map type are what keep the rest from growing it.

*Not done.* The escape analysis is still by name (shadowing boxes both), so a function's locals that
share a name with any captured, assigned name elsewhere are cells — `decimalToPercentHexString`'s `n`
and `hex` allocate two cells per call. Scope-aware escape analysis would remove most of what is left.

## D-444

**RegExp: a global match costs the length of its subject once, not per match — the subject is
matched where it is, and a pristine RegExp's `@@match`/`@@replace` loop runs privately.**

Status: Accepted

D-440 measured `/\w+/g` over 120 KB (20,003 matches) at ~7.5 s and `replace` with groups at ~7.9 s, and
recorded it as the global loop's per-`exec` cost. Profiled (`sample`, release), the loop was quadratic:

- `JsRegExp::exec` converted between code units and bytes by walking the text — `code_unit_len`,
  `byte_of_code_unit` and `code_unit_of_byte` on every call — about half the time;
- `wants_units` scanned every byte of the subject on every call;
- every `exec` copied the subject out of the heap (`argument_contents`), `match_result` made a second
  copy for `input`, and the legacy statics (D-433) cloned a third;
- `@@match`, `@@replace` and `@@split` re-rooted everything collected so far on every step
  (`with_rooted(&collected, …)`), quadratic in the number of matches;
- an empty match in `@@match` converted the whole subject to UTF-16 again.

*The subject.* `RegExpBuiltinExec` reads its subject as a `MatchSubject`: the contents, and the code
units unless every byte is ASCII. `PATTERNS` (the compiled-pattern cache, a thread-local every program
already has) keeps the last one, keyed by the string's cell — a string never changes once made and a
freed cell's handle comes back with a new generation — and the address and length of its bytes. ASCII is
matched by bytes with `JsRegExp::exec_ascii`, where a byte offset is a code-unit index, so `lastIndex`
needs no conversion either way; anything else is matched by code units (`exec_units`, D-395), the same
for every offset. A well-formed subject in a Unicode mode with `lastIndex` between the halves of a pair
starts after the pair, as the byte search it replaces did. `input` is `S` itself, the string `exec` was
given; the legacy statics share the subject (`Rc<MatchSubject>`). `exec` and `wants_units` (the
converting paths) stay in `crisol-builtins` for its other callers and tests.

*Rooting.* `with_growing_roots` hands a loop a `keep` that roots a value once in a scope opened for the
loop; inner scopes close before the next `keep`, so their truncations never reach it. `@@match`,
`@@replace` and `@@split` collect through it.

*The private loop.* Linear, the loop still built an `exec` result per match and read it back through
generic property paths — about 4 µs a match. A global `@@match` or `@@replace` whose receiver
`match_privately` accepts runs the matcher directly (`find_all_privately`): a RegExp of this realm
(`[[OriginalSource]]`, original flags with `g`), whose prototype is `%RegExp.prototype%`, with no own
`exec`, whose prototype's own `exec` is the built-in (a data property — an accessor's slot holds its
pair, never the function) and whose own `lastIndex` is a writable data property holding a number.
Under those guards every step the specification takes between two matches — `Get(rx, "exec")`,
`Get`/`Set` of `lastIndex`, the result object, `Get(result, "0")` — reads or writes a data property and
runs no program code, so only its end is observable: the matched strings, `lastIndex` left at `0` (the
failing `exec`'s write), and the legacy statics at the last match. `@@replace` then applies each match
exactly as the specification's second loop does (`Replacer::piece`, shared by both paths), the replacer
called after every match is found, `groups` made only when the pattern names a group. The `flags` read,
the first `Set(lastIndex, 0)`, `@@species` and everything else before the loop are unchanged. A
subclass, an overridden `exec`, another realm's RegExp, a non-writable `lastIndex` take the
specification's path, as do `@@split`, `matchAll` and `@@search` (linear now, not private).

*Measured* (release, macOS arm64, before = bfe2f62, after = this; each program run alternately with the
other, three rounds at 120 KB and one at 1.2 MB, a host under load from other builds; `>120 s` is the
harness's limit; ms inside the program):

| | before | after |
|---|---|---|
| `s.match(/\w+/g)`, 120 KB ASCII (20,003 matches) | 19.1–20.9 s | 9–12 ms |
| same, 120 KB with `é` (24,004 matches) | 25.9–33.3 s | 11–22 ms |
| same, 1.2 MB | >120 s | 89 ms |
| `matchAll(/(\w)(\w*)/g)`, 120 KB ASCII / `é` | 10.2–13.9 / 13.5–18.5 s | 144–337 / 190–475 ms |
| same, 1.2 MB | >120 s | 1.0 s |
| `replace(/\w+/g, fn)`, 120 KB ASCII / `é` | 40.9–58.3 / 59.3–69.0 s | 36–41 / 37–39 ms |
| same, 1.2 MB | >120 s | 372 ms |
| `replace(/(\w+)/g, '<$1>')`, 120 KB ASCII / `é` | 48.9–53.5 / 69.6–72.4 s (once >120 s) | 17–71 / 15–21 ms |
| same, 1.2 MB | >120 s | 134 ms |
| `split(/\s+/)`, 120 KB ASCII / `é` | 90.3–115.2 s (once >120 s) / 97.4–111.4 s | 539–773 / 524–697 ms |
| same, 1.2 MB | >120 s | 3.9 s |

Every output (match counts, lengths) is the same before and after. `matchAll` (an iterator object per
step) and `split` (a sticky `exec` at every position) are linear but still take the specification's
steps per position; a private path for them is the obvious next step.

*Size.* Release, both linked from one archive path under the release lock, against bfe2f62: hello world
2,800,392 → 2,800,216 bytes; a program using `exec`/`replace`/`split` 2,818,616 → 2,801,912. Every
program carries the RegExp natives (the prototype is always built), so the new code is weighed there:
`__text` shrinks (the converting paths are gone) and the cache lives in `PATTERNS` rather than a
thread-local of its own, whose symbols alone made a first cut 800 bytes larger. `regress` stays linked
on use (`PATTERN_REWRITE`).

*Verified* (local test262, debug runtime, per-case limit raised to 60 s for a loaded host):
`built-ins/RegExp` 1945/1945, `String.prototype.{match,matchAll,replace,replaceAll,search,split}`
345/345, `annexB/built-ins/RegExp` + `staging/sm/RegExp` 153/153 — no failure, so none new against
bfe2f62. A run at the default 10 s limit under a load average of 60–160 reported seven crashes (six
`CharacterClassEscapes/*-cases` and `property-escapes/generated/Alphabetic`): each passes on its own,
before and after alike — debug 7.8–9.1 s before, 7.7–9.1 s after; release 7.0–10.0 s before, 6.4–7.5 s
after; peak resident 84–275 MB against the 1,536 MB cap — so they were the 10 s limit, not memory and not
this change; their time is `buildString` concatenating 1.1 M code points, not matching. A first cut
matched a non-ASCII well-formed subject by units without the mid-pair rule above, and
`matchAll/regexp-prototype-matchAll-v-u-flag` found an empty match between the halves of a pair
(`matchAll`'s own empty-match step is `+1`, not `AdvanceStringIndex` — unchanged here); with the rule it
passes. `cargo test -p crisol --test build regexp` 36/36 (the new `regexp_global_loops_reuse_the_subject`
covers ASCII and BMP subjects, alternating subjects, empty `u` steps, a long subject, the private loop's
effects and its guards), `crisol-builtins --test regexp` 28/28 (`exec_ascii` against `exec`), `cargo fmt
--all --check`, `cargo clippy --workspace --all-targets --all-features -D warnings`.

## D-445

**Classes and `super`: an escaped `static`/`get`/`set` is a field name (a patched `oxc_parser`); a
direct `eval` may name `super.x` only with a home object; a generator's `new.target` is `undefined`
everywhere inside it; `super.x` is a destructuring target; a bound function's prototype is its
target's.**

Status: Accepted

The last 42 class/`super` cases in the whole-corpus CI run, five root causes:

- **Escaped modifiers (32 cases, `class/elements/escaped-{get,set,static}-field-asi-*`): oxc.**
  `oxc_parser` 0.150 took an escaped keyword token as a modifier, so `static⏎ a = 1` was
  `static a = 1` with an "escaped keyword" error, and `get⏎ m() {}` a getter. A keyword spelled
  with an escape is only ever an identifier (§12.7.1), so each is a field named `static`/`get`/`set`
  ended by ASI. Upstream fixed it in oxc 3dbf1409ab (#28748, 2026-11-03): `try_parse_modifier` and
  `parse_contextual_modifier` leave an escaped token alone. That is two conditions, so it is
  backported, not worked around: `oxc_parser` 0.150.0 (as published, from 5a6e37e5cf, MIT `LICENSE`
  kept) is copied into `vendor/oxc_parser` and named in `[patch.crates-io]`, outside the workspace
  like `vendor/regress` and `vendor/ixdtf` (D-440, D-442), each change marked `crisol:`. The
  copy goes when the workspace moves to an oxc release with the fix (oxc 0.16x; the rest of that
  move is AST churn and not this decision's).
- **`super.x` in a direct `eval` (5 `eval-code/direct/super-prop*`, `staging/sm/class/
  superPropEvalInsideNested`).** PerformEval's `inMethod`: the eval text may contain a
  `SuperProperty` only when the caller's `this` environment has a home object. The inline eval was
  checked with `super.x` always allowed, so `eval('super.x')` at the top level, in a plain function
  or in a function nested in a method compiled and threw a `TypeError` at run time — and
  `super[evaluated = true]` evaluated its key first. `EvalPermits` (D-423) now carries
  `super_property`, and `Unit::DirectEval` with it: set for a method, accessor or class
  constructor (a `method_pending` flag set where one is lowered — `lower_method`, the explicit
  constructor, an object literal's method function expression — and taken by the function lowered
  next), a field initialiser and a static block; an arrow keeps its function's, any other function
  starts without. A run-time direct eval (D-437) was already checked as global code.
- **A generator's `new.target` (`staging/sm/class/newTargetGenerators`).** A generator or async body
  was left out of `binds_new_target` (it is never constructed, so `new.target` is a constant
  `undefined` there). That also meant `eval('new.target')` in it was a `SyntaxError` — the eval saw
  no function — and an arrow inside a generator nested in a function walked out to that function's
  `new.target`. The body now pushes `NO_NEW_TARGET`: it has a `new.target`, and every reader —
  directly, in an arrow, in an inline eval — answers `undefined`.
- **`super.x` as a destructuring target (`staging/sm/class/superPropDestructuring`,
  `staging/sm/destructuring/order-super`, both refused "super").** `target_reference` evaluated a
  member target's object, and `super` is no expression. It now answers a `TargetRef`: a member's
  object and key, or a `super` reference (`this`, key, then the home object's prototype — D-430's
  order), made before the element's value is read as §13.15.5.5 orders it; `put_reference` stores
  through `super_put`. Array elements, renamed properties, defaults and both rests.
- **`bind` (`staging/sm/class/boundFunctionSubclassing`).** `BoundFunctionCreate` gives the bound
  function its target's `[[GetPrototypeOf]]()`; crisol gave it `%Function.prototype%`, so a bound
  `Function` subclass instance was not an instance of the subclass. `function_bind` asks first (a
  proxy's trap runs before `length` and `name` are read) and sets it.

*Size.* Release hello world, macOS arm64, both linked from one archive path
(`$TMPDIR/target-rel/release`) under the release lock: 140fc9b 2,784,776 → 2,784,776 bytes. The
parser runs at build time only, and `bind` is linked on use (D-439).

*Verified* (local test262 with the debug runtime; cases missing from or older in the local checkout
fetched from upstream), compared per path with CI's whole-corpus run on 140fc9b: `language/eval-code`
344/347; `language/expressions/super`, `staging/sm/class` and `staging/sm/destructuring` 195/195;
`language/statements/class/subclass` 111/111; `language/expressions/class/elements` 1477/1477; the
first 505 cases of `language/expressions/class` 505/505; all 32 `escaped-*-field-asi-*` cases (both
`class/elements` directories) 32/32. All 42 target cases pass, and nothing that passes in CI fails
here. The three failures left (`arrow-fn-body-cntns-arguments-var-bind-…-incl-def-param-arrow-arguments`,
`var-env-{func,var}-init-local-new-delete`) failed on 140fc9b too and are unrelated: an eval's `var
arguments` in an arrow's parameter scope, and deleting an eval-created binding. Not run locally: the
rest of `language/{expressions,statements}/class`, which the whole-corpus CI run covers. New acceptance
test `super_targets_eval_permits_and_escaped_modifiers` (destructuring through `super`, `super.x` in
an eval from each kind of caller, a generator's `new.target`, bound prototypes, escaped field names);
`cargo test -p crisol-frontend` (the IR corpus is unchanged); `cargo fmt --all --check`; `cargo clippy
--workspace --all-targets --all-features -D warnings`.

## D-446

**References and evaluation order: a literal eval's new `var` is a binding made when it runs, a reference
is resolved before its right side, a label set labels the loop, a `return` outside a function is a
Script's error, mapped `arguments` survives closures that do not name a parameter, and an object rest never
asks about the keys it leaves out.**

Status: Accepted

The whole-corpus CI run at 140fc9b left 46 failures (44 FAIL, 2 REFUSED) around references and the
order things are evaluated in. Grouped by root cause:

*A literal direct eval's `var` in a function (13: `S11.13.1_A6_T1`/`T2`, the eleven
`S11.13.2_A6.*_T1`; and `call/tco-non-eval-function-dynamic`).* `(function () { x *= (eval("var x =
2"), 4); return x; })()` with an outer `x`: the eval runs in the middle of the assignment, and its `var
x` is a **new** binding of the inner function, made when the eval runs — the reference `x *=` resolved
before it, so the outer `x` is read and written, and only `return x` sees the new one. D-387 lowers a
literal eval inline, and its `var`s became slots of the function — and a name the function had already
captured (the `x` the assignment's read had just made a capture) *was* that slot, so the eval's `var x
= 2` assigned the outer `x`. The run-time half already existed (D-438: an **eval-variables object**,
a declarative `with` scope over the body, asked first by every name the function does not bind
itself). Now a sloppy function whose body makes a direct eval of literal text that declares a `var` or
function the function does not bind itself (`introduces_eval_vars`: its parameters, `var`s, top-level
functions and `arguments` are its own) gets the object as well, and the inline eval makes each such
name dynamic for its own code (`dynamic_vars` at the caller's depth, `dynamic_depth`), defining it on
the object first (`CreateMutableBinding`) — a capture of an outer binding no longer counts as the
function's own (`is_dynamic_var`). So a reference resolved before the eval keeps the outer binding (a
`with` reference is resolved once, D-405, and the object did not have the name then), everything after
it — the function's code, its closures, later evals — sees the new one, and `delete` removes it, as for
a run-time eval. `tco-non-eval-function-dynamic` is the same root: `eval("var eval = f")` declared a
slot no closure lowered earlier could see, so `f`'s `eval(n - 1)` reached `%eval%`; through the object,
`f` finds the new `eval` and the call is an ordinary one. A function whose literal evals only assign
its own names lowers exactly as before (no object); so does every function without such an eval.

*`eval(...args)` (3: `call/eval-spread*`).* A spread argument list kept the call off the direct-eval
path, so it was an indirect eval that wrote the global `x`. `run_time_direct_eval` now gathers the
arguments into an array (`spread_arguments`, the spread call's own lowering) and hands that array to
the direct eval, or to `CallSpread` when the callee is not `%eval%`. One with a `yield` in its
arguments stays an ordinary call, as before.

*Eval in a parameter list declaring a parameter's name (4: `function`/method/generator-method/
async-generator-method `eval-var-scope-syntax-err`).* With parameter expressions the parameters live in
an environment between the eval and the function's variable environment, so `f(a = eval("var a =
42"))` is a `SyntaxError` (EvalDeclarationInstantiation step 3.d). The check D-431 made for `var
arguments` now covers every parameter name (`parameter_names`).

*The method is read before the arguments (1: `call/11.2.3-3_3`).* `o.bar.gar(foo())` with `o.bar`
undefined: the `PropertyLoad` of `gar` was an exception value that nothing checked until the call, so
`foo()` ran first. A method read (`o.m(…)`, `o[k](…)`) is now propagated before the arguments when
there are any; with none there is nothing in between and the call passes the exception on as before.

*A label set (2 REFUSED: `continue/labeled-continue-label-set*`, fetched from upstream).* In `a: b:
for (…) { continue a; }` only the innermost label was attached to the loop; `a` labelled the labelled
statement, a `break`-only target, and `continue a` was refused. Every label down to the loop now waits
for it.

*Early errors (13).* `return` outside a function (`return/S12.9_A1_T1`–`T10`; `global-code/return`
too): a program file is read as a function body (the parser's `allow_return_outside_function`, as Node
reads CommonJS) — the IR corpus and the acceptance tests rely on a top-level `return` ending the
program with its value, so that reading stays. A test262 case is an ECMAScript **Script**, so the runner
now builds with `crisol::build::build_script`, which lowers through `lower_program`: a top-level
`return` is a parse error there (`refuse_top_level_return`, shared with the `new.target` eval path,
and checked before the `import()` graph path). `if (x) l: function f() {}` (`if/labelled-fn-stmt-*`):
`IsLabelledFunction` was checked for a loop body only; it is for an `if` branch too.

*Mapped `arguments` and closures (4: `mapped-arguments-nonconfigurable-strict-delete-2`–`4`,
`nonconfigurable-descriptors-define-failure`).* D-399 maps a function only if it holds no nested
function at all — every one of these holds `assert.throws` callbacks — so `a = 2` did not reach
`arguments[0]`. A closure that does not **name** a parameter cannot capture its slot, so it no longer
refuses the mapping: `maps_arguments` refuses only a nested function, arrow or class that mentions a
parameter's name (shadowed or not), a `with` inside one, or a direct `eval` anywhere; an arrow's
`arguments` still counts as a mention of the function's. `sloppy_arguments_are_mapped_to_the_parameters` pinned the old
conservatism (an arrow or a nested function that never names `a` left `a` unmapped); it now expects
the write to reach `a`, and pins that a closure naming `a` still leaves it unmapped.

*`var arguments` (1: `function/S13_A15_T4`).* Hoisting declared a fresh slot holding `undefined`, so
`typeof arguments` before `var arguments = …` was `"undefined"`. In a function with an `arguments`
object the declaration names that binding; the hoist now binds it (as a first mention would).

*`new F` with a primitive `F.prototype` (2: `function/S13.2.2_A3_T1`/`T2`).* The single-realm fallback
left the receiver with no prototype, relying on a built-in's body to supply its default. A compiled
function's default is `%Object.prototype%` (GetPrototypeFromConstructor step 4); the receiver now
inherits it unless the constructor is a native, which still recognises the unlinked receiver.

*BigInt property keys (1: `object/literal-property-name-bigint`).* A literal BigInt key — `{ 1n: v }`,
`{ 1n() {} }`, `{ 1n: a } = …`, a class method — is now the string constant of its digits (the
parser normalises `0x1n` to decimal); the destructuring form read through `ToPropertyKey` of the
BigInt, which the runtime's `key_of` does not convert. Converting there too (`o[k]` with `k` a BigInt
at run time) was tried: `key_of` is in every program and the BigInt-to-text path it pulls in cost the
hello world 192–272 bytes, so it is left (*Not done*).

*Object rest and a proxy (1: `object/dstr/object-rest-proxy-gopd-not-called-on-excluded-keys`).* The
rest element copied everything (`{ ...source }`) and deleted the named keys afterwards, so a proxy's
`getOwnPropertyDescriptor` trap saw every excluded key. `Op::ObjectRest { object, source, excluded }`
(`crisol_object_rest`) is `CopyDataProperties` with its excluded list: an excluded key is skipped before
the source is asked about it. A rest with no named keys keeps `ObjectExtend`.

*Measured (test262).* The 46 cases, run by the runner from a private root (the two `continue` label-set
cases fetched from upstream, which the local checkout lacks): 46 of 46 pass (at 140fc9b: 44 fail, 2
refused). Whole directories, after, against CI's whole-corpus run at 140fc9b (run 48746854620; a path
passed before only if both its runs passed), local test262 checkout: `expressions/compound-assignment`
454/454, `expressions/assignment` 485/485, `statements/return` + `expressions/call` 108/108,
`expressions/object` 1,170/1,170, `arguments-object` 263/263, `statements/with`/`if`/`continue`/
`labeled` + `global-code` 336/340, `eval-code` + `annexB/language/eval-code` + `statements/function`
1,261/1,267 — **no case that passed before fails**; the ten failing are the ones that failed before
(`global-code/export`/`import`, `labeled/value-yield-strict*`, five `eval-code/direct/super-prop*`
and one `arrow-fn-body-cntns-arguments-…`). Beyond the list, `global-code/return` and
`eval-code/direct/var-env-func-init-local-new-delete` (a D-438 *Remaining*) pass now.

*Size.* Release hello world, both linked from one archive path (`$TMPDIR/target-rel/release`) under
the release lock: 2,784,552 bytes at 140fc9b, 2,784,552 now. A run-time BigInt case in `key_of` made it
2,784,744 (`BigInt::to_string`) or 2,784,824 (through `to_text`) and was dropped. `crisol_object_rest` is
linked only by a program with an object rest; the method-read check is code in programs that call
methods with arguments, nothing in the runtime. The IR corpus is unchanged.

*Not done.* `o[k]` with `k` a BigInt computed at run time still names nothing (see above). A literal
eval whose `var` shadows a name is now dynamic in its function, and every free name of that function
asks the eval-variables object first — the cost D-438 accepted for a run-time eval, now paid by these
functions too. A mapped function still may not hold a closure that names a parameter (D-399's
deferred aliasing).

## D-447

**Parse and early errors, evaluation order, and eval leftovers: `ToNumeric(lhs)` finishes before the
right operand converts; reserved words are no labels and `let` is one; Annex B's call targets and
`for (var x = init in o)`; `import`/`export` are no Script's; a run-time direct eval sees its caller's
`new.target` and `arguments`, also through `(eval)` and a local `eval`; labelled functions hoist.**

Status: Accepted

The whole-corpus CI run at 740737d left 149 failures; this takes the *language*/parse share of them
that the built-ins work (D-448) does not. By root cause:

*`ToNumeric` order (11: `expressions/{subtraction,multiplication,division,modulus,exponentiation,
left-shift,right-shift,unsigned-right-shift,bitwise-and,bitwise-or,bitwise-xor}/order-of-evaluation`).*
`numeric_operands` already converted the left operand completely before the right one, but its
`ToPrimitive` could answer a **symbol** (`valueOf` returning one), which went on to the right
operand's conversion and only failed in `ToNumber` after it. `numeric_operand` now checks what
`ToPrimitive` answered as it checks a primitive operand, so the left one's `TypeError` comes before
the right one's `valueOf` runs. Runtime only; `+` was already right.

*Labels (4: `labeled/value-yield-strict`, `-escaped`; `staging/sm/misc/future-reserved-words`,
`staging/sm/syntax/let-as-label`).* A `LabelIdentifier` is checked like any identifier: in strict code
none of `implements`, `interface`, `let`, `package`, `private`, `protected`, `public`, `static`,
`yield` (escaped or not — the parser hands over the decoded name), and in a module not `await`. The
other way round, `let: 42` is a labelled statement in sloppy code; `oxc_parser` 0.150 took `let`
followed by `:` for a declaration and reported "Unexpected token". `vendor/oxc_parser`'s `parse_let`
now hands `let :` to the labelled-statement path (`crisol:`-marked, with the one `pub(crate)` it
needs).

*`await` in a module (2: `staging/sm/module/await-restricted-nested`, `staging/sm/fields/
await-identifier-module-2`).* `await` is reserved throughout module code, a plain function nested in it
included; the parser accepted it as an identifier there. The early-error pass now refuses it as a
binding, a reference or a label in a module (`Checker::module`).

*`for (var a = init in o)` (4: `annexB/…/for-in/strict-initializer`, `var-{array,object}
bindingpattern-initializer`, `nonstrict-initializer`).* The initializer is Annex B's (§B.3.5) for a
sloppy `var` of a plain name only: strict code, a pattern or `let`/`const` with one is an early error.
Where it is allowed it was ignored; it is now evaluated and assigned once, before the object.

*Annex B call targets (7 REFUSED: `annexB/…/assignmenttargettype/callexpression*`,
`cover-callexpression-and-asyncarrowhead`).* In sloppy code `f() = 1`, `f() += 1`, `f()++`, `--f()` and
`for (f() in/of …)` parse, call `f`, and then throw a `ReferenceError` (the call's value is no
reference) — before the right side, and without reading the value. oxc refuses them; the patched
cover grammar (`SimpleAssignmentTarget::cover`) now accepts a `CallExpression` in JavaScript and marks
it with a `TSNonNullExpression` around the call — a node JavaScript can never otherwise produce. The
early-error pass refuses the mark in strict code, in a destructuring pattern and under a logical
assignment (only `=`, a compound operator, `++`/`--` and a `for-in`/`for-of` head allow it); the
lowering evaluates the call and throws (`call_target`, the existing `ThrowReferenceError` operation).

*Scripts (2 REFUSED: `global-code/export`, `import`).* A test262 case is lowered as a Script (D-446);
`lower_program` now refuses an `import`/`export` declaration as `refuse_module_declarations` does for
eval code, instead of leaving it to the lowering to refuse as unsupported.

*`super()?.a` (1 REFUSED: `optional-chaining/call-expression`).* A chain's object that is a `super(…)`
call lowers through the ordinary call path, which has its semantics.

*`Function` parameters (1: `staging/sm/Function/invalid-parameter-list`).* CreateDynamicFunction parses
the parameters as `FormalParameters` and the body as a `FunctionBody` **separately**; crisol parsed only
the assembled text, so parameters `/*` and body `*/) {` made a well-formed whole. Each part is now also
parsed alone (in a function of the same kind, the other part empty) before the whole is. Two extra
parses per compiled `Function` text, at build time or in the run-time compiler.

*A run-time direct eval's `new.target` (1: `staging/sm/expressions/destructuring-array-default-class`)
and `arguments` (1: `staging/sm/Function/strict-arguments`).* A direct eval of computed text (D-437) was
compiled as global code, so `new.target` in it (an arrow's, at its top level) was a `SyntaxError` and
`arguments` a global. The environment object a caller hands over now also carries, when the caller has
them, `" newtarget"` (a name no identifier can spell) and `arguments` as **data properties** — an
accessor's own `arguments` would shadow the caller's, and the arrow that builds the object sees both.
`lower_eval_direct` sees ` newtarget` among the environment's names, parses with `new.target` allowed,
checks the text as a direct eval with a `new.target`, and reads it once into the unit's ` newtarget`
slot. No runtime change: the names list already travels to the run-time compiler.

That turned up a lowering bug: `new_target_slot` took any ` newtarget` slot in scope before asking
which function owns `new.target` here, so a function expression lowered after its enclosing function
read `new.target` captured that function's (`function F() { new.target; return function () { return
new.target; }(); }` answered `F` under `new`). Only a slot at or inside the owner counts now.

*Direct eval through parentheses and a local `eval` (2: `staging/sm/global/parenthesized-eval-is-
direct`, `eval-02`).* `(eval)(s)` is a direct eval — parentheses keep the reference — and so is a call
through a *local* binding named `eval` that holds `%eval%` (§13.3.6.1 asks for the name, not where it
resolves). The direct-eval paths and the analyses that look for a direct eval (escape sharing, mapped
`arguments`, `eval`-variables objects) now see through parentheses. A local `eval` takes the run-time
direct-eval path only if the program can hand `%eval%` to one — it names `eval` other than as a
callee, or has a `with` (`escape::eval_value_flows`) — so a program with its own `function eval` does
not link the run-time compiler.

*`arguments` (3: `staging/sm/argumentsLengthOpt`, `Function/arguments-parameter-shadowing`,
`annexB/…/block-decl-func-skip-arguments`).* A
function's own `arguments` object (`bind_arguments`) is a plain slot, but its capture by an arrow was
made a cell whenever the escape analysis shared the *name* — which another function's `var arguments`
does — so `(() => arguments.length)()` read a property of the object as if it were a cell. The capture
of `arguments` is now a cell only when the binding it finds is one. And a block `function arguments()
{}` in a function with an `arguments` object stays in its block (§B.3.2.1: "arguments" is among the
parameter names), instead of replacing the object function-wide. And `typeof arguments` in a function
that names `arguments` nowhere else read the global (`"undefined"`); it now binds the object as any
other mention does.

*Function names and hoisting (4: `staging/sm/Function/function-name-computed-02`, `staging/sm/
lexical-environment/block-scoped-functions-annex-b-label`, `-deprecated-redecl`, `annexB/…/
block-decl-nested-blocks-with-fun-decl`).* A class field with a computed key names an anonymous function
or class from the key at run time (`NameComputed`, as an object literal's computed property already
did). A labelled function declaration is hoisted as the function it labels (`declared_function` sees
through labels, everywhere a statement list's functions are collected) — the early-error pass already
allows it only where Annex B does. A block's functions are lexical in it, so a nested block's function
of the same name is not Annex B-applicable (replacing it by `var` would be an early error).

*Evaluation order with `with` (1: `destructuring/binding/keyed-destructuring-property-reference-target-
evaluation-order-with-bindings`).* `SingleNameBinding` resolves a `var`'s name before the property is
read (§14.3.3.3); inside `with` that decides which object is written, so the reference is now taken
before the read, as D-446 did for assignment targets.

*A `switch` case's dead zone (1: `staging/sm/lexical-environment/block-scoped-functions-hoisted-tdz`).*
A later case can be entered without running an earlier case's `let`, but the lowering took a declaration
lowered in one case as proof it had run in the next, so a closure there read `x` without a dead-zone
check. Each case body after the first now starts with the case block's names back in their dead zone as
far as the lowering knows.

*Measured (test262).* Every case named above, by the runner from the local checkout: all pass (at
740737d all failed or were refused). Two more CI failures pass as a side effect:
`staging/sm/Function/function-name-for` and `staging/sm/fields/numeric-fields`. Regression slices,
after, against CI's whole-corpus run at 740737d (a path counts as a regression if it fails here and not
there): `annexB/language/{function-code,statements,global-code,expressions}`,
`expressions/assignmenttargettype`, `eval-code/direct`, `statements/{labeled,for-in}`, `global-code`,
the eleven `order-of-evaluation` cases and `staging/sm/{lexical-environment,syntax,misc,generators,
global,Function,fields,strict,module}`: 1,687/1,700; `arguments-object`, `block-scope`, `function-code`,
`statements/switch`, `expressions/{new.target,optional-chaining,typeof}`, `eval-code/indirect`,
`staging/sm/{expressions,destructuring,eval,class}` and both `class/elements/syntax` directories:
1,877/1,885. **No case that passed in CI fails**; every failure left was failing there. New acceptance
test `evaluation_order_early_errors_and_annex_b_targets`; the `eval`, `arguments`, `annex`, `label`,
`switch`, `target`, `with_`, `class`, `field`, `direct`, `dynamic`, `destructur`, `order`, `hoist`,
`script` and `import` acceptance slices pass; `cargo test -p crisol-frontend` (the IR corpus is
unchanged); `cargo fmt --all --check`; `cargo clippy --workspace --all-targets --all-features -D
warnings`.

*Size.* Release hello world, macOS arm64, both linked from one archive path
(`$TMPDIR/target-rel/release`) under the release lock: 740737d 2,784,816 → 2,784,816 bytes. The parser
and early-error changes run at build time; the `ToNumeric` check is in the arithmetic helpers, linked on
use; a local `eval` takes the run-time compiler only when `%eval%` can reach it.

*Not done.*
- `assign-to-global-undefined` (strict `x = (this.x = 5)` with `x` undeclared): the reference must be
  found unresolvable *before* the right side runs, which needs a global `HasBinding` operation (a new
  runtime symbol) at every strict assignment to an undeclared name; left for one case.
- Mapped `arguments` in generators and async functions (`yield/formal-parameters-after-reassignment-
  non-strict`, `async-function/evaluation-mapped-arguments`): their parameters live on the suspended
  frame, not in slots `ParamSet` can alias — D-399's mapping would have to be carried there.
- A literal eval in a loop reuses one template object per site (`tagged-template/cache-eval-inner-
  function`): each evaluation of eval code is a new parse, so its sites must be new each time, which the
  inline lowering (D-387) cannot give without a per-call registry key.
- Run-time eval environment cases: `staging/sm/eval/exhaustive-*`, `strict/eval-variable-environment`,
  `lexical-environment/{block-scoped-functions-annex-b-eval,var-in-catch-body-annex-b-eval}`,
  `eval/redeclared-arguments-in-param-expression-eval` and `eval-code/direct/arrow-fn-…-arrow-arguments`
  (an eval's `var arguments` in a parameter scope; a catch parameter an eval's `var` initializer writes;
  `delete` of eval bindings; Annex B functions in eval code under `with`). Each needs the eval's
  variable environment modelled separately from the parameter scope and block scopes around it — a
  redesign of D-438's eval-variables object, not a fix.
- `staging/sm/lexical-environment/block-scoped-functions-annex-b-arguments` expects a block
  `function arguments` to replace the `arguments` object; test262's own
  `annexB/language/function-code/block-decl-func-skip-arguments` (§B.3.2.1, "arguments" in
  parameterNames) expects the opposite. Both cannot pass; the specification's reading is kept.
- `extensions/arguments-property-access-in-function` (`f.arguments` of an active call) needs call-stack
  tracking of arguments objects, which crisol does not keep.

## D-448

**Built-ins: a `DataView` out of bounds answers 0; typed arrays enumerate, refuse writes over an
immutable buffer, and gain `Float16Array`; the function-kind constructors compile when reached through
a binding and parse before they read `new.target.prototype`; `v`-mode case folding; a proxy's
`[[Construct]]` and `GetFunctionRealm`; and three binding bugs a closure could see.**

Status: Accepted

The whole-corpus CI run at 740737d left 149 failures; this takes the built-ins half (D-447 has the
language/parse/eval/`arguments` half). The local test262 checkout is older than CI's pin
(tc39/test262@85c7677), so every target case, the harness and `harness/sm` were fetched at the pin into
a private root and run there. Grouped by root cause:

*`DataView` (6: `byteLength`/`byteOffset` `detached-buffer`, `resizable-array-buffer-{auto,fixed}`).*
The getters now return +0 when `IsViewOutOfBounds` (detached, or a resize left the view outside the
buffer) instead of throwing — the current spec and the tests at the pin. The older checkout still has
the throwing versions; those six (and the removed `instance-has-detached-buffer`) fail against it.

*Typed arrays (6 `internals/*/immutable-buffer*`, 3 `staging/built-ins/*/*-variable-length-typed-arrays`,
`for-in/resizable-buffer`, `sm/TypedArray/{seal-and-freeze,test-integrity-level,sort-negative-nan,toString}`).*
- `for-in` over a typed array visited nothing: `enumerable_keys` asked the shape (or the array/string
  derived properties) about each own key, and a typed array's elements are neither. A valid numeric key
  of a typed array now counts as enumerable. (That also broke `propertyHelper`'s `isEnumerable`, the
  `GetOwnProperty/immutable-buffer` failure.)
- `[[Set]]` over an immutable buffer answers false for **every** canonical numeric key, whoever the
  receiver and whether or not the index is in range (the immutable-ArrayBuffer proposal's step 1.b.ii):
  `set_with_receiver`, the strict/sloppy store fast path (strict now throws for an out-of-range index
  too), and an ordinary object whose prototype is such a view (`typed_array_on_chain`) unless the object
  holds the key itself.
- `same_value` compared BigInts by handle, so `Reflect.defineProperty(ta, "0", { value: 0n })` on an
  immutable `BigInt64Array` was refused and `Object.is(5n, 5n)` was false; two BigInts now compare by
  value (through `crisol_strict_equal`, already in every program that has BigInts).
- `IsTypedArrayFixedLength` counted any buffer with a maximum as variable; a growable
  `SharedArrayBuffer` only grows, so a fixed-length view over one is fixed-length
  (`preventExtensions`/`seal` succeed).
- A failed `Object.seal`/`freeze` of a non-empty view threw before `[[PreventExtensions]]`, which
  `SetIntegrityLevel` does first; the view is now left non-extensible.
- **`Float16Array`** (`sort-negative-nan`, `toString` use it unguarded). `ElementKind::F16`, tag 11 after
  the BigInt kinds so no tag moves, reading and writing through the binary16 conversion `getFloat16`/
  `setFloat16`/`Math.f16round` already had (ties to even, never through `f32`). One global native, one
  name, and the 11-element typed-array tables become 12. With it defined, test262's `testTypedArray.js`
  harness adds it to `floatArrayConstructors`, so every typed-array case now also runs it:
  `built-ins/TypedArray` + `TypedArrayConstructors` (+ the few `Float16Array` mentions elsewhere) 2191/2191.

*Run-time function constructors (`AsyncFunction/instance-construct-throws`, `toString/AsyncFunction`,
`toString/AsyncGenerator`, `GeneratorFunction/instance-restricted-properties`,
`sm/async-functions/constructor`; four `*/create-function-parse-before-getprototype`).*
- The runtime could already compile all four kinds; these programs got the "not enabled" `EvalError`
  because the build did not link the run-time compiler. D-401's check saw `constructor` read off a
  closure or a call given one, but not off a function held in a variable (`async function f() {} …
  f.constructor`). `reaches_a_function_kind_constructor` now follows a function through slots (unified
  with the slots they are copied to, and a closure's captures with the callee's capture slots, by
  union-find), a shared variable's cell (its contents are its slot's), named properties (by name,
  not the cell key) and globals, to a fixpoint over the program. It stays a build-time question; a
  program that never reads `constructor` off something that may be a function links nothing new.
- `CreateDynamicFunction` parses the text before `GetPrototypeFromConstructor`: `Function` and its three
  siblings join the `defers_receiver_prototype` constructors (D-422), so `new` makes their receiver
  unlinked and the body reads `new.target.prototype` after compiling.

*Proxies and realms (`sm/ArrayBuffer/slice-species`, `sm/Error/constructor-ordering`,
`sm/Proxy/revoked-get-function-realm-typeerror`, `sm/Reflect/argumentsList`).* `new P()` for a proxy
read `P.prototype` while allocating a receiver the proxy never uses, then again in its target's
`[[Construct]]`; `allocate_receiver_reading` now makes nothing of a proxy constructor. With one realm,
`GetFunctionRealm` was "realm 0" without looking — a proxy revoked by its own `get` trap during
`GetPrototypeFromConstructor` must throw; `function_realm`, `default_prototype` and `relink_to_realm_of`
now walk the proxy chain for a revoked handler (`single_realm_function_realm`). `Reflect.construct`
took a string or symbol argument list (they have a heap cell) — `CreateListFromArrayLike` wants an object.

*Three binding bugs (`sm/Proxy/revoke-as-side-effect`, `sm/Reflect/set`, `sm/Symbol/as-base-value`).*
Each left a closure reading a stale copy:
- `for (var x of …)`/`for (var x in …)` lowered the head as `let`'s per-iteration `bind`, which makes a
  captured name a fresh cell each turn; it now writes the hoisted `var` (`write_var`, as `var x = v`
  does), patterns included.
- The escape pass (`escape.rs`) counted neither a `for-in`/`for-of` head nor a destructuring assignment
  (`[a] = …`, `({ b: a } = …)`) as assigning, nor a `var` destructuring declaration's names, so a
  function declared earlier captured the hoisted `undefined` — `var { proxy, revoke } =
  Proxy.revocable(t, { get() { revoke(); } })` called `undefined`. All three now count (a pattern's
  every identifier, over-approximating as the pass does by design).

*Iterator helpers (`sm/Iterator/from/proxy-*`, `take-drop-throw-eagerly-on-non-integer`).*
`Iterator.from`'s `OrdinaryHasInstance(%Iterator%, it)` read the heap prototype chain; a proxy's
`getPrototypeOf` trap now runs (`inherits_iterator_prototype_checked`). `take`/`drop` coerced the limit
with the lenient `ToNumber`, so `0n` was a `NaN` `RangeError`; it is `coerce_number_strict`'s `TypeError`.

*Temporal (2).* `Duration.from("P18446744073709551615D")` was `-P1D`: `ixdtf` parses days and the time
units as `u64` and `temporal_rs` casts them with `as i64`. The vendored `ixdtf` (D-442) now refuses a
duration value above `i64::MAX` (marked `crisol:`); anything that large is out of range anyway (upstream
tc39/test262 a0d14da652). `PlainMonthDay.from({ year: 1000000000000004, monthCode: "M02", day: 29 })`
saturated the year to an `i32`, a common year; with the ISO calendar the year only decides leap-ness, so
it is mapped to 2000 + (year mod 400) before `temporal_rs` sees it.

*RegExp `v` with `i` (3 `unicodeSets/*-ignorecase`).* `MaybeSimpleCaseFolding` was applied only to the
final class, after the set operations, and `\P` complemented before folding. In the vendored `regress`
(`crisol:`-marked, licence kept) a class set built with both flags now takes every operand closed under
simple case folding (a character, an escape, a one-character string; a longer string has each character
folded) before union, intersection or difference, and a nested class is closed before it is
complemented. A closed set stands for its folded image (each is the other's preimage/image, and the set
operations commute with taking the preimage), so `[\p{Any}--\q{K}]` removes `k`, `\q{ſK}` subtracts
`\q{sk}`, and `\P{ASCII}` (in or out of a class) is the complement of the closed set. A one-character
string in a class is that character, which also fixes `[^\q{a}]` dropping the `^`.

*Smaller ones.* `Math.atanh` is fdlibm's (on `|x|`, sign restored): Rust's `0.5 * ln_1p(2x/(1-x))` on a
negative `x` near -1 cancels (`sm/Math/atanh-approx`). `GetSubstitution` refuses to build a string past
`MAX_STRING_UNITS` (bytes counted, as `join` does) with a `RangeError` — `sm/String/replace-math` asked
for 2^36 characters and was killed on memory. `%GeneratorPrototype%` had its own `[Symbol.iterator]`
from before `%Iterator.prototype%` existed; it inherits it now (`sm/generators/runtime`). `delete
o[key]` converts an object key with `ToPropertyKey` (to a symbol, too; `sm/expressions/
ToPropertyKey-symbols`). A computed or numeric class field (`128 = class {}`) names its anonymous
initialiser from the key at run time with `NameComputed`, as a computed method is
(`sm/fields/numeric-fields`, `sm/Function/function-name-computed-02`).

*Size.* Release hello world, macOS arm64, both linked from one archive path
(`$TMPDIR/target-rel/release`) under the release lock: 740737d 2,784,824 → 2,785,272 bytes (+448). What
is new in it: the `Float16Array` row of the global natives (`make_float16_array`), BigInt `same_value`,
the one-realm `GetFunctionRealm` walk, `data_view_record` in place of `data_view_parts`, and the
`regress` folding helper (the regexp parser is linked for every program). A first version converted
`delete`'s object key with `crisol_to_property_key`, whose `ToString` goes through `crisol_add` and so
the BigInt arithmetic: +35,824 bytes; it uses `to_primitive_text` and `key_of` instead.

*Verified.* The 104 non-`language` failures plus `language/statements/for-in/resizable-buffer`, at the
pin: 55 pass (were 0) — every target above, and four in D-447's area that these fixes carried along
(`sm/regress/regress-646820-{1,2,3}`, `sm/strict/8.12.7-2`; not investigated one by one). Regression runs against the local checkout, compared with
CI's run at 740737d: `GeneratorFunction`, `AsyncFunction`, `AsyncGeneratorFunction`, `Reflect`,
`Proxy/construct`, `Object/{seal,freeze,preventExtensions}`, `DataView/prototype/byte*`,
`TypedArrayConstructors/internals`, `Function/prototype/toString` 772/784 (the twelve: six old-spec
`DataView` cases, see above, and six `proto-from-ctor-realm*` that failed before); `RegExp/unicodeSets`,
`String/prototype/replace`, `RegExp/prototype/Symbol.replace`, `Math/atanh`, `GeneratorPrototype`,
`Iterator/prototype/Symbol.iterator` 368/368; `Temporal/{PlainMonthDay,Duration}/from`,
`Iterator/{from,prototype/take,prototype/drop}` 176/176; `expressions/delete` and the class field
naming/computed-key directories 484/484; typed arrays with `Float16Array` 2191/2191. New acceptance
tests `typed_arrays_data_views_and_proxies_follow_d448`, `loop_heads_and_patterns_write_shared_bindings`,
`iterators_regexps_and_dynamic_constructors_follow_d448`, `temporal_duration_range_and_month_day_year_follow_d448`;
the acceptance slices for typed arrays, proxies, generators, regexps, closures, captures, destructuring,
`for-of`, Temporal, dynamic code, iterators, `Reflect` and atomics (114); `cargo test -p crisol-frontend`
(the IR corpus is unchanged); `cargo fmt --all --check`; `cargo clippy --workspace --all-targets
--all-features -D warnings`.

*Not done.* The realm cases (`*/proto-from-ctor-realm*`, `Function/internals/Construct/*-realm`,
`sm/Error/AggregateError`'s cross-realm `errors` prototype): each needs the constructor's default
prototype taken from `new.target`'s realm through a path this did not touch (run-time-compiled
functions, derived-constructor errors raised in the callee's realm, `AggregateError`'s list) — a realm
pass of its own. `sm/Date/{non-iso,two-digit-years}` pin SpiderMonkey's fallback date heuristics
(`1997-3-8 1:1:1`, two-digit years, written months in any order), which the spec leaves to the
implementation; not taken on. `types/reference/get-value-prop-base-primitive-realm` is D-447's area.

## D-449

**A long array literal compiles in linear time and memory: one of constants is a single runtime call
over a table in the data section, any other keeps at most 32 elements live, and the backend's text
interning stops scanning a list.**

Status: Accepted

`staging/sm/String/string-upper-lower-mapping.js` is a generated 3.2 MB `var mapping = [["\u0000",
"\u0000"], …]` of 65,536 pairs. Compiling it grew the test262 harness process — `build_script`, in
process — past 11.5 GB and killed the 16 GB runner before the program existed. Generated data literals
are ordinary in bundles, so this is a compiler bug, not a test262 curiosity.

*Measured, not guessed.* Truncated copies (the header, the first N entries, the original loop over N)
built with the debug CLI under `/usr/bin/time -l`; the full file was never compiled locally. Before, at
6202a33, peak RSS (the linker child included, ~248 MB of it fixed): 125 entries 257 MB, 250 285 MB,
500 388 MB, 1,000 799 MB — the increment quadruples per doubling — and the 1,000-entry binary was
80 MB. Extrapolated to 65,536 that is terabytes; the curve was stopped at 1,000.

*Root cause: stack maps quadratic in the literal's length.* `[e0, e1, …]` lowered to one `CreateArray`
over every element's SSA value, so every element made so far was live across each later element's
allocations — three per pair here, the two `crisol_create_string` calls and the inner array. Codegen
declares every such value to Cranelift as needing a stack map (D-99), so each was a user-stack-map
entry, a 24-byte `crisol_stack_maps` row and a relocation at every one of those safepoints: about
1.5·n² of each, in the compiler, in the object, in the linker and in the binary. A second, smaller
quadratic: `keys_of` deduplicated the texts a function interns by scanning a `Vec`, billions of
string comparisons for 65,536 distinct strings.

*The fix, three parts.*
- **Constant tables.** An array literal made only of constants — numbers (a negated literal too),
  strings plain or escaped (D-395), booleans, `null`, holes, and nested such literals — with at least
  `LITERAL_RUN` (32) elements counted at every depth lowers to `Op::CreateConstantArray { elements:
  Vec<TableElement> }`. The backend encodes it (`TableElement::encode_table`) as UTF-8 text — `a<n>;`
  an array of the n elements after it, `s<len>;`/`e<len>;` a string, `n` and 16 hex digits a number's
  bits, `t`/`f`/`z`/`h` — interned like any string constant, and emits one call,
  `crisol_create_constant_array(text, length)` (new runtime symbol, in `runtime_symbols()`, `SYMBOLS`
  and the JIT table). The runtime reads a table **once**, into a template cached by its address
  (the data is the program's, or the JIT's, which is never freed): the elements with every immediate
  in place, and the indices of what must be fresh. Each evaluation copies the elements in one go
  (`replace_elements`) and makes only the strings and nested arrays, with the array being filled
  rooted, each made value stored before the next allocation. The literal still makes a fresh array,
  fresh nested arrays and fresh strings every time, as the language says. `undefined` is not in a table
  (it is a binding), nor a BigInt. `names_any` (D-433's link-on-use test) reads strings inside tables,
  so `["JSON", …]` still links what it names.
- **Long non-constant literals hold at most 32 values.** Past its first `LITERAL_RUN` elements a
  literal is made — at its final length when it has no spread, the rest holes — and each later element
  is stored as soon as it is made with the new `Op::ArrayInitialize { array, index, value }` (the
  `crisol_array_initialize` call `CreateArray` already makes per element; no safepoint, it allocates
  nothing collected), or appended with `ArrayExtend` once a spread has made the index a run-time
  matter. The backend skips writing a hole into a fresh array, which is all holes already, so the
  padded `CreateArray` costs what the old one did. A first version held a run of 32 values before
  storing them: no faster, and half again as heavy to compile (487 against 334 MB at 8,000
  non-constant entries), each held value being a stack-map entry at every safepoint until its store.
- `keys_of` deduplicates with a `HashSet`.

*After.* Compiler alone (the link skipped with `CC=/usr/bin/true`): a one-line program 15.0 MB; the
mapping copy at 1,000 / 4,000 / 8,000 entries 17.4 / 19.2 / 21.8 MB, in 0.2 s — about 0.9 KB an entry,
most of it the source text and the AST. With the link, ~248 MB flat: the linker reading the runtime
archive. Projected for the full file: about 75 MB of compiler, so CI's run is the full-size check. The
binary grows ~70 bytes an entry, mostly the program's own `[[SourceText]]` (D-431); the table itself
is ~15 bytes a pair. A non-constant copy (`[c, "…", "…"]` per entry) is linear too — 62 / 176 / 334 MB
at 1,000 / 4,000 / 8,000 — but its constant is regalloc2 working through one enormous function, about
40 KB of compiler an element (see *Not done*).

*Run time.* Release, macOS arm64, a literal rebuilt in a loop, medians of ten interleaved runs,
6202a33 → this: 1,000 numbers × 20,000 evaluations 96 → 13 ms; 500 two-string pairs × 4,000 328 →
272 ms; 300 object literals × 5,000 283 → 283 ms; 1,000 computed elements (`x + i`) × 20,000 222 →
250 ms. The last is the one loss, about 1.4 ns an element of a long literal that is not all constants,
rebuilt in a hot loop: the instructions per element are the same (the add, its exception check, one
`crisol_array_initialize` call), only interleaved rather than in two runs; presizing the array and
skipping its hole writes took it from +37% (appending with `ArrayExtend`) to this. Accepted as the price
of a compile that is no longer quadratic.

*Size.* Release hello world, macOS arm64, both linked from one archive path
(`/tmp/d449-tmp/target-rel/release`) under the release lock: 6202a33 2,785,128 → 2,785,128 bytes.
`crisol_create_constant_array` is reached only from a program with a table literal.

*Verified.* New acceptance tests `large_array_literals_compile_linearly_and_read_back_d449` (20,000
nested entries — numbers, negatives, strings, booleans, `null`, holes, a nested array — plus a flat
table of the awkward constants (`-0`, `NaN`, lone surrogates, a hole), 2,000 computed elements, holes
and a spread past the first run, and a function whose table literal must be fresh each call; the build
must take under a minute) and `constant_array_tables_survive_a_collection_at_every_allocation_d449`
(the same at 1,500 entries, also under `CRISOL_GC_STRESS`). The `array`, `literal`, `spread`,
`destructur`, `table`, `json` and `hole` acceptance slices (102/102) against a fresh `crisol-abi`
with `CRISOL_REQUIRE_BUILD=1`; `cargo test -p crisol-frontend` (the IR corpus is unchanged — no corpus
literal reaches 32 elements), `-p crisol-ir`, `-p crisol-codegen`; `cargo fmt --all --check`; `cargo
clippy --workspace --all-targets --all-features -D warnings`.

*Not done.*
- **Every slot is still spilled at every safepoint** (`Lowering::variable`'s
  `declare_var_needs_stack_map`): a huge function with many live locals makes slots × safepoints
  stack-map rows — the same quadratic shape, through slots instead of SSA values. Narrowing it needs
  the IR to say which slots can hold references (M20).
- **One enormous function is expensive in Cranelift whatever it holds**: a 65,536-element literal of
  object literals or computed values is linear now, but at ~40 KB of compiler an element (regalloc2's
  live ranges) it would still want gigabytes. Splitting a very long literal into helper functions, or
  tabling object literals of constants as this tables arrays, would bound it.
- No compile-time guard against a pathological input: with the quadratic gone there was no clean
  threshold that would not also cap a legitimate program.

## D-450

**`f.caller` and `f.arguments` of an active call, tracked only by a program that reads them; mapped
`arguments` in generators and async functions; a block `function arguments` replaces the object
(the current Annex B reading); and eval's variable environment modelled apart from the parameter
scope, catch and block bindings, the global object and the bindings a caller captures.**

Status: Accepted

At 26ca571 CI failed 48 of 54,005 cases. These were the 24 that D-447 and D-448 left as "needs a
redesign": eval's variable environment, mapped `arguments` on a suspended frame, `f.caller`/
`f.arguments`, and the Annex B `arguments` contradiction. D-451, running alongside, takes realms,
modules, `Date`, `AggregateError`, async-generator ticks, dynamic import from eval, template caching
and the optional-chain/generator/reference cases. Every target case, the harness and `harness/sm`
were fetched at CI's pin (tc39/test262@85c7677) into a private root (`/tmp/d450-t262`); the target
files are byte-identical to the local checkout. Grouped by design:

*`f.caller` / `f.arguments` (12: `sm/extensions/{arguments-property-access-in-function,
censor-strict-caller,function-caller-skips-eval-frames,function-properties}`,
`sm/Function/function-caller-restrictions`, `sm/regress/regress-{577648-1,577648-2,584355,
586482-1,586482-2,586482-3,586482-4}`).* `regress-602621` is not one of these: it is Annex B, below.
`584355` is `'' + ff.caller` inside `new Function` text, so it also reads `[[SourceText]]`, which
D-431 already keeps.
- **Decided at build time.** `needs_call_tracking` holds when the lowered program reads a property
  named `caller` or `arguments`, or holds either name as a string (`Reflect.get(f, "caller")`, a
  computed key). A program that can compile code at run time also counts when one of its strings
  merely contains `caller` or `.arguments`, since the text it hands the compiler is usually such a
  string. Only then does the backend's `set_call_tracking` compile each sloppy ordinary function
  with two calls:
  - `crisol_call_enter(closure, argc, argv, fp)` after the stack guard;
  - `crisol_call_leave(fp)` before every `return`. A thrown exception is a returned signal, so that
    is every way out.
  The frontend marks those functions with `Function::legacy_reflection`, set exactly where `close_over`
  makes a `sloppy` closure (D-431's kind 2), the only receivers whose `caller`/`arguments` do not throw.
  Generators, async functions, arrows, methods, classes and strict functions record nothing.
- **The caller is read off the frame chain.** The records are a per-thread stack of `(closure, argc,
  argv, frame pointer)`. `f.caller` takes `f`'s latest record. The record below it is the caller
  only if its frame pointer is the one saved at `[fp]` in `f`'s own frame. A strict function, a
  generator, an arrow, global code, run-time eval code or a built-in (`Reflect.apply`,
  `Array.prototype.map`) in between records nothing, so the frames do not match and the answer is
  `null`, as the `es-legacy-function-reflection` proposal asks. No marker frames are needed, and
  natives pay nothing. A literal eval is lowered inline (D-387), so it is not a frame at all, which
  is why `function-caller-skips-eval-frames` sees through it.
- `f.arguments` is a fresh unmapped arguments object made from the latest activation's `argv`, or
  `null` when `f` is not running.
- **A missed `leave` cannot corrupt the stack.** Stacks grow down, so `enter`, `leave` and the
  lookup first drop every record whose frame is at or below their own: calls that have returned.
- While a call runs, its closure and arguments are GC roots: a parameter nothing reads after the
  prologue is in no stack map, and `f.arguments` would otherwise hand out a freed object.
- **Linked on use.** `crisol_enable_call_reflection`, called by the entry point of a tracking
  program only, fills one `OnceLock` of two function pointers: the answer and the roots.
  - The property load asks the hook only when it is about to call an accessor's getter. It answers
    only for `%ThrowTypeError%` reached as `caller`/`arguments` of a sloppy function.
  - So `Function.prototype`'s accessors keep their identity: the `ThrowTypeError` and
    `restricted-property` cases are untouched.
  - `Reflect.get`'s path and a getter called by hand keep D-431's `undefined`.
  - The run-time compiler tracks the functions it compiles when the hook is set (`Jit::set_call_tracking`).
  - New runtime symbols `crisol_call_enter`, `crisol_call_leave` (in `runtime_symbols()`, `SYMBOLS`
    and the JIT table) and the C-entry-only `crisol_enable_call_reflection`.
- Not modelled:
  - A run-time eval's own frames are not skipped: `eval(s)` with computed text that calls `f`
    reports `null`, not the function that called `eval`.
  - A call made through `new`, a spread call or `call`/`apply` goes through the runtime, so its
    caller is `null`. SpiderMonkey reports the JavaScript frame, and no target case needs it.

*Mapped `arguments` on a suspended frame (2: `expressions/yield/formal-parameters-after-reassignment-
non-strict`, `async-function/evaluation-mapped-arguments`).* A sloppy generator or async function
whose simple parameters and body pass D-399's `maps_arguments` gets the mapped object.
- The outer stub's prologue builds it (`mapped_parameters`, mode `2 + n`) and hands it to the body
  as `$g_arguments`, as D-414 did with the unmapped one.
- The body copies it into a private frame local (` mapped arguments`) in its start block and enters
  it in `Lowering::mapped`. Every read and write of a parameter becomes `ParamGet`/`ParamSet`
  against it. `mapped_arguments` reads the copy fresh from the frame after each resumption (an
  ordinary function still loads the slot, so its IR is unchanged).
- Rest, default or pattern parameters, strict code, async arrows and bodies holding a closure that
  names a parameter stay unmapped, as before.

*Annex B `function arguments` (2: `sm/lexical-environment/block-scoped-functions-annex-b-arguments`,
`sm/regress/regress-602621`).* D-447 judged this contradictory with test262's
`annexB/language/function-code/block-decl-func-skip-arguments`, and kept the latter.
- **Re-read against the current text** (ecma262 `spec.html`, FunctionDeclarationInstantiation):
  - The Annex B eligibility test consults `paramNames`, the formals' bound names.
  - `"arguments"` is added only to `paramBindings` (the list-concatenation in step 22).
  - The guard `funcName is not "arguments"` only skips creating a *new* `var`; the binding already
    holds the arguments object.
  - The `SetMutableBinding` when the declaration is evaluated still runs.
  - So the object **is** replaced, which is the SpiderMonkey case's reading.
- **The test262 case was written in 2017** against an edition that appended `"arguments"` to
  `parameterNames`. **test262 corrected it upstream in 1ad4043dde** (#5112, 2026-12-15: three
  assertions after the block become `typeof arguments === "function"`, and a case where a parameter
  really named `arguments` is left alone). That commit is six after CI's pin, so at the pin the old
  file fails here and nothing can make both pass. The corrected file passes. **CI's pin moves to
  1ad4043dde in a separate commit.**
- The lowering no longer adds `"arguments"` to Annex B's exclusions (ordinary functions and generator
  bodies alike). When a function with an arguments object hoists the Annex B `var arguments`, it
  binds the object's slot rather than declaring an `undefined` one. A parameter named `arguments`
  is a parameter name and keeps its value.
- D-447's acceptance check `eval-new-target-and-references` now expects `object+function+function`.

*Eval's variable environment (7: `sm/eval/exhaustive-{fun,global}-normalcaller-direct-normalcode`,
`sm/eval/redeclared-arguments-in-param-expression-eval`, `sm/strict/eval-variable-environment`,
`sm/lexical-environment/{block-scoped-functions-annex-b-eval,var-in-catch-body-annex-b-eval}`,
`eval-code/direct/arrow-fn-…-arrow-arguments`).* D-438's eval-variables object was right; what was
wrong was which names it, the parameters and the caller's environment object each answered for.
Five separate things are modelled:
- **The parameters' environment.** A sloppy inline eval in a parameter list records its `var`s
  (`parameter_eval_vars`). The body's `var` of such a name is a new binding of the body's own
  environment (`undefined`), not the parameters' one that a closure in the list keeps (as D-430 did
  for a captured name). So `q = () => arguments` keeps reading `'param'` beside the body's
  `var arguments = 'local'`.
- **The function's own names, fixed when the body starts.** `EvalVariables::own` lists the
  parameters, `var`s, functions and `arguments`. An inline eval's `var` of a name that is only a
  block's binding (a catch parameter, B.3.5) is not the function's: it is defined on the
  eval-variables object (`CreateMutableBinding`), while its initializer still writes the nearest
  binding, the catch parameter. `x = "g"` after the `catch` then reaches the new `var`, not the
  global.
- **Annex B functions in eval code** declare their `var` on the eval-variables object too:
  configurable, so `delete q` before the block is `true`. This applies unless the function already
  binds the name or a block's `let`/`const`/class lies between.
  `introduces_eval_vars` now counts those names (`eval_var_and_annexb_names`).
- **Eval nested in a function's eval code.** A run-time direct eval called from a function
  (`DirectEval::global` false) lowers its unit with `function_eval` set.
  - Its top level is that function's eval code, not global code, so a literal eval nested there no
    longer publishes its `var`s on the global object.
  - When the outer eval joins the caller's variable environment, the nested one does too: the
    caller's own name through the environment object, a new one on its eval-variables object.
  - A strict outer eval's nested eval is strict, so its `var`s stay its own.
- **The caller's environment object.**
  - It is **sealed** (`jit::eval_direct`): its accessors stand for the caller's declarative bindings
    (a parameter, a `var`, a script's top-level `var`). So `delete x` there is `false`, instead of
    removing the accessor and letting `x` resolve past it to a global.
  - Its names travel in **two groups** split by the marker ` outer`: the caller function's own
    bindings first, then the ones it captures from outside. The unit asks the object twice with
    those disjoint name sets, around the caller's eval-variables object. So a `var y` an eval added
    to the function shadows the script's `y` (it was found behind it), and `delete y` deletes the
    eval's binding.
  - No runtime protocol change: the marker is one more name in the list.

*Measured (test262).*
- **The 24 cases above, at the pin:** 23 pass (all failed at 26ca571). The 24th is the old
  `block-decl-func-skip-arguments` (above), which passes at 1ad4043dde.
- **Regression slices**, local checkout against CI's run at 26ca571 (a regression is a path that
  fails here and passed there):
  - `language/{eval-code,arguments-object,function-code}`, `annexB`, `expressions/yield`,
    `statements/{async-function,generators}`, `staging/sm/{eval,lexical-environment,Function,
    extensions,regress,strict}`, `built-ins/{ThrowTypeError,Function}`: 3,162/3,167. Every target
    case in them passes. The five failures are four realm cases that already failed in CI and the
    pinned `block-decl-func-skip-arguments`.
  - `statements/with`, `global-code`, `expressions/{arrow-function,async-function,
    async-arrow-function,async-generator}`, `statements/async-generator`, `staging/sm/generators`:
    1,822/1,823. The one failure, `async-generator/yield-star-return-then-getter-ticks`, fails in
    CI too and is D-451's.
- **No other case that passed in CI fails.**

*Verified.*
- New acceptance tests, each also under `CRISOL_GC_STRESS`:
  - `function_caller_and_arguments_of_an_active_call_d450`, which also pins `needs_call_tracking`:
    hello world and an `arguments[0]` reader do not track;
  - `mapped_arguments_in_generators_and_async_functions_d450`;
  - `annex_b_function_arguments_replaces_the_arguments_object_d450`;
  - `eval_variable_environment_is_modelled_apart_from_parameters_and_blocks_d450`.
- The acceptance slices `arguments`, `annex`, `generator`, `async`, `dynamic`, `with_`, `direct`,
  `captur`, `closure`, `caller`, `function`, `hoist`, `link`: 115/115, with a fresh `crisol-abi` and
  `CRISOL_REQUIRE_BUILD=1`.
- `cargo test -p crisol-frontend` (the IR corpus is unchanged).
- `cargo fmt --all --check`; `cargo clippy --workspace --all-targets --all-features -D warnings`.

*Size and speed.* Release builds under the release lock, macOS arm64, every build linked from one
archive path (`/tmp/d450-tmp/target-rel/release`):
- **Hello world: 26ca571 2,785,016 → 2,785,016 bytes.**
- A first cut added 320 bytes. `__text` grew 184 bytes, which stayed within the segment's page
  slack. The file grew through `__LINKEDIT`:
  - a named static for the hooks;
  - `is_sloppy_function` moved out of line;
  - the symbol name of `RawVec<Activation>::grow_one`. Identical-code folding keeps the name of
    every folded copy, and the dead `crisol_call_enter` had instantiated it.
- The final version puts the hooks in an extension slot (`CALL_REFLECTION`), so it needs no static
  of its own. It keeps `is_sloppy_function` inline, and keeps the records in a hand-grown buffer
  that needs no `Vec` instantiation and no thread-local destructor.
- **`fib(30)`, runs 2–5:** 26ca571 0.178/0.198/0.200/0.210 s → 0.178/0.176/0.180/0.175 s. A program
  that does not track calls compiles exactly as before.
- **The same program reading `fib.caller`** (so every call records and drops its activation):
  0.193/0.193/0.222/0.201 s before (untracked) and 0.193/0.193/0.211/0.194 s now (tracked). The two
  calls per sloppy call do not show at this scale.

*Not done.* The two limitations noted under `f.caller` above:
- a run-time eval's frames are not skipped;
- `new`, spread calls and `call`/`apply` report `null` as the caller.

No target case needs either.

## D-451

**The last of the whole-corpus failures outside D-450's area: cross-realm defaults and construction
failures, bytes modules, a private field on a namespace, `import()` and tagged templates in an
inline `eval`, an async `yield*` that awaited a `return` twice, a strict assignment resolved before
its right side, `delete a?.b`, `AggregateError`'s `errors`, and SpiderMonkey's `Date.parse`
fallback.**

Status: Accepted

CI's whole-corpus run at 26ca571 passed 53,957 of 54,005 (99.911%). D-450 takes eval variable
environments, mapped `arguments` in generators and async functions, `f.caller`/`f.arguments` and
the `staging/sm/{regress,extensions,lexical-environment}` and eval cases; this takes the rest. The
local test262 checkout is older than CI's pin (tc39/test262@85c7677), so every target case, its
`_FIXTURE`s (the `.bin`, `.json`, `.png` and `.txt` ones byte for byte) and the whole `harness/`
were fetched at the pin into a private root and run there. By root cause:

*Realms (11: the seven `{Function,GeneratorFunction,AsyncFunction,AsyncGeneratorFunction}/proto-
from-ctor-realm*`, `Function/internals/Construct/derived-{return-val,this-uninitialized}-realm`,
`types/reference/get-value-prop-base-primitive-realm`, `sm/Error/AggregateError`).* `$262.
createRealm` was not a one-realm relink: D-400's realms are real (each its own intrinsics, a switch
around every call into another realm), and the four failures had four causes.
- **A realm's intrinsic was found by the address of its `thread_local!` key.** `intrinsic_in_realm`
  looked the cell up in `REALM_CELLS` with `ptr::eq(known, cell)`; a `thread_local!` key is a
  `const`, so `&FUNCTION_PROTOTYPE` written in `create_dynamic_function` was a promoted copy at
  another address and matched nothing — `relink_to_realm_of` silently kept the current realm's
  `%Function.prototype%`. (`&ARRAY_PROTOTYPE` happened to be merged with the table's, which is why
  `Reflect.construct(Array, [], C)` worked.) Cells are now compared by the thread's storage
  (`cell.with(ptr::from_ref)`), here and in the one other key comparison.
- **A derived constructor's construction failure is the constructing realm's error.** `return 1`
  (a `TypeError`) and a `this` never bound (a `ReferenceError`) are raised by `[[Construct]]` after
  the callee's context is gone (§10.2.2 steps 10–12), but crisol checks them in the callee's own
  epilogue, under its realm. The frontend now marks those two messages (`derived_return` sets
  `construct_epilogue`; the message gets a leading U+0001), and the runtime's
  `crisol_throw_type_error`/`crisol_throw_uninitialized` strip the mark and — only once a second
  realm exists, through two new `RealmHooks` entries — remember the error. `cross_realm_call`, the
  switch around a call into another realm, takes the memory on every return and raises a remembered
  failure again in the caller's realm when the call was a construction (`new.target` an object) and
  the failure is what it returned. A `super()` call (`crisol_super_result`) forgets it, so a
  parent's failure a derived body lets through stays the body's error. A `this` read before
  `super()` in the body is still the callee's realm's, as it must be.
- **A string carries the realm that made it.** A string cell links its realm's `%String.prototype%`,
  so `value.test262` on a string made in the other realm missed the current one's. As D-433 did for
  symbols, a named read on a string (`crisol_property_load`, which computed reads reach too) starts
  at the current realm's prototype once a second realm exists — `length` and indices stay its own.
  D-433's symbol check and this one are now one function behind `RealmHooks`
  (`primitive_load_in_realm`), so a one-realm program carries a branch, not either body.
- `AggregateError`'s `errors` was defined non-configurable (`define_hidden`);
  `CreateNonEnumerableDataPropertyOrThrow` makes it configurable (`define_linking`). The array was
  already made in the constructor's realm.

*Bytes modules (5 REFUSED "module graph": `import/import-bytes/bytes-from-{empty,js,json,png,txt}`).*
`import x from './f' with { type: 'bytes' }` (stage 3, with immutable `ArrayBuffer`s) is
`CreateBytesModule`: `export default` a `Uint8Array` over an immutable buffer of the file's bytes.
The graph read every module with `read_to_string`, so a PNG could not load, and `bytes` was an
unknown type. A `bytes` module is now read as bytes and compiled from
`export default new Uint8Array(Uint8Array.fromBase64("…").buffer.transferToImmutable());` — base64
is a third over the file, a string constant like any other, decoded once natively when the module
evaluates, and `transferToImmutable` makes the buffer immutable without a copy. Only a program
that imports bytes names `fromBase64` and `transferToImmutable`, so only it links them.

*A private field on a namespace (1: `import-defer/evaluation-triggers/ignore-private-name-
access`).* `PrivateFieldAdd` asks `? IsExtensible(O)` first (the nonextensible-applies-to-private
proposal); `crisol_private_add` read the object's own extensibility slot, and a module namespace is
a proxy (D-420) whose target is the non-extensible one. A proxy now answers through
`[[IsExtensible]]` — its trap or its target — so adding to a namespace is the `TypeError`, and a
deferred one is not evaluated by the question.

*`import()` in an inline `eval` (1: `dynamic-import/usage-from-eval`).* A literal direct `eval` is
lowered inline (D-387), but its text's `import('./m')` was in no unit's table (the scan did not
read eval text) and the faithfulness check lowered it with no importer, so the eval fell to the
run-time compiler, which refuses `import()`. The scan (`scan_program`) now also reads the text of a
literal `eval` that mentions `import` and adds its `import()` specifiers to the unit's, and the
check lowers the text as the importing unit's (`lower_eval_unit`'s new `importer`).

*Tagged templates in an inline `eval` (1: `tagged-template/cache-eval-inner-function`).* Each
evaluation of eval code parses it anew, so its tagged templates are new Parse Nodes and new
`[[TemplateMap]]` entries each time — but one site within that evaluation, its nested functions
included. The inline lowering numbered sites once, at build time. An inline eval with tagged
templates now makes, on entry, a table of `undefined`s — one per site, so no read reaches
`Array.prototype` — bound to a hidden lexical name (`" templates"`) its functions capture like any
binding; a template there is cached at its site's index in that table instead of the realm's
registry. No new operation: the table is an ordinary array, read and written with `ComputedLoad`/
`ComputedStore`. An eval without tagged templates is lowered as before.

*Async `yield*` and `return` (1: `async-generator/yield-star-return-then-getter-ticks`).* A
`return(v)` resuming an async generator at a `yield` is awaited by the runtime before the body
resumes (`AsyncGeneratorUnwrapYieldResumption`, D-423); `yield*`'s return branch awaited it a
second time before `GetMethod(iterator, "return")` — one extra `then` lookup and a tick. Removed.

*A strict assignment to an undeclared name (1: `identifier-resolution/assign-to-global-undefined`).*
`x = (this.x = 5)` in strict code with `x` declared nowhere is a `ReferenceError`: the reference is
resolved — unresolvable — before the right side makes the property, and `PutValue` throws after
it. The strict global store checked for the property only when storing. Now, for a strict `x = v`
whose name no declaration binds and whose right side is not inert, the lowering reads the global
object's **shape** first (`UnaryOp::GlobalShape` → `crisol_global_shape`, one field read), runs
the right side, and stores with that shape in hand (`Op::GlobalStore`'s new `resolved` operand →
`crisol_global_store_resolved`). A shape never changes once made and every property added makes a
new one, so an unchanged shape means nothing was added and the name resolves now exactly when it
did then: a writable own data property is written in place with one lookup (the old strict store
made two), and anything else goes to the old strict store, which still throws for a name the right
side deleted. A changed shape is asked whether it had the name (`Shapes::id` + `lookup` on the old
shape); one that did not is the `ReferenceError`. A first version asked `HasProperty` before the
right side (`crisol_in`) and then branched: correct, and 1.85× slower on a strict loop assigning an
undeclared global; reading the shape twice was still 1.37×. "Inert" is a right side that runs no
code of the program's: a literal, a template without substitutions, a function or arrow, a binding
that resolves to a slot, `undefined`/`NaN`/`Infinity`, and arrays and plain objects of those. Sloppy
code, a declared name and `x = 1` lower exactly as before. Two new runtime symbols,
`crisol_global_shape` (through `UNARY_SYMBOLS`) and `crisol_global_store_resolved`, each in
`runtime_symbols()`, `SYMBOLS` and the JIT table.

*`delete a?.b` (1: `sm/expressions/optional-chain`).* `delete` of an optional chain evaluated the
chain and answered `true` without deleting. It now evaluates the chain's object with the chain's
short-circuits and deletes the last member (`delete_chain`), answering `true` when a `?.`
short-circuits.

*SpiderMonkey's `Date.parse` fallback (2: `sm/Date/{non-iso,two-digit-years}`).* §21.4.3.2 lets a
string outside the Date Time String Format be read "with any implementation-specific heuristics";
crisol read only its own printed forms. A scan with SpiderMonkey's rules (`parse_heuristic`,
reimplemented here, over bytes, from the rules of SpiderMonkey's `ParseDate` in `jsdate.cpp`) now
reads: a dashed date with one-digit fields or an unpadded year and a
space before the time (`1997-3-8 1:1:1.5`, `+001997-3-8 11:19:20`), and never a `T` after one;
`m/d/y` and `y/m/d` with a two-digit year (under 50 is 20yy, else 19yy) and 13 to 31 first refused
as ambiguous; a written month before, between or after the numbers (`may 1 99`, `1 99 may`,
`1999 may 1`); `AM`/`PM`; `GMT±h[:mm]`, `±hhmm`, `Z`, `UT`/`UTC`/`GMT` and the four US zones; a
weekday, commas and parenthesised comments ignored. With it, `parse_fallback` is the format, then the
heuristics — which read this engine's printed forms too, and read `may 1 0` as the year 2000 as
`5/1/0` is, where the printed-form reader takes `0` literally — then the printed forms. A year
written with four digits or more is taken as written (`-0001`, as `toString` prints it); a shorter
one is fixed up. Local time is UTC here (`date.rs`), so no fallback string is read as local.

It is **link-on-use**: `crisol_enable_date_heuristics`, an `EXTENSIONS` entry linked when the program
names `Date` (only `Date` builds a date from a string), installs it in a new extension slot
(`DATE_HEURISTICS`, through a `date_parse` field of `ExtensionHooks` rather than a static of its own,
which cost hello world a symbol-table entry); without it `Date.parse` is exactly what it was —
`NaN` for anything else, which the specification allows too. `parse` itself is unchanged
(`parse_iso`/`parse_printed` are `#[inline(always)]` so the second caller does not outline them into
every binary).

*Not taken: `sm/generators/iteration`.* With its one mapped-`arguments` case (`g14`, `arguments[0] =
…` in a sloppy generator then `yield a`) removed, the file passes; that case is D-450's mapped
`arguments` in generators, left to it.

*Size.* Release hello world (`print("Hello, world!")`), macOS arm64, both linked from one archive
path (`/tmp/d451-tmp/target-rel/release`) under the release lock: 26ca571 2,785,272 → 2,785,272
bytes. Base's `__TEXT` had 140 bytes of slack before its next 16 KB page, so this was measured per
symbol, not only per file. The first version grew the file by 17,568 bytes: the `Date` heuristics in
every binary, the construction-failure memory in `crisol_construct_result`, and a `Vec<char>`
collection the heuristics shared with the regexp parser, which outlined it. Now the heuristics are
an extension (above) over bytes; the realm-only work sits behind `RealmHooks`; `crisol_construct_result`
is untouched; `__text` is +68 bytes, inside the slack, and no symbol is added to hello world.

*Run time.* Release, macOS arm64, 20,000,000 iterations, seven interleaved runs, 26ca571 → this:
sloppy `g = g + i` with `var g` 447–531 → 433–527 ms (unchanged); strict `g = i` on a
`globalThis.g` (inert, the old store) 3,562–4,179 → 3,559–4,223 ms (unchanged); strict `g = g + i`
on a `globalThis.g` (the new resolved store) 4,729–5,245 → 3,825–4,553 ms, about 20% faster: the
store's one lookup more than pays for the shape read.

*Verified.* Every target case, from a root fetched at the pin 85c7677 and again at CI's new pin
1ad4043 (the 34 files and the whole `harness/` are byte-identical between the two): 24/25 pass at
both (were 0; the one left is `sm/generators/iteration`, D-450's). Regression runs against the local
checkout on the final build, compared with CI's run at 26ca571: `built-ins/{Function,
GeneratorFunction,AsyncFunction,AsyncGeneratorFunction,Date}` and `staging/sm/Date` 1,225/1,225;
`language/{import,expressions/dynamic-import,expressions/tagged-template,statements/async-generator,
identifier-resolution}` 1,476/1,476; every case naming `createRealm` (282) with
`expressions/{delete,optional-chaining}`, `NativeErrors/AggregateError`,
`staging/sm/{PrivateName,expressions,Error,generators}`, `statements/class/subclass` and
`private-class-field-on-nonextensible*` 588/589 (`iteration`); `expressions/assignment` and
`annexB/built-ins/Date` 511/511. **No case that passed in CI fails.** New acceptance tests
`realms_default_prototypes_and_construction_failures_d451`,
`global_resolution_optional_delete_and_eval_templates_d451`,
`date_parse_falls_back_to_browser_heuristics_d451` and
`bytes_modules_deferred_namespaces_and_eval_imports_d451`;
`link_on_use_built_ins_follow_the_names_a_program_uses` counts the new extension; the acceptance
tests matching realm, date, template, global, class, import, module, async, private, delete,
optional and strict (108); `cargo test -p crisol-frontend` (the IR corpus is unchanged);
`cargo fmt --all --check`; `cargo clippy --workspace --all-targets --all-features -D warnings`.

*Not done.*
- `sm/generators/iteration`: its `g14` writes `arguments[0]` in a sloppy generator and yields `a` —
  mapped `arguments` in generators, D-450's.
- A construction failure is re-raised in the constructing realm only at the boundary of a
  cross-realm *construction*. A derived constructor that fails inside the body of a constructor
  called from another realm, uncaught there, is re-raised in the outer caller's realm rather than
  left as the body's error. Forgetting it at every construction in one realm
  (`crisol_construct_result`) would be exact, but cost every binary 48 bytes; it waits for a
  cheaper place.
- ~~`crisol_global_store_strict` still asks for an *own* property where `SetMutableBinding` asks
  `HasProperty`~~ — fixed after the merge: both strict stores walk the global object's prototype
  chain (`chain_has`), so `'use strict'; toString = 1` writes the global object
  (`strict_assignment_to_an_inherited_global_resolves`).

## D-452

**RegExp buffer boundaries: `\A`, `\z` and `\Z` are assertions in the Unicode modes, built from what
the engine already has, and stay identity escapes outside them; in a Unicode mode a `lastIndex`
between the halves of a pair starts the match at the pair; and `Array.prototype.sort` of a length of
one touches nothing.**

Status: Accepted

CI's test262 pin moves from 85c7677 to 1ad4043dde, six upstream commits. Every new or changed case
in them was fetched at 1ad4043dde with the whole `harness/` (and `harness/sm/`) into a private root,
`/tmp/d452-t262`, laid out like a checkout: 17 new cases, two modified ones and `features.txt`.
`features.txt` gains `regexp-buffer-boundaries` among the proposals. The runner parses a case's
`features` but never skips on them, so those cases simply run.

*Buffer boundaries (proposal-regexp-buffer-boundaries; 11 new cases).* In vendored `regress`'s
`consume_term`, with `u` or `v`, `\` followed by `A`, `z` or `Z` is an Assertion (marked `crisol:`):
- `\A` holds where `EndIndex` is 0 and `\z` where it is the input's length, whatever `m` says. That
  is exactly `^` and `$` without multiline, so they are those anchors with `multiline: false`. A
  pattern led by `\A` gets the start-anchored search for free.
- `\Z` holds at the end, before a final `LineTerminator`, or before a final `<CR><LF>` (so also
  between them). It is the lookahead `(?=\r\n\z|[\n\r  ]\z|\z)` built as IR. A first cut
  gave it its own instruction, executed by both backends: that grew hello world's `__text` by 956
  bytes, since every input type monomorphises the backtracker. The composed lookahead adds nothing
  to the matcher. A lookahead runs forwards even inside a lookbehind, which is what the
  `(?<=x\Z)` cases need.
- None takes a quantifier, unlike a lookahead in Annex B: `\A*`, `\z{1}`, `\Z??` are SyntaxErrors.
- `[\A]` is still a SyntaxError in a Unicode mode. Outside the Unicode modes the escape is untouched,
  so `/^\A$/` matches `"A"` (Annex B's `SourceCharacterIdentityEscape`).
The literal check at compile time (D-367) uses the same parser, so `/\A/u` builds and `/\A*/u` is
an early error.

*`lastIndex` between the halves of a pair (4 cases).* `RegExpBuiltinExec` now matches against the
code points of the string and starts at the one `lastIndex` falls in. So with `u` or `v`, a
`lastIndex` on a trail surrogate that follows a lead starts the match at the lead, sticky included;
`index` and the `d` indices report the lead, and `lastIndex` ends after the pair. Crisol did the
opposite on purpose: `run_pattern` moved such a `lastIndex` *past* the pair. That bump is gone.
`JsRegExp::exec_units` steps back to the lead instead (`mid_pair`), for any string, not only
well-formed ones, since a pair is a pair either way. The text path's `byte_of_code_unit` rounds down
to the character's start rather than up. A non-Unicode pattern still starts on the trail.

*`Array.prototype.sort` (1 case).* Step 4, "if length ≤ 1, return obj", comes before
`SortIndexedProperties`, so a length of one reads and writes no element.

*`number-zero-sign`* (`0 * -5`, `-5 * 0`) already passed; nothing changed.

*Modified cases.* `unicode_restricted_identity_escape_alpha.js` and `sm/RegExp/unicode-disallow-
extended.js` now treat `\A`, `\z`, `\Z` as valid in `u` mode. Their old versions, in the older local
checkout, are the only two slice failures below and are superseded at the pin.

*Measured (test262).*
- **The 19 new or modified cases at 1ad4043dde: 19/19 pass.**
- **Regression slices**, local checkout (older than the pin) against CI's run at 26ca571:
  `built-ins/RegExp`, `annexB/built-ins/RegExp`, `staging/sm/RegExp`,
  `built-ins/Array/prototype/sort`, `language/expressions/multiplication` (the substring filter also
takes in the 17 `RegExpStringIteratorPrototype` cases): 2,145/2,147. The two failures are the old
versions of the two modified files; their versions at the pin pass. The
  five cases CI ran there but the local checkout lacks (`sort/delete-holes` and four
  `RegExp/unicodeSets/*-ignorecase`) were fetched at the pin: 5/5. No case that passed in CI fails,
  apart from the two superseded files.

*Verified.*
- New acceptance tests `regexp_buffer_boundaries_d452` and
  `regexp_last_index_mid_pair_and_short_sort_d452`.
- The acceptance slices `regex`, `regexp`, `sort`, `surrogate`, `sticky`, `last_index`, `unicode`,
  `match`, `replace` and `split`: 68/68, with a fresh `crisol-abi` and `CRISOL_REQUIRE_BUILD=1`.
- `cargo test -p crisol-builtins`; vendored `regress`'s own tests (`cargo test --manifest-path
  vendor/regress/Cargo.toml`, in a private target dir); `cargo fmt --all --check`; `cargo clippy
  --workspace --all-targets --all-features -D warnings`.

*Size and speed.* Release builds under the release lock, macOS arm64, every build linked from one
archive path (`/tmp/d452-tmp/target-rel/release`):
- **Hello world: 25f0143 2,801,784 → 2,801,720 bytes.** `regress` is linked into every program. The
  dedicated-instruction version was 2,801,880 bytes.
- **A regexp-heavy loop** (60,000 rounds of a global `exec` over e-mail addresses, a `\p{L}+/gu`
  scan of text with astral characters, an anchored `test` and a global `replace`), five interleaved
  runs: 25f0143 1.30/1.33/1.26/1.26/1.26 s → 1.26/1.25/1.26/1.25/1.24 s.

*Not done.* Nothing that a case needs.

## D-453

**M13's benchmark: ten programs in `bench/js`, built by a release crisol and run against QuickJS and
Node.js by `bench/run.py`, in a dispatch-only workflow (`bench.yml`) on Linux x86-64 and macOS
arm64. It only measures. The numbers decide §7's M13 kill criterion and which of §M13's three call
optimisations comes first.**

Status: Accepted (method). Results pending: see the placeholder below.

§M13 makes a QuickJS comparison unconditional *inside* the milestone, because §7's second kill
criterion fires right after it: "if AOT output is not at least 2x QuickJS on representative
application code, the compiler is not earning its complexity." Nothing measured that before this
entry. The work is measurement only. No compiler or runtime code changes here.

*The programs.* Plain scripts with no `require`, `import` or I/O. Each is deterministic (an
xorshift generator where it needs data, never `Math.random`) and prints one line: its name and an
int32 checksum. That way no float formatting can differ between engines, and the three outputs
can be compared byte for byte before any timing counts.
- `hello`: startup only.
- `calls`: recursion (`fib(25)`), closures over mutable state, a callback passed to a higher-order
  function, chained method calls, `forEach`/`reduce`. The uniform call convention is the main
  suspect, so this one is the call path.
- `objects`: a small class allocated per step with a getter, a three-level `extends` hierarchy
  dispatched polymorphically, same-shape literals read and written by name, and computed keys
  (§3.4).
- `arrays`: `push`/`pop`, `map`/`filter`/`reduce`/`sort` with a comparator,
  `slice`/`reverse`/`concat`, `some`/`every`/`findIndex`, and a dense indexed loop.
- `strings`: `+=`, `slice`, `indexOf`, template literals, `split`/`join`, `toUpperCase`,
  `charCodeAt` hashing.
- `numeric`: a sieve, `Math.imul` hashing, a Mandelbrot grid (float arithmetic, counted in
  integers), a matrix multiply on nested arrays.
- `regexp`: `exec` with groups, `test`, global `replace` with a string and with a function,
  `split`, `matchAll`.
- `json`: `stringify` and `parse` of a 2,000-item document, then a walk over it.
- `collections`: `Map`/`Set` with number and string keys: set, get, delete, iterate.
- `alloc`: binary trees built and dropped around a long-lived one, plus a million short-lived
  objects. This is GC pressure.

Each program has one `const SCALE = n;`, sized so Node.js takes about 0.15–0.6 s on an M-series
laptop and QuickJS about 1–2 s. Node.js's own figure is mostly startup at this size. Sizing to
"0.2–2 s on Node" would have put QuickJS, the engine the criterion is about, at 10–60 s a run. The
driver's `--scale` replaces every program's `SCALE` for a smoke run, and the report says so.

*Printing.* crisol and QuickJS have `print`, and Node.js has only `console.log`, so every program
ends with `const log = typeof print === "function" ? print : console.log;`. `crisol build` also
prints a script's completion value, which is `undefined` after that final call. The driver drops
exactly one trailing `undefined` line from crisol's output and changes nothing else.

*The driver (`bench/run.py`).* Python, standard library only, because a bare runner has it and
this is orchestration rather than product code. For each program:
1. `crisol build`, timed. This is compile plus link, with the release `crisol` and the
   `libcrisol_abi.a` next to it. The binary's size is recorded too.
2. One run on each engine, and the three outputs must be identical. A mismatch, a crash or a
   timeout marks the program and skips its timing. The run as a whole then exits non-zero, so a
   wrong answer cannot be reported as fast. This run also serves as the warm-up.
3. `--runs` timed runs (default 5), round-robin across the engines, so drift on a shared runner
   lands on all three alike.
Wall time comes from `perf_counter` around the child. Peak RSS comes from the child's own `rusage`
through `wait4`, which is the figure `/usr/bin/time -v`/`-l` prints, without parsing two output
formats. The report gives median and minimum wall time, peak RSS, speed-up (the other engine's
median ÷ crisol's, so above 1 means crisol is faster) against QuickJS and against Node.js, and the
geometric mean of each speed-up over every program except `hello`. It goes to
`$GITHUB_STEP_SUMMARY`, and to `results.json`, `results.tsv` and `summary.md` in the uploaded
artifact.

*The workflow (`.github/workflows/bench.yml`).* `workflow_dispatch` only, with inputs `runs`,
`only` and `scale`. Each run is a thin-LTO release build plus about 150 engine runs per platform,
which is the wrong cost for every push. The two jobs are Linux x86-64 on `ubuntu-24.04` and macOS
arm64 on `macos-15`. Both images are pinned rather than `-latest`, so a roll cannot move numbers
that are meant to be compared. Each job has `continue-on-error` and `fail-fast: false`, so a
starved macOS queue does not hold up or cancel the Linux table. Node.js is pinned to 22.15.0
through `actions/setup-node`. QuickJS is Bellard's 2026-06-04 release, built from the tarball and
checked against its SHA-256 (`b376e839…70ad2a`), not a distribution package whose version floats
with the image. The toolchain and cache follow `ci.yml`, with a cache key of its own because
`target/release` shares nothing with the debug tree. A cached `libcrisol_abi.a` is deleted before
the build, for the reason `ci.yml` gives. `ci.yml` is unchanged.

*What the numbers will decide.*
- **§7, after M13.** Read the geometric-mean speed-up against QuickJS, and the per-program column
  for the "representative application code" programs: `objects`, `arrays`, `strings`, `json`,
  `collections`. At 2x or more, M13 has earned its complexity. Below 2x, §7 says re-evaluate (an
  embedded interpreter, with the UI engine as the differentiator) rather than tune past it.
- **Which call optimisation comes first.** If `calls` (and `objects`' dispatch) is where crisol
  falls furthest behind QuickJS, take §M13's three optimisations in their written order. Removing
  the `crisol_closure_code` call costs nothing to try. If another program is the outlier, the
  call path is not the bottleneck, and this entry's results should say what is.
- **Startup and size.** `hello` and the binary-size column are the AOT claim's other half: a native
  binary should start faster than either engine.

*Observed while building the suite (not a measurement).* A debug crisol (`opt-level = 1` runtime)
on this Mac matched Node.js and QuickJS on every program: at `SCALE = 1` for all ten, and at the
committed scale for all but `collections`. That run was not timed for the record. Two things from
it are worth checking against the release numbers:
- `collections` took about 15 s at `SCALE = 1`, against QuickJS's 0.08 s. That is roughly 20 times
  the gap seen on every other program.
- Cranelift is never given an `opt_level` (`compiler/codegen/src/lib.rs` sets only `is_pic` and
  `preserve_frame_pointers`), so program code is generated at Cranelift's default, `none`.

*Results.*

> **PLACEHOLDER: to be filled from the first CI run of `bench.yml`.** Record the run URL, the commit,
> both platforms' tables (median/min wall, peak RSS, compile time, binary size), the two geometric
> means, and the verdict against §7's 2x. Then name the call optimisation, or the other bottleneck,
> that the numbers point to.

## D-454

**A nightly test262 regression run: the whole corpus at upstream's latest, compared case by case with
the last green run, and a report that says at which step each failing case stopped.**

Status: Accepted

With the whole corpus at 100% (54,022/54,022 at `23e7ee0`), what is left to guard is drift — a crisol
change that breaks a case, or a test262 change crisol does not meet yet. Both need a run that happens
without anyone starting it, and a report that can be acted on without re-running anything.

- **Scheduled.** `ci.yml` has `schedule: cron '0 21 * * *'` (02:30 IST). It runs only the whole-corpus
  jobs (48 shards) — the platform matrix, MSRV, mobile and the sampled test262 job skip on `schedule` —
  in a concurrency group of its own, so a merge to `main` and the nightly cannot cancel each other.
- **Upstream's latest, resolved once.** `whole-plan` turns `test262_ref` (empty = `main`) into one SHA;
  every shard checks it out, and it is in the artifact as `test262-ref.txt` (the hand-moved pin is gone).
- **Against a baseline.** `whole-plan` picks the newest *successful, complete* whole-corpus run
  (nightly or dispatched) whose artifact has not expired. A run of only some shards uploads its result
  as `test262-partial`, so it can never be the baseline. The nightly **skips itself** when crisol's
  commit and test262's commit are both what the baseline measured.
- **The report** (`tools/test262_report.py`, in `whole-total`) classifies every case that does not
  pass by why it is new — `regression` (passed before, the test262 file unchanged: a crisol change),
  `upstream-changed` (test262 modified or renamed it), `new-upstream` (test262 added it),
  `still-failing`, and `missing` (in the baseline, absent now, not deleted upstream: a lost shard) —
  using `git diff --name-status -M` between the two test262 SHAs, and lists the crisol commits in
  between. Each row has the case (linked at the exact test262 SHA), outcome, **step**, milliseconds,
  **shard** and the whole detail, then how to reproduce it locally and as a one-shard CI run. It goes
  to the step summary (150 rows per class) and, complete, to the `test262-report` artifact
  (`report.md`, `failures.tsv`). Any non-pass or missing shard fails the run, which is what makes the
  nightly's red mean something.
- **The step, recorded at the source.** `cli/tests/test262.rs` writes three more columns per case:
  the step the case reached (`harness`, `parse`, `compile`, `link`, `run`, `throw`, `async`,
  `timeout`, `oom`, `signal`, `exit`, `spawn`), its milliseconds, and the whole detail — the full
  uncaught message rather than the eight-word shape the ranking groups by, the compiler's whole
  error, the linker's last line, and for a crash the signal name or exit code with stderr's last
  lines. A `CRASH` used to carry no reason at all. The first three columns are unchanged, so every
  existing reader of `all.tsv` still works; `whole-total` adds the shard as a seventh.

*Verified.* The report on the two complete runs on record: `23e7ee0` against `26ca571` is green
(48 fixed); the reverse, with shard 37 marked missing, is red with 48 regressions, the 17 upstream
additions as missing and the shard named. The runner's new columns on a synthetic corpus: an
assertion (`throw`, whole message), a negative parse case that parsed (`parse`), a wrong runtime error
(`throw`, expected vs thrown), an async failure and an async case that never finished (`async`), an
infinite loop (`timeout`, killed after 3 s) and a syntax error (`parse`, the parser's message).
`actionlint` on `ci.yml`: nothing new.

## D-455

**`Map` and `Set` find a key through a hash index kept in the backing array's own byte store, so
`get`, `set`, `has` and `delete` take constant time on average instead of scanning every entry;
BigInt keys compare by value; and the set methods build their result in a real set.**

Status: Accepted

`find_entry` scanned the backing array (D-386) on every access, so n insertions cost O(n²), and the
specification asks for access that is sublinear on average. The `collections` benchmark (M13's
`bench/js/collections.js` at `SCALE = 1`) took about 30 s here, where QuickJS takes 0.08 s.
`runtime/builtins`' `JsMap`, which has a `HashMap` index, is used only by its own tests. Nothing
compiled reaches it.

*Where the index lives.* A backing array is an array cell, and its `bytes` field, which
`ArrayBuffer`s, BigInts and lone-surrogate strings use, is otherwise empty. Once the array holds
`INDEX_MIN_ENTRIES` (8) entries, live or tombstoned, that field holds an open-addressed table of
little-endian `u32`s. A bucket holds 0 when empty, or an entry's ordinal (element index ÷ stride)
plus one. Three things follow:
- **No new heap object and no collector allocation.** The table is a Rust allocation that
  `Heap::set_bytes` swaps in and `write_bytes` updates, so `set`/`add` still never collect, and no
  argument needs rooting that did not before.
- **Nothing new to trace.** The table holds numbers, not references, so a key is kept alive only by
  its entry, as before. Nothing in the table can dangle: the collector never moves a cell (D-433),
  and an entry's key stays in the array until the entry is deleted.
- **Smaller collections are unchanged.** They have no table and are still scanned, which is as fast
  for a handful of keys.

Two heap methods were added: `with_elements_and_bytes`, which reads the entries and the table in
one borrow, and `set_bytes`.

*The hash (`key_hash`) follows SameValueZero.* Numbers hash by value: both zeros hash as `+0`,
every NaN hashes alike, and the integer 1 and the double `1.0` hash alike (all numbers are doubles
here anyway). Strings hash by their stored WTF-8. A lone surrogate is therefore its own key, as
D-395 made it, and equality is still `same_string`. BigInts hash by their two's-complement digits
with redundant sign bytes trimmed. Objects, symbols, booleans, `undefined` and `null` hash by their
bits. The bytes are mixed eight at a time and finished with murmur3's `fmix64`, so a bucket taken
from the low bits of a handle, which are its slot number, still spreads.

*Keeping the table right.*
- **Append** (`index_appended`) writes the new ordinal into the first free bucket along the probe.
  The table is rebuilt at 2× the entry count (a power of two, at least 16 buckets) when the array
  first reaches 8 entries, or when the entry count (tombstones included) would pass three-quarters
  of the buckets. That count is an upper bound on occupied buckets, so a probe always ends at an
  empty one.
- **Delete** writes nothing to the table. The tombstoned entry's bucket stays, a probe steps past
  it because `EMPTY` matches no key, and the next rebuild drops it.
- **Compaction** renumbers the entries, so the fresh array gets a table of its own
  (`reindex_entries`).
- **`clear`** installs an empty array, which has no table.
- In both of those cases the forwarded old array's table is dropped with its entries, so a cursor
  still on it costs what it did before.

Iteration never reads the table, so liveness, forwarding, deletions, additions and `clear` during
iteration are exactly as D-386 had them.

*The lookup before an insert returns the key's hash* (`locate_entry`), and `append_entry` takes it,
so a string key is hashed once per `set`.

*BigInt keys compare by value.* The scan compared a BigInt by handle, so
`new Map([[1n, "a"]]).get(BigInt(1))` was `undefined`, against SameValueZero. `KeyProbe` compares
trimmed digits, which matches the hash.

*The set methods* (`union`, `intersection`, `difference`, `symmetricDifference`) collected their
result in a `Vec`. They tested membership with a linear `list_has`, and re-rooted the whole list
around every call into the set-like. Both were quadratic. They now build the result in a real
`Set`, rooted once, through `set_store` and `set_remove`. The result's order is unchanged: a removal
followed by an addition appends, as the specification's list does. The branch taken by `size`, and
each call made to `has`, `keys` and `next`, are unchanged too. `build_set` uses the same insert.
`WeakMap`/`WeakSet` already had their own hash table (D-433) and are untouched. `Map.groupBy` goes
through `Map.prototype.set` and gets the index for free.

*Memory.* Four bytes per bucket, with between 2× and 2.67× as many buckets as entries (tombstones
included) between rebuilds. That is 8 to about 11 bytes per entry, against the 16 bytes (Map) or 8
bytes (Set) the entries themselves take before `Vec` slack. Collections under 8 entries pay
nothing. For example, 200,000 map entries add a 2 MiB table (524,288 buckets) to about 3.2 MB of
entries.

*Size and speed.* Release builds under the release lock, macOS arm64. Both trees were built from one
source path and one target directory (`/tmp/d455-base`, `/tmp/d455-rel`):
- **Hello world: f7f87e6 2,801,624 → 2,801,608 bytes.** Every new function is reached only from the
  `Map`/`Set` natives, so a program that does not name them does not grow.
- **`collections.js` at `SCALE = 1`:**
  - Release: 28.45/29.01/32.87 s → 0.61/0.64 s, plus a first, cold 2.59 s.
  - Debug (the dev profile is optimised): 30.1 s user → 0.83–0.87 s.
  - Output identical (`collections 222754260`).
- **`SCALE = 20`, release:** 14.97 s (not run before, which would have taken about ten minutes).

*Verified.*
- New acceptance tests:
  - `collection_keys_hash_on_same_value_zero_d455` covers `−0`/`+0`, NaN, equal strings built
    separately, lone surrogates against U+FFFD and the pair, BigInts, identity keys, and a small
    collection that still scans.
  - `collection_iteration_is_live_over_the_hash_index_d455` covers deleting and adding during
    `forEach`, `clear` during `for…of`, an iterator held across compaction, and lookups after
    churn, compaction and `clear`.
  - `set_methods_and_group_by_over_the_hash_index_d455` covers every set method in both `size`
    branches, a set-like that yields `-0`, and both `groupBy`s.
  - `collections_with_many_entries_stay_fast_d455` covers 200,000 inserts, 600,000 lookups and
    100,000 deletes, 200,000 string adds, set methods on 50,000 elements, and a 1,000-group
    `groupBy`. It runs without GC stress (`check_once`).
  - The expected outputs come from Node 22. Every test except the last also passes under
    `CRISOL_GC_STRESS=1`.
- The acceptance slices `d455`, `map`, `set`, `collection`, `group` and `weak` pass: 58/58.
- test262 with `CRISOL_TEST262_SCOPE=all` over `built-ins/{Map,Set,WeakMap,WeakSet}`,
  `built-ins/Object/groupBy` and `built-ins/Map/groupBy` passes 849/849, including the
  Map/Set iterator prototypes.
- The full acceptance suite (`CRISOL_REQUIRE_BUILD=1`) passes, 667/667. 624 passed in one run.
  The other 43 failed only to link, when another job filled the disk (`errno=28`), and passed
  when re-run with the same test binary.
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features -D warnings`
  and `cargo doc --workspace --no-deps --all-features` with `-D warnings` are clean.

*Not done.*
- `collections.js` at `SCALE = 20` is still about 10× QuickJS. What remains is no longer the
  lookup: it is the per-call native dispatch, the `[k, v]` pair each `for…of` step allocates, and
  the string concatenation that builds keys.
- The table is rebuilt by rehashing every live key, which for long string keys means rereading
  them. Storing each hash beside its ordinal would avoid that at twice the table's memory.

## D-457

**M14 starts: a differential harness that runs each program through crisol's AOT path, the dev-mode
engine and Node and compares what they print; a seeded generator of deterministic programs; a
hand-written corpus; and a CI workflow of its own. The dev-mode leg is a standalone QuickJS until
`crisol dev` exists, and its divergences are reported, not failed on.**

Status: Provisional (the dev-mode leg changes when the `rquickjs` bridge lands, M17)

*Where it lives.* `cli/tests/differential.rs` is the harness, an integration test of `crisol` like
`test262.rs`, because the AOT leg is `crisol::build::build_script` called in-process. The data is
under `tests/differential/`: `corpus/*.js` (47 programs, one feature area each), `runners/node.js`
and `runners/quickjs.mjs`, and `known-divergences.txt`. The generator is
`tests/support/jsgen.rs`, included by `#[path]` the way the test262 metadata parser is, so it needs
no crate of its own. It is off unless `CRISOL_DIFFERENTIAL=1`, skipping cleanly without a `node` or
a runtime archive; `CRISOL_REQUIRE_DIFFERENTIAL=1` turns either absence into a failure, as
`CRISOL_REQUIRE_TEST262` does. Opt-in rather than on whenever `node` is found, because every GitHub
runner has a `node`, so the four-platform matrix in ci.yml would have started compiling and linking
fifty programs on Windows on the strength of a harness only ever run on macOS. It widens to the
matrix once it has a record on Linux.

*The dev-mode leg.* There is no dev mode to call. `crisol dev` and `crisol run` print
"unimplemented", `runtime/interp` is a five-line stub, and `rquickjs` is not a dependency. Adding the
bridge is M17's work. So the leg is a standalone `qjs` running `runners/quickjs.mjs`: the engine
`rquickjs` embeds, so what QuickJS and Node disagree about is found now rather than when the bridge
lands. Its divergences are printed and do not fail the run, since they are QuickJS's and nothing in
this repository can fix them. AOT divergences fail it. When `crisol dev` can run a file, the leg
becomes `crisol dev` and the D-03 rule applies to it in full: any AOT/interpreter divergence is a P0.
`qjs` was not run locally, because building QuickJS from source on this machine was refused, so the
runner's first execution is CI's (Ubuntu 24.04's `quickjs`, 2021-03-27).

*What is compared.* Every leg runs the program as an ECMAScript **Script** (Node through
`vm.runInThisContext`, QuickJS through `std.evalScript`), so top-level `var` and functions are
global bindings everywhere. The runners reproduce crisol's entry protocol rather than the reverse:
- `print(value)`, one argument, one line: primitives by `ToString`, a BigInt with `n`, anything else
  `[unprintable]` (crisol's `crisol_print` says why it cannot; normalised to the short form).
  `console` is not ECMAScript and crisol has none.
- An uncaught throw is `uncaught: <description>` on stderr and exit status 1, reported after the
  microtask queue drains (crisol's entry drains, then checks). Only the description's **leading
  kind**, the text before the first `": "`, is compared, because engine error messages are
  implementation-defined and differ between every pair of engines. Programs that care about a
  message catch and print it.
- **The completion value is dropped.** crisol's entry prints its program's result as a last line,
  and a Script's is always `undefined`. The first run had the runners print the completion value
  too, and all five completion programs in the corpus diverged on it. That line is host output, not
  language: what a host does with a Script's completion value is up to it. A completed AOT run loses
  its last line and the runners print nothing.
- A crisol parse error counts as `uncaught SyntaxError`; any other build failure is its own ending,
  `refused`.
A divergence reports both endings and a minimal line diff (LCS, two lines of context, `-` the
reference). The program and its diff go to `target/tmp/differential-failures/`.

*Known divergences.* `known-divergences.txt` lists programs expected to diverge on the AOT leg, each
with its reason. They are expected, not skipped: a listed program that starts agreeing fails the
run until it is taken off, so the list only shrinks on purpose.

*The generator.* SplitMix64, written out, so a seed's program depends on `jsgen.rs` alone. A program
is four to nine independent block-scoped snippets drawn from seventeen kinds (arithmetic over edge
numbers, int32 conversions, strings, number formatting, arrays and sorting, object key order and
JSON, closures, classes with private and static members, control flow, exceptions with engine-raised
errors, recursion, `Map`/`Set`, generators and iterators, destructuring and tagged templates,
promise and `async` ordering, BigInt, property descriptors). Eight percent end in an uncaught throw.
It is typed, so an expression only reads a variable of a kind it can use without throwing. It
avoids what the specification leaves open: implementation-approximated maths (`sin`, `exp`,
non-integer or negative `**`), host APIs, error messages, `toLocale*`, `toString(radix)` of
non-integers, inconsistent sort comparators. A program's first line names its seed and the command
that reruns it. `the_generator_is_deterministic_and_its_programs_parse` runs without any engine on
every `cargo test`: 300 seeds, each reproducible and distinct, each parsed by the frontend.

*CI.* `.github/workflows/differential.yml`, not a job in ci.yml. It needs triggers ci.yml lacks: a
nightly run with a moving seed, which is what makes the generator a fuzzer, and dispatch inputs for
seed and count. It also installs a Node and a QuickJS no other job wants. Being Linux-only and
self-contained, it can go red, rerun or be cancelled without touching ci.yml's matrix and its
whole-run concurrency group. Pushes and pull requests use seeds 1..=300 so a red run belongs to the
commit; the nightly run takes 1,000 from `1000000 + run_number × 1000`. Every binary also runs under
`CRISOL_GC_STRESS=1`. Ubuntu 24.04, Node 22, four programs at a time, 45-minute ceiling. Locally a
program costs under a second for both runs on two jobs, so 347 programs should take a few
minutes on the runner's four cores after the build.

*What the first runs found* (the corpus + seeds 1..=250, then the corpus + seeds 1..=100 under GC
stress; macOS arm64, debug build):
- **Harness: the completion value** (above). Five corpus programs.
- **Corpus: `10 ** -5`.** Node prints `0.000009999999999999999`. `Number::exponentiate` is
  implementation-approximated, so the corpus may not ask; removed. The generator already kept `**`
  to non-negative integer powers of small integers.
- **Generator: `queueMicrotask`.** Fourteen of the first fifty seeds ended in `ReferenceError` on the
  AOT leg. `queueMicrotask` is HTML's, not ECMAScript's, and crisol has none until M15; the
  generator uses a promise job instead. **Generator: a sealed object's `delete` in strict mode**
  throws, and a quarter of programs are strict; it is caught now.
- **crisol bug, fixed: a closure in a parameter default read an earlier parameter as
  `undefined`.** `function f(a, b = () => a) { return b(); }` gave `undefined` whenever `a` was
  shared, which is whenever any `a` anywhere in the program is assigned and mentioned in a function
  (D-97's by-name rule). A shared parameter was wrapped in its cell only after every default had run,
  so the default's closure captured the bare argument where a cell belongs. When the list has
  parameter expressions, the cell is now made as each plain parameter is declared.
- **crisol bug, fixed: a generator's or async function's shared parameter read `undefined` in any
  closure.** `function* g(a) { const f = () => a; a = 2; yield f(); }` yielded `undefined`, with no
  default needed. The outer stub copied the parameter's *value* onto the generator frame, but the
  body's closures treat a shared name as a cell. The stub now makes the cell before any default runs
  and stores the cell on the frame, and the body marks those parameters as cells instead of making
  its own. A default's closure and the body's closures therefore share one binding:
  `function* d(a, b = () => a) { a = 4; yield b(); }` yields 4. A mapped-`arguments` parameter
  (D-450) never shares, on both sides.
- **crisol bug, fixed: a function with a rest parameter lost its captures under GC stress.**
  `function mk(k) { return function (...a) { return k; }; } mk(5)()` gave `undefined`. The prologue
  allocates the rest array (`crisol_rest_from`) before reading captures out of the closure, and
  nothing kept the closure alive: the caller need not hold it past the call. `crisol_create_arguments`
  roots its callee for this reason and `crisol_rest_from` was never given one. The closure is now
  declared as needing a stack map when the function has a rest parameter, which is how a generator
  stub already keeps its closure.
- **crisol bug, open: a body `var` does not get its own binding when the parameters have
  expressions.** FunctionDeclarationInstantiation step 28 gives the body a separate variable
  environment, initialised from the parameter of the same name, so
  `function f(a, b = () => a) { var a = "body"; return b(); }` returns `"param"`. crisol shares one
  binding and returns `"body"`. Listed as `scoping-and-hoisting` in `known-divergences.txt`. Not a
  small change: it needs a second binding per redeclared name and a copy at body entry, in both
  function paths.
After these, the final run (47 corpus programs + seeds 1..=100, each binary also under GC stress,
128 s on two jobs) agrees with Node on 146 of 147; the other is the listed one. Seeds 101..=250 agreed
in an earlier run without GC stress. `parameter-scope-generators` joined the corpus for the
generator fix.

*Verified.* New acceptance tests `a_default_closure_sees_an_earlier_shared_parameter_d453`,
`a_generator_parameter_closures_share_is_one_cell_d453` and
`a_rest_parameter_function_keeps_its_captures_across_its_prologue_d453`. test262, local checkout,
`dflt-params`, `scope-param`, `arguments-object/mapped`, `rest-param`, `statements/async-function`
and `expressions/async-arrow-function`: 612/612. `statements/generators/`, `expressions/generators/`, `statements/async-generator/`,
`expressions/async-function/` and `statements/for-of/`: 1,702/1,702.
`cargo test -p crisol-frontend -p crisol-codegen` (the IR corpus is unchanged); the whole
`cargo test -p crisol --test build`; `cargo fmt --all --check`; `cargo clippy --workspace
--all-targets --all-features -- -D warnings`; `RUSTDOCFLAGS='-D warnings' cargo doc --workspace
--no-deps --all-features`.

*Not done.*
- The 1,000-program zero-divergence acceptance. The generator produces 1,000 (`CRISOL_DIFF_EMIT=<dir>
  CRISOL_DIFF_GENERATED=1000`, all of which Node runs and ends the way the generator intended), and
  the nightly run attempts them. M14's acceptance names three legs, though, and one of them is a
  stand-in until M17.
- The parameter-expression variable environment, above.
- The generator does not yet write programs that use `eval`, `with`, getters on the global object,
  labelled `continue` across `finally`, `Proxy`, typed arrays or regular expressions. The hand corpus
  covers the last three.

## D-456

**Cranelift compiles at `opt_level = "speed"`, ahead of time and at run time; it shrinks generated
code by a quarter and does not change run time.**

Status: Accepted

Both ISAs crisol builds — the object module's (`Codegen::new`) and the run-time compiler's
(`Jit::new`, D-381) — set `is_pic`/`preserve_frame_pointers` and nothing else, so every function
was compiled at Cranelift's default, `none`. Both now set `opt_level` from one constant,
`OPT_LEVEL` in `compiler/codegen/src/lib.rs`. In Cranelift 0.135 the level gates exactly one thing,
the e-graph pass in `Context::optimize` (GVN, constant folding and algebraic rewrites, LICM, and
alias analysis: redundant-load and dead-store elimination, store-to-load forwarding). `speed` and
`speed_and_size` run the same pipeline, so there is no third option to measure.

*Why it cannot move a root.* The collector's roots are the user stack maps (D-93, D-371), and by
the time the e-graph pass runs they are explicit CLIF: `FunctionBuilder::finalize` has already
stored every value marked `declare_value_needs_stack_map` to a stack slot before each safepoint and
reloaded it after, and the call carries the slots. The alias analysis treats every call as
observing and fencing all memory, so a spill before a call is never a dead store and a reload after
it is never forwarded from before it. Frame layout is the ABI's, not the optimiser's: the frame
record still sits at the top of the frame and `active_size` is still what the row carries
(D-371). And the collector never moves a cell, so a value the optimiser keeps in a register across
a call — a reused address computation, say — is still the same object afterwards. Nothing in the
stack-map path changed.

*Verified.*
- **Acceptance, `cargo test -p crisol --all-features --test build` with `CRISOL_REQUIRE_BUILD=1`
  and a fresh `crisol-abi`: 663/663** (every program run twice, the second under
  `CRISOL_GC_STRESS=1`). The run passed 627 before the shell's one-hour limit stopped it, none
  failing; the other 36 were run by name afterwards and passed.
- **test262**, local checkout, `CRISOL_TEST262_SCOPE=all`, debug runtime:
  - `language/statements/{try,generators,class/subclass}`, `language/expressions/async-generator`,
    `built-ins/Promise` and `built-ins/Array/prototype/sort` (the filter also takes in their
    `annexB` counterparts): **2,028/2,028**. 67 of them first came back REFUSED with a linker
    error, in one contiguous run while the disk was nearly full; all 67, run again by path, pass.
  - A wider first run (`language/expressions/class` and all of `built-ins/Array/prototype` as well)
    was stopped for time after 378 cases (`annexB` and `Array.prototype.at` through `fill`): 378/378.
  - **Under `CRISOL_GC_STRESS=1`**: `language/statements/generators`, `built-ins/Promise/all` and
    `built-ins/Array/prototype/sort`, 417/418. The one CRASH,
    `sort/comparefn-resizable-buffer.js`, passes alone through the same runner and setting three
    times out of three and five times out of five run directly. It takes 2.3 s alone under stress on
    the debug runtime and took 5.6 s once with the machine loaded, against the runner's 10 s limit,
    which reports a timeout as a crash. So this is read as a timeout, not a miscompile. The release
    binary of the case passes under stress at both levels.
- `cargo fmt --all --check`; `cargo clippy -p crisol-codegen --all-targets --all-features -D
  warnings`.

*Size and speed.* Release builds under the release lock, macOS arm64 (Apple M2), f7f87e6 with
`none` against the same tree with `speed`, each its own `crisol` and `libcrisol_abi.a`. The
programs are the M13 benchmark's (D-453, `bench/js`) without `collections.js`, run directly
rather than through `bench/run.py`; three interleaved runs each, median shown, while two other
agents were compiling — so a few per cent either way is noise. Every output matched Node.js under
both.

| program | run `none` s | run `speed` s | ratio | compile `none` s | compile `speed` s | generated code `none` → `speed` bytes | binary `none` → `speed` bytes |
|---|---|---|---|---|---|---|---|
| hello | 0.006 | 0.005 | 1.07 | 0.151 | 0.198 | 668 → 468 | 2,801,784 → 2,801,800 |
| alloc | 12.703 | 12.602 | 1.01 | 0.188 | 0.143 | 6,748 → 5,000 | 2,855,800 → 2,855,816 |
| arrays | 8.142 | 8.215 | 0.99 | 0.141 | 0.142 | 16,452 → 11,932 | 2,873,560 → 2,873,560 |
| calls | 15.704 | 15.814 | 0.99 | 0.147 | 0.170 | 14,712 → 11,268 | 2,889,432 → 2,889,448 |
| json | 8.222 | 8.195 | 1.00 | 0.139 | 0.142 | 9,244 → 6,552 | 2,931,416 → 2,914,904 |
| numeric | 6.924 | 6.870 | 1.01 | 0.142 | 0.146 | 12,068 → 8,124 | 2,855,544 → 2,855,560 |
| objects | 18.281 | 18.782 | 0.97 | 0.141 | 0.150 | 24,664 → 18,256 | 2,923,960 → 2,907,448 |
| regexp | 23.633 | 22.492 | 1.05 | 0.238 | 0.204 | 11,016 → 7,844 | 2,891,288 → 2,891,288 |
| strings | 15.032 | 15.169 | 0.99 | 0.145 | 0.209 | 10,696 → 7,760 | 2,855,720 → 2,855,720 |

"Generated code" is `_crisol_program` through the last `_crisol_fn*` in the linked binary.
- **Run time: unchanged** (geometric mean of the ratios 1.00 without hello world). The benchmark's
  time is in the runtime's helpers, which `rustc` already optimises: generated code is mostly
  calls into them (ROADMAP §M13's three call optimisations are about exactly that), and the
  e-graph pass has little to fold between calls. It should start to matter once those land and
  more work stays in generated code.
- **Generated code: 26–33% smaller** in every program (hello world 30%). Binaries are page-rounded
  and the generated code is under 1% of them, so most do not move; `json` and `objects` drop one
  16 KB page. A larger program — every benchmark program four times over, each wrapped in an
  uncalled function, 46 KB of source — is 5,275,296 → 5,159,600 bytes (−2.2%).
- **Compile time: about +5% where it is measurable.** The single programs are 0.14–0.24 s and
  within noise; the 46 KB program, seven interleaved builds, median 0.293 → 0.307 s, and
  `objects.js` 0.110 → 0.112 s. Run-time compilation (`eval`, `new Function`) pays the same
  proportion on what it compiles.

Taken because it is free where it is not a gain: smaller code, the same speed, a few per cent of
compile time, and no change to the collector's contract. It is one constant to set back to
`"none"` if a miscompile is ever suspected, which is the first thing to try.

*Not done.*
- Not measured on Linux or Windows; CI's acceptance job (which runs GC stress on every target)
  covers correctness there, and the stack-map argument above does not depend on the target.
- The whole test262 corpus was not run locally (it is CI's); only the slices above.

## D-458

**A function whose parameter list has expressions gives its body's `var`s a binding of their own
(FunctionDeclarationInstantiation step 28): a body `var` or function declaration that reuses a
parameter's name is a second binding, a `var` starting with the parameter's value, so a closure made
among the parameters keeps seeing the parameter.**

Status: Accepted

*The bug.* Found by D-457's differential harness and listed there as `scoping-and-hoisting`.
`function f(a, b = () => a) { var a = "body"; return b(); }` returned `"body"`; Node returns
`"param"`. crisol gave the parameter and the body's `var a` one slot, so the closure in the default,
holding the parameter's cell (D-457), saw every write the body made. The specification makes a
separate variable environment whenever `hasParameterExpressions`, and step 28.f.i.4 initialises each
of its `var`s from the parameter binding of the same name (or `undefined` for a name that is also a
body function declaration, which step 36 then sets).

*The fix.* `Lowering::separate_body_variables`, called once the parameters are bound and before
`hoist`, in both function paths: `lower_function_inner` and the generator/async body
(`lower_generator_body`, which runs on the frame the D-457 stub filled). For each name the body's
`var`s redeclare from the parameter list it reads the parameter's value (through its cell, or off the
generator's frame), drops the name's slot, declares it afresh (a cell when the name is shared) and
writes the value in. A parameter name that a top-level body function declares is only dropped;
`hoist` declares it again and stores the function. `hoist` skips a name that already has a slot, so
it neither resets the copied value nor makes a second cell. The parameters' closures were lowered
first and captured the old slot, which is what keeps them on the parameter; everything lowered in
the body, nested functions and inline direct evals included, resolves the name to the new one.

In a generator body the new slot reuses the frame key `$g_<name>`: the stub's closures capture the
parameter's cell or a copy of its value, never the frame, so overwriting the key is invisible to them,
and the parameter's value has been read before it is.

*Which functions.* "Has parameter expressions" is the existing D-457 test, moved into
`has_parameter_expressions`: a default, or a pattern parameter (rest included). A pattern with no
initialiser or computed key is not a parameter expression in the specification, but nothing among
such parameters can close over the parameter, so a separate binding holding the same value is
unobservable. The work is done only for names that clash, so a function with simple parameters, or
with expressions but no body `var` of a parameter's name, lowers exactly as before; the IR corpus is
unchanged.

*What already held and is now tested.* With parameter expressions `arguments` is unmapped (D-399 maps
only a simple list), so `arguments[0]` keeps the argument whatever the body does to its `var`; a body
`var arguments` is already apart from the object a parameter's closure sees (D-446). Annex B consults
the parameter names (D-450), so a block function named like a parameter is not hoisted and an
assignment after the block is the parameter's. A sloppy direct eval in a default writes the parameter
before the body copies it; one in a parameter's closure reads the parameter, one in the body reads
the body's binding; and a `var` an eval among the parameters declares is still apart from the body's
`var` of that name (D-450, `parameter_eval_vars`).

*Verified.* New acceptance tests `a_body_var_is_apart_from_a_parameter_with_expressions_d458`,
`a_parameter_expression_function_keeps_arguments_unmapped_d458`,
`every_function_form_keeps_its_body_vars_apart_d458` (generator, async function, async generator,
object method, class method, arrow), `a_body_function_and_annex_b_under_parameter_expressions_d458` and
`a_direct_eval_around_the_separate_var_environment_d458`, each checked against Node first. The whole
`cargo test -p crisol --all-features --test build`: 671/671. The differential harness, with
`scoping-and-hoisting` off `known-divergences.txt` (now empty): the 47 corpus programs + seeds
1..=100, 147/147 agree with Node (0 diverge, 0 known). test262, local checkout, `language/function-code`,
`language/arguments-object`, `language/expressions/arrow-function`, `language/statements/function`,
`language/expressions/function`, `language/statements/generators`, `language/statements/async-function`,
`language/statements/class/definition`, `language/expressions/object/method-definition` and
`annexB/language/function-code`: 2,405/2,406. The one failure,
`annexB/language/function-code/block-decl-func-skip-arguments.js`, fails identically without this
change: the local test262 checkout expects a block `function arguments() {}` *not* to replace the
`arguments` object, where D-450 (and `annex_b_function_arguments_replaces_the_arguments_object_d450`)
follow the version CI pins. `cargo test -p crisol-frontend -p crisol-codegen`; `cargo fmt --all
--check`; `cargo clippy --workspace --all-targets --all-features -- -D warnings`;
`RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features`.

## D-460

**The benchmark reads each program's peak RSS through a small C helper that forks it, because on
Linux `ru_maxrss` carries the Python driver's own size across `execve`. And a compiled program is
linked without debug info or a symbol table (`-Wl,--strip-all` on Linux, `-Wl,-S -Wl,-x` on
macOS), which takes a Linux hello world from about 7 MB to about 2.7 MB.**

Status: Accepted. The Linux halves are measured by emulation here and confirmed only by the next
`bench.yml` run (see the end).

The first `bench.yml` run (D-453; run 50409699828, commit `4c560f1`) had two numbers that were
wrong for reasons that had nothing to do with crisol's code.

*Peak RSS on Linux.* Every engine read at least 14.7 MiB, and QuickJS read exactly 14.7 for all
nine programs, where macOS gave it 1.8–2.7 MiB on most of them. The driver forked each command
from Python and read the child's `rusage` through `wait4` (D-453). On Linux that figure is not
the program's own. When `execve` replaces a process's address space, the kernel folds the old
space's high-water RSS into the process's `signal->maxrss` (`setmax_mm_hiwater_rss`, now in
`exec_mm_put_old()` in `fs/exec.c`), and `wait4` reports the larger of that and the new image's.
The child of a Python process has Python's pages mapped until exec, so 14.7 MiB, Python's size,
was the floor for everything. `posix_spawn` does not avoid it: a `vfork`-style child exec's from
the parent's address space and gets the parent's high-water mark the same way. macOS starts the
count again at exec, which is why its column looked right.

`bench/rusage.c` forks the command from a process of a few hundred KiB instead, times it with
`CLOCK_MONOTONIC`, reads its `rusage` through `wait4`, and writes `status wall-ns rss-bytes` to a
file. `run.py` compiles it with `cc` (which every runner has, since `crisol build` links with it)
and runs every measured command under it, including `crisol build`, in a session of its own so a
timeout kills the command and not just the helper. Rejected:
- `/usr/bin/time -f %M` is the same mechanism, but GNU and BSD `time` differ in flags and output
  and GNU `time` is not guaranteed on the image.
- Polling `VmHWM` in `/proc/<pid>/status` races the exit: a zombie has no `Vm*` lines, so a
  short program's last reading is lost.
- `/proc/<pid>/clear_refs` with `5` resets the high-water mark only to the current RSS, which is
  still Python's.

Wall time now comes from the helper's monotonic clock around fork and wait, so the fork and exec
of the helper itself are not counted. That is the same small constant for every engine.

Checked on macOS against the old method, three runs each: a crisol hello world 3.06–3.09 MiB
(was 3.08–3.11), Node.js 37.6 MiB (37.5–37.6), `/bin/echo` 1.11 (1.12), and a Python that
allocates 50 MB 64.4 (64.5). So the macOS column does not move. Not run on Linux here. It is
correct by construction: the helper's pre-exec image is tiny, so its child's floor is too.

*Binary size on Linux.* Hello world was 7,068 KiB on Linux x86-64 against 2,736 KiB on macOS
arm64. The runtime archive holds Rust's prebuilt `std`, `core` and `alloc` objects as they are,
and those are compiled with DWARF even when crisol's own crates are not. In the x86-64 release
archive (cross-built here), `crisol_abi`, Cranelift, oxc and ICU carry no `.debug_*` sections at
all. `std` carries 3.1 MB of them, `core` 0.6 MB, `alloc` 0.24 MB, and the
`compiler_builtins` units a little each. GNU ld copies the debug sections of every object it
keeps into the executable, and `--gc-sections` collects only loaded sections, so all of that
landed in every program. ld64 never copies DWARF into an executable, which is the whole
platform difference. It does write a debug map (`N_OSO` stabs) and every local symbol.

Linking that archive with `ld.lld --gc-sections -no-pie` here, rooted at the 133 runtime symbols
a hello world references, reproduces the CI size and shows where it goes:

| Linux x86-64 hello world (emulated link) | bytes |
|---|---:|
| as linked today (CI measured 7,068 KiB = 7,237,632) | 7,225,520 |
| of which `.debug_str` + `.debug_info` + `.debug_ranges` + `.debug_line` | 4,110,703 |
| `--strip-debug` | 3,072,168 |
| `--strip-all` | 2,746,040 |

So `cli/src/build.rs` now passes `-Wl,--strip-all` on Linux and `-Wl,-S -Wl,-x` on macOS
(no debug map, no local symbols). macOS release, this Mac, commit `5e0eda4`'s runtime:

| program (`SCALE = 1`) | before | after |
|---|---:|---:|
| hello | 2,924,264 | 2,531,992 |
| alloc | 2,980,680 | 2,584,376 |
| json | 3,060,040 | 2,653,080 |
| objects | 3,049,688 | 2,651,224 |

All ten programs print the same with and without, so −13% everywhere and link-on-use is
unchanged (each program still links only what it reaches). `strip` on the binary afterwards
would save another 70 KB (the global symbols), which ld64 has no flag for. Not worth a second
tool.

Nothing reads symbols or DWARF at run time, so dropping them is safe:
- The stack map and function tables are bound through absolute relocations at static link time
  (D-371). The symbol table is not consulted after the link.
- The run-time compiler resolves runtime functions through a table of addresses
  (`runtime_symbols` in `runtime/abi/src/jit.rs`), not `dlsym`.
- No `dladdr`, `backtrace` or symbolisation call exists in `runtime/`, `compiler/` or `cli/`.
- `dlsym`/`dladdr` would read `.dynsym`, which `--strip-all` keeps.
- With `panic = "abort"` the only loss is names in a `RUST_BACKTRACE` dump and in a debugger.
  `CRISOL_KEEP_SYMBOLS=1` at build time links as before, for that case.

`calls` built stripped runs correctly under `CRISOL_GC_STRESS=1`, which collects at every
allocation and so walks every compiled frame through the stack map.

Rejected:
- Turning debug info off for `std` itself (`-Z build-std`) needs nightly.
- `--icf=all` is gold/lld only, and the CI link is GNU ld.

*Verified here (macOS arm64).* The full acceptance suite (`CRISOL_REQUIRE_BUILD=1`, every program
stripped, each run normally and under GC stress) passes 667/667. `cargo fmt --all --check` and
`cargo clippy --workspace --all-targets --all-features -- -D warnings` are clean. `bench/run.py`
smoke-ran `hello`, `calls` and `objects` at `--scale 1`, and its timeout path killed the
command's whole process group.

*What the next `bench.yml` run must confirm (Linux, not run here).*
1. The QuickJS RSS column drops well below 14.7 MiB. Expect 1–3 MiB for most programs, as on
   macOS.
2. hello's binary is about 2,700 KiB, not 7,068. It must still print `hello`.
3. Every program still matches Node.js byte for byte. A stripped binary that broke the stack map
   would show up as a mismatch or crash under allocation (`alloc`, `json`).
4. `ci.yml`'s Linux acceptance jobs (x86-64 and arm64) pass with the new link. The suite's
   `check` runs each program once normally and once under `CRISOL_GC_STRESS`, so it is the broader
   check that `--strip-all` costs the collector nothing.

## D-461

**M15 starts: a compiled command-line program has `setTimeout`, `setInterval`, `clearTimeout`,
`clearInterval` and `queueMicrotask`, and an event loop that runs its timers after the script —
Node's semantics where the hosts differ, numbers for handles, linked only into a program that names
one of the five.**

Status: Accepted (`requestAnimationFrame` and the `winit` loop are the windowed host's, next)

Before this, a program's entry point ran the script, drained the microtask queue
(`crisol_run_microtasks`, D-411) and exited. Promises and `async`/`await` were complete, but there
was no macrotask of any kind, and `queueMicrotask` did not exist (D-457's generator had to avoid it).

*Where it lives.* `runtime/abi/src/timers.rs`, an extension slot (`TIMERS`, D-433). Its natives are
the five globals followed by three hooks, as `CALL_REFLECTION` (D-450) carries its hooks:
`microtask_failed` (below), `ROOTS` (the collector's walk) and `WAIT` (how long until the next timer
is due). The build links the slot when the program names one of the five (a global read, a property
read or the name as a string), or compiles code at run time. Such a program's C entry calls
`crisol_run_event_loop(result)` where every other calls `crisol_run_microtasks(result)`, so nothing
else references the loop. Neither entry symbol is called by compiled code, so neither is in
`SYMBOLS`, `runtime_symbols()` or the JIT table. Those list the imports of generated code, and the
enable functions of D-433 are not in them either.

*The loop.* Drain the microtasks; if a `queueMicrotask` callback failed, report it; take the
earliest timer; if it is not due, sleep (`std::thread::sleep`) until it is; else run it and start
again. It returns when no timer is pending. Each timer runs as its own task, so the microtasks
drain after every callback, which is HTML's order and Node's since v11. The program's result is
rooted throughout and printed after the loop, so a script's completion value stays the last line.
A script that threw drains its microtasks, as it always has, and runs no timer.

*Semantics.* Node is M14's reference, so where HTML and Node differ crisol follows Node, except
where Node's answer is an object model of its own:
- **Delay.** `ToNumber` (a symbol or BigInt is a `TypeError`, a `valueOf` runs), and anything below
  1 ms, above 2³¹−1 ms, or `NaN` is 1 ms. That is Node's clamp: `setTimeout(f, 0)` is 1 ms, and
  there is no nested-timer 4 ms clamp. HTML clamps a timer nested more than five deep to 4 ms, and
  with a 0 ms base the two orders could differ.
- **Order.** By due time, then by scheduling order. A due time is the loop's clock when the timer
  was set, in whole milliseconds as libuv keeps it, plus the delay. A timer set by a running
  callback is therefore never due in the same turn as the timers already due. An interval's next
  due time is counted from when its callback started, and it is rescheduled behind the timers
  already queued for that time. Node keeps one list per duration and a priority queue of lists;
  for every case written here the two agree. The order of timers that compete only through how
  long code takes is up to the clock in both.
- **A callback that throws** is an uncaught error. The program prints `uncaught: …` and exits with
  status 1 at once: no later microtask, no later timer. Node does this with no `uncaughtException`
  listener (a browser reports the error and carries on). For `queueMicrotask`, the job is a promise
  job whose derived capability is `[undefined, undefined, failed]`. A throw rejects it, which calls
  `microtask_failed`; that records the error and empties the queue, and the loop reports it.
  The promise machinery is unchanged: a pass-through job (`finally`'s kind) already calls its
  handler with no arguments and an `undefined` `this`, which is what `queueMicrotask`'s callback
  gets. Jobs of both kinds run in one FIFO queue, in the order they were queued.
- **Handles are numbers**, browser-like: positive integers from 1, shared by both setters, so
  `clearTimeout` and `clearInterval` are interchangeable, as in both hosts. Node returns `Timeout`
  objects, and the differential harness never compares handles. A clear with anything but a pending
  timer's number does nothing. A timeout clearing itself while it runs does nothing; an interval
  clearing itself stops.
- **`this`** in a timer callback is the global object, as HTML says (Node passes the `Timeout`).
  Extra arguments are passed to the callback.
- A non-callable callback is a `TypeError`, as in Node. A browser compiles a string handler as
  code; crisol does not.
- The functions' `length`s are WebIDL's (1, 1, 0, 0, 1; Node's setters say 5). The properties are
  writable, enumerable and configurable, as in both hosts.

*Rooting.* A pending timer's callback and arguments live in a thread-local table that the
collector walks through the `ROOTS` hook. The root walk reaches it the way it reaches
`CALL_REFLECTION`'s, through the extension table, so a program without timers references nothing.
A running callback, its `this` and its arguments are rooted for the call. An interval stays in the
table while it runs. The failure capability and a recorded failure are rooted the same way.

*`Atomics.waitAsync` (D-415).* With the queue empty, the drain blocks until an asynchronous waiter
is notified or times out. With a timer pending that wait is now bounded by the timer's due time
(the `WAIT` hook), so a timer is not held up behind a waiter. Agents (D-422) run their timers too:
their scripts end in the event loop, since an agent's program can compile code, which links the
timers. test262's `atomicsHelper.js` defines its own `setTimeout` only when the global has none.
It now finds crisol's, so `$262.agent.getReportAsync` polls every second, as it does under Node and
d8.

*Size.* Release hello world (`print("Hello, world!")`), macOS arm64, built from this worktree's
one source path and target directory under the release lock: `1a75d60` **2,802,280 → 2,802,280
bytes**, with the same symbols (`nm`, only a `__MergedGlobals` number differs) and `__text` +544
bytes inside `__TEXT`'s page. The first version grew the file by 368 bytes. It added three symbols:
`drain_microtasks`, outlined once it had a second caller; `atomics::take_settled_waiters`, outlined
once the `WAIT` bound enlarged `settle_next_timeout`; and a `RawVec::grow_one` name that
identical-code folding kept for the `BinaryHeap` the queue was. The loop now drains through
`crisol_run_microtasks`, `take_settled_waiters` is `#[inline(always)]`, and the queue is a
`BTreeMap`. A program with one `setTimeout` is 2,823,224 bytes (+20,944).

*Verified.*
- **The ordering suite**, twelve `event-loop-*` programs in `tests/differential/corpus/`:
  - sync code against microtasks against timers;
  - promise chains and `queueMicrotask` inside timers;
  - timers set by microtasks and by timers' microtasks;
  - nested `setTimeout(0)` against a sibling, and two interleaved chains;
  - intervals with arguments, cleared after N from inside and from another interval;
  - clearing pending, fired, unknown and self timers, across the two clear functions;
  - `queueMicrotask` against `Promise.resolve().then` and `await`;
  - `async` functions awaiting timers (`Promise.all`, sequential sleeps, `race`), with delay
    coercion and arguments;
  - caught errors and an unhandled rejection in callbacks;
  - an uncaught throw in a timer and in a microtask, and a script that throws with timers pending.

  `CRISOL_DIFFERENTIAL=1 CRISOL_DIFF_FILTER=event-loop CRISOL_DIFF_GC_STRESS=1`: 12/12 agree with
  Node 22.15, every binary also under GC stress. Timers whose order depends on their delays are set
  back to back or tens of milliseconds apart, so the order holds under GC stress too.
- The runners: Node's reports an `uncaughtException` as `uncaught: …` and exits 1. It wraps
  `setTimeout`/`setInterval` (still Node's, called as the program called them) only to cancel a
  throwing script's timers. The QuickJS runner gains the five globals over `os.setTimeout`; it is
  untested, as no `qjs` is installed here (D-457).
- Acceptance tests (`d461`):
  - `timers_are_linked_on_use_d461`: the link rule, the globals absent without it, and their
    descriptors.
  - `timers_and_microtasks_interleave_in_order_d461`: the order, `this`, arguments, delays, an
    `async` sleep, and a measured wait of at least the delay.
  - `intervals_and_clearing_d461`.
  - `pending_timers_root_their_callbacks_and_arguments_d461`.
  - `a_throwing_callback_is_an_uncaught_error_d461`: exit status and stderr, with and without
    GC stress.
  - `a_module_awaits_a_timer_at_top_level_d461`.

  All pass, also under `CRISOL_GC_STRESS=1`.
- Sleeping is a real wait. A release program with a 1 s timer and a 25 ms interval takes 1.00 s
  wall time and 0.00 s user and system time.
- The whole differential run (59 corpus programs and seeds 1..=50, every binary also under GC
  stress) agrees with Node on 108 of 109. The other is the listed `scoping-and-hoisting` (D-457).
  The event-loop slice was also run five more times on four jobs while a test262 run loaded the
  machine, and agreed every time.
- test262, local checkout, `CRISOL_TEST262_SCOPE=all` over `built-ins/Promise`, `built-ins/Atomics`,
  `language/expressions/await`, `language/statements/async-function` and
  `built-ins/AsyncGeneratorPrototype`: **1,265/1,265**. The three `waitAsync` cases that use
  `setTimeout`, and the fifty that poll with `getReportAsync`, now run on crisol's timers. The 101
  `Atomics/waitAsync` cases average 1.2 s, against a 10 s case limit.
- The full acceptance suite (`CRISOL_REQUIRE_BUILD=1 cargo test -p crisol --all-features --test
  build`) passes, 676/676.
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`
  and `RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features` are clean.

*Not done.*
- **`requestAnimationFrame` and the `winit` integration**, M15's other half. They belong to the
  windowed host. Their loop is the same one driven from `winit`'s `about_to_wait`: run due timers,
  drain, run the frame callbacks before paint, and sleep with `ControlFlow::WaitUntil(next due)`
  rather than `thread::sleep`. The rAF ordering cases join this suite then, against a browser
  rather than Node.
- `setImmediate`, `process.nextTick` and the `Timeout` object's methods (`ref`, `unref`,
  `refresh`, `hasRef`), which are Node's own, and `AbortSignal.timeout`.
- Agents' timers are wired (their scripts end in the event loop) but no test sets a timer inside an
  agent.
- No test runs on Linux or Windows yet; the loop uses only `std::time::Instant` and
  `std::thread::sleep`, which both have.

## D-459

**M13's performance analysis: where a release crisol binary spends its time on the D-453 benchmark,
why, and an ordered plan. The finding that decides the plan is that generated code is 0.1–6.7% of
self time on every program. The other 93–99.9% is the runtime. §M13's three call optimisations
together can win at most a few percent. The gap to QuickJS (3–11x) is in how the runtime reads and
writes properties, allocates, and does arithmetic on values the IR could not type.**

Status: Accepted (analysis and plan). One fix in it is applied (the `own_data` cache index, item 1).
The rest are proposals, each with its evidence.

*Method.* A release build at `f0375e2` (thin LTO, `codegen-units = 1`, `panic = "abort"`, Cranelift
`opt_level` unset, so `none`), built with `CARGO_PROFILE_RELEASE_DEBUG=line-tables-only` so runtime
frames keep their names. The profiled code is the same code CI runs. Each program ran to completion
under macOS `sample` (1 ms interval, Apple M-series, macOS 26.6), with the committed `SCALE`.
`bench/profile.py` does this and is committed with this entry. It reads the call graph of the
program's own thread (the main thread is parked in `pthread_join`), so a sample counts once:
- **self** is the time with that symbol at the top of the stack;
- **incl** is the time with it anywhere on the stack, counted once per sample even when recursive.

The categories group self time by what a symbol is for (`CATEGORIES` in the script). `--report`
re-reads saved reports without running anything. Linux was not profiled. Its CI ratios are within
20% of macOS's, so the attribution is assumed to carry over, but that is an assumption.

The machine was shared with two other agents' builds the whole time. Wall times were inflated (real
time was often 2–4x user time), so every timing below is **user+sys CPU time**, the median of
alternating runs. Sample *shares* are unaffected by that load. Absolute nanoseconds are not, so read
them as ±30%.

The CI baseline the plan is measured against (Linux x86-64, seconds, crisol / QuickJS / Node):
regexp 19.8/1.8/0.22, strings 13.5/1.8/0.18, calls 14.0/2.5/0.16, objects 11.6/2.2/0.13,
arrays 6.7/1.2/0.31, json 7.4/1.4/0.55, alloc 11.1/2.4/0.16, numeric 6.0/1.9/0.18. The geometric
mean is 0.18x QuickJS. §7 asks for 2x, which is about **11x faster than today**. `collections` is
left out: Map/Set lookup is O(n) here and is fixed separately.

### Where the time goes, per program

Self time by category (% of the program thread's samples), then the top symbols as self% / incl%.
"Property lookup" is the named and keyed access machinery: `own_data`, the shape walk and its
memo, `PropertyKey` construction, the proxy check, key validation, and the define/store paths.
"Heap cell access" is `Heap::{internal,get,set,shape_of,attributes_of,is_deleted,allocate,…}`. Each
of those is a `RefCell` borrow of the whole cell table, a generation check and an enum match.

| program | samples | generated | property lookup | heap cell access | malloc/free (+memcpy) | numeric helpers | other notable |
|---|---|---|---|---|---|---|---|
| calls | 12,295 | 5.5 | 30.3 | 27.9 | 10.0 (+2.2) | 12.8 | call machinery 2.9, TLS 2.8, GC 1.6 |
| objects | 11,920 | 3.0 | 37.7 | 16.8 | 22.0 (+5.6) | 6.6 | TLS 1.7, GC 0.3 |
| arrays | 7,142 | 2.1 | 21.6 | 10.2 | 27.3 (+8.2) | 11.2 | number→string 4.6 |
| strings | 15,060 | 2.1 | 16.7 | 11.3 | 29.8 (+6.9) | 5.7 | UTF-16 transcoding 11.6 |
| numeric | 5,735 | 6.7 | 22.1 | 12.8 | 9.8 (+3.0) | **35.4** | TLS 2.4 |
| regexp | 21,072 | 0.1 | 22.7 | 11.8 | **33.4** (+6.8) | 0.2 | regex engine (regress) 12.6 |
| json | 6,651 | 0.1 | 14.8 | 7.4 | **36.7** (+10.0) | 0.3 | JSON code 10.5, `fmt` 6.0 |
| alloc | 10,388 | 2.2 | 30.3 | 16.5 | 27.0 (+5.8) | 5.4 | GC 2.8 |

Top symbols (self / incl %):
- **calls**: `own_data` 8.1/22.5, `Heap::internal` 7.4/7.4, `proxy_parts` 5.0/8.5,
  `Heap::shape_of` 4.9, `memcmp` 3.9, `free` 3.8/5.1, `to_number` 3.7, `crisol_property_load`
  3.5/25.8, `Heap::attributes_of` 3.0. Entry points (incl): property access 26.0,
  `crisol_name_closure`+`crisol_create_closure` **13.0**, untyped arithmetic helpers 10.3,
  `Heap::allocate` 8.1, `crisol_closure_code` **2.3**, `crisol_sloppy_this` 1.2,
  `crisol_closure_capture` 0.8.
- **objects**: `free` 6.7/9.0, `own_data` 6.5/38.9, `Shapes::walk` 6.0/7.2, `Heap::internal` 5.3,
  `crisol_property_load` 5.0/**72.3**, `memcmp` 3.7, `attributes_of` 3.2. `PropertyKey::new` and
  `::internal` (an `Arc<str>` allocated per lookup) are 19.9 incl.
- **arrays**: `free` 8.6/11.4, `PropertyKey::internal` 4.8/**15.1**, `memmove` 4.6, `malloc` 6.7,
  `crisol_property_load` 2.4/22.6, `sort_indexed_properties` 2.1/7.0. `create_index_or_throw`
  formats each appended index as a string (`number_text`) to look for an own property of that name:
  **10.7% incl**, in `map`/`filter`/`slice`/`concat`. `plain_array` checks four hidden
  internal-key properties per call, each building a `PropertyKey`.
- **strings**: `free` 8.3/10.8, `Vec<u16>::extend` (UTF-16 transcoding) 8.1/**20.2**,
  `attributes_of` 4.2, `memmove` 4.2, `crisol_property_load` 3.4/27.2. `String.prototype.charCodeAt`
  copies the **whole receiver** to a `Vec<u16>` on every call (`code_units`): **24.5% incl**.
  `crisol_global_load` (`String`, `Math`, looked up by name every time) is 10.0 incl, and
  `crisol_add` 13.6 incl.
- **numeric**: `to_number` 8.3, `crisol_relational` 5.4/11.4, `bigint_numeric` 4.8,
  `numeric_operands` 4.4, `coerce_primitive_hinted` 4.4, the generated code itself 6.8.
  `crisol_global_load` (`Math.imul` in the hash loop) is **16.8 incl**, `crisol_computed_store`
  (the sieve) 20.6 incl, and the untyped arithmetic helpers **29.4 incl**.
- **regexp**: `free` 11.4/14.5, `regress` `try_at_pos` 6.6/9.0, `malloc` 8.9, `attributes_of` 3.3,
  `PropertyKey::internal` 3.2/9.0, `Shapes::walk` 3.2. Inside `regexp_exec` (59% incl) the match
  itself (`exec_ascii`) is 2,219 samples of 14,811. The protocol around it costs more: property
  loads of `lastIndex` and the flags 4,068, `set_honoring` 1,828, internal-key lookups 1,238, a
  `HashMap<(String, String), JsRegExp>` keyed by pattern text and SipHashed on every exec ~600, and
  `text_of` copying the subject 475.
- **json**: `free` 12.1/15.4, `memmove` 5.9, `malloc` 8.7, `Shapes::walk` 3.3,
  `JsonSerializer::property` 3.3/77.4. `stringify` is 77% and `parse` 17%. Inside stringify:
  `crisol_property_load` (the `toJSON` probe, which walks the chain) 22.4 incl,
  `crisol_computed_load` (each value read back through a string key) 19.8, and `fmt::format`
  12.7, from formatting numbers and keys through `format!`.
- **alloc**: `free` 8.7/11.6, `Shapes::walk` 5.5/7.2, `malloc` 7.4, `Shapes::lookup` 3.1/9.0,
  `define_literal_property` 3.0/**45.2**. One property of an object literal (`{l, r}`, `{i, pair,
  next}`) costs a `PropertyKey` allocation, two `own_property_keyed` shape walks, an
  `is_extensible` probe (another `PropertyKey` plus a walk), the proxy check, a transition that
  reallocates the slot `Vec`, and `set_attributes`/`set_deleted`. `Heap::collect` is only 7.4 incl.

Who calls the allocator (self samples of `malloc`/`free`/`realloc`/`Arc` drops, credited to the
nearest runtime frame): objects: `own_data` 840, `PropertyKey::new` 649, `property_load` 557,
`PropertyKey::internal` 392 (of 2,792). alloc: `define_literal_property` 861,
`crisol_property_define` 443, `PropertyKey::internal` 420, `PropertyKey::new` 401, sweep's
`drop(State)` 213 (of 3,009). strings: `code_units` 1,779 (of 5,003). calls: sweep's `drop(State)`
480, `crisol_name_closure` 249, `Heap::transition` 197 (of 1,346). The allocator cost is mostly the
runtime's own bookkeeping allocations, not JavaScript objects.

### Per-operation cost

Microbenchmarks with 20M iterations each, user CPU, on the loaded machine (±30%):

| loop body | ns per iteration | over the bare loop |
|---|---|---|
| `s = (s + i) \| 0` (the bare loop: `<`, `+`, `\|`, `++`) | 30 | — |
| plus `o.x`, a monomorphic own data property | 54 | **+23** |
| plus `id(i)`, a call through a plain slot | 45 | **+15** |
| plus `const f = (a) => a; f(i)`, a closure made per iteration | 463 | **+430** |
| plus `const o = {a: i, b: 1}; o.b`, a two-property literal | 464 | **+430** |
| `fib(30)` | 60 ns per activation | — |

Calls are not the outlier. Making a closure or an object literal is about 20x the cost of a call
or a property read, because both go through the general define path (items 4 and 5).

### Anatomy of one JavaScript call and its neighbours (aarch64, `opt_level` none)

`crisol_fn1_fib`, disassembled from `crisol-program.o` with relocations
(`objdump -dr --no-show-raw-insn`):
- **Prologue**: the frame record plus seven callee-saved registers (four `stp` and a `str`), and a
  48-byte frame. The stack guard is five instructions (`adrp`, two `ldr`, `cmp`, `b.lo`). Then
  **`crisol_sloppy_this`**, a runtime call, made even though `fib` never reads `this`. The parameter
  unpack is 11 instructions: two selects, a `mul` by 8 and a load. Then **`crisol_closure_capture`**,
  which reads `fib`'s own cell out of the closure.
- **`fib(n - 1)` at the call site**: `crisol_property_load(cell, "value")` to read the binding `fib`.
  It is a cell because `escape.rs` counts a function declaration's own name as assigned, so every
  self-referencing or later-referenced function is boxed. Then `crisol_subtract`, because `n` is
  untyped. Then an exception check, a store of the argument into the frame, **`crisol_closure_code`**,
  the `blr`, and an exception check on the result.
- **Each exception check is 11 instructions**: three constants built with `mov`/`movk` pairs,
  `cmp`, `csel` (box the condition), another constant, `cmp`, `b.eq`. A folding pass would make it
  `cmp` + `b.eq`. Six of these sit on the recursive path.
- **Totals per activation**: the recursive path is 194 straight-line instructions with 11 runtime
  calls (`sloppy_this`, `closure_capture`, `relational`, `property_load` ×2, `subtract` ×2,
  `closure_code` ×2, `add`) plus 2 JS calls. The base case is about 64 instructions and 3 runtime
  calls. Spills and reloads for the stack maps are about 5 `stur` and 8 `ldur`.
- **What each runtime call costs inside**: `crisol_closure_code` does a TLS lookup (`_tlv_get_addr`),
  a `RefCell` borrow of the cell table, a generation check, an internal-slot read, an `f64` to index
  conversion and a table index. `crisol_property_load` on a cache hit does, in order:
  - `proxy_parts`: TLS, a borrow and an internal-slot read;
  - a kind check;
  - `own_data`: TLS, a borrow in `shape_of`, a `borrow_mut` of the cache, and a `memcmp` of the key
    text;
  - `attributes_of`: a borrow;
  - `Heap::get`: a borrow.

  That is five `RefCell` borrows, two TLS lookups and a `memcmp` for one `o.x`. It measured about
  23 ns above the bare loop.
- **`a + b` on values the IR did not type** (every parameter, every array element, every cell read,
  every slot load): `crisol_add` → kind checks → `numeric_operands` → `bigint_numeric` →
  `to_number` ×2 → box. `x | 0` takes the same route through `crisol_bit_or`. Neither helper checks
  "both operands are numbers" first. Only `-`, `*`, `/`, unary minus, `++`/`--` and comparisons on
  *proven* numbers are inline. **`+` is a call even when both operands are proven numbers**: the
  codegen fast path in `instruction` admits only `Subtract | Multiply | Divide`. So are `|`, `&`,
  `^`, the shifts and `%`, which need `ToInt32` or `fmod`.

So the three §M13 optimisations cost, per call: `crisol_closure_code` (2.3% incl on calls, 0–2.7%
elsewhere), the stack-map spills (part of the 5.5% that is generated code), and the indirect call.
Together that is at most ~5–8% on `calls` and under 3% on the rest. A fully direct call still makes
the runtime calls around it, and those are the cost.

Removing the `crisol_closure_code` call needs more than §M13 assumed. Generated code cannot "read
slot zero" of a closure today: a heap object is an `Entry` in a `RefCell<Vec<Entry>>`, reachable
only through `Heap` methods. Inlining it needs either an addressable object layout (item 9) or a
second table indexed by the handle's slot.

### Cross-cutting causes, ranked by expected gain × effort

Gains are per-program reductions in CPU time. Measured ones are marked; the rest are estimated from
the inclusive share each removes, shrunk for what survives the change.

1. **The own-property cache collided on neighbouring keys. FIXED in this entry, measured.**
   `own_data` indexed its 1,024 entries by `key address >> 3`. The backend packs key constants one
   byte apart (`_crisol_key_16`–`22` sit at `0x4f`–`0x55`), so up to eight keys of one object
   shared an entry. `o.a + o.b + o.c` evicted itself on every read, and each miss built two
   `PropertyKey`s and walked the shape. The index is now a multiplicative hash of the full address
   and the shape (`runtime/abi/src/lib.rs`, `own_data`). Correctness cannot change: an entry is
   still checked against shape and key text on every hit. CPU time, median of 3 alternating runs,
   outputs identical:

   | program | before | after | change |
   |---|---|---|---|
   | objects | 13.54 s | 10.46 s | **−22.7%** (a repeat: 11.73 → 9.24 s, −21.2%) |
   | alloc | 12.46 s | 11.37 s | **−8.8%** (a repeat: 11.41 → 10.49 s, −8.1%) |
   | regexp | 25.15 s | 22.98 s | −8.6%, **not reproducible**: repeats gave +11% and −3%, and two builds of identical code differed by 14%, so this machine's noise on a 25 s run swamps it |
   | json | 8.30 s | 8.06 s | −2.9%, within noise |
   | calls, arrays, numeric, strings | | | within ±2% |

   Geometric mean about −4% from objects and alloc alone. No size effect. No GC or test262 risk:
   the cache holds shapes and keys, never heap references. The acceptance suite
   (`cargo test --release -p crisol --test build`, every program run plain and under
   `CRISOL_GC_STRESS=1`) passes: 666 of 666.

2. **A `PropertyKey` (an `Arc<str>` allocation and a hash) is built for every runtime lookup that
   misses a cache**: every hidden-slot probe (`Slot::key()` → `PropertyKey::internal` in
   `plain_array`, `is_extensible`, `element_rule`, `regexp_exec`, `define_literal_property`) and
   every named access that takes the general path (`key_text` → `PropertyKey::new` in
   `crisol_property_define`, `crisol_global_load`, the chain walk in `crisol_property_load`). Incl
   share of `PropertyKey::new`+`::internal`: objects 19.9, arrays 20.0, regexp 17.7, alloc 15.3,
   numeric 11.9, json 9.5, strings 9.0, calls 2.8.
   - *Fix, step 1 (S)*: hidden slots get keys made once, in a `thread_local` per `Slot`, cloned as
     an `Arc` increment or borrowed.
   - *Fix, step 2 (M)*: named keys get the same `address → PropertyKey` cache `own_data` uses, so
     `crisol_property_define`/`global_load`/the chain walk stop allocating.

   *Expected*: −8 to −15% on objects/arrays/regexp/alloc, −5% on numeric/json/strings. *Risk*:
   none to GC (keys are not heap cells). Low to test262, since key identity semantics are unchanged.

3. **Untyped arithmetic is always a runtime call with no fast path.** Numeric helpers self: numeric
   35.4, calls 12.8, arrays 11.2.
   - *Fix, step 1 (XS)*: each of `crisol_add`/`subtract`/`multiply`/`bit_*`/shifts/`relational`/
     `strict_equal` starts with "both operands are numbers → compute and return". Codegen lowers
     `+` on two proven numbers to `fadd`, as it already does for `-`.
   - *Fix, step 2 (M)*: codegen emits that test inline (a NaN-box tag test is 2–3 instructions per
     operand) and calls only on the slow side. The int32 operators need an inline `ToInt32` for the
     in-range case (`fcvtzs`, then a range check, then the call when out of range).
   - *Fix, step 3 (M–L)*: a slot type pass in the frontend, so `let i = 0; i++` counters and float
     accumulators are `Type::Number`.

   *Expected*: numeric −25 to −35%, calls −10%, arrays −8%. *Risk*: correctness of −0, NaN and
   int32 wrap. test262's `language/expressions` covers them well. No GC risk: the results are
   numbers.

4. **Object literals go through the general define path** (`define_literal_property`: 45.2% of
   alloc, 62% of the literal microbenchmark). *Fix (S)*: a fast path in `crisol_property_define`
   for a fresh ordinary object (no proxy, extensible, key absent): a cached transition by
   `(shape, key address)`, then one slot write. No `PropertyKey`, no attribute map, since defaults
   need none. Later (M): codegen allocates a literal with static keys straight at its final shape and
   width. *Expected*: alloc −30 to −40%, json parse −20%. *Risk*: low with the guard. `__proto__`
   and computed/duplicate keys keep the general path.

5. **Making a closure costs about 430 ns**, 55% of it in `crisol_name_closure`. It builds two
   `PropertyKey`s, does two shape lookups and two `Shapes::add`, two transitions that each
   reallocate the slot `Vec`, and two `set_attributes`, which allocate a per-object
   `HashMap<u32, Attributes>` because `name`/`length` are non-writable and non-enumerable.
   *Fix (S–M)*: cache the `root → length → name` shape once per runtime and write both slots
   directly. Then record non-default attributes **per shape** for the slots that every function
   shares, so no closure allocates an attribute map. *Expected*: calls −10%, closure-heavy code 2x.
   *Risk*: function `name`/`length` attribute semantics. test262's `built-ins/Function` and
   `language/*/fn-name-*` cover them.

6. **Every property access asks "is this a proxy?" through the heap** (`proxy_parts`: TLS, a
   borrow, an internal read). Incl: calls 8.5, objects 5.3, alloc 3.7, arrays 2.7. *Fix (XS)*: a
   process-wide "a proxy has been created" flag, as `multi_realm()` already does for realms, so a
   program with no proxies skips the probe. *Expected*: −3 to −8%. *Risk*: every proxy-creating path
   must set the flag (`Proxy`, `Proxy.revocable`, a realm's). Low, and test262's `built-ins/Proxy`
   would catch a miss.

7. **Globals are looked up by name every time** (`crisol_global_load` builds a `PropertyKey` and
   walks the global object's memoised shape for `Math`, `String`, …): numeric 16.8 incl, strings
   10.0. *Fix (S)*: the `own_data` scheme applied to the global object, keyed on its shape, so a
   global that is added or redefined still misses correctly. *Expected*: numeric −12%, strings −8%.
   *Risk*: low. Cells for script bindings (D-406) keep their path.

8. **Quadratic or wasteful builtins.**
   - `String.prototype.charCodeAt` (and `slice`, `indexOf` through `coercible_units`) transcodes the
     whole receiver to UTF-16 per call. *Fix (S)*: an ASCII/BMP fast path indexing the stored WTF-8,
     or a cached UTF-16 form per string. Strings −20%.
   - `create_index_or_throw` formats each appended index as text to probe for an own property
     named like it. *Fix (XS)*: skip the probe when the shape has no index-named keys
     (`chain_free_of_indices` already knows). Arrays −8 to −10%.
   - `plain_array`'s four hidden-key probes become one flags word. Arrays −5%.
   - `JSON.stringify`: walk an ordinary object's shape slots directly, cache "no `toJSON` on this
     chain" per shape, and write numbers with a shortest-float formatter into the output buffer
     rather than `format!`. Json −30 to −40%.
   - `regexp_exec`: keep the compiled `JsRegExp` in the RegExp object's internal slot instead of a
     text-keyed `HashMap`, and skip the observable `lastIndex`/`flags`/`exec` lookups while
     `RegExp.prototype` and the instance are unmodified (checked by shape, as V8 does). Regexp −30
     to −45%.
   - *Risk*: low for the first three. The RegExp fast path must fall back the moment anything
     observable is touched, and test262's `built-ins/RegExp` (the `Symbol.replace`/`split`
     protocol tests) will check it.

9. **The object model itself** costs every access whatever is cached:
   - each read is a `RefCell` borrow of the whole cell table, a generation compare and an enum
     match. Heap cell access is 7–28% self;
   - each `with_runtime` is a TLS lookup. `_tlv_get_addr` is 1–3% self, more than all the stack-map
     work;
   - each object is an `Entry` plus a `Vec` of slots plus a `Vec` of internals, plus a boxed
     `HashMap` once any attribute is non-default. That is two to four `malloc`/`free` pairs per JS
     object, and a reallocation per added property.

   *Fix, step 1 (M)*: fuse the borrows. One `Heap::with_object(handle, |&Object| …)` per runtime
   entry point, so `own_data` + `attributes_of` + `is_deleted` + `get` is one borrow, not four. Pass
   `&Runtime` down instead of re-entering `with_runtime`. *Expected*: −10 to −15% on calls/objects/
   alloc.

   *Fix, step 2 (L, the real one)*: objects in GC-managed memory with inline slots and the shape
   pointer in a header, handles as addresses, and a size-class or bump allocator for cells. That
   makes **inline caches in generated code** possible: a shape compare plus a load, about 4
   instructions, for `o.x`, and the same for a closure's code pointer (§M13's optimisation 1). This
   is what QuickJS and every engine that beats it have. *Expected*: this, together with item 3, is
   the only item on the list whose size matches the 11x gap. Estimated 3–5x on
   calls/objects/alloc/arrays. It is not measured, and it is the item with the most uncertainty.
   *Risk*: high. It is a rewrite of `crisol-gc` and of every `Heap` call site in a 44k-line
   `crisol-abi`. Stack maps stay as they are, since roots are still NaN-boxed values in frames, but
   a moving or compacting collector would need the frames' values *updated*, not just read. Keep it
   non-moving. GC stress mode and the whole test262 corpus are the gate.

10. **Cells are general objects.** A captured-and-assigned variable, and every self-referencing
    function name (`escape.rs` counts a declaration's own name as assigned, and matches by name, so
    a parameter `i` in any function boxes a top-level `i`), is read and written through the full
    named-property protocol. In `calls`, `sum`, the loop counters and `fib` are all cells. *Fix
    (M)*:
    - `Op::CellLoad`/`Op::CellStore` with a dedicated runtime call (one borrow, internal slot 0), and
      a load once item 9 lands;
    - a function declaration that is never reassigned is initialised before anything can read it
      (hoisting), so it need not be boxed: its closure can capture itself after creation;
    - scope-correct escape analysis, so `function (x, i)` no longer boxes an outer `i`.

    *Expected*: calls −10 to −20%, and wider wins because a cell read is typed `Unknown` and so
    defeats item 3. *Risk*: TDZ and hoisting semantics (D-406/D-423 cases). test262's
    `language/statements/{let,class,function}` cover them.

11. **§M13's call optimisations, in their written order**, now ranked last:
    - remove `crisol_closure_code`: ≤2.7% on any program, and possible only after item 9 or with a
      side table;
    - narrow stack maps: a share of the 0.1–6.7% that is generated code, estimated ≤3%;
    - direct calls: ≤5% on calls.

    `crisol_sloppy_this` on entry to every sloppy function that never reads `this` (`fib`, `add`) is
    an XS frontend fix worth ~1% on calls. Bind `this_slot` only when the body or an arrow in it
    reads `this`.

12. **Cranelift `opt_level = "speed"`**, which another agent is evaluating. It is bounded above by
    the generated code's self share (0.1–6.7%). It would collapse the 11-instruction exception
    checks and the constant rebuilding, so expect ≤3–5% on numeric and calls, nothing measurable on
    regexp/json. It was not rebuilt and measured here.

GC proper (`Heap::collect`, mark, sweep, the stack walk) is 0.3–2.8% self and ≤7.4% incl even on
`alloc`. The collector is not the problem. The allocation done *beside* the collector is.

### The ordered work plan

Small, safe and measured first; then the arithmetic and cells; then the redesign the kill criterion
actually turns on. Each step re-runs `bench/profile.py` and the A/B to confirm before the next.

| # | change | where | expected (CPU) | effort | GC / test262 risk | size |
|---|---|---|---|---|---|---|
| 1 | own-cache index hash (**done**) | `abi::own_data` | objects −21 to −23%, alloc −8 to −9% (measured twice) | XS | none | 0 |
| 2 | number fast path at the top of each arithmetic helper | `abi::crisol_add` & co. | numeric −10%, calls −5% | XS | none / low | ~0 |
| 3 | "any proxy exists" flag in `proxy_parts` | `abi::proxy_parts`, proxy constructors | −3 to −8% (calls, objects, alloc) | XS | none / low | 0 |
| 4 | skip the index-name probe on append | `abi::create_index_or_throw` | arrays −8 to −10% | XS | none / low | 0 |
| 5 | bind `this` only when read | frontend `this_slot` | calls −1% | XS | none / low | − |
| 6 | cached `PropertyKey`s for hidden slots, then for named keys | `abi::Slot::key`, `key_text` users | −5 to −15% on 6 of 8 | S → M | none / low | ~0 |
| 7 | `charCodeAt`/`slice`/`indexOf` without whole-string UTF-16 | `abi::code_units` users | strings −20% | S | none / low | ~0 |
| 8 | global lookups cached by key address and shape | `abi::crisol_global_load` | numeric −12%, strings −8% | S | none / low | 0 |
| 9 | literal-define fast path | `abi::crisol_property_define` | alloc −30 to −40% | S | low / low | 0 |
| 10 | closure naming at a cached shape; per-shape default attributes | `abi::crisol_name_closure`, `crisol_value::shape` | calls −10%, closures 2x | S–M | low / medium | 0 |
| 11 | fused heap borrows, `&Runtime` passed down | `gc::Heap`, `abi` hot paths | −10 to −15% | M | low / low | 0 |
| 12 | inline number test in codegen; inline `ToInt32` fast path | `codegen::instruction` | numeric −25 to −35% | M | none / medium | +~10% code |
| 13 | cell ops; unboxed function declarations; scoped escape analysis | `frontend::escape`, `lower` | calls −10 to −20% | M | medium / medium | − |
| 14 | RegExp and JSON fast paths | `abi::regexp_exec`, `JsonSerializer` | regexp −30 to −45%, json −30 to −40% | M | low / medium | small |
| 15 | object model with inline slots and addressable handles; ICs in generated code; then §M13's call optimisations on top | `gc`, `abi`, `codegen` | 3–5x on calls/objects/alloc/arrays (unmeasured) | L | **high** / high | + |

*What the plan buys, honestly.* Items 1–14, compounded with the shrinkage above, plausibly reach
**2–3x geometric mean**, which is about 0.4–0.5x QuickJS. That is not 2x. Reaching §7's bar needs
item 15 as well, and its gain is an estimate from how other engines are built, not a measurement
here. It should be timeboxed with a prototype on `objects` and `calls` first. If the prototype does
not show ≥3x on those two, §7's "re-evaluate" branch is the honest outcome, and this entry is the
evidence for it.

### Not verified

- Linux was not profiled. The categories are assumed to transfer from macOS arm64.
- Timings were taken on a shared, loaded machine: user CPU time, ±30% absolute; the A/B ratios in
  item 1 alternate runs to cancel drift.
- No QuickJS on this machine, so the per-operation costs are not paired with QuickJS's.
- `opt_level = "speed"` and every gain marked "expected" are not measured.
- `<deduplicated_symbol>` (linker-folded functions, 1–5% self) is unattributed and counted under
  "other".

## D-462

**D-459's plan items 2–10, the small ones, each applied and measured on its own. Together they
make the eight M13 programs 1.64x faster (geometric mean of CPU time on this machine), from 5%
(`json`) to 2.3x (`numeric`). Every change keeps the observable behaviour; one half-item, default
attributes per shape, is not done, for the reason given under item 10.**

Status: Accepted. One commit per item (`D-462 (item N): …`), each message carrying its own A/B.

*Method.* A release build (the CI profile: thin LTO, `codegen-units = 1`, `panic = "abort"`) of
the commit before and after each item, every bench program built by each, and run alternately
(A B, B A, A B) three times. The figure is **user+sys CPU time** of the program process (from
`wait4`), the median of three. The machine was shared with two other agents' builds and test runs
throughout, so absolute times drift by up to 2x between sessions (`calls` at the base measured
16.6 s in one session and 11.3 s in another); only each A/B pair, measured together, is compared.
Within a pair the three runs mostly agree within 2%; `regexp` is the noisy one (single runs 10–15%
apart). Every after-binary printed exactly what its before-binary printed.

| # | change | where | program: before → after (CPU s, median of 3), change |
|---|---|---|---|
| 2 | number fast path at the top of every arithmetic helper (`+ - * / %`, bitwise, shifts, `++`/`--`, `<` & co.); `ToInt32` of an in-range value is a cast; `+` of two proven Numbers typed `Number` and lowered to `fadd` | `abi::crisol_add` & co., `to_int32`; `frontend::arithmetic`; `codegen` | numeric 8.78 → 5.56 (**−36.7%**), calls 16.61 → 14.40 (−13.3%), arrays 8.51 → 7.36 (−13.5%), strings −2.5% (noise) |
| 3 | process-wide `ANY_PROXY` flag, set by `new_proxy_object` before the proxy exists | `abi::proxy_parts`, `own_data` | calls 10.19 → 9.22 (−9.5%), objects 7.48 → 6.72 (−10.1%), alloc 8.76 → 8.24 (−5.9%), arrays −3.5% |
| 4 | appending an index skips the "own property named like it" probe when the shape has no index-named key (cached per shape) | `abi::create_index_or_throw`, `shape_free_of_indices` | arrays 6.17 → 5.12 (**−17.0%**); strings −2.8%, regexp −3.9% (with item 3) |
| 5 | `crisol_sloppy_this` only when the function's IR loads its `this` slot | `codegen` prologue | calls 9.23 → 9.12 (−1.1%), as estimated |
| 6 | property keys cached: hidden-slot keys by the slot name's address, named keys by the text's address checked against the text | `abi::Slot::key`, `named_key` | alloc 7.88 → 6.20 (−21.3%), arrays 4.56 → 3.03 (**−33.6%**), numeric 3.24 → 2.43 (−24.9%), objects 6.71 → 5.39 (−19.7%), strings 11.65 → 10.25 (−12.1%), regexp 17.03 → 15.20 (−10.7%), json 5.79 → 5.49 (−5.2%), calls −3.7% |
| 7 | `charCodeAt` of a string at a number position reads one code unit from the WTF-8 | `abi::string_char_code_at` | strings 10.14 → 7.37 (**−27.4%**) |
| 8 | global reads through `own_data` (name address + global object's shape) before the shape walk | `abi::crisol_global_load` | numeric 2.42 → 2.23 (−7.6%), strings 7.35 → 6.50 (−11.6%) |
| 9 | literal define: absent key on an extensible ordinary object → memoised transition + one slot write; present default data property → overwrite | `abi::crisol_property_define` | alloc 6.19 → 4.09 (**−33.9%**); json, objects within noise |
| 10 | a fresh closure (root shape) goes straight to a cached root → `length` → `name` shape | `abi::name_fresh_closure` | calls 8.35 → 7.91 (−5.3%) |

All of it, base (`72cb221`, D-459's own commit) against item 10, measured together in one session:

| program | before | after | change | speed-up |
|---|---|---|---|---|
| alloc | 8.63 | 4.10 | −52.5% | 2.10x |
| arrays | 6.07 | 3.01 | −50.4% | 2.02x |
| calls | 11.35 | 8.03 | −29.2% | 1.41x |
| json | 5.95 | 5.65 | −5.0% | 1.05x |
| numeric | 5.16 | 2.24 | −56.5% | 2.30x |
| objects | 8.08 | 5.58 | −31.0% | 1.45x |
| regexp | 19.27 | 15.01 | −22.1% | 1.28x |
| strings | 12.57 | 6.59 | −47.6% | 1.91x |

Geometric mean speed-up **1.64x**. Applied to D-459's CI baseline (Linux x86-64), and assuming the
macOS arm64 ratios carry over (not measured on Linux), the geometric mean against QuickJS moves from
**0.18x to about 0.29x**. §7's bar is 2x; D-459's estimate that items 1–14 reach 0.4–0.5x and that
item 15 (the object model) is what remains still stands.

Size: release `hello` 2,802,488 → 2,803,768 bytes (+1,280, +0.05%). Link-on-use is unchanged: no
item adds a symbol a program must link.

### Why each is safe

- **2.** A number operand needs no `ToPrimitive`/`ToNumeric` and cannot be a BigInt or a string,
  so the fast path computes exactly what the general path computed for two numbers (`fmod` for
  `%`, IEEE comparison, so `NaN` stays false for all four relational operators). `ToInt32`'s cast
  is taken only in `(-2^31-1, 2^31)`, where truncation toward zero *is* the conversion; `NaN`
  fails both comparisons and `-0` casts to `0`. Typing `+` as `Number` needs both operands proven
  Numbers, so a string or BigInt operand keeps `Unknown`, the call and the exception check. The
  IR snapshot changes in exactly the two `+` of constants it holds.
- **3.** One place makes a proxy cell, and it sets the flag before the cell exists; nothing clears
  it. Before it is set no object can carry the marker. Process-wide like `MULTI_REALM`, so an agent
  thread's proxy is seen by every thread.
- **4.** The probe asked whether the target's shape names the index; a shape with no index-named
  key cannot. Deleted slots count as present, which only errs towards the old probe.
- **5.** The coercion's only observable effect is the `this` value, and every way of reading it
  (the body, an arrow's capture, a generator frame, a direct eval's `this` element) is an
  `Op::Load` of `this_slot`. No load, no reader.
- **6.** A cached key is a clone of a key equal in text, hash and symbol field to a fresh one, so
  equality, hashing and shapes cannot tell. A named entry is checked against the text (a temporary
  can reuse an address). Run-time names (computed keys, `JSON.parse` names, own-key lists,
  `arguments` indices, `Runtime::define`) keep `PropertyKey::new`: caching them too made `json` 5%
  *slower*, the temporaries evicting the constants.
- **7.** Only for a string receiver and a number or absent position, where neither conversion
  runs user code; `unit_at` is the reader `"s"[i]` already uses, lone surrogates included.
- **8.** `own_data` checks shape and key text on every hit and honours tombstones; an accessor
  (a script binding's cell, D-406) is still detected and read as before.
- **9.** `own_data` has excluded proxies, exotic shapes, special keys (`length`, digit-leading,
  typed-array numeric) and deleted slots. A define ignores the prototype chain, so an absent key on
  an extensible object is just an addition with default attributes; a present key with default
  attributes keeps them. Anything else takes `define_literal_property` as before.
- **10.** The shape a fresh closure reaches is the one the general loop reaches (`Shapes::add`
  memoises transitions), with the same values, attributes and own-key order; a rename keeps the
  loop. The cache is per thread, as the runtime is.

### Not done

- **Default attributes per shape** (the second half of item 10). Every closure still allocates an
  attribute map for its non-writable `name`/`length`. `Heap::attributes_of` reads a per-object
  map and does not see the shape table, and the attributes would have to survive the transition
  the next property (`prototype`, at once for every constructor) makes. That belongs with the
  fused borrows and the object model (D-459 items 11 and 15).
- Item 6's step 1 and 2 are both done; `plain_array`'s four probes are not folded into one flags
  word (D-459 item 8's third bullet), since with cached keys they no longer allocate.

### Verification

On the final tree (item 10 plus the clippy type alias), debug build, this machine:

- Acceptance suite, `CRISOL_REQUIRE_BUILD=1 cargo test -p crisol --all-features --test build`
  (every program plain and again under GC stress): **670 of 670**.
- Differential harness, `CRISOL_DIFFERENTIAL=1 CRISOL_DIFF_GENERATED=200`: 247 programs (47 corpus,
  200 generated), **0 divergences**, 1 known (`known-divergences.txt`); no `qjs` here, so the
  interpreter leg was absent.
- test262, filtered (`CRISOL_TEST262_SCOPE=all`), 4,428 tests over `built-ins/{Proxy, Reflect,
  Math, String/prototype/charCodeAt, Array/prototype/{push,map,slice,concat,filter},
  Function/prototype/bind}`, `language/types`, `language/function-code` (and, by substring,
  `annexB/language/function-code`), and `language/expressions/{addition, subtraction,
  multiplication, division, modulus, bitwise-*, left-shift, right-shift, unsigned-right-shift,
  less-than*, greater-than*, postfix-*, prefix-*, compound-assignment, object, this}`: **4,427
  pass**. The one failure is `annexB/language/function-code/block-decl-func-skip-arguments.js`, the
  known local-only one (the checkout here is older than CI's). A first run after items 2–5 also had
  `built-ins/Math/clz32/int32bit.js` killed by signal 9 under machine load; it passes in the final
  run and its values match Node.
- Each item was also checked against Node on a targeted program (int32 wrap, `-0`, `NaN`, mixed
  `+`; `charCodeAt` with surrogates and odd positions; replaced, deleted and accessor globals;
  literal duplicate keys, inherited read-only and setter keys, `__proto__`; function
  `name`/`length` attributes and key order).
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`
  and `RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features`: clean.

Not verified: Linux (timings and the speed-up are macOS arm64 only), the full test262 corpus (only
the areas above), and QuickJS side by side (none on this machine).

## D-463

**M13's object model: cells at stable addresses with the shape and flags in a one-word header and
property slots inline; generated code reaches a cell from a value with one table load, and named
property loads and stores carry inline caches that compare that word and touch the slot directly.**

Status: Proposed (design); stages land below as they are measured.

D-459 found that generated code is 0.1–6.7% of a release program's time and the runtime the rest:
property lookup 15–38%, heap cell access (a `RefCell` borrow of the whole cell table, a generation
compare and an enum match per read) 7–28%, `malloc`/`free` 10–37%. Its item 15 is this entry: an
object representation that generated code can address, inline slots, inline caches in generated
code, then §M13's call optimisations on top. D-462 (a concurrent agent) takes D-459's items 2–10 in
`runtime/abi`; this entry keeps out of those paths, so the two merge by file region.

### Constraints that shape it

- **A `Value` stays as it is**: 47 bits of payload, a handle of 31 bits of slot and 16 of
  generation (D-53, D-248). Stack maps, rooting, weak collections hashed on value bits (D-433) and
  every `GcRef` user keep working unchanged. A handle is not a machine address; it becomes one
  through a table, which costs one load.
- **The collector never moves a cell** (D-433, D-455, and D-459's warning about a compacting
  collector). Stack maps report roots; they are never rewritten. So a cell's address is stable for
  its life, which is what lets generated code and caches hold it.
- **The `Heap` API stays**: about 550 call sites in `runtime/abi` go through `Heap::{get, set,
  internal, …}` by `GcRef`. The representation changes behind it, so stage 1 touches one crate.
- **Windows is a target** (CI), and the memory ceiling counts every byte through the global
  allocator (D-439). So no `mmap` reservation: chunks come from the global allocator and are
  counted like everything else.
- **Agents are threads with their own heaps** (D-422), and generated code must not pay a TLS lookup
  per access. So the slot space is process-wide: one static chunk directory serves every heap.

### Data layout (stage 1)

A **cell** is 64 bytes, aligned to 64 (one cache line), in a **chunk** of 4,096 cells (256 KiB). A
handle's slot is `chunk << 12 | index`. The process-wide directory `crisol_cell_chunks` is a static
array of 2^19 chunk pointers (4 MiB of zero-fill, untouched past the chunks in use; no file size).
A heap owns its chunks; chunk numbers are handed out and returned process-wide, so an agent's heap
and the main thread's never share one. `cell address = crisol_cell_chunks[slot >> 12] + (slot &
4095) * 64`.

```text
word 0     shape u32 | flags u8 | layout u8 | generation u16      (the "header word")
word 1     prototype: a packed GcRef, or all ones for none
word 2     ext: *mut Ext, null when the cell needs nothing out of line
word 3..7  body: five words
```

- **flags**: `LIVE`, `MARKED`, `DELETED` (some slot is a tombstone, D-386), `ACCESSOR` (some slot
  holds an accessor pair), `READONLY` (some data slot is non-writable), `PROTO` (the cell is, or
  was, some object's prototype), `TEXT` (a string's text is in the body), `EXOTIC` (the runtime
  said so: a proxy). Attributes stay per object (as before); the flags summarise them so a cache
  can tell "nothing unusual here" from one compare.
- **layout**: the number of internals kept in the body (0–5), whether they live in `Ext` instead,
  and how many body words hold property slots now.
- **body**: property slots from the front (slot *s* in `body[s]` while *s* < 5 − *k*), internals
  from the back (internal *i* in `body[4 − i]`, so internal 0 — a closure's function index, a
  proxy's marker — is always at byte 56). A string keeps its `Box<str>` in `body[0..2]`. Slots past
  the body's room go to `Ext::overflow` in order.
- **Ext** (boxed, only when needed): overflow slots, internals when more than five, array
  elements, a string's text when it could not be inline, the byte store, the attribute map and the
  tombstone set — the fields that were `Object`'s before, minus the ones the body now holds.

An object literal of up to five properties, a closure with up to three captures and its `length`
and `name`, a cell for a captured variable, and a string are each **one 64-byte cell and no other
allocation** (the string's text aside). Before, every object was a ~150-byte `Entry` plus a slot
`Vec` plus an internal `Vec`.

`Heap` methods read cells through the directory with no `RefCell`: one shift, one load, the
generation compare against the header (kept — it is what makes a stale handle a caught error), and
the field. Re-entrancy (a `with_text` body writing the same cell) was a `RefCell` panic and is now a
debug-build assertion: an active-reader count checked by every mutating method, so the acceptance
suite (a debug build) still catches it.

### The collector

Unchanged in kind: precise, non-moving mark-sweep, roots from scopes and the compiled-frame provider.
Marking pushes children straight onto the work list (no per-object `Vec`). Sweeping walks the
heap's chunks up to their high-water mark; a dead cell drops its `Ext` and inline text, clears its
flags, and advances its generation or is retired at the wrap (as before). The free list is LIFO
(a test depends on a freed slot being reused). Finalisation, weak references and weak collections
are runtime structures over handles and `is_live`, which keep their meaning. A heap dropped (an
agent ending) frees its chunks and returns their numbers.

### Exotic objects

They keep their current runtime representations; what matters is that no cache can hit on them
wrongly.
- **Proxies**: flagged `EXOTIC` at creation (one call where `PROXY_MARKER` is written). Every cache
  compare includes the flags, so a proxy never hits.
- **Arrays, typed arrays, arguments, string wrappers**: elements and `length` are not shape slots,
  and the caches only ever fill for keys `own_data` (D-443) answers — never `length`, an index, or
  a typed array's numeric key. That rule is the one the runtime's fast paths already pass test262
  with.
- **Strings, symbols, BigInts**: not object-tagged values, so generated code's tag check sends them
  to the runtime.
- **Functions**: ordinary cells with internals in the body. `name`/`length` are read-only, so a
  function is `READONLY` and stores to it miss (loads still hit).
- **Module namespaces, the global object**: whatever `own_data` refuses is never cached; global
  name lookups are a different operation and are not part of this entry.

### Inline caches

Each named `PropertyLoad`/`PropertyStore` site gets a 32-byte writable record in the program's data.
- **Own load, in generated code**: the value is object-tagged → slot → chunk (one load) → cell →
  header word with the mark bit, the generation and the slot-count nibble masked off → compare with
  the site's word → load the slot at the site's byte offset. A handful of instructions and two
  dependent loads beyond the table load; no call. The runtime fills the site only when `own_data`
  found the key in a body slot and the object was not `DELETED`/`ACCESSOR`/`EXOTIC`, so a hit
  implies exactly what `own_data` and the accessor test checked.
- **Own store, in generated code**: the same, with `READONLY` also required clear at fill.
- **Misses call `crisol_property_load_ic`/`…_store_ic`**, which check the site's slower kinds without
  touching the runtime's thread-local: an own slot in `Ext::overflow`, and a **prototype hit**
  (receiver header word, receiver's prototype handle, holder handle, holder slot, and a process-wide
  **prototype epoch** all equal → read the holder's slot). The epoch is bumped whenever a `PROTO`
  cell gains a property, changes attributes, gains a tombstone, changes prototype or becomes exotic,
  so a cached "nothing up the chain until the holder" can only go stale together with the epoch.
  Holders are read live, so `C.prototype.m = g` needs no bump. Anything else takes the existing
  general path and refills the site.
- **GC safety**: a hit makes no call, so it is not a safepoint; its result joins the miss's result
  as a block parameter declared in the stack map like any call result. A site holds handles (the
  prototype, the holder) that are never traced: they are dereferenced only after the receiver's
  header and prototype matched and the epoch did not move, which together say the holder is still
  on a live receiver's chain.

### Calls (the stage after the caches)

`crisol_closure_code`'s answer is `table[internal 0]` for a closure in the current realm. Generated
code reads internal 0 at byte 56 of the callee's cell when the layout says it is in the body and it
is a non-negative number, indexes the program's function table directly, and calls; anything else
(a built-in, a proxy, another realm, not callable) calls `crisol_closure_code` as now.

### Migration order and the gate per stage

1. The heap behind the unchanged API (`runtime/gc` only, plus `set_exotic` at proxy creation).
   Gate: the acceptance suite (plain and GC stress), the differential harness, broad test262 slices,
   then CI's whole corpus; `objects` and `calls` must not regress, and memory per object must fall.
2. Load and store caches: codegen emits the site records and the fast paths; the runtime gains the
   two miss entry points and the fill. Gate as above plus `language/expressions/{assignment,
   property-accessors,…}`, `built-ins/{Object,Proxy,Reflect}`, `language/statements/class`.
3. The closure code read at call sites. Gate as above plus `built-ins/Function` and the realm tests.
4. Then D-459's remaining structural items on top: literal and closure creation at a final shape,
   cell variables as direct slot loads, `length` and global caches.

Each stage is measured release against release on `objects` and `calls` (and the rest of `bench/js`
where it could matter), user+sys CPU, median of at least three interleaved runs under the release
lock, with the spread recorded; plus the release `hello` binary size, link-on-use (an empty program
links nothing new) and peak RSS on `alloc` and `objects`.

### Measurements

(Filled in per stage.)

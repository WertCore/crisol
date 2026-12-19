const out = [];
outer: for (let i = 0; i < 4; i++) {
  inner: for (let j = 0; j < 4; j++) {
    if (j === 1) continue inner;
    if (i === 2) continue outer;
    if (i + j === 5) break outer;
    out.push(`${i}${j}`);
  }
}
print(out.join());
function grade(n) { switch (true) { case n >= 90: return "A"; case n >= 80: return "B"; default: return "C"; } }
print([95, 85, 10].map(grade).join());
function fall(x) { const r = []; switch (x) { case 1: r.push(1); case 2: r.push(2); break; default: r.push("d"); case 3: r.push(3); } return r.join(); }
print([1, 2, 3, 4].map(fall).join(" | "));
let k = 0, total = 0; while (true) { if (++k > 10) break; if (k % 2) continue; total += k; } print(total);
let d = 10; do { d -= 3; } while (d > 0); print(d);
block: { print("in block"); if (d < 0) break block; print("not reached"); }
for (const [i, ch] of [..."xyz"].entries()) print(i + ch);
for (let i = 0, j = 10; i < j; i += 3, j -= 3) print(i + ":" + j);
print(1 ? "a" : 0 ? "b" : "c"); print(null || undefined || 0 || "last"); print(1 && "x" && 0); print(undefined ?? null ?? "nn");
let assigned = null; assigned ||= "or"; let amp = 1; amp &&= "and"; let q; q ??= "q"; print(assigned + amp + q);

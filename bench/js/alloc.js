// Allocation and GC pressure: binary trees built and dropped, short-lived arrays and objects,
// and a long-lived structure that survives every collection.
const SCALE = 4;

function tree(depth) {
  return depth === 0 ? { l: null, r: null } : { l: tree(depth - 1), r: tree(depth - 1) };
}
function check(t) {
  return t.l === null ? 1 : 1 + check(t.l) + check(t.r);
}

let sum = 0;
const longLived = tree(16);
for (let d = 4; d <= 14; d += 2) {
  const iterations = (1 << (14 - d + 4)) * SCALE;
  for (let i = 0; i < iterations; i++) sum = (sum + check(tree(d))) | 0;
}
sum = (sum + check(longLived)) | 0;

// Short-lived small objects and arrays, with a chain that is cut every thousand links.
let keep = null;
for (let i = 0; i < 1000000 * SCALE; i++) {
  const o = { i, pair: [i, i + 1], next: keep };
  keep = i % 1000 === 0 ? null : o;
  sum = (sum + o.pair[1]) | 0;
}

// crisol and QuickJS have `print`; Node.js has only `console.log`.
const log = typeof print === "function" ? print : console.log;
log("alloc " + sum);

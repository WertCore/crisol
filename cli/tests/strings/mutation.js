const out = [];
const log = (...a) => out.push(a.join(" "));
{ const a = [1, 2, 3, 4]; const s = []; for (const x of a) { s.push(x); a.length = 1; } log("len=", s.join()); }
{ const a = [1, 2, 3, 4]; const s = []; for (const x of a) { s.push(x); if (x === 1) a.splice(1, 2); } log("splice", s.join()); }
{ const a = [1, 2, 3, 4]; const s = []; for (const x of a) { s.push(x); if (x === 1) { a.pop(); a.pop(); } } log("pop", s.join()); }
{ const a = [1, 2, 3, 4]; const s = []; for (const x of a) { s.push(x); if (x === 1) a.shift(); } log("shift", s.join()); }
{ const a = [1, 2, 3, 4]; const s = []; let n = 0; for (const x of a) { s.push(x); if (x === 1) Object.defineProperty(a, 2, { get() { n++; return "g"; } }); } log("getter", s.join(), n); }
{ const a = [1, 2, 3]; const s = []; for (const x of a) { s.push(x); if (x === 1) delete a[1]; } log("delete", s.join()); }
{ Array.prototype[1] = "proto"; const a = [1, , 3]; const s = []; for (const x of a) s.push(x); delete Array.prototype[1]; log("hole", s.join()); }
function f(a, b, c) { const s = []; for (const x of arguments) { s.push(x); b = "changed"; c = "c2"; } return s.join(); }
log("mapped", f(1, 2, 3));
function g(a, b) { "use strict"; const s = []; for (const x of arguments) { s.push(x); b = 9; } return s.join(); }
log("strictargs", g(1, 2));
{ const ta = new Int8Array([5, 6, 7]); const s = []; for (const x of ta) s.push(x); log("typed", s.join()); }
{ const a = [1, 2, 3]; const s = []; const P = Object.getPrototypeOf([][Symbol.iterator]()); const orig = P.next; let k = 0;
  for (const x of a) { s.push(x); if (k++ === 0) P.next = function () { return { done: true }; }; }
  P.next = orig; log("nextswap", s.join()); }
{ const a = [1, 2, 3]; const s = []; for (const x of a) { s.push(x); if (x === 1) Object.freeze(a); } log("frozen", s.join()); }
{ const a = [1, 2, 3]; Object.defineProperty(a, "length", { writable: false }); const s = []; for (const x of a) s.push(x); log("ro-len", s.join()); }
{ let calls = 0; const o = { a: 1, b: { c: 2 } };
  const r = JSON.stringify(o, function (k, v) { if (k === "a") { Object.prototype.toJSON = function () { calls++; return "T"; }; } return v; });
  delete Object.prototype.toJSON; log("tojson-replacer", r, calls); }
{ const o = { x: { y: 1 }, z: { w: 2 } };
  Object.defineProperty(o, "x", { enumerable: true, get() { Object.defineProperty(Object.prototype, "toJSON", { configurable: true, value: function () { return "J"; } }); return { y: 1 }; } });
  const r = JSON.stringify([o, { q: 1 }]); delete Object.prototype.toJSON; log("tojson-getter", r); }
{ let parts = []; const v = { valueOf() { return "V" + ("a".repeat(40) + "b"); } }; parts.push("x".repeat(40), v, "y"); log("join-valueof", parts.join("-").length, ("p".repeat(50) + v).length); }
{ const arr = ["a".repeat(40), { toString() { return "b".repeat(40) + "c".repeat(10); } }]; log("join-tostring", arr.join("+").length); }
{ const k = "key".repeat(15) + "Z"; const o = {}; o[k] = 1; const k2 = "key".repeat(14) + "keyZ"; log("ropekey", o[k2], Object.keys(o)[0] === k2, k in o, k2.localeCompare(k), ("a".repeat(40) + "b").localeCompare("a".repeat(40) + "c")); }
log("u0031", JSON.stringify(JSON.parse('{"\\u0031":1,"\\u0061b":2}')), JSON.parse('{"\\u0031":1}')[1]);
print(out.join("\n"));
return "end";

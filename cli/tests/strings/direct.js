const log0 = print; const log = (...a) => log0(a.map((x) => typeof x === "string" ? JSON.stringify(x) : String(x)).join(" "));
const caught = (f) => { try { return f(); } catch (e) { return e.constructor.name; } };

// charCodeAt: every layout of receiver, every kind of position.
const short = "hello, world";
let long = ""; for (let i = 0; i < 100; i++) long += String.fromCharCode(97 + (i % 26));
const accented = "caf\u00e9 \u{1F600} na\u00efve";
const lone = "ab\uD800cd";
let rope = "start-"; for (let i = 0; i < 50; i++) rope += "xy" + i;
const receivers = [short, long, accented, lone, "", "x".repeat(40), rope];
const positions = [0, 1, 3, 5.5, -0, -1, NaN, undefined, Infinity, -Infinity, 2 ** 31, 2 ** 32 + 1, 1e300, "2", "  4 ", null, true, 99, 39];
for (const s of receivers) {
  const out = [];
  for (const p of positions) out.push(s.charCodeAt(p));
  out.push(s.charCodeAt());
  out.push(s.charCodeAt(1, "extra", 3));
  log("cca", s.length, out.join(","));
}
let sum = 0;
for (let r = 0; r < 3; r++) for (let i = 0; i < rope.length + 2; i++) sum = (sum * 31 + (rope.charCodeAt(i) | 0)) | 0;
log("ccasum", sum);
// A position with a valueOf: called once, before the receiver is read.
let calls = 0;
const pos = { valueOf() { calls++; return 2; } };
log("ccaobj", short.charCodeAt(pos), calls);
// Receivers that are not primitive strings, and the method borrowed or moved.
const cca = String.prototype.charCodeAt;
log("borrowed", cca.call("abc", 1), cca.call(12345, 2), cca.call(new String("xyz"), 0), caught(() => cca.call(null, 0)), caught(() => cca.call(undefined)));
const holder = { charCodeAt: cca, toString() { return "QRS"; } };
log("moved", holder.charCodeAt(1), new String("wrapped").charCodeAt(3), (5).toString().charCodeAt(0));
Number.prototype.charCodeAt = cca;
log("onnumber", (42).charCodeAt(1), (3.5).charCodeAt(1));
delete Number.prototype.charCodeAt;

// Each direct method, with the usual and the unusual arguments.
for (const s of [short, long, accented, lone, rope]) {
  log("charAt", JSON.stringify([s.charAt(0), s.charAt(3), s.charAt(-1), s.charAt(1.7), s.charAt(NaN), s.charAt(1000), s.charAt(), s.charAt("5")]));
  log("indexOf", s.indexOf("o"), s.indexOf("o", 6), s.indexOf(""), s.indexOf("", 1000), s.indexOf("xyz", 20), s.indexOf("\u00e9"), s.indexOf("\uD800"), s.indexOf(undefined), s.indexOf("a", -5), s.indexOf(1));
  log("slice", JSON.stringify([s.slice(2, 6), s.slice(-4), s.slice(3), s.slice(), s.slice(5, 2), s.slice(1.5, 4.9), s.slice(NaN, 3), s.slice(0, -3).length, s.slice(2, undefined).length]));
  log("substring", JSON.stringify([s.substring(2, 6), s.substring(6, 2), s.substring(-4), s.substring(3), s.substring(), s.substring(NaN, 3)]));
  log("startsWith", s.startsWith("he"), s.startsWith("ll", 2), s.startsWith(""), s.startsWith("x", 1000), s.startsWith(s), s.startsWith("st", -10));
  log("includes", s.includes("o, w"), s.includes("o", 9), s.includes(""), s.includes("nope"), s.includes("\u{1F600}"));
  log("codePointAt", s.codePointAt(0), s.codePointAt(5), s.codePointAt(-1), s.codePointAt(1000), s.codePointAt(2));
}
log("errors", caught(() => "abc".startsWith(/a/)), caught(() => "abc".includes(/a/)), caught(() => "abc".indexOf(Symbol())), caught(() => "abc".slice(Symbol())));
log("charAtpatched", (() => { const old = String.prototype.charAt; String.prototype.charAt = function (i) { return "patched" + i; }; const r = "abc".charAt(1); String.prototype.charAt = old; return r + "abc".charAt(1); })());
// A method replaced in the middle of a loop, and restored.
const original = String.prototype.charCodeAt;
const seen = [];
for (let i = 0; i < 6; i++) {
  if (i === 2) String.prototype.charCodeAt = function (k) { return -k; };
  if (i === 4) String.prototype.charCodeAt = original;
  seen.push("abcdef".charCodeAt(i));
}
log("replaced", seen.join(","));

// Joined `+` chains: every primitive part, short and long results, and what must not be joined.
const parts = [];
for (let i = -3; i < 4; i++) {
  const n = i * 7;
  parts.push("k" + i + "_" + (i & 255) + ":" + n);
  parts.push(`t${i}-${n / 2}|${i === 0}`);
  parts.push("b" + true + false + null + undefined + -0 + NaN + 0.1 + 1e21 + -1e-7 + 2 ** 53);
  parts.push("long-" + i + "-" + "0123456789".repeat(3) + "-" + n);
}
log("chains", JSON.stringify(parts));
let acc = "";
for (let i = 0; i < 3000; i++) acc = acc + "x" + (i % 10);
log("accum", acc.length, acc.slice(-8), acc.charCodeAt(5999));
const surrogate = "\uD83D" + 1 + "\uDE00";
const pair = "\uD83D" + "" + "\uDE00" + "!";
log("pairs", surrogate.length, surrogate.codePointAt(0), pair.length, pair.codePointAt(0), pair === "\u{1F600}!");
const order = [];
const valued = { valueOf() { order.push("valueOf"); return 7; }, toString() { order.push("toString"); return "S"; } };
const r1 = "a" + valued + (order.push("next"), "c") + valued;
const r2 = `a${valued}${(order.push("tnext"), "c")}`;
log("order", r1, r2, order.join(","));

// Literals, single characters and their identity.
const lits = [];
for (let i = 0; i < 2000; i++) { const a = "lit"; const b = "lit"; lits.push(a === b && a + b === "litlit"); if (i % 500 === 0) lits.push(new Array(100).fill("lit").join("").length); }
log("literals", lits.filter((x) => x === true).length, lits.filter((x) => typeof x === "number").join(","));
let fc = "";
for (let i = 0; i < 400; i++) fc += String.fromCharCode(i % 130);
log("fromCharCode", fc.length, fc.charCodeAt(127), fc.charCodeAt(129), fc.charCodeAt(399), String.fromCharCode(65.9, 66), String.fromCharCode(-1).charCodeAt(0), String.fromCharCode(65536 + 65), String.fromCharCode(NaN).charCodeAt(0), String.fromCharCode("67"), String.fromCharCode({ valueOf() { return 68; } }), String.fromCharCode());
const chars = [];
for (let i = 0; i < 300; i++) chars.push(String.fromCharCode(97 + (i % 3)));
log("chars", chars.join("").slice(0, 9), chars[0] === chars[3], chars.filter((c) => c === "b").length);
// A getter on the prototype, a proxy, a bound method.
Object.defineProperty(String.prototype, "slice", { get() { return () => "from-getter"; }, configurable: true });
log("getter", "abc".slice(1));
Object.defineProperty(String.prototype, "slice", { value: original === cca ? Array.prototype.slice : null, writable: true, configurable: true });
log("arrayslice", JSON.stringify("abcd".slice(1, 3)));
delete String.prototype.slice;
log("deleted", caught(() => "abc".slice(1)));
String.prototype.slice = function (a, b) { return this.substring(a, b) + "!"; };
log("own", "abcdef".slice(1, 3));
String.prototype.indexOf = new Proxy(String.prototype.indexOf, {});
log("proxied", "abcabc".indexOf("c", 3));
String.prototype.includes = String.prototype.includes.bind("zzz");
log("bound", "abc".includes("z"));
return "end";

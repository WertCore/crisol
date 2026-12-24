const log0 = print;
const log = (...a) => log0(a.join(" "));
const S = (v) => JSON.stringify(v);
log(S(JSON.parse('{"a":1,"b":[1,2,{"c":null}],"d":"x\\u0041\\n","e\\"q":true}')));
log(S(JSON.parse('{"a":1,"a":2,"b":{"a":3},"b":4}')));
const p = JSON.parse('{"__proto__":{"x":1},"y":2}');
log(Object.getPrototypeOf(p) === Object.prototype, S(Object.keys(p)), p.__proto__.x);
log(S(JSON.parse('[[[[[[[[[[1]]]]]]]]]]')));
log(S(JSON.parse('{"1":1,"0":0,"b":2,"a":1}')));
log(S(JSON.parse('{"\\ud83d\\ude00k":"v","k\\u00e9":1}')));
log(S(JSON.parse('{"a":[1,{"b":2}],"c":3}', function (k, v) { return typeof v === "number" ? v * 10 : v; })));
log(S(JSON.parse('{"a":1,"b":2}', function (k, v) { if (k === "a") { this.b = 99; } return v; })));
try { JSON.parse('{"a":1,}'); } catch (e) { log(e.name); }
try { JSON.parse('[1,2'); } catch (e) { log(e.name); }
try { JSON.parse(''); } catch (e) { log(e.name); }
let deep = ""; for (let i = 0; i < 5000; i++) deep += "["; for (let i = 0; i < 5000; i++) deep += "]";
log(Array.isArray(JSON.parse(deep)));
const big = []; for (let i = 0; i < 3000; i++) big.push({ id: i, name: "n" + i, tags: ["a", "b"], o: { k: i * 0.5 } });
const t = S(big); log(t.length, S(JSON.parse(t)) === t);
// stringify caches
class P { constructor(x) { this.x = x; } }
const a1 = [new P(1), new P(2), new P(3)];
log(S(a1));
P.prototype.toJSON = function () { return "P" + this.x; };
log(S(a1));
delete P.prototype.toJSON;
log(S(a1));
const o = { a: 1, b: 2 };
log(S([o, o]));
Object.defineProperty(o, "a", { enumerable: false });
log(S([o, o]));
const q = { "k\"ey": 1, "\u2028": 2, "é": 3, "\ud800": 4 };
log(S(q));
const g = { get v() { return 7; }, w: undefined, f() {}, s: Symbol("x") };
log(S(g));
log(S({ a: [undefined, function () {}, NaN, -0, 1e21] }));
log(S({ a: 1, b: [1, 2] }, null, 2));
log(S({ a: 1, b: 2, c: 3 }, ["c", "a"]));
let n = 0; const objs = []; for (let i = 0; i < 4; i++) objs.push({ v: i });
Object.prototype.toJSON = function () { n++; return 1; };
log(S(objs), n);
delete Object.prototype.toJSON;
log(S(objs));
if (typeof JSON.rawJSON === "function") log(S({ r: JSON.rawJSON("123") }));
log(S(new Map([[1, 2]])), S(new Set([1])), S(new Date(0)));
const m = new Map(); for (let i = 0; i < 10; i++) m.set("k" + i, i);
let sum = 0; for (const [k, v] of m) sum += v + k.length; log(sum);
const arr = [[1, 2], [3, 4]]; let z = 0; for (const [x, y] of arr) z += x * y; log(z);
const holes = [1, , 3]; let hs = []; for (const h of holes) hs.push(String(h)); log(hs.join());
const grow = [1, 2]; let gi = 0; for (const x of grow) { if (gi++ < 3) grow.push(x); } log(grow.join());
Array.prototype[Symbol.iterator] = function* () { yield "patched"; };
let pv = []; for (const x of [1, 2]) pv.push(x); log(pv.join());
return "end";

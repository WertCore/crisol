const log0 = print; const log = (...a) => log0(a.join(" "));
const m = new Map();
m.set(-0, "z"); log(m.get(0), m.has(-0), [...m.keys()].map(k => Object.is(k, -0)).join());
m.set(NaN, 1); m.set(NaN, 2); log(m.size, m.get(NaN));
for (let i = 0; i < 100; i++) m.set("k" + i, i);
for (let i = 0; i < 100; i += 2) m.delete("k" + i);
log(m.size, m.get("k51"), m.get("k50"), m.has("k99"));
const seen = []; for (const [k, v] of m) { if (k === "k1") m.delete("k3"); if (k === "k5") m.set("late", 7); seen.push(k); } log(seen.length, seen.slice(-3).join());
class M2 extends Map { set(k, v) { return super.set(k, v * 2); } } const m2 = new M2([[1, 2]]); m2.set(3, 4); log(m2.get(1), m2.get(3), m2.size, m2 instanceof Map);
try { Map.prototype.get.call(new Set(), 1); } catch (e) { log(e.constructor.name); }
try { Set.prototype.add.call(new Map(), 1); } catch (e) { log(e.constructor.name); }
try { Map.prototype.set.call({}, 1, 2); } catch (e) { log(e.constructor.name); }
const s = new Set([1, 2, 3, 2, 1]); s.add(-0); log(s.size, s.has(0), s.delete(2), s.delete(2), s.size, [...s].join());
for (let i = 0; i < 50; i++) s.add({ i }); log(s.size); for (const v of s) if (typeof v === "object" && v.i % 3) s.delete(v); log(s.size);
const big = new Map(); for (let i = 0; i < 5000; i++) big.set(i * 7, i); for (let i = 0; i < 5000; i += 3) big.delete(i * 7); let t = 0; for (const [k, v] of big) t += k ^ v; log(big.size, t, big.get(7 * 4999), big.get(0));
const p = new Proxy(new Map(), {}); try { p.get(1); } catch (e) { log("proxy", e.constructor.name); }
const ws = new Set(["a".repeat(40) + "b"]); log(ws.has("a".repeat(40) + "b"), ws.has("a".repeat(41)));
const it = m.entries(); m.clear(); log(it.next().done, m.size);
const sm = new Map(); for (let i = 0; i < 5000; i++) { const k = "key" + (i % 1500); sm.set(k, (sm.get(k) || 0) + 1); } let q = 0; sm.forEach((v, k) => { q += v + k.length; }); log(q, sm.size);
return "end";

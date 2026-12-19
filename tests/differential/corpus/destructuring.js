const { a, b: { c = "cdef", d } = {}, e = "edef", ...rest } = { a: 1, b: { d: 4 }, f: 6, g: 7 };
print([a, c, d, e, JSON.stringify(rest)].join());
const [x, , y = 10, [z] = [20], ...others] = [1, 2, undefined, undefined, 5, 6]; print([x, y, z, others.join("+")].join());
function opts({ size = "m", color = "red" } = {}, ...more) { return size + color + more.length; } print(opts() + " " + opts({ size: "l" }, 1, 2));
let m = 1, n = 2; [m, n] = [n, m]; print(m + "," + n);
const key = "dyn"; const { [key]: renamed = "none", ["lit" + "eral"]: lit } = { dyn: "D", literal: "L" }; print(renamed + lit);
for (const [k, v] of Object.entries({ p: 1, q: 2 })) print(k + v);
for (const { id, tags: [first = "none"] = [] } of [{ id: 1, tags: ["t"] }, { id: 2 }]) print(id + first);
const { length } = "hello"; const [h, ...ello] = "hello"; print(length + h + ello.join(""));
function def(a, b = a * 2, c = b + 1) { return [a, b, c].join(); } print(def(1) + " " + def(1, undefined, 0) + " " + def.length);
try { const { boom } = null; } catch (err) { print(err.name); }
try { const [bad] = {}; } catch (err) { print(err.name); }

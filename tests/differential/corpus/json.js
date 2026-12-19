const value = { s: "str", n: -0, nan: NaN, inf: Infinity, u: undefined, f() {}, nested: { arr: [1, undefined, () => 1, null] }, d: new Date(0), b: true };
print(JSON.stringify(value)); print(JSON.stringify(value, null, 2)); print(JSON.stringify(value, ["s", "nested", "arr"], "--"));
print(JSON.stringify(value, (k, v) => typeof v === "number" ? v + 1 : v));
print(JSON.stringify({ toJSON(key) { return "custom:" + key; } })); print(JSON.stringify([{ toJSON(k) { return k; } }]));
print(JSON.stringify("\u2028\u2029\ud800") + " " + JSON.stringify(undefined) + " " + JSON.stringify(null) + " " + JSON.stringify([new Number(3), new String("s"), new Boolean(false)]));
const parsed = JSON.parse('{"a":[1,2,{"b":"c"}],"n":1e3,"e":-0.5,"u":"\\u00e9","5":true}', (k, v) => (k === "n" ? v * 2 : v));
print(Object.keys(parsed).join() + " " + parsed.n + " " + parsed.u + " " + parsed.a[2].b);
for (const bad of ["{a:1}", "[1,]", "'x'", "01", "", "{\"a\":1}}"]) { try { JSON.parse(bad); print("parsed " + bad); } catch (e) { print(e.name); } }
const cyclic = {}; cyclic.self = cyclic; try { JSON.stringify(cyclic); } catch (e) { print(e.name); }
try { JSON.stringify({ big: 1n }); } catch (e) { print(e.name); }

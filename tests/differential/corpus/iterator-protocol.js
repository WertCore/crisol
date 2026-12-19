const log = [];
function tracked(items) {
  let i = 0;
  return {
    [Symbol.iterator]() { log.push("iter"); return this; },
    next() { log.push("next" + i); return i < items.length ? { value: items[i++], done: false } : { value: "ret", done: true }; },
    return(v) { log.push("return"); return { done: true, value: v }; },
  };
}
for (const x of tracked([1, 2, 3])) { if (x === 2) break; } print(log.join()); log.length = 0;
const [a, b] = tracked([1, 2, 3]); print(a + b + " " + log.join()); log.length = 0;
const [p, ...rest] = tracked([1, 2, 3]); print(p + ":" + rest.join() + " " + log.join()); log.length = 0;
try { for (const x of tracked([1])) throw new Error("x"); } catch { print(log.join()); } log.length = 0;
print(Array.from(tracked([4, 5]), x => x * 2).join() + " " + log.join()); log.length = 0;
const m = new Map([[1, "a"], [2, "b"]]); const mi = m[Symbol.iterator](); print(JSON.stringify(mi.next()) + " " + Object.prototype.toString.call(mi));
print([..."ab"].join() + " " + [...new Set("hello")].join("") + " " + [...[1, 2].keys()].join() + " " + [...["x"].entries()].join());
const ai = [1, 2, 3].values(); ai.next(); print([...ai].join());

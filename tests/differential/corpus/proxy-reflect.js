const log = [];
const target = { a: 1, b: 2 };
const p = new Proxy(target, {
  get(t, k, r) { log.push("get " + String(k)); return Reflect.get(t, k, r); },
  set(t, k, v, r) { log.push("set " + k); return Reflect.set(t, k, v * 10, r); },
  has(t, k) { log.push("has " + k); return k !== "b" && k in t; },
  deleteProperty(t, k) { log.push("delete " + k); return delete t[k]; },
  ownKeys(t) { log.push("ownKeys"); return Reflect.ownKeys(t).reverse(); },
});
p.c = 3; print(p.c); print("b" in p); delete p.a; print(Object.keys(p).join()); print(JSON.stringify(p)); print(log.join(" | "));
const fnProxy = new Proxy(function (a, b) { return a + b; }, { apply(t, thisArg, args) { return t(...args) * 2; }, construct(t, args) { return { made: args.length }; } });
print(fnProxy(1, 2) + " " + new fnProxy(1, 2, 3).made);
const { proxy, revoke } = Proxy.revocable({}, {}); revoke(); try { proxy.x; } catch (e) { print(e.name); }
print(Reflect.has({ x: 1 }, "x") + " " + Reflect.ownKeys([1]).join() + " " + Reflect.apply(Math.max, null, [1, 3]) + " " + Reflect.construct(Date, [0]).getTime());
print(Reflect.defineProperty(Object.freeze({}), "x", { value: 1 }) + " " + (Reflect.getPrototypeOf([]) === Array.prototype));

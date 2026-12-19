const o = { b: 1, 2: "two", a: 2, 1: "one", "-1": "neg", "01": "lead", 4294967294: "max", 4294967295: "beyond" };
o.c = 3; o[0] = "zero"; o["1.5"] = "frac";
print(Object.keys(o).join()); print(JSON.stringify(o)); for (const k in o) print(k);
print(Object.values(o).length + " " + Object.entries(o)[0].join("="));
const proto = { inherited: 1, b: "shadowed" }; const child = Object.create(proto); child.own = 1; child.b = 2;
const seen = []; for (const k in child) seen.push(k); print(seen.join());
delete o.a; o.a = "again"; print(Object.keys(o).slice(-3).join());
print(JSON.stringify(Object.fromEntries([["x", 1], ["y", [2]]])) + " " + JSON.stringify(Object.assign({}, "ab", null, [9])));
print(Reflect.ownKeys({ [Symbol.iterator]: 0, z: 1, 3: 2 }).map(String).join());

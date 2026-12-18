const values = [0, -0, "", "0", "1", " ", null, undefined, NaN, [], [0], [1, 2], {}, true, false, "abc"];
const names = values.map(v => Array.isArray(v) ? "[" + v + "]" : typeof v === "object" && v !== null ? "{}" : typeof v === "string" ? JSON.stringify(v) : String(v));
for (let i = 0; i < values.length; i++) {
  let row = names[i] + ":";
  for (let j = 0; j < values.length; j++) row += values[i] == values[j] ? "1" : "0";
  print(row + " " + !!values[i] + " " + Number(values[i]) + " " + typeof values[i]);
}
const order = []; const obj = { valueOf() { order.push("valueOf"); return 42; }, toString() { order.push("toString"); return "str"; } };
print(obj + 1); print(`${obj}`); print(obj * 1); print(String(obj)); print([obj] + ""); print(order.join());
print([] + []); print([] + {}); print(1 + "2" - 1); print("3" * "4"); print(true + 1); print(null + 1); print(undefined + 1); print("b" + "a" + +"a" + "a");
print(1 < 2 < 3); print(3 > 2 > 1); print("2" > "12"); print(2 > "12"); print(null >= 0); print(null == 0); print(undefined == null);

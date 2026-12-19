const h = [1, , 3, , 5];
print(h.length); print(1 in h); print(h.join("-")); print(JSON.stringify(h)); print(h.map(x => x * 2).join("-"));
let visits = 0; h.forEach(() => visits++); print(visits);
print(h.filter(() => true).length); print(Object.keys(h).join()); print(h.indexOf(undefined)); print(h.includes(undefined));
print([, "a"].findIndex(x => x === undefined)); print([...[, 1]].length + "," + (0 in [...[, 1]]));
const arr = [1, 2, 3]; delete arr[1]; print(arr.length + "," + arr.join() + "," + (1 in arr));
const sparse = []; sparse[3] = "x"; sparse[1] = "y"; for (const k in sparse) print("key " + k);
print(Array.from({ length: 3 }).join("|") + " " + new Array(2).join("x") + " " + [, ,].length);

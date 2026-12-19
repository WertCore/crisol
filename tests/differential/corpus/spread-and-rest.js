const merged = { ...{ a: 1, b: 2 }, ...null, ...undefined, ..."hi", ...[9], b: 3 }; print(JSON.stringify(merged));
function sum(...nums) { return nums.reduce((s, n) => s + n, 0); } print(sum(...[1, 2], 3, ...new Set([4, 4, 5])));
print(Math.max(...[], -Infinity) + " " + [..."abc", ...[1, 2]].length + " " + [...[, 1]].join("-"));
const withGetter = { get g() { return "got"; } }; const copied = { ...withGetter }; print(Object.getOwnPropertyDescriptor(copied, "g").value);
print(Array.prototype.concat.call([1], [2, [3]], 4).length);
function args() { return [...arguments].reverse().join(); } print(args(1, 2, 3));
const obj = { f(...a) { return this.v + a.length; }, v: 10 }; print(obj.f(...[1, 2, 3]));
print(new Date(...[0]).getTime() + " " + String.fromCharCode(...[104, 105]));

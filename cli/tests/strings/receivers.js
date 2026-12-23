const out = [];
function len(x) { return x.length; }
function cc(x) { return x.charAt; }
const o = Object.create(String.prototype);
const lone = "abc\uD800";
const rope = "x".repeat(40) + "y".repeat(40);
const vals = [o, lone, o, rope, o, "short", o, lone + "z", o, rope + rope];
for (let r = 0; r < 3; r++) for (const v of vals) out.push(len(v));
for (const v of vals) out.push(typeof cc(v));
const it = [1, 2][Symbol.iterator]();
Object.setPrototypeOf(it, String.prototype);
for (let r = 0; r < 3; r++) for (const v of [it, "a".repeat(50) + "b".repeat(50), it, "\uDC00xyz", it]) out.push(len(v));
const m = new Map(); Object.setPrototypeOf(m, String.prototype);
for (let r = 0; r < 2; r++) for (const v of [m, "q".repeat(70) + "r", m, "\uD801"]) out.push(len(v));
print(out.join(","));
return "end";

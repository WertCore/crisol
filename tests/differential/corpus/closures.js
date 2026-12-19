function counter() { let n = 0; return { inc: () => ++n, dec: () => --n, get value() { return n; } }; }
const c1 = counter(), c2 = counter(); c1.inc(); c1.inc(); c2.dec(); print(c1.value + "," + c2.value);
const fns = []; for (let i = 0; i < 3; i++) fns.push(() => i); print(fns.map(f => f()).join());
const vfns = []; for (var j = 0; j < 3; j++) vfns.push(() => j); print(vfns.map(f => f()).join());
const once = f => { let done = false, r; return (...a) => done ? r : (done = true, r = f(...a)); };
const o = once(x => x * 2); print(o(5) + "," + o(100));
function curry(f) { return function c(...a) { return a.length >= f.length ? f(...a) : (...b) => c(...a, ...b); }; }
print(curry((a, b, c) => a + b + c)(1)(2)(3));
let shared = 1; const read = () => shared; shared = 2; print(read());
function makeAdders() { const out = []; for (const k of [10, 20]) out.push(x => x + k); return out; } print(makeAdders().map(f => f(1)).join());
const fib = (() => { const memo = {}; const f = n => n < 2 ? n : memo[n] ?? (memo[n] = f(n - 1) + f(n - 2)); return f; })(); print(fib(70));
print((function () { return typeof arguments + arguments.length; })(1, 2, 3));
print((x => { const inner = () => this === globalThis; return inner(); })());

function* counter(limit) { let i = 0; while (i < limit) { const reset = yield i++; if (reset) i = 0; } return "end"; }
const g = counter(3); print(JSON.stringify([g.next(), g.next(), g.next(true), g.next(), g.next(), g.next(), g.next()]));
function* delegating() { const r = yield* counter(2); yield "inner returned " + r; yield* [7, 8]; yield* "hi"; }
print([...delegating()].join("|"));
function* withFinally() { try { yield 1; yield 2; } finally { print("cleanup"); } }
for (const v of withFinally()) { print("got " + v); break; }
const it = withFinally(); it.next(); print(JSON.stringify(it.return("early"))); print(JSON.stringify(it.next()));
function* catcher() { while (true) { try { yield "waiting"; } catch (e) { print("caught " + e); return "stopped"; } } }
const c = catcher(); c.next(); print(JSON.stringify(c.throw("boom")));
const fibs = function* () { let [a, b] = [0, 1]; for (;;) { yield a; [a, b] = [b, a + b]; } };
const first = []; for (const f of fibs()) { if (f > 100) break; first.push(f); } print(first.join());
const obj = { *[Symbol.iterator]() { yield* Object.keys(this); }, x: 1, y: 2 }; print([...obj].join());
print(typeof counter + " " + Object.prototype.toString.call(counter(1)) + " " + (counter(1)[Symbol.iterator]() !== null));

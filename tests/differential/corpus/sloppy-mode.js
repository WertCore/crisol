function who() { return this === globalThis; } print(who()); print(typeof who.call(5)); print(who.call(null));
function args(a) { a = 2; return arguments[0]; } print(args(1));
function args2(a) { arguments[0] = "changed"; return a; } print(args2("orig"));
implicitGlobal = "made"; print(globalThis.implicitGlobal); print(delete globalThis.implicitGlobal);
var declared = 1; print(delete globalThis.declared);
const frozen = Object.freeze({ a: 1 }); frozen.a = 2; print(frozen.a);
print(typeof (function () { return arguments.callee; })());
with ({ inWith: "with works" }) { print(inWith); }
print(010 + " " + 0o10);

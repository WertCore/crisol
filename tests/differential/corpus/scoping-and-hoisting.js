print(typeof hoisted + " " + typeof later + " " + typeof notYet);
function hoisted() { return "h"; }
var later = function () {};
try { print(letLater); } catch (e) { print(e.name); }
let letLater = 1;
var v = "global var"; let l = "global let";
print(globalThis.v + " " + globalThis.l + " " + ("v" in globalThis) + " " + (this === globalThis));
{ function blockFn() { return "block"; } let inner = 1; var leaks = "leaked"; }
print(typeof blockFn + " " + typeof inner + " " + leaks);
const fns = []; for (var i = 0; i < 2; i++) { let j = i; fns.push(() => i + ":" + j); } print(fns.map(f => f()).join());
function shadow() { var x = "outer"; { let x = "inner"; } return x; } print(shadow());
function argsShadow(a) { var a; return a; } print(argsShadow("param kept"));
function defaultsScope(a, b = () => a) { var a = "body"; return b(); } print(defaultsScope("param"));
(function () { "use strict"; print(this === undefined); })(); (function () { print(this === globalThis); })();
print(typeof undeclared + " " + (() => { try { undeclared; } catch (e) { return e.name; } })());
label: { var inLabel = 1; } print(inLabel);
const counter = (function () { let count = 0; return () => ++count; })(); counter(); print(counter());

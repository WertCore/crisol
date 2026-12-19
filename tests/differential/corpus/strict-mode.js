"use strict";
function who() { return this; } print(who() === undefined); print(who.call(5) === 5); print(typeof who.call("s"));
try { undeclared = 1; } catch (e) { print(e.name); }
try { Object.freeze([1]).push(2); } catch (e) { print(e.name); }
try { delete Object.prototype; } catch (e) { print(e.name); }
try { ({ get x() { return 1; } }).x = 2; } catch (e) { print(e.name); }
try { "str".length = 1; } catch (e) { print(e.name); }
function args(a) { a = 2; return arguments[0]; } print(args(1));
try { (function () { return arguments.callee; })(); } catch (e) { print(e.name); }
print((() => typeof this)());

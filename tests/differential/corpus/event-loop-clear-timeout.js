// Clearing a pending timer, a fired one, an unknown id and a timer from another timer's callback.
const a = setTimeout(() => print("a should not run"), 0);
const b = setTimeout(() => print("b runs"), 0);
clearTimeout(a);
const c = setTimeout(() => print("c should not run"), 30);
setTimeout(() => {
  print("d clears c");
  clearTimeout(c);
  clearTimeout(b);
}, 0);
const e = setTimeout(() => print("e should not run"), 0);
clearInterval(e);
const f = setInterval(() => print("f should not run"), 0);
clearTimeout(f);
clearTimeout();
clearTimeout(undefined);
clearTimeout(null);
clearTimeout(987654);
clearTimeout("nope");
clearTimeout({});
const self = setTimeout(() => {
  clearTimeout(self);
  print("clearing itself while running is harmless");
}, 0);
print(typeof a === typeof b ? "handles share a type" : "handles differ");
print(a === b ? "handles collide" : "handles are distinct");

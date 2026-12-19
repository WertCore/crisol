// A queueMicrotask callback that throws ends the program at once, before the jobs after it.
queueMicrotask(() => print("q1"));
queueMicrotask(() => {
  throw new TypeError("bad microtask");
});
queueMicrotask(() => print("never: q3"));
Promise.resolve().then(() => print("never: a later reaction"));
setTimeout(() => print("never: a timer"), 0);
print("sync");

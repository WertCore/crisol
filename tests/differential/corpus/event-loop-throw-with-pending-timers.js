// A script that throws still drains its microtasks, but runs none of its timers.
setTimeout(() => print("never: a timer"), 0);
Promise.resolve().then(() => {
  print("microtask still runs");
  setTimeout(() => print("never: a timer set by a microtask"), 0);
});
throw new EvalError("the script failed");

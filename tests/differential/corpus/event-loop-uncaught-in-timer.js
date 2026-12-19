// A timer callback that throws ends the program at once: nothing it queued and no later timer runs.
setTimeout(() => print("first"), 0);
setTimeout(() => {
  print("second throws");
  Promise.resolve().then(() => print("never: a microtask after the throw"));
  throw new RangeError("boom");
}, 0);
setTimeout(() => print("never: the third timer"), 0);
setTimeout(() => print("never: a later timer"), 20);

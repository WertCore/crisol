// A timer set by a microtask runs after the timers set before it for the same delay; one set by a
// timer runs in a later turn than every timer already due.
Promise.resolve().then(() => {
  print("p1");
  setTimeout(() => print("timer from p1"), 0);
  queueMicrotask(() => print("q from p1"));
});
setTimeout(() => {
  print("timer top");
  Promise.resolve().then(() => {
    print("microtask of timer top");
    setTimeout(() => print("timer from a timer's microtask"), 0);
  });
}, 0);
queueMicrotask(() => {
  print("q top");
  Promise.resolve().then(() => setTimeout(() => print("timer from q top's reaction"), 0));
});
print("sync");

// requestAnimationFrame against sync code and microtasks (D-465). No engine here has rAF, so the
// reference is event-loop-raf-ordering.expected, written from the HTML standard:
// - §8.1.7.3: the script's microtask checkpoint runs before "update the rendering", so a callback
//   requested by one of the script's microtasks is in the map when the first frame starts;
// - §8.10 "run the animation frame callbacks": the frame invokes every callback in the map when it
//   starts, in order, each followed by a microtask checkpoint ("clean up after running script");
//   a callback requested during the frame waits for the next one.
print("sync 1");
requestAnimationFrame(() => {
  print("raf 1");
  Promise.resolve()
    .then(() => print("raf 1 promise"))
    .then(() => print("raf 1 promise 2"));
  queueMicrotask(() => print("raf 1 microtask"));
  requestAnimationFrame(() => print("raf 4, next frame"));
});
requestAnimationFrame(async () => {
  print("raf 2");
  await null;
  print("raf 2 after await");
});
Promise.resolve().then(() => print("promise"));
queueMicrotask(() => {
  print("microtask");
  requestAnimationFrame(() => print("raf 3, from a microtask"));
});
print("sync 2");

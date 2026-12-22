// requestAnimationFrame against timers (D-465; reference: event-loop-raf-timers.expected, from the
// HTML standard). §8.1.7.3 runs one task, then the microtask checkpoint, then "update the
// rendering"; §8.10 runs every callback of a frame before the loop takes another task. So a timer
// set by a frame's callback runs after the whole frame, and a callback a timer requests runs after
// the timer and its microtasks. Which of a zero-delay timer and the next frame comes first depends
// on the clock in a browser too, so nothing here races the two: the timers are 2 s apart, well past any startup delay, so the first frame always comes first.
setTimeout(() => {
  print("timer at 2 s");
  requestAnimationFrame((t) => print("raf from the timer " + typeof t));
  Promise.resolve().then(() => print("timer promise"));
  setTimeout(() => print("timer at 4 s"), 2000);
}, 2000);
requestAnimationFrame(() => {
  print("raf 1");
  setTimeout(() => print("timeout from raf 1"), 0);
  Promise.resolve().then(() => print("raf 1 promise"));
});
requestAnimationFrame(() => print("raf 2"));
const frame = () => new Promise((resolve) => requestAnimationFrame(resolve));
(async () => {
  const t = await frame();
  print("awaited the frame " + typeof t);
})();

// cancelAnimationFrame (D-465; reference: event-loop-raf-cancel.expected, from the HTML standard).
// §8.10: a handle is the global's counter from 1; cancelling removes the callback from the map, and
// "run the animation frame callbacks" skips a handle no longer in it, so a callback cancelled by an
// earlier one in the same frame does not run. The handle is a WebIDL `unsigned long`.
const a = requestAnimationFrame(() => print("never a"));
const b = requestAnimationFrame(() => {
  print("b");
  cancelAnimationFrame(c);
  cancelAnimationFrame(b);
  cancelAnimationFrame(12345);
  const later = requestAnimationFrame(() => print("never later"));
  Promise.resolve().then(() => cancelAnimationFrame(later));
  requestAnimationFrame(() => print("next frame"));
});
const c = requestAnimationFrame(() => print("never c"));
requestAnimationFrame(() => print("d"));
cancelAnimationFrame(a);
const e = requestAnimationFrame(() => print("never e"));
cancelAnimationFrame(String(e));
const f = requestAnimationFrame(() => print("never f"));
cancelAnimationFrame(f + 2 ** 32);
print([a, b, c, e, f].join());

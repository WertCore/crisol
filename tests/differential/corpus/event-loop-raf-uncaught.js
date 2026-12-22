// An animation frame callback that throws (D-465; reference: event-loop-raf-uncaught.expected).
// HTML invokes the callback with "report" and carries on; crisol's command-line host treats it as a
// timer's throw (D-461): the program's uncaught error, reported at once, nothing more running.
requestAnimationFrame(() => print("first"));
requestAnimationFrame(() => {
  print("second");
  Promise.resolve().then(() => print("never"));
  throw new RangeError("boom");
});
requestAnimationFrame(() => print("never"));
setTimeout(() => print("never"), 60000); // never due: the throw ends the program first

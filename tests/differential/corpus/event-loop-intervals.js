// setInterval: arguments reach every call, it repeats until cleared (from inside its own callback
// too), and clearTimeout and clearInterval are interchangeable.
let ticks = 0;
let other = 0;
let finished = 0;
function finish() {
  if (++finished === 2) setTimeout(() => print("both cleared: " + ticks + " and " + other + " ticks"), 5);
}
const id = setInterval((a, b) => {
  ticks++;
  print("tick " + ticks + " " + a + b);
  Promise.resolve().then(() => print("tick " + ticks + " microtask"));
  if (ticks === 5) {
    clearInterval(id);
    print("cleared");
    finish();
  }
}, 1, "x", "y");
const second = setInterval(() => {
  other++;
  if (other === 3) {
    clearTimeout(second);
    finish();
  }
}, 2);
const never = setInterval(() => print("never"), 0);
clearInterval(never);

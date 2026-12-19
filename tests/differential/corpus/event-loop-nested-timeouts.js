// Nested setTimeout(0): each level is a new turn, so a sibling set at the start runs after level 0
// and before level 1. No 4 ms clamp is observable in the order.
let depth = 0;
function nest() {
  print("depth " + depth);
  if (++depth < 8) setTimeout(nest, 0);
}
setTimeout(nest, 0);
setTimeout(() => print("sibling"), 0);
let other = 0;
function interleave(tag) {
  print(tag + " " + other);
  if (++other < 6) setTimeout(interleave, 0, tag === "a" ? "b" : "a");
}
setTimeout(interleave, 0, "a");

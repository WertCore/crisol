// An error a timer callback catches is no error; a rejection nobody handles is not reported.
setTimeout(() => {
  try {
    null.x;
  } catch (error) {
    print("caught " + error.name);
  }
}, 0);
setTimeout(() => {
  Promise.reject(new Error("ignored"));
  print("unhandled rejection left alone");
}, 0);
setTimeout(async () => {
  try {
    await Promise.reject(new RangeError("awaited"));
  } catch (error) {
    print("async caught " + error.name);
  }
}, 0);
setTimeout(() => print("last"), 10);

// queueMicrotask and promise reactions share one FIFO queue; async functions resume on it too.
Promise.resolve().then(() => print("then 1"));
queueMicrotask(() => print("qm 1"));
Promise.resolve().then(() => print("then 2")).then(() => print("then 2b"));
queueMicrotask(() => {
  print("qm 2");
  queueMicrotask(() => print("qm nested"));
  Promise.resolve().then(() => print("then from qm 2"));
});
(async () => {
  print("async start");
  await null;
  print("async after await 1");
  await new Promise((resolve) => queueMicrotask(resolve));
  print("async after await 2");
})();
queueMicrotask(function () {
  print("arguments " + arguments.length);
  print("this is " + (this === undefined ? "undefined" : this === globalThis ? "global" : "other"));
});
try {
  queueMicrotask(42);
} catch (error) {
  print("queueMicrotask(42) " + (error instanceof TypeError));
}
try {
  setTimeout("print('code')", 0);
} catch (error) {
  print("setTimeout(string) " + (error instanceof TypeError));
}
try {
  setInterval();
} catch (error) {
  print("setInterval() " + (error instanceof TypeError));
}
print("sync end");

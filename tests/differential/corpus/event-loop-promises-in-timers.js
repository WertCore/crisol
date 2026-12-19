// Every microtask a timer callback queues runs before the next timer, however deep the chain.
setTimeout(() => {
  print("t1 start");
  Promise.resolve().then(() => print("t1 p1")).then(() => print("t1 p2")).then(() => print("t1 p3"));
  queueMicrotask(() => print("t1 q"));
  print("t1 end");
}, 0);
setTimeout(() => {
  print("t2");
  Promise.reject(new Error("handled")).catch((e) => print("t2 caught " + e.message));
}, 0);
setTimeout(() => {
  print("t3");
  let chain = Promise.resolve(0);
  for (let i = 1; i <= 5; i++) chain = chain.then((n) => n + i);
  chain.then((n) => print("t3 chain " + n));
}, 0);
setTimeout(() => print("t4"), 0);

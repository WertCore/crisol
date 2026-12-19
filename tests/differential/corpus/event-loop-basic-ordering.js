// Sync code, then every microtask (promise reactions and queueMicrotask in the order queued), then
// the timers by due time and scheduling order (D-461).
print("sync 1");
setTimeout(() => print("timeout 0"), 0);
Promise.resolve().then(() => print("promise 1"));
queueMicrotask(() => print("microtask 1"));
Promise.resolve().then(() => print("promise 2")).then(() => print("promise 2b"));
setTimeout(() => print("timeout 1 ms"), 1);
setTimeout(() => print("timeout 60 ms"), 60);
setTimeout(() => print("timeout 30 ms"), 30);
setTimeout(() => print("timeout negative"), -5);
setTimeout(() => print("timeout NaN"), NaN);
setTimeout(() => print("timeout string 0"), "0");
setTimeout(() => print("timeout no delay"));
queueMicrotask(() => print("microtask 2"));
print("sync 2");

// async functions awaiting timers: Promise.all over sleeps, a sequential loop of sleeps, and the
// arguments and delay coercion setTimeout performs. Timers that race are set back to back, so the
// order cannot depend on how long the code between them takes.
setTimeout((a, b, c) => print("arguments " + [a, b, c].join("/")), 0, 1, "two", 3n);
setTimeout(() => print("valueOf delay fired"), { valueOf() { print("valueOf read"); return 2; } });
try {
  setTimeout(() => {}, Symbol("no"));
} catch (error) {
  print("symbol delay " + (error instanceof TypeError));
}
try {
  setTimeout(() => {}, 1n);
} catch (error) {
  print("bigint delay " + (error instanceof TypeError));
}
const sleep = (ms, value) => new Promise((resolve) => setTimeout(resolve, ms, value));
async function worker(name, ms) {
  print(name + " start");
  const value = await sleep(ms, name + "!");
  print("got " + value);
  await null;
  print(name + " end");
  return name;
}
(async () => {
  const results = await Promise.all([worker("slow", 80), worker("fast", 20)]);
  print(results.join());
  for (const ms of [3, 2, 1]) {
    await sleep(ms);
    print("slept " + ms);
  }
  const winner = await Promise.race([sleep(40, "late"), sleep(2, "early")]);
  print("race " + winner);
})();
print("sync done");

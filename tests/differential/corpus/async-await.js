const log = [];
async function a() { log.push("a start"); await b(); log.push("a end"); return "A"; }
async function b() { log.push("b"); }
async function failing() { await null; throw new TypeError("async fail"); }
a().then(v => log.push("a resolved " + v));
failing().catch(e => log.push("caught " + e.name));
(async () => { for (const x of [1, 2]) { await x; log.push("loop " + x); } })();
(async () => { try { await Promise.reject(new Error("r")); } catch (e) { log.push("try/catch " + e.message); } finally { log.push("async finally"); } })();
async function* gen() { yield 1; await null; yield 2; }
(async () => { const got = []; for await (const v of gen()) got.push(v); log.push("for await " + got.join()); })();
const arrow = async x => x * 2; arrow(21).then(v => log.push("arrow " + v));
log.push("sync");
let chain = Promise.resolve(); for (let i = 0; i < 20; i++) chain = chain.then(() => {});
chain.then(() => print(log.join("\n")));
print(Object.prototype.toString.call(a) + " " + (a() instanceof Promise));

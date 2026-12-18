// Map and Set: insertion, lookup, deletion, iteration, with string and number keys.
const SCALE = 20;

let sum = 0;
for (let r = 0; r < 10 * SCALE; r++) {
  const m = new Map();
  for (let i = 0; i < 20000; i++) m.set(i * 7, i);
  for (let i = 0; i < 40000; i++) {
    const v = m.get(i);
    if (v !== undefined) sum = (sum + v) | 0;
  }
  for (let i = 0; i < 20000; i += 3) m.delete(i * 7);
  for (const [k, v] of m) sum = (sum + ((k ^ v) & 1023)) | 0;
  sum = (sum + m.size) | 0;

  const sm = new Map();
  for (let i = 0; i < 5000; i++) {
    const k = "key" + (i % 1500);
    sm.set(k, (sm.get(k) || 0) + 1);
  }
  sm.forEach((v, k) => {
    sum = (sum + v + k.length) | 0;
  });

  const s = new Set();
  for (let i = 0; i < 30000; i++) s.add((i * 31) % 10007);
  sum = (sum + s.size) | 0;
  for (let i = 0; i < 10007; i += 5) if (s.has(i)) sum = (sum + 1) | 0;
  for (const v of s) sum = (sum + (v & 7)) | 0;
}

// crisol and QuickJS have `print`; Node.js has only `console.log`.
const log = typeof print === "function" ? print : console.log;
log("collections " + sum);

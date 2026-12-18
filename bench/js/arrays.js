// Arrays: indexed loops, push/pop, and the callback-taking methods.
const SCALE = 8;

let seed = 2463534242;
function rand() {
  seed ^= seed << 13;
  seed ^= seed >>> 17;
  seed ^= seed << 5;
  return seed >>> 0;
}

let sum = 0;
for (let r = 0; r < 20 * SCALE; r++) {
  const a = [];
  for (let i = 0; i < 10000; i++) a.push(rand() % 100000);
  const b = a.map((x) => x * 2).filter((x) => x % 3 !== 0);
  sum = (sum + b.reduce((s, x) => (s + x) | 0, 0)) | 0;
  b.sort((x, y) => x - y);
  sum = (sum + b[0] + b[b.length >> 1] + b[b.length - 1]) | 0;
  sum = (sum + a.indexOf(a[5000]) + (a.includes(-1) ? 1 : 0)) | 0;
  const c = a.slice(100, 5100).reverse().concat(b.slice(0, 100));
  sum = (sum + c.length + c[7]) | 0;
  sum = (sum + (a.some((x) => x === 77777) ? 1 : 0) + (a.every((x) => x >= 0) ? 1 : 0)) | 0;
  sum = (sum + a.findIndex((x) => x > 99990)) | 0;
  while (a.length > 5000) sum = (sum + a.pop()) | 0;
}

// Plain indexed reads and writes on a dense array.
const grid = new Array(256 * 256).fill(0);
for (let r = 0; r < 20 * SCALE; r++) {
  for (let i = 0; i < grid.length; i++) {
    grid[i] = (grid[i] + i * r) & 0xffff;
  }
}
for (let i = 0; i < grid.length; i += 97) sum = (sum + grid[i]) | 0;

// crisol and QuickJS have `print`; Node.js has only `console.log`.
const log = typeof print === "function" ? print : console.log;
log("arrays " + sum);

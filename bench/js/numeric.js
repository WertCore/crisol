// Numeric loops: integer bit operations, float arithmetic, a sieve, nested loops.
const SCALE = 5;

let sum = 0;

// Sieve of Eratosthenes.
const N = 500000;
for (let r = 0; r < 4 * SCALE; r++) {
  const comp = new Array(N + 1).fill(false);
  let primes = 0;
  for (let i = 2; i <= N; i++) {
    if (!comp[i]) {
      primes++;
      for (let j = i * i; j <= N; j += i) comp[j] = true;
    }
  }
  sum = (sum + primes) | 0;
}

// Integer hashing.
let x = 1;
for (let i = 0; i < 3000000 * SCALE; i++) {
  x = (Math.imul(x ^ (x >>> 15), 0x2c1b3c6d) + i) | 0;
  x ^= x << 7;
}
sum = (sum + x) | 0;

// Floating point: a Mandelbrot grid, counted in integers so no float is ever printed.
const H = 120 * SCALE;
let inside = 0;
for (let py = 0; py < H; py++) {
  for (let px = 0; px < 160; px++) {
    const cr = (px / 160) * 3.0 - 2.0;
    const ci = (py / H) * 2.0 - 1.0;
    let zr = 0.0;
    let zi = 0.0;
    let k = 0;
    while (k < 100 && zr * zr + zi * zi < 4.0) {
      const t = zr * zr - zi * zi + cr;
      zi = 2.0 * zr * zi + ci;
      zr = t;
      k++;
    }
    inside = (inside + k) | 0;
  }
}
sum = (sum + inside) | 0;

// Matrix multiply on nested arrays.
const M = 60;
const A = [];
const B = [];
for (let i = 0; i < M; i++) {
  A.push([]);
  B.push([]);
  for (let j = 0; j < M; j++) {
    A[i].push((i * j) % 7);
    B[i].push((i + j) % 5);
  }
}
for (let r = 0; r < 5 * SCALE; r++) {
  for (let i = 0; i < M; i++) {
    for (let j = 0; j < M; j++) {
      let acc = 0;
      for (let k = 0; k < M; k++) acc += A[i][k] * B[k][j];
      sum = (sum + acc) | 0;
    }
  }
}

// crisol and QuickJS have `print`; Node.js has only `console.log`.
const log = typeof print === "function" ? print : console.log;
log("numeric " + sum);

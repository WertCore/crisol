// Function calls: the uniform call path (ROADMAP §M13) is the main suspect, so this is
// recursion, closures, callbacks into array methods, and method calls on an object.
const SCALE = 15;

function fib(n) {
  return n < 2 ? n : fib(n - 1) + fib(n - 2);
}

function makeCounter(step) {
  let count = 0;
  return function () {
    count = (count + step) | 0;
    return count;
  };
}

function apply3(f, a, b, c) {
  return f(f(a, b), c);
}

function add(a, b) {
  return (a + b) | 0;
}

const calc = {
  total: 0,
  bump(x) {
    this.total = (this.total + x) | 0;
    return this;
  },
};

let sum = 0;
for (let r = 0; r < 4 * SCALE; r++) {
  sum = (sum + fib(25)) | 0;
}

const counters = [];
for (let i = 0; i < 8; i++) counters.push(makeCounter(i + 1));
for (let i = 0; i < 400000 * SCALE; i++) {
  sum = (sum + counters[i & 7]()) | 0;
}

for (let i = 0; i < 400000 * SCALE; i++) {
  sum = (sum + apply3(add, i, 1, 2)) | 0;
  sum = (sum + apply3((a, b) => (a ^ b) | 0, i, 3, 5)) | 0;
}

for (let i = 0; i < 400000 * SCALE; i++) {
  calc.bump(i & 15).bump(1);
}
sum = (sum + calc.total) | 0;

const xs = [];
for (let i = 0; i < 1000; i++) xs.push(i);
for (let r = 0; r < 200 * SCALE; r++) {
  xs.forEach(function (x, i) {
    sum = (sum + x * i) | 0;
  });
  sum = (sum + xs.reduce((acc, x) => (acc + x) | 0, 0)) | 0;
}

// crisol and QuickJS have `print`; Node.js has only `console.log`.
const log = typeof print === "function" ? print : console.log;
log("calls " + sum);

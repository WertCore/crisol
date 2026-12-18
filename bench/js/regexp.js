// Regular expressions: test, exec with groups, global replace, split, matchAll.
const SCALE = 30;

const words = ["alpha", "beta42", "gamma_7", "delta-x", "eps1lon", "zeta", "eta99", "theta"];
const lines = [];
for (let i = 0; i < 400; i++) {
  lines.push(`${i}: user${i % 37}@host${i % 5}.example.com ${words[i % 8]} ${i * 17}ms`);
}
const text = lines.join("\n");

const email = /([a-z0-9]+)@([a-z0-9]+)\.example\.com/;
const digits = /\d+/g;
const ident = /^[a-z_][a-z0-9_]*$/;

let sum = 0;
for (let r = 0; r < 30 * SCALE; r++) {
  for (let i = 0; i < lines.length; i++) {
    const m = email.exec(lines[i]);
    if (m) sum = (sum + m[1].length + m[2].length + m.index) | 0;
  }
  for (let i = 0; i < words.length; i++) if (ident.test(words[i])) sum = (sum + i) | 0;
  sum = (sum + text.replace(digits, "#").length) | 0;
  sum = (sum + text.split(/\s+/).length) | 0;
  let n = 0;
  for (const m of text.matchAll(/(\d+)ms/g)) n = (n + m[1].length) | 0;
  sum = (sum + n) | 0;
  sum = (sum + text.replace(/(user)(\d+)/g, (_, a, b) => b + a).length) | 0;
}

// crisol and QuickJS have `print`; Node.js has only `console.log`.
const log = typeof print === "function" ? print : console.log;
log("regexp " + sum);

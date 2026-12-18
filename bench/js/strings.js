// Strings: concatenation, slice, indexOf, template literals, split/join, char codes.
const SCALE = 20;

let sum = 0;
for (let r = 0; r < 30 * SCALE; r++) {
  let s = "";
  for (let i = 0; i < 2000; i++) s += String.fromCharCode(97 + (i % 26));
  for (let i = 0; i < 2000; i += 7) {
    sum = (sum + s.indexOf("xyz", i) + s.charCodeAt(i)) | 0;
  }
  const parts = [];
  for (let i = 0; i < 500; i++) parts.push(`item-${i}:${s.slice(i, i + 5)}`);
  const joined = parts.join(",");
  sum = (sum + joined.length) | 0;
  const back = joined.split(",");
  for (let i = 0; i < back.length; i += 13) {
    sum = (sum + back[i].length + (back[i].startsWith("item-1") ? 1 : 0)) | 0;
  }
  sum = (sum + joined.toUpperCase().lastIndexOf("ITEM-4")) | 0;
  sum = (sum + s.replace("abc", "-").length + s.trim().length + s.substring(10, 20).length) | 0;
}

let h = 0;
for (let i = 0; i < 100000 * SCALE; i++) {
  const t = "k" + i + "_" + (i & 255);
  for (let j = 0; j < t.length; j++) h = (Math.imul(h, 31) + t.charCodeAt(j)) | 0;
}
sum = (sum + h) | 0;

// crisol and QuickJS have `print`; Node.js has only `console.log`.
const log = typeof print === "function" ? print : console.log;
log("strings " + sum);

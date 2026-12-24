// D-482: RegExp fast paths — unmodified-RegExp guard and its invalidation, the for-of RegExp
// String Iterator step, exec subjects reused across strings, and the single-pass matcher's classes.
{
const log = typeof print === "function" ? print : console.log;
const out = [];
const re = /(\d+)/g;
const s = "a1b22c333";
function run(tag) {
  re.lastIndex = 0;
  const a = [];
  a.push(re.test(s), re.lastIndex);
  re.lastIndex = 0;
  a.push(JSON.stringify(re.exec(s)), re.lastIndex);
  a.push(s.replace(re, "<$1>"), re.lastIndex);
  a.push(JSON.stringify(s.match(re)));
  a.push(JSON.stringify(s.split(/(\d)/)));
  a.push(JSON.stringify([...s.matchAll(re)].map(m => m[0] + "@" + m.index)));
  out.push(tag + ": " + a.join(" | "));
}
run("plain");
run("again");
const orig = RegExp.prototype.exec;
let calls = 0;
RegExp.prototype.exec = function (x) { calls++; return orig.call(this, x); };
run("user exec on proto"); out.push("calls>0 " + (calls > 0));
RegExp.prototype.exec = orig;
run("restored");
re.exec = function (x) { calls = -1000; return null; };
run("own exec"); out.push("calls " + calls);
delete re.exec;
run("own deleted");
Object.defineProperty(RegExp.prototype, "exec", { get() { out.push("getter"); return orig; }, configurable: true });
run("getter exec");
Object.defineProperty(RegExp.prototype, "exec", { value: orig, writable: true, configurable: true });
run("data again");
const r2 = /x/g;
Object.defineProperty(r2, "lastIndex", { writable: false, value: 0 });
try { r2.exec("x"); out.push("no throw"); } catch (e) { out.push("ro: " + e.constructor.name); }
try { out.push("test ro " + r2.test("y")); } catch (e) { out.push("ro test: " + e.constructor.name); }
const r3 = /x/g;
r3.lastIndex = { valueOf() { out.push("valueOf"); return 1; } };
out.push(String(r3.exec("xx") && r3.lastIndex));
const r4 = /y/y; r4.lastIndex = 1; out.push(String(r4.test("ay")), r4.lastIndex);
const sub = new (class extends RegExp {})("\\d", "g");
out.push(JSON.stringify("1a2".match(sub)));
/(z)/.exec("xyz"); out.push(RegExp.$1, RegExp.lastMatch, RegExp.leftContext);
Object.setPrototypeOf(r4, Object.prototype);
try { r4.exec("y"); } catch (e) { out.push("noproto " + e.constructor.name); }
log(out.join("\n"));
}
{
const log = typeof print === "function" ? print : console.log;
const out = [];
for (const m of "a1b22c333".matchAll(/(\d+)/g)) out.push(m[0] + "@" + m.index + ":" + m[1]);
for (const m of "abc".matchAll(/(?:)/g)) out.push("e" + m.index);
for (const m of "a\u{1F600}b".matchAll(/(?:)/gu)) out.push("u" + m.index);
for (const m of "a\u{1F600}b".matchAll(/(?:)/g)) out.push("n" + m.index);
const it = "x1x2".matchAll(/\d/g);
const proto = Object.getPrototypeOf(it);
const origNext = proto.next;
proto.next = function () { const r = origNext.call(this); out.push("custom " + JSON.stringify(r.value && r.value[0])); return r; };
for (const m of "x1x2".matchAll(/\d/g)) out.push("v" + m[0]);
proto.next = origNext;
for (const m of "q9".matchAll(/\d/g)) { out.push("b" + m[0]); break; }
const orig = RegExp.prototype.exec;
RegExp.prototype.exec = function (s) { out.push("exec"); return orig.call(this, s); };
for (const m of "x1x2".matchAll(/\d/g)) out.push("w" + m[0]);
RegExp.prototype.exec = orig;
try { proto.next.call({}); } catch (e) { out.push(e.constructor.name); }
const nonG = [..."a1b2".matchAll({ [Symbol.matchAll]: RegExp.prototype[Symbol.matchAll], flags: "", source: "\\d", exec: orig, lastIndex: 0, constructor: RegExp })];
out.push(nonG.length);
log(out.join("\n"));
}
{
const log = typeof print === "function" ? print : console.log;
const out = [];
const re = /(\w)(\d*)/;
const ss = ["a1", "é22b3", "x", "\u{1F600}q9", "\ud800z5", "zz", "日本7", "long string of text ".repeat(20) + "k9"];
for (let k = 0; k < 2; k++) for (const s of ss) { const m = re.exec(s); out.push(m && (m[0] + "," + m.index + "," + m[1])); out.push(RegExp.$1 + "|" + RegExp.lastMatch + "|" + RegExp.rightContext.length); }
const g = /./gu;
for (const s of ss) { g.lastIndex = 0; let n = 0; while (g.exec(s)) n++; out.push(n); }
log(out.join("\n"));
}
{
const log = typeof print === "function" ? print : console.log;
const out = [];
const re = /(\w)(\d*)/;
const ss = ["a1", "é22b3", "x", "\u{1F600}q9", "\ud800z5", "zz", "日本7", "long string of text ".repeat(20) + "k9", "a1"];
for (let k = 0; k < 2; k++) for (const s of ss) { const m = re.exec(s); out.push(m && (m[0] + "," + m.index + "," + m[1] + "," + m.input.length)); }
log(out.join("\n"));
}
{
const log = typeof print === "function" ? print : console.log;
const out = [];
const texts = ["", "a-z.+/,", "0-9 a b", "--//..", "\t x\ty", "!@#$%^&*()_+=-", "user12@host3.example.com 2091ms"];
for (const p of ["[\\w-z]+", "[\\d-a-z]+", "[\\w--/]+", "[a-\\d]+", "[\\s-]+", "[-\\w]+", "[\\w-]+", "[+--]+", "[a-z-0]+", "[--]+", "[\\--/]+", "\\d+", "(\\d+)ms", "([a-z0-9]+)@([a-z0-9]+)\\.example\\.com", "^[a-z_][a-z0-9_]*$", "\\s+"]) {
  for (const f of ["g", "gu", "gy", ""]) {
    let re; try { re = new RegExp(p, f); } catch (e) { out.push(p + "/" + f + " " + e.constructor.name); continue; }
    for (const t of texts) out.push(p + "/" + f + " " + JSON.stringify(t.match(re)) + " " + JSON.stringify(t.split(re)) + " " + t.replace(re, "<$&>"));
  }
}
log(out.join("\n"));
}
return "end";

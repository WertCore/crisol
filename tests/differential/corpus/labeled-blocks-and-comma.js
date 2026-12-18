let trace = "";
a: { trace += "a"; b: { trace += "b"; if (trace.length) break a; trace += "no"; } trace += "no"; }
print(trace);
const x = (trace += "!", trace.length, "comma result"); print(x + trace);
for (var i = 0, j = 10; i < 3; i++, j--); print(i + j);
switch (3) { case 1: case 3: print("grouped"); break; case 2: print("no"); }
let count = 0; loop: while (true) { switch (count++) { case 3: break loop; default: continue loop; } } print(count);
print(void 0 === undefined ? "void" : "nope"); print(typeof void 0); print([, , 1].length);

const name = "crisol", n = 3;
print(`Hello ${name}, ${n * 2} ${n > 2 ? "big" : "small"} ${[1, 2]} ${{}} ${null} ${undefined}`);
print(`nested ${`inner ${n + 1}`} done`); print(`line1\nline2\ttab \u0041 \x41 \``);
function tag(strings, ...values) { return JSON.stringify(strings) + JSON.stringify(strings.raw) + JSON.stringify(values); }
print(tag`a${1}b${2}`); print(tag``); print(tag`\unicode bad escape ${0}`);
const sameSite = s => s; const first = sameSite`x`; const second = sameSite`x`; print(first === second);
function call() { return sameSite`y`; } print(call() === call());
print(String.raw`C:\new\table${1 + 1}`); print(String.raw({ raw: ["a", "b", "c"] }, 1, 2, 3));
print(`${1}${2}` + `` + `${"" + 3}`);

const xs = [0, -0, 0.5, -0.5, 1.5, -1.5, 2.5, 0.49999999999999994, -0.49999999999999994, 4503599627370495.5, NaN, Infinity, -Infinity, 1e300];
for (const x of xs) print([Math.round(x), Math.floor(x), Math.ceil(x), Math.trunc(x), Math.sign(x), Math.abs(x)].map(v => Object.is(v, -0) ? "-0" : String(v)).join(" "));
print(Math.sqrt(2) + " " + Math.sqrt(-1) + " " + Math.sqrt(-0) + " " + Math.fround(5.5) + " " + Math.fround(5.05) + " " + Math.fround(2 ** 128));
print(Math.max() + " " + Math.min() + " " + Object.is(Math.max(-0, 0), 0) + " " + Object.is(Math.min(-0, 0), -0) + " " + Math.max(1, NaN, 3));
print(Math.pow(2, 10) + " " + 2 ** 3 ** 2 + " " + Math.pow(NaN, 0) + " " + Math.pow(1, Infinity) + " " + (-2) ** 3 + " " + Math.abs(-(2 ** 31)));
print(Number.isInteger(5.0) + " " + Number.isSafeInteger(2 ** 53) + " " + (Number.parseFloat === parseFloat) + " " + (0.1 + 0.2 === 0.3) + " " + (Math.abs(0.3 - (0.1 + 0.2)) < Number.EPSILON));

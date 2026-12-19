const xs = [0, 1.005, 1.45, 2.5, -2.5, 123.456, 0.000123, 1e21, 1e-10, 999.995, 5e-7, -0];
for (const x of xs) {
  print([x.toFixed(0), x.toFixed(2), x.toFixed(5)].join(" "));
  print([x.toPrecision(1), x.toPrecision(3), x.toPrecision(8)].join(" "));
  print([x.toExponential(0), x.toExponential(3)].join(" "));
}
print((1e21).toFixed(2));
print(NaN.toFixed(2) + " " + Infinity.toExponential(2) + " " + (-Infinity).toPrecision(3));
print((0.5).toFixed(0) + " " + (1.5).toFixed(0) + " " + (-1.5).toFixed(0));

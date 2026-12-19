const values = [0, -0, 1, -1, 0.1, 0.2, 0.1 + 0.2, 1 / 3, 2 / 3, 123e-20, 1e21, 1e-7, 1.5e-7, 123456789012345680000,
  2 ** 53, 2 ** 53 + 1, 2 ** 64, -(2 ** 31), 4294967295, 5e-324, Number.MAX_VALUE, Number.EPSILON,
  NaN, Infinity, -Infinity, 100, 1e20, 0.000001, 0.0000001, 25.5, -1e-300];
for (const v of values) print(String(v));
print(JSON.stringify(values));
print((255).toString(16) + " " + (255).toString(2) + " " + (-255).toString(36) + " " + (2 ** 40).toString(32));
print(Number("  12  ") + "," + Number("") + "," + Number("0x10") + "," + Number("1e3") + "," + Number("12px") + "," + Number("-0"));
print(parseInt("08") + "," + parseInt("0x1f") + "," + parseInt("1e3") + "," + parseFloat("1e3") + "," + parseFloat(".5.5") + "," + parseInt("  -12abc", 10));

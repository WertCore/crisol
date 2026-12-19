const big = 2n ** 100n; print(big); print(String(big)); print(big.toString(36)); print(-big / 7n); print(-big % 7n);
print(typeof big + " " + (big > Number.MAX_VALUE) + " " + (10n == 10) + " " + (10n === 10) + " " + (1n < 1.5));
print(BigInt.asIntN(64, 2n ** 63n) + " " + BigInt.asUintN(64, -1n) + " " + BigInt.asIntN(3, 7n));
print(BigInt("123456789012345678901234567890") * 3n); print(BigInt(Number.MAX_SAFE_INTEGER) + 2n); print(BigInt("0b1010") + BigInt("0o17"));
print(5n / 2n + " " + -5n / 2n + " " + 5n % -2n + " " + (-5n) % 2n + " " + (0n === -0n) + " " + (-(2n ** 64n)));
print(1n << 64n); print(-1n >> 3n); print(255n & 15n); print(5n | 2n); print(~0n); print(5n ^ 1n);
for (const bad of [() => 1n + 1, () => BigInt(1.5), () => 1n / 0n, () => BigInt("1.5"), () => +1n, () => 2n ** -1n, () => Math.max(1n)]) {
  try { print(bad()); } catch (e) { print(e.name); }
}
print([3n, 1n, 2n].sort().join() + " " + JSON.stringify({ n: 1n.toString() }) + " " + (0n ? "t" : "f") + " " + `${12n}`);

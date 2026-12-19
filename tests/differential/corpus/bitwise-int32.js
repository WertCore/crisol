const xs = [0, 1, -1, 2147483647, 2147483648, -2147483649, 4294967296, 4294967297, 1.9, -1.9, NaN, Infinity, 1e20, 2 ** 53];
for (const x of xs) print([x | 0, x >>> 0, x >> 1, x << 1, ~x, x & 0xffff, x ^ 0x55].join(","));
print(1 << 31); print(1 << 32); print(1 << 33); print(-1 >>> 0); print(-1 >>> 31); print(-1 >> 31); print(5 >>> -1);
print(Math.clz32(1) + "," + Math.clz32(0) + "," + Math.clz32(-1) + "," + Math.imul(0xffffffff, 5) + "," + Math.imul(3, 4));

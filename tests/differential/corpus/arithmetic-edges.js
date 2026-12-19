print(0 / 0); print(1 / 0); print(-1 / 0); print(1 / -0); print(-0 === 0); print(Object.is(-0, 0));
print(5 % 3); print(-5 % 3); print(5 % -3); print(-5 % -3); print(5.5 % 2); print(-0 % 5); print(Object.is(-0 % 5, -0));
print(Infinity % 2); print(2 % Infinity); print(Infinity - Infinity); print(Infinity * 0);
print(0.1 * 3); print(9007199254740993); print(2 ** 53 + 2); print(1e308 * 10); print(-1e308 * 10);
print(Number.MIN_VALUE / 2); print(Number.MAX_SAFE_INTEGER + 2);
print(2 ** -1074); print(2 ** 1023 * 2); print(10 ** 21);
print(7 / 2 | 0); print(-7 / 2 | 0); print(Math.floor(-7 / 2)); print(Math.round(-2.5)); print(Math.round(2.5)); print(Math.round(-0.4));
let i = 0; i += 1.5; i -= 0.5; i *= 3; i /= 2; i %= 1; print(i);
let x = 5; print(x++ + ++x); print(x-- - --x); print(x);

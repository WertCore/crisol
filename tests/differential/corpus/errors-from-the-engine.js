const attempts = [
  () => null.x, () => undefined.x, () => (void 0)(), () => notDefinedAnywhere, () => { const c = 1; c = 2; },
  () => new Array(-1), () => "x".repeat(-1), () => (1).toFixed(200), () => Symbol() + "", () => BigInt(1.5),
  () => JSON.parse("{"), () => ({}).x.y, () => [].reduce((a, b) => a),
  () => Object.defineProperty(Object.freeze({}), "x", { value: 1 }), () => new Uint8Array(-1), () => decodeURIComponent("%"),
  () => { class A { constructor() { this.x; } } class B extends A { constructor() { this.y = 1; super(); } } new B(); },
  () => { let f = () => {}; new f(); }, () => 1n + 1, () => Reflect.ownKeys(1), () => new Proxy({}, null),
  () => { "use strict"; undeclaredStrict = 1; }, () => { tdz; let tdz = 1; }, () => [].at.call(null),
  () => { const o = {}; o.f(); }, () => new Map([1]), () => Symbol.keyFor("x"),
];
for (const attempt of attempts) {
  try { const r = attempt(); print("returned " + String(r)); }
  catch (e) { print(e.name + " " + (e instanceof Error) + " " + (e.constructor === globalThis[e.name])); }
}

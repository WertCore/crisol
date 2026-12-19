var gv = 1; let gl = 2; const gc = 3; function gf() {} class GC {}
print([typeof globalThis.gv, typeof globalThis.gl, typeof globalThis.gc, typeof globalThis.gf, typeof globalThis.GC].join());
print(Object.getOwnPropertyDescriptor(globalThis, "gv").configurable + " " + Object.getOwnPropertyDescriptor(globalThis, "gf").enumerable);
print(this === globalThis); print(typeof globalThis.print); print(typeof globalThis.Array + " " + (globalThis.Array === Array));
globalThis.fromProperty = "prop"; print(fromProperty);
print(typeof NaN + " " + Object.getOwnPropertyDescriptor(globalThis, "NaN").writable + " " + Object.getOwnPropertyDescriptor(globalThis, "undefined").configurable);
NaN = 5; undefined = 1; print(NaN + " " + undefined);
print(Object.keys(globalThis).includes("gv"));

const o = {};
Object.defineProperty(o, "ro", { value: 1, enumerable: true });
Object.defineProperty(o, "hidden", { value: 2, writable: true });
let backing = 0;
Object.defineProperty(o, "acc", { get() { return backing; }, set(v) { backing = v * 2; }, enumerable: true, configurable: true });
o.ro = 99; o.acc = 5; print(o.ro + " " + o.acc + " " + Object.keys(o).join() + " " + JSON.stringify(o));
print(JSON.stringify(Object.getOwnPropertyDescriptor(o, "ro")) + " " + JSON.stringify(Object.getOwnPropertyDescriptor(o, "hidden")));
try { (() => { "use strict"; o.ro = 3; })(); } catch (e) { print(e.name); }
try { Object.defineProperty(o, "ro", { value: 3 }); } catch (e) { print(e.name); }
delete o.acc; print("acc" in o);
const frozen = Object.freeze({ inner: { x: 1 } }); frozen.inner.x = 2; frozen.added = 1; print(frozen.inner.x + " " + frozen.added + " " + Object.isFrozen(frozen));
const sealed = Object.seal({ s: 1 }); sealed.s = 2; delete sealed.s; sealed.n = 1; print(sealed.s + " " + sealed.n);
const ne = Object.preventExtensions({ k: 1 }); ne.z = 1; print(Object.isExtensible(ne) + " " + ne.z);
const props = Object.defineProperties({}, { a: { value: "A", enumerable: true }, b: { get() { return this.a + "B"; }, enumerable: false } });
print(props.b + " " + Object.getOwnPropertyNames(props).join() + " " + JSON.stringify(Object.getOwnPropertyDescriptors({ get x() { return 1; } }).x.enumerable));
const literal = { _v: 1, get v() { return this._v; }, set v(n) { this._v = n + 1; } }; literal.v = 10; print(literal.v);

class Temperature {
  static #count = 0;
  static get count() { return Temperature.#count; }
  #celsius = 0;
  constructor(c) { this.#celsius = c; Temperature.#count++; }
  get fahrenheit() { return this.#celsius * 9 / 5 + 32; }
  set fahrenheit(f) { this.#celsius = (f - 32) * 5 / 9; }
  static from(f) { const t = new Temperature(0); t.fahrenheit = f; return t; }
  get celsius() { return this.#celsius; }
}
const t = new Temperature(100); print(t.fahrenheit); t.fahrenheit = 212; print(t.celsius); print(Temperature.from(-40).celsius); print(Temperature.count);
class Shape { area() { return 0; } toString() { return this.constructor.name + ":" + this.area(); } }
class Square extends Shape { constructor(s) { super(); this.s = s; } area() { return this.s ** 2; } }
class Circle extends Shape { constructor(r) { super(); this.r = r; } area() { return Math.round(Math.PI * this.r ** 2); } }
print([new Square(3), new Circle(2), new Shape()].map(String).join(" "));
const mixin = Base => class extends Base { mixed() { return "mixed:" + this.area(); } };
class Mixed extends mixin(Square) {} print(new Mixed(4).mixed() + " " + (new Mixed(1) instanceof Square));
const methods = { ["computed" + 1]() { return 1; }, async am() {}, *gm() {}, get [Symbol.toStringTag]() { return "M"; } };
print(Object.keys(methods).join() + " " + String(methods));

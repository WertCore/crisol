class Animal {
  static count = 0;
  #name;
  sound = "...";
  constructor(name) { this.#name = name; Animal.count++; }
  get name() { return this.#name; }
  set name(v) { this.#name = v.toUpperCase(); }
  speak() { return this.#name + " says " + this.sound; }
  static #secret() { return "s"; }
  static reveal() { return Animal.#secret(); }
  #privateMethod() { return "pm:" + this.#name; }
  callPrivate() { return this.#privateMethod(); }
  static isAnimal(o) { return #name in o; }
}
class Dog extends Animal {
  sound = "woof";
  constructor(name, tricks) { super(name); this.tricks = tricks; }
  speak() { return super.speak() + "!"; }
  get [Symbol.toStringTag]() { return "Dog"; }
  static create(...a) { return new this(...a); }
}
const d = Dog.create("rex", 2);
print(d.speak()); d.name = "max"; print(d.name); print(d.callPrivate()); print(Animal.reveal()); print(Animal.count);
print(Object.prototype.toString.call(d)); print(Animal.isAnimal(d) + "," + Animal.isAnimal({}));
print(d instanceof Dog && d instanceof Animal); print(Object.getPrototypeOf(Dog) === Animal); print(Object.keys(d).join());
print(typeof Dog + " " + Dog.name + " " + Dog.length + " " + Object.getOwnPropertyNames(Dog.prototype).join());
try { Dog("x"); } catch (e) { print(e.name); }
class Point { constructor(x, y) { this.x = x; this.y = y; } toString() { return `(${this.x}, ${this.y})`; } valueOf() { return this.x * 100 + this.y; } }
const p = new Point(1, 2); print(`${p}`); print(p + 1); print(String(p)); print(p > 50);
const Anon = class {}; print(Anon.name + "|" + (class Named {}).name);
class WithReturn { constructor() { return { replaced: true }; } } print(new WithReturn().replaced);
class Base { constructor() { this.who = new.target.name; } } class Sub extends Base {} print(new Sub().who);

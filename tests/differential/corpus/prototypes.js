function Shape(name) { this.name = name; }
Shape.prototype.describe = function () { return "shape " + this.name; };
function Circle(r) { Shape.call(this, "circle"); this.r = r; }
Circle.prototype = Object.create(Shape.prototype); Circle.prototype.constructor = Circle;
Circle.prototype.area = function () { return Math.round(this.r * this.r * 314) / 100; };
const c = new Circle(2); print(c.describe() + " " + c.area() + " " + (c instanceof Shape) + " " + c.constructor.name);
const base = { greet() { return "hi " + this.n; } }; const obj = { n: "o", __proto__: base }; print(obj.greet());
const plain = Object.create(null); plain.k = 1; print(Object.keys(plain).join() + " " + ("toString" in plain) + " " + typeof Object.getPrototypeOf(plain));
Object.setPrototypeOf(obj, { greet() { return "swapped"; } }); print(obj.greet());
print(Object.prototype.hasOwnProperty.call(c, "r") + "," + ("describe" in c));
function F() {} print(F.prototype.constructor === F); print(Object.getPrototypeOf(F) === Function.prototype); print(typeof F.prototype);
const bound = function (a, b) { return this.v + a + b; }.bind({ v: 1 }, 2); print(bound(3) + " " + bound.name + " " + bound.length);
print(Math.max.apply(null, [1, 5, 2]) + " " + Array.prototype.map.call("abc", x => x + x).join(""));

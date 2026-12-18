// Property access, object literals, classes with inheritance, getters and method dispatch.
const SCALE = 15;

class Vec {
  constructor(x, y) {
    this.x = x;
    this.y = y;
  }
  add(o) {
    return new Vec(this.x + o.x, this.y + o.y);
  }
  dot(o) {
    return this.x * o.x + this.y * o.y;
  }
  get len2() {
    return this.dot(this);
  }
}

class Shape {
  constructor(id) {
    this.id = id;
  }
  area() {
    return 0;
  }
  describe() {
    return this.area() + this.id;
  }
}
class Rect extends Shape {
  constructor(id, w, h) {
    super(id);
    this.w = w;
    this.h = h;
  }
  area() {
    return this.w * this.h;
  }
}
class Square extends Rect {
  constructor(id, s) {
    super(id, s, s);
  }
}
class Tri extends Shape {
  constructor(id, b, h) {
    super(id);
    this.b = b;
    this.h = h;
  }
  area() {
    return (this.b * this.h) >> 1;
  }
}

let sum = 0;
let v = new Vec(0, 0);
const step = new Vec(1, 2);
for (let i = 0; i < 300000 * SCALE; i++) {
  v = v.add(step);
  if (v.x > 1000) v = new Vec(0, 0);
  sum = (sum + v.len2) | 0;
}

const shapes = [];
for (let i = 0; i < 300; i++) {
  const k = i % 3;
  shapes.push(k === 0 ? new Rect(i, i & 7, 3) : k === 1 ? new Square(i, i & 5) : new Tri(i, i & 9, 4));
}
for (let r = 0; r < 1000 * SCALE; r++) {
  for (let i = 0; i < shapes.length; i++) {
    sum = (sum + shapes[i].describe()) | 0;
  }
}

// Literal objects of one shape, read and written by name.
const recs = [];
for (let i = 0; i < 1000; i++) recs.push({ a: i, b: i * 2, c: i & 3, d: "k" + (i & 7) });
for (let r = 0; r < 300 * SCALE; r++) {
  for (let i = 0; i < recs.length; i++) {
    const o = recs[i];
    o.a = (o.a + o.c) | 0;
    sum = (sum + o.a + o.b + o.d.length) | 0;
  }
}

// Computed keys: dynamic property access (ROADMAP §3.4).
const bag = {};
const keys = [];
for (let i = 0; i < 64; i++) keys.push("p" + i);
for (let i = 0; i < 64; i++) bag[keys[i]] = i;
for (let r = 0; r < 200000 * SCALE; r++) {
  const k = keys[r & 63];
  bag[k] = (bag[k] + 1) | 0;
}
for (let i = 0; i < 64; i++) sum = (sum + bag[keys[i]]) | 0;

// crisol and QuickJS have `print`; Node.js has only `console.log`.
const log = typeof print === "function" ? print : console.log;
log("objects " + sum);

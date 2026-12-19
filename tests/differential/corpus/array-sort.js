const people = [{ n: "a", age: 30 }, { n: "b", age: 25 }, { n: "c", age: 30 }, { n: "d", age: 25 }, { n: "e", age: 40 }];
print(people.slice().sort((x, y) => x.age - y.age).map(p => p.n).join());
print([10, 9, 1, 100, 25, -3].sort().join()); print([10, 9, 1, 100, 25, -3].sort((a, b) => a - b).join());
print([undefined, 3, , 1, undefined, 2].sort().length); print(JSON.stringify([undefined, 3, , 1, 2].sort()));
print(["b", undefined, "a", "c"].sort().join("|")); print([true, false, "true", 1, "1"].sort().join());
const big = []; for (let i = 0; i < 100; i++) big.push((i * 37) % 101);
big.sort((a, b) => b - a); print(big.slice(0, 10).join()); print(big.slice(-5).join());
const stable = []; for (let i = 0; i < 30; i++) stable.push({ k: i % 3, i });
print(stable.sort((a, b) => a.k - b.k).map(x => x.i).join());

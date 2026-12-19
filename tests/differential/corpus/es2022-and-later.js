print("abc".at(-1) + "abc".at(5)); print(Object.hasOwn({ x: 1 }, "x")); print([1, 2, 3, 2].findLastIndex(x => x === 2));
print([1, 2, 3].at(-1) + "," + [1, 2, 3].findLast(x => x < 3) + "," + [3, 1, 2].toSorted().join() + "," + [1, 2].with(0, 9).join());
print("xyz".split("").toReversed().join("") + " " + Array.prototype.toSpliced.call([1, 2, 3], 1, 1).join());
print("ab".isWellFormed() + " " + "\ud800".isWellFormed() + " " + "\ud800a".toWellFormed().charCodeAt(0));
const grouped = Map.groupBy([1, 2, 3, 4, 5], x => x % 2 ? "odd" : "even"); print(JSON.stringify([...grouped]));
print(JSON.stringify(Object.groupBy(["ab", "c", "de"], w => w.length)));
class Counter { static #instances = 0; static { Counter.#instances = 10; } static next() { return ++Counter.#instances; } } print(Counter.next());
const err = new Error("e", { cause: 1 }); print(err.cause);

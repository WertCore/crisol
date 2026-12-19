function depth(n) { return n === 0 ? 0 : 1 + depth(n - 1); } print(depth(3000));
function sumTo(n, acc = 0) { return n === 0 ? acc : sumTo(n - 1, acc + n); } print(sumTo(2000));
const hanoi = (n, from, to, via, moves) => { if (n === 0) return moves; hanoi(n - 1, from, via, to, moves); moves.push(from + to); return hanoi(n - 1, via, to, from, moves); };
print(hanoi(6, "A", "C", "B", []).length); print(hanoi(3, "A", "C", "B", []).join());
function perms(xs) { if (xs.length <= 1) return [xs]; const out = []; xs.forEach((x, i) => { for (const p of perms([...xs.slice(0, i), ...xs.slice(i + 1)])) out.push([x, ...p]); }); return out; }
print(perms([1, 2, 3, 4]).map(p => p.join("")).join());
function infinite() { return infinite(); } try { infinite(); } catch (e) { print(e.name); }

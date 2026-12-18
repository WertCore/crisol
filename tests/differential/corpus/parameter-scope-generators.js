function* gen(a, b = () => a) { yield b(); }
print(gen(1).next().value);
async function run(a, b = () => a) { return b(); }
run(2).then(print);
const arrowAsync = async (a, b = () => a) => b();
arrowAsync(3).then(print);
function* reassigned(a, b = () => a) { a = 4; yield b(); }
print(reassigned(0).next().value);
// What makes `a` a shared binding: assigned somewhere, mentioned in a closure.
function touch() { let a = 0; a = 1; return () => a; }
touch();

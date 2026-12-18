const log = [];
function f(mode) {
  try {
    log.push("try" + mode);
    if (mode === 1) throw new Error("one");
    if (mode === 2) return "returned";
    return "normal";
  } catch (e) {
    log.push("catch:" + e.message);
    return "caught";
  } finally {
    log.push("finally" + mode);
    if (mode === 3) return "finally-override";
  }
}
print([0, 1, 2, 3].map(f).join()); print(log.join());
function loop() { const r = []; for (let i = 0; i < 3; i++) { try { if (i === 1) continue; if (i === 2) break; r.push("body" + i); } finally { r.push("fin" + i); } } return r.join(); }
print(loop());
function nested() { try { try { throw new TypeError("inner"); } finally { log.push("inner finally"); } } catch (e) { return e.name + ":" + e.message; } }
print(nested());
try { try { throw 1; } catch (e) { throw e + 1; } } catch (e) { print("rethrown " + e); }
const err = new RangeError("r", { cause: "why" }); print(err.cause + " " + err.name + " " + (err instanceof RangeError) + " " + (err instanceof Error) + " " + String(err));
class ValidationError extends Error { constructor(field) { super("bad " + field); this.name = "ValidationError"; this.field = field; } }
try { throw new ValidationError("email"); } catch (e) { print(e.name + "|" + e.message + "|" + e.field + "|" + (e instanceof ValidationError) + "|" + e.toString()); }
const agg = new AggregateError([new Error("a"), 2], "many"); print(agg.name + " " + agg.errors.length + " " + agg.message);
print(Object.prototype.toString.call(new TypeError()) + " " + TypeError.prototype.name + " " + new Error().message.length);

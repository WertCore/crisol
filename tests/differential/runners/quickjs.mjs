// Runs one program under a standalone QuickJS (`qjs`), the stand-in for the dev-mode leg (D-457).
//
//   qjs -m tests/differential/runners/quickjs.mjs program.js
//
// crisol's dev mode is to be QuickJS through `rquickjs` (ROADMAP §2.4) and does not exist yet
// (`crisol dev` is M17). Until it does, the same engine run standalone predicts what that leg will
// say, so a QuickJS-versus-Node difference is found now rather than when the bridge lands.
//
// The protocol is node.js's, line for line: the program runs as a global Script; `print` writes
// one line by crisol's rules; after the job queue drains, an uncaught throw is
// `uncaught: <description>` on stderr with exit status 1.
import * as std from 'std';
import * as os from 'os';

const path = scriptArgs[1];
const source = std.loadFile(path);

function show(value) {
  switch (typeof value) {
    case 'undefined':
    case 'boolean':
    case 'number':
    case 'string':
      return String(value);
    case 'bigint':
      return String(value) + 'n';
    default:
      return value === null ? 'null' : '[unprintable]';
  }
}

function line(text) {
  std.out.puts(text + '\n');
}

function describe(thrown) {
  if (thrown !== null && (typeof thrown === 'object' || typeof thrown === 'function')) {
    const read = (key) => {
      try {
        const value = thrown[key];
        return typeof value === 'string' && value !== '' ? value : undefined;
      } catch (_) {
        return undefined;
      }
    };
    const name = read('name');
    const message = read('message');
    if (name !== undefined && message !== undefined) return name + ': ' + message;
    if (message !== undefined) return message;
    if (name !== undefined) return name;
  }
  try {
    return String(thrown);
  } catch (_) {
    return 'an object';
  }
}

Object.defineProperty(globalThis, 'print', {
  value: function print(value) {
    line(show(value));
  },
  writable: true,
  configurable: true,
  enumerable: false,
});

let threw = false;
let error;

function fail(thrown) {
  std.out.flush();
  std.err.puts('uncaught: ' + describe(thrown) + '\n');
  std.err.flush();
  std.exit(1);
}

// The timer globals and `queueMicrotask` (D-461), which `qjs` lacks, over `os`'s one-shot timers:
// Node's delay clamp, numeric handles, arguments, intervals, and a throwing callback ending the
// program. A script that throws runs none of its timers. Untested locally (no `qjs` here).
const timers = new Map();
let lastTimer = 0;
function delayOf(delay) {
  const number = +delay;
  return number >= 1 && number <= 2147483647 ? number : 1;
}
function arm(id, callback, delay, args, repeat) {
  timers.set(
    id,
    os.setTimeout(() => {
      if (repeat) arm(id, callback, delay, args, repeat);
      else timers.delete(id);
      try {
        callback.apply(globalThis, args);
      } catch (thrown) {
        fail(thrown);
      }
    }, delay),
  );
}
function setter(name, repeat) {
  return {
    [name](callback, delay, ...args) {
      if (typeof callback !== 'function') throw new TypeError('callback is not a function');
      const ms = delayOf(delay);
      if (threw) return undefined;
      const id = ++lastTimer;
      arm(id, callback, ms, args, repeat);
      return id;
    },
  }[name];
}
function clearer(name) {
  return {
    [name](id) {
      const handle = timers.get(id);
      if (handle !== undefined) {
        os.clearTimeout(handle);
        timers.delete(id);
      }
    },
  }[name];
}
globalThis.setTimeout = setter('setTimeout', false);
globalThis.setInterval = setter('setInterval', true);
globalThis.clearTimeout = clearer('clearTimeout');
globalThis.clearInterval = clearer('clearInterval');
globalThis.queueMicrotask = function queueMicrotask(callback) {
  if (typeof callback !== 'function') throw new TypeError('callback is not a function');
  Promise.resolve().then(() => {
    try {
      callback();
    } catch (thrown) {
      fail(thrown);
    }
  });
};

if (source === null) {
  threw = true;
  error = new Error('cannot read ' + path);
} else {
  try {
    std.evalScript(source);
  } catch (thrown) {
    threw = true;
    error = thrown;
    for (const handle of timers.values()) os.clearTimeout(handle);
    timers.clear();
  }
}

// The job queue drains before a timer fires, so this runs after every microtask the program queued.
os.setTimeout(() => {
  if (threw) {
    std.out.flush();
    std.err.puts('uncaught: ' + describe(error) + '\n');
    std.err.flush();
    std.exit(1);
  }
  std.out.flush();
}, 0);

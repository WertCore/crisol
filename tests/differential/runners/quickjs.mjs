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
if (source === null) {
  threw = true;
  error = new Error('cannot read ' + path);
} else {
  try {
    std.evalScript(source);
  } catch (thrown) {
    threw = true;
    error = thrown;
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

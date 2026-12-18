// Runs one program under Node.js the way a compiled crisol program runs (D-457).
//
//   node tests/differential/runners/node.js program.js
//
// The program runs as an ECMAScript *Script* in the main realm (`vm.runInThisContext`), not as a
// CommonJS module: top-level `var` and function declarations are global bindings and `this` is the
// global object, as `crisol::build::build_script` compiles them. Node's own module wrapper would
// make them function locals.
//
// What it prints is crisol's entry-point protocol, reproduced exactly:
//   - `print(value)` writes one line: undefined, null, booleans, numbers and strings as `String`
//     gives them, a BigInt with an `n` after it, and anything else as `[unprintable]`.
//   - A throw that reaches the top is reported on stderr as `uncaught: <description>` and the
//     exit status is 1 — after the microtasks have drained, as crisol's entry drains them before
//     checking for the exception.
'use strict';

const fs = require('fs');
const vm = require('vm');

const path = process.argv[2];
const source = fs.readFileSync(path, 'utf8');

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
  fs.writeSync(1, text + '\n');
}

// crisol's `crisol_report_uncaught`: an object's non-empty string `name` and `message`, else its
// string conversion.
function describe(thrown) {
  if (thrown !== null && (typeof thrown === 'object' || typeof thrown === 'function')) {
    const read = (key) => {
      try {
        const value = thrown[key];
        return typeof value === 'string' && value !== '' ? value : undefined;
      } catch {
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
  } catch {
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

// A rejection nobody handled is not an error in crisol's entry; Node would end the process.
process.on('unhandledRejection', () => {});

let threw = false;
let error;
try {
  vm.runInThisContext(source, { filename: path });
} catch (thrown) {
  threw = true;
  error = thrown;
}

// Every microtask runs before a macrotask, so this sees the program after its jobs have drained.
setImmediate(() => {
  if (threw) {
    fs.writeSync(2, 'uncaught: ' + describe(error) + '\n');
    process.exit(1);
  }
});

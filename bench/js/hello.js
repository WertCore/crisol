// Startup only: what a program pays before it does anything. No SCALE, because there is no work.
// crisol and QuickJS have `print`; Node.js has only `console.log`.
const log = typeof print === "function" ? print : console.log;
log("hello");

//! `$262.agent` — more than one agent, each on a thread of its own (D-422).
//!
//! test262's host interface for shared memory: the main agent `start`s others from source text,
//! `broadcast`s a `SharedArrayBuffer` to them, and reads what they `report`. A compiled program is
//! one agent; another is a thread with a runtime of its own — the runtime is thread-local, heap and
//! intrinsics included — that compiles its source with the run-time compiler (D-381) and runs it.
//! Nothing on the heap ever crosses between them: a broadcast carries the buffer's
//! [`crisol_gc::SharedBytes`], which the receiving agent wraps in a `SharedArrayBuffer` of its own,
//! and a report carries text.
//!
//! **Only a program that starts an agent pays for any of this.** `start` needs the run-time
//! compiler, which the build links in only for a program that names `$262.agent.start`
//! (`needs_dynamic_code`); every other program has the natives and none of the threads.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use super::*;

/// What a broadcast hands each agent: the buffer's shared bytes, its maximum byte length when it
/// is growable, and the number that came with it.
#[derive(Clone)]
struct Message {
    store: Arc<crisol_gc::SharedBytes>,
    max: Option<usize>,
    number: f64,
}

/// One started agent, as the others see it.
struct Mailbox {
    id: u64,
    /// A broadcast not yet taken.
    pending: Option<Message>,
    /// Still running — a broadcast waits only for agents that can still take it.
    alive: bool,
}

/// What the agents share.
struct Agents {
    mailboxes: Vec<Mailbox>,
    /// `report`ed text, oldest first, for `getReport`.
    reports: VecDeque<String>,
}

static AGENTS: Mutex<Agents> = Mutex::new(Agents {
    mailboxes: Vec::new(),
    reports: VecDeque::new(),
});
/// Signalled on every change to [`AGENTS`].
static AGENTS_CHANGED: Condvar = Condvar::new();
/// The last agent number handed out; the main agent is `0`.
static LAST_AGENT: AtomicU64 = AtomicU64::new(0);
/// Agents started and not yet finished.
static RUNNING: AtomicUsize = AtomicUsize::new(0);
/// Whether any agent was ever started — the microtask drain's bound is lifted then (see
/// [`agents_started`]).
static STARTED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// This thread's agent number.
    static AGENT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The function this agent gave `receiveBroadcast`. Rooted by [`agent_roots`].
    static ON_BROADCAST: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn agents() -> MutexGuard<'static, Agents> {
    AGENTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// This thread's agent number — `0` for the program's own.
pub(super) fn current_agent() -> u64 {
    AGENT.with(std::cell::Cell::get)
}

/// Whether an agent other than this one is still running, and so might yet `notify` it.
pub(super) fn other_agents_running() -> bool {
    let running = RUNNING.load(Ordering::SeqCst);
    if current_agent() == 0 {
        running > 0
    } else {
        // The main agent, and any other started one.
        true
    }
}

/// Whether this program ever started an agent. A program polling for another agent's report with
/// a chain of reactions — test262's `setTimeout` stand-in does — runs far more jobs than a
/// self-contained one ever does, so the drain's runaway bound does not apply to it.
pub(super) fn agents_started() -> bool {
    STARTED.load(Ordering::Relaxed)
}

/// The values this agent's `$262.agent` state holds, for the collector.
pub(super) fn agent_roots(roots: &mut Vec<GcRef>) {
    let callback = ON_BROADCAST.with(std::cell::Cell::get);
    if callback != 0 {
        roots.extend(
            Value::from_bits(callback)
                .as_address()
                .map(GcRef::from_address),
        );
    }
}

/// `$262.agent.start(source)` — runs `source` as a script in a new agent, on a thread of its own.
///
/// **Or `$262.agent.start(f)`, for a function the program compiled ahead of time that captures
/// nothing** (D-468): the agent makes its own closure over the same compiled code and calls it. Two
/// agents then run one function's machine code at once, each in its own runtime — the shape of a
/// Web Worker in one binary, and what the inline caches must survive.
pub(super) extern "C" fn host_agent_start(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let first = unsafe { argument(argc, argv, 0) };
    if is_callable(first) {
        let Some(hooks) = AGENT_HOOKS.get() else {
            return raise(
                "$262.agent.start needs the run-time compiler (build with --dynamic-code)",
                "TypeError",
            );
        };
        return match shareable_function(first) {
            Some((index, kind)) => (hooks.start_function)(index, kind),
            None => raise(
                "$262.agent.start takes a function compiled with the program that captures nothing",
                "TypeError",
            ),
        };
    }
    let source = match string_argument(first) {
        Ok(source) => source,
        Err(thrown) => return thrown,
    };
    match AGENT_HOOKS.get() {
        Some(hooks) => (hooks.start)(source),
        None => raise(
            "$262.agent.start needs the run-time compiler (build with --dynamic-code)",
            "TypeError",
        ),
    }
}

/// The agent machinery that threads and broadcasts need, installed by [`install_agents`].
///
/// **Reached only through this table**, as the run-time compiler is (D-382): starting a thread,
/// running an agent's script, and handing shared memory to it are referenced from nowhere else, so
/// a program the build did not see start an agent leaves them to dead stripping.
struct AgentHooks {
    /// [`start_agent`].
    start: fn(String) -> u64,
    /// [`start_agent_function`].
    start_function: fn(u64, u64) -> u64,
    /// [`broadcast_to_agents`].
    broadcast: fn(u64, f64) -> u64,
}

static AGENT_HOOKS: std::sync::OnceLock<AgentHooks> = std::sync::OnceLock::new();

/// Installs the agent machinery. Called with the run-time compiler, which an agent's script
/// needs — so only a program that can start an agent carries it (D-422).
pub(super) fn install_agents() {
    let _ = AGENT_HOOKS.set(AgentHooks {
        start: start_agent,
        start_function: start_agent_function,
        broadcast: broadcast_to_agents,
    });
}

/// `$262.agent.start`'s work once its argument is text: a new agent on a thread of its own.
fn start_agent(source: String) -> u64 {
    let id = LAST_AGENT.fetch_add(1, Ordering::SeqCst) + 1;
    agents().mailboxes.push(Mailbox {
        id,
        pending: None,
        alive: true,
    });
    STARTED.store(true, Ordering::Relaxed);
    RUNNING.fetch_add(1, Ordering::SeqCst);
    let spawned = std::thread::Builder::new()
        .name(format!("agent {id}"))
        .stack_size(AGENT_STACK)
        .spawn(move || run_agent(id, &source));
    if spawned.is_err() {
        finish_agent(id);
        return raise("could not start an agent", "Error");
    }
    Value::UNDEFINED.to_bits()
}

/// A closure another agent can run: one over a function compiled ahead of time (not by the run-time
/// compiler, whose code belongs to its thread) that captures nothing, as its function index and the
/// `crisol_create_closure` flags that remake it.
fn shareable_function(value: u64) -> Option<(u64, u64)> {
    let handle = handle_of(value)?;
    with_runtime(|runtime| {
        let heap = &runtime.heap;
        let index = heap.internal(handle, 0)?.as_number()?;
        if !(0.0..f64::from(jit::JIT_FUNCTION_BASE)).contains(&index)
            || heap.internal(handle, CLOSURE_CAPTURES_AT).is_some()
        {
            return None;
        }
        let kind = heap
            .internal(handle, CLOSURE_KIND_AT)
            .and_then(|kind| kind.as_number());
        let flags = match kind {
            Some(kind) if kind == 1.0 => CLOSURE_NON_CONSTRUCTOR,
            Some(kind) if kind == 2.0 => CLOSURE_SLOPPY,
            _ => 0,
        };
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "checked non-negative and below the run-time compiler's range"
        )]
        let index = index as u64;
        Some((index, flags))
    })
}

/// `$262.agent.start(f)`'s work: a new agent that remakes `f` in its own runtime and calls it.
fn start_agent_function(index: u64, flags: u64) -> u64 {
    let id = LAST_AGENT.fetch_add(1, Ordering::SeqCst) + 1;
    agents().mailboxes.push(Mailbox {
        id,
        pending: None,
        alive: true,
    });
    STARTED.store(true, Ordering::Relaxed);
    RUNNING.fetch_add(1, Ordering::SeqCst);
    let spawned = std::thread::Builder::new()
        .name(format!("agent {id}"))
        .stack_size(AGENT_STACK)
        .spawn(move || {
            AGENT.with(|agent| agent.set(id));
            let closure = crisol_create_closure(index, flags);
            let result = with_rooted(&[closure], || {
                call_value(closure, Value::UNDEFINED.to_bits(), &[])
            });
            after_script(id, result);
        });
    if spawned.is_err() {
        finish_agent(id);
        return raise("could not start an agent", "Error");
    }
    Value::UNDEFINED.to_bits()
}

/// An agent thread's stack — as deep as a main thread's usually is, reserved rather than committed.
const AGENT_STACK: usize = 64 << 20;

/// An agent's whole life: the script, then the broadcast it asked for, each followed by the jobs
/// and timers it queued (D-461: an agent's program can compile code, so it has the timers).
fn run_agent(id: u64, source: &str) {
    AGENT.with(|agent| agent.set(id));
    match dynamic_eval(source) {
        Ok(result) => after_script(id, result),
        Err(_) => finish_agent(id),
    }
}

/// What an agent does once its script has run: its jobs and timers, then the broadcast it asked
/// for, then it is finished.
fn after_script(id: u64, result: u64) {
    if !Value::from_bits(result).is_exception() {
        let _ = crisol_run_event_loop(result);
        let callback = ON_BROADCAST.with(std::cell::Cell::get);
        if callback != 0
            && let Some(message) = take_broadcast(id)
        {
            deliver(callback, &message);
        }
    }
    finish_agent(id);
}

/// Waits for a broadcast to this agent and takes it — telling the broadcaster it was received.
fn take_broadcast(id: u64) -> Option<Message> {
    let mut table = agents();
    loop {
        let mailbox = table
            .mailboxes
            .iter_mut()
            .find(|mailbox| mailbox.id == id)?;
        if let Some(message) = mailbox.pending.take() {
            AGENTS_CHANGED.notify_all();
            return Some(message);
        }
        table = AGENTS_CHANGED
            .wait(table)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// Calls this agent's `receiveBroadcast` function with a `SharedArrayBuffer` over the broadcast
/// memory and the number, then runs the jobs that queued.
fn deliver(callback: u64, message: &Message) {
    let capacity = message.max.unwrap_or(0);
    let Ok(buffer) = allocate_shared_array_buffer(None, 0, message.max.map(|_| capacity)) else {
        return;
    };
    with_rooted(&[buffer], || {
        if let Some(handle) = handle_of(buffer) {
            with_runtime(|runtime| {
                runtime
                    .heap
                    .attach_shared_bytes(handle, Arc::clone(&message.store));
            });
        }
        let number = Value::number(message.number).to_bits();
        let result = call_value(callback, Value::UNDEFINED.to_bits(), &[buffer, number]);
        if !Value::from_bits(result).is_exception() {
            let _ = crisol_run_event_loop(result);
        }
    });
}

/// Marks agent `id` finished, so no broadcast waits for it.
fn finish_agent(id: u64) {
    let mut table = agents();
    if let Some(mailbox) = table.mailboxes.iter_mut().find(|mailbox| mailbox.id == id) {
        mailbox.alive = false;
        mailbox.pending = None;
    }
    RUNNING.fetch_sub(1, Ordering::SeqCst);
    AGENTS_CHANGED.notify_all();
    drop(table);
    // An agent waiting on a waiter list re-checks whether anyone is left to wake it.
    wake_waiters();
}

/// `$262.agent.broadcast(sab, number)` — hands the buffer to every running agent and returns once
/// each has received it.
pub(super) extern "C" fn host_agent_broadcast(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (buffer, number) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    if !is_shared_array_buffer(buffer) {
        return raise(
            "$262.agent.broadcast needs a SharedArrayBuffer",
            "TypeError",
        );
    }
    let number = match with_rooted(&[buffer], || {
        if Value::from_bits(number).is_undefined() {
            Ok(0.0)
        } else {
            coerce_number_strict(number)
        }
    }) {
        Ok(number) => number,
        Err(thrown) => return thrown,
    };
    match AGENT_HOOKS.get() {
        Some(hooks) => (hooks.broadcast)(buffer, number),
        // No agent can have been started, so there is no one to hand it to.
        None => Value::UNDEFINED.to_bits(),
    }
}

/// `$262.agent.broadcast`'s work once its arguments are checked.
fn broadcast_to_agents(buffer: u64, number: f64) -> u64 {
    let max = buffer_max_byte_length(buffer);
    let Some(store) = handle_of(buffer).and_then(|handle| {
        with_runtime(|runtime| runtime.heap.share_bytes(handle, max.unwrap_or(0)))
    }) else {
        return raise("the SharedArrayBuffer has no memory", "TypeError");
    };
    let message = Message { store, max, number };
    let mut table = agents();
    for mailbox in table.mailboxes.iter_mut().filter(|mailbox| mailbox.alive) {
        mailbox.pending = Some(message.clone());
    }
    AGENTS_CHANGED.notify_all();
    while table
        .mailboxes
        .iter()
        .any(|mailbox| mailbox.alive && mailbox.pending.is_some())
    {
        table = AGENTS_CHANGED
            .wait(table)
            .unwrap_or_else(PoisonError::into_inner);
    }
    Value::UNDEFINED.to_bits()
}

/// `$262.agent.receiveBroadcast(callback)` — what this agent runs when a broadcast arrives.
pub(super) extern "C" fn host_agent_receive_broadcast(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let callback = unsafe { argument(argc, argv, 0) };
    if !is_callable(callback) {
        return raise("receiveBroadcast needs a function", "TypeError");
    }
    ON_BROADCAST.with(|held| held.set(callback));
    Value::UNDEFINED.to_bits()
}

/// `$262.agent.report(value)` — `ToString(value)`, queued for the main agent's `getReport`.
pub(super) extern "C" fn host_agent_report(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let text = match string_argument(unsafe { argument(argc, argv, 0) }) {
        Ok(text) => text,
        Err(thrown) => return thrown,
    };
    agents().reports.push_back(text);
    AGENTS_CHANGED.notify_all();
    Value::UNDEFINED.to_bits()
}

/// `$262.agent.getReport()` — the oldest report not yet read, or `null`.
pub(super) extern "C" fn host_agent_get_report(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    match agents().reports.pop_front() {
        Some(text) => new_string(&text),
        None => Value::NULL.to_bits(),
    }
}

/// `$262.agent.leaving()` — an agent announcing it is done; nothing needs to happen.
pub(super) extern "C" fn host_agent_leaving(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    Value::UNDEFINED.to_bits()
}

/// `$262.agent.sleep(ms)` — blocks this agent for `ms` milliseconds.
pub(super) extern "C" fn host_agent_sleep(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let millis = match coerce_number_strict(unsafe { argument(argc, argv, 0) }) {
        Ok(millis) => millis,
        Err(thrown) => return thrown,
    };
    if millis.is_finite() && millis > 0.0 {
        std::thread::sleep(std::time::Duration::from_secs_f64(millis / 1000.0));
    }
    Value::UNDEFINED.to_bits()
}

/// `$262.agent.monotonicNow()` — milliseconds on a clock that never goes back, shared by every
/// agent.
pub(super) extern "C" fn host_agent_monotonic_now(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let elapsed = ORIGIN.get_or_init(std::time::Instant::now).elapsed();
    Value::number((elapsed.as_secs_f64() * 1000.0).floor()).to_bits()
}

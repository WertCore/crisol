//! The host's task queue for a command-line program (D-461, §M15): `setTimeout`, `setInterval`,
//! `clearTimeout`, `clearInterval` and `queueMicrotask`, and the event loop that runs the timers
//! once the program's script has returned.
//!
//! **Linked on use.** All of it is an extension slot (D-433): a program that never names one of the
//! five globals neither installs them nor references the loop, and its entry point calls
//! [`crate::crisol_run_microtasks`] exactly as before. One that does calls [`crisol_run_event_loop`]
//! instead, which drains the microtasks, then runs every timer as it comes due — draining the
//! microtasks again after each — and returns once nothing is left.
//!
//! **Node's semantics, where the hosts differ**, because Node is what M14's differential harness
//! compares against:
//! - A delay is `ToNumber`ed, and anything below 1 ms, above 2³¹−1 ms or `NaN` is 1 ms. There is no
//!   nested-timer 4 ms clamp (HTML has one; Node does not).
//! - Timers run in order of due time, then of scheduling. A due time is the loop's clock in whole
//!   milliseconds when the timer was set, plus its delay, so a timer set by a running timer never
//!   runs in the same turn; an interval's next due time is counted from when its callback started.
//! - A callback that throws — a timer's or a `queueMicrotask` one's — is an uncaught error: the
//!   program reports it and exits with status 1 at once, running nothing more. That is what Node
//!   does with no `uncaughtException` listener (a browser reports it and carries on).
//!
//! **Browser semantics where Node's would be an object model of its own**: a timer is named by a
//! positive integer, not a `Timeout` object, a callback's `this` is the global object, and the
//! functions' lengths are WebIDL's (1, 1, 0, 0, 1). A string handler, which a browser compiles as
//! code, is a `TypeError`, as in Node.
//!
//! **Rooting.** A pending timer's callback and arguments live in [`Loop`], which the collector walks
//! through the slot's [`ROOTS`] hook. A running callback is rooted for the length of its call.

use super::*;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// The slot's natives: the five globals, then the hooks the always-linked runtime reaches them by.
pub(super) static NATIVES: &[Native] = &[
    set_timeout,
    set_interval,
    clear_timer,
    clear_timer,
    queue_microtask,
    microtask_failed,
    roots,
    wait,
];

/// The globals, their natives' indices and their `length`s.
const GLOBALS_INSTALLED: [(&str, usize, f64); 5] = [
    ("setTimeout", 0, 1.0),
    ("setInterval", 1, 1.0),
    ("clearTimeout", 2, 0.0),
    ("clearInterval", 3, 0.0),
    ("queueMicrotask", 4, 1.0),
];

/// The function a `queueMicrotask` job's capability rejects with when its callback throws.
const FAILED: usize = 5;
/// The collector's walk over the pending timers (`(roots: &mut Vec<GcRef>)`).
pub(super) const ROOTS: usize = 6;
/// How long until the next timer is due, in milliseconds, or `undefined` with none pending: what an
/// `Atomics.waitAsync` wait bounds itself by (D-415).
pub(super) const WAIT: usize = 7;

/// The longest delay a timer keeps; anything longer (or shorter than 1 ms, or `NaN`) is 1 ms.
const TIMEOUT_MAX: f64 = 2_147_483_647.0;

/// One pending timer.
struct Timer {
    callback: u64,
    arguments: Vec<u64>,
    /// When it is due, in milliseconds of the loop's clock.
    due: f64,
    /// Its place among timers due at the same time: the order they were scheduled in.
    sequence: u64,
    /// An interval's period.
    repeat: Option<f64>,
}

/// This thread's timers.
#[derive(Default)]
struct Loop {
    /// Time zero of the loop's clock: the first timer.
    epoch: Option<Instant>,
    /// The last id handed out.
    last_id: u64,
    /// The last sequence number handed out.
    last_sequence: u64,
    /// The pending timers, by id. An interval stays here while its callback runs.
    timers: HashMap<u64, Timer>,
    /// The queued timers' ids by `(due, sequence)`, earliest first. A due time is a non-negative
    /// finite number, whose bits order as it does. An interval whose callback is running is not here.
    queue: BTreeMap<(u64, u64), u64>,
    /// `[undefined, undefined, failed]`: the capability every `queueMicrotask` job rejects when its
    /// callback throws (made once).
    capability: u64,
    /// What a `queueMicrotask` callback threw.
    failure: Option<u64>,
}

thread_local! {
    static LOOP: RefCell<Loop> = RefCell::new(Loop::default());
}

impl Loop {
    /// The loop's clock: whole milliseconds since its epoch, as libuv keeps it.
    fn now(&mut self) -> f64 {
        let epoch = *self.epoch.get_or_insert_with(Instant::now);
        epoch.elapsed().as_millis() as f64
    }

    /// Queues timer `id` at `due`, after every timer already queued for the same time.
    fn schedule(&mut self, id: u64, due: f64) {
        self.last_sequence += 1;
        let sequence = self.last_sequence;
        if let Some(timer) = self.timers.get_mut(&id) {
            timer.due = due;
            timer.sequence = sequence;
            self.queue.insert((due.to_bits(), sequence), id);
        }
    }

    /// The next queued timer: its id and due time.
    fn next(&self) -> Option<(u64, f64)> {
        self.queue
            .first_key_value()
            .map(|(&(due, _), &id)| (id, f64::from_bits(due)))
    }

    /// Cancels timer `id`, queued or running.
    fn cancel(&mut self, id: u64) {
        if let Some(timer) = self.timers.remove(&id) {
            self.queue.remove(&(timer.due.to_bits(), timer.sequence));
        }
    }

    /// The instant `due` is reached on the loop's clock (a whole millisecond, as [`Loop::now`] counts).
    fn instant(&self, due: f64) -> Instant {
        let epoch = self.epoch.unwrap_or_else(Instant::now);
        epoch + Duration::from_millis(due.ceil() as u64)
    }
}

/// Installs the five globals and their hooks. Called by the entry point of a program that names one
/// of them; idempotent.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_timers() {
    let _ = extensions::EXTENSIONS[extensions::TIMERS].set(extensions::ExtensionHooks {
        natives: NATIVES,
        constructors: &[],
        install,
        date_parse: None,
    });
}

/// Defines the globals on the realm being built: writable, enumerable and configurable, as a
/// browser's `Window` operations and Node's globals are.
fn install(runtime: &Runtime) {
    let Some(globals) = GLOBALS.with(std::cell::Cell::get) else {
        return;
    };
    for (name, index, length) in GLOBALS_INSTALLED {
        let function = extensions::function(runtime, extensions::TIMERS, index);
        // Stored first: `native_function` answers an unrooted handle.
        runtime.define(globals, name, function.to_value());
        runtime.define_named(function, "length", Value::number(length));
        let text = runtime.string(name);
        runtime.define_named(function, "name", text);
    }
}

/// `setTimeout(callback, delay, ...arguments)`.
extern "C" fn set_timeout(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let live = unsafe { live_values(this_value, argc, argv) };
    with_rooted(&live, || add_timer(&live[1..], false))
}

/// `setInterval(callback, delay, ...arguments)`.
extern "C" fn set_interval(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let live = unsafe { live_values(this_value, argc, argv) };
    with_rooted(&live, || add_timer(&live[1..], true))
}

/// The two setters, over their (rooted) arguments: the callback must be callable, and the delay is
/// `ToNumber`ed before anything is scheduled.
fn add_timer(arguments: &[u64], repeat: bool) -> u64 {
    let callback = arguments
        .first()
        .copied()
        .unwrap_or(Value::UNDEFINED.to_bits());
    if !is_callable(callback) {
        return raise(
            "The \"callback\" argument must be of type function",
            "TypeError",
        );
    }
    let delay = match arguments.get(1) {
        Some(&delay) => match coerce_number_strict(delay) {
            Ok(delay) => delay,
            Err(thrown) => return thrown,
        },
        None => f64::NAN,
    };
    let delay = if (1.0..=TIMEOUT_MAX).contains(&delay) {
        delay
    } else {
        1.0
    };
    let id = LOOP.with(|state| {
        let mut state = state.borrow_mut();
        state.last_id += 1;
        let id = state.last_id;
        let due = state.now() + delay;
        state.timers.insert(
            id,
            Timer {
                callback,
                arguments: arguments.get(2..).unwrap_or(&[]).to_vec(),
                due,
                sequence: 0,
                repeat: repeat.then_some(delay),
            },
        );
        state.schedule(id, due);
        id
    });
    // An id is far below 2^53.
    Value::number(id as f64).to_bits()
}

/// `clearTimeout(id)` and `clearInterval(id)`, which are interchangeable: cancels the timer `id`
/// names, if it is pending — or the interval whose callback is running. Anything else does nothing.
extern "C" fn clear_timer(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let id = Value::from_bits(unsafe { argument(argc, argv, 0) }).as_number();
    if let Some(id) = id.filter(|id| *id >= 1.0 && id.fract() == 0.0) {
        LOOP.with(|state| state.borrow_mut().cancel(id as u64));
    }
    Value::UNDEFINED.to_bits()
}

/// `queueMicrotask(callback)`: a job on the same queue promise reactions use, so the two interleave
/// in the order they were queued. The job calls `callback` with no arguments and `this` undefined —
/// a promise job with no settlement to pass on — and a throw rejects a capability whose reject is
/// [`microtask_failed`].
extern "C" fn queue_microtask(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let callback = unsafe { argument(argc, argv, 0) };
    if !is_callable(callback) {
        return raise(
            "The \"callback\" argument must be of type function",
            "TypeError",
        );
    }
    let capability = with_rooted(&[callback], failure_capability);
    enqueue_reaction(
        callback,
        Value::UNDEFINED.to_bits(),
        capability,
        false,
        true,
    );
    Value::UNDEFINED.to_bits()
}

/// The capability a failing `queueMicrotask` job rejects: made on first use and kept (rooted by
/// [`roots`]).
fn failure_capability() -> u64 {
    let made = LOOP.with(|state| state.borrow().capability);
    if made != 0 {
        return made;
    }
    let failed = with_runtime(|runtime| {
        extensions::function(runtime, extensions::TIMERS, FAILED)
            .to_value()
            .to_bits()
    });
    let undefined = Value::UNDEFINED.to_bits();
    let capability = with_rooted(&[failed], || {
        array_of_values(&[undefined, undefined, failed])
    });
    LOOP.with(|state| state.borrow_mut().capability = capability);
    capability
}

/// A `queueMicrotask` callback threw `reason`: it is the program's uncaught error. Recorded for the
/// loop to report, and every other queued job dropped, since the program ends here.
extern "C" fn microtask_failed(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let reason = unsafe { argument(argc, argv, 0) };
    LOOP.with(|state| {
        let mut state = state.borrow_mut();
        state.failure.get_or_insert(reason);
    });
    PROMISE_JOBS.with(|jobs| jobs.borrow_mut().clear());
    Value::UNDEFINED.to_bits()
}

/// The collector's walk: every pending timer's callback and arguments, the failure capability and a
/// recorded failure. The first operand is the collector's `&mut Vec<GcRef>`.
extern "C" fn roots(into: u64, _: u64, _: u64, _: u64, _: *const u64) -> u64 {
    // SAFETY: the collector passes its own live, exclusively borrowed root list.
    let into = unsafe { &mut *(into as *mut Vec<GcRef>) };
    LOOP.with(|state| {
        // `try_borrow`: a collection can start inside an allocation made while the state is
        // borrowed — none is, but failing to root beats panicking in the collector.
        let Ok(state) = state.try_borrow() else {
            return;
        };
        let held = state
            .timers
            .values()
            .flat_map(|timer| std::iter::once(&timer.callback).chain(&timer.arguments))
            .chain([&state.capability])
            .chain(&state.failure);
        into.extend(
            held.filter_map(|value| Value::from_bits(*value).as_address())
                .map(GcRef::from_address),
        );
    });
    // The pending animation frame callbacks (D-465), whose slot is linked only with this one.
    if let Some(walk) = extensions::hook(extensions::ANIMATION_FRAMES, frames::ROOTS) {
        walk(std::ptr::from_mut(into) as u64, 0, 0, 0, std::ptr::null());
    }
    0
}

/// [`WAIT`]: milliseconds until the next timer or frame is due (zero when it is), or `undefined`.
extern "C" fn wait(_: u64, _: u64, _: u64, _: u64, _: *const u64) -> u64 {
    let timer = LOOP.with(|state| {
        let state = state.borrow();
        let (_, due) = state.next()?;
        Some(state.instant(due).saturating_duration_since(Instant::now()))
    });
    // A frame due sooner bounds the wait as a timer does (D-465).
    let left = match (timer, frames::frame_wait()) {
        (Some(timer), Some(frame)) => timer.min(frame),
        (Some(left), None) | (None, Some(left)) => left,
        (None, None) => return Value::UNDEFINED.to_bits(),
    };
    Value::number(left.as_secs_f64() * 1000.0).to_bits()
}

/// How long an `Atomics.waitAsync` wait may block before the next timer is due: `None` with no timer
/// pending (or none linked). Read by the drain's wait (D-415) through the slot, so a program without
/// timers references none of this.
#[inline(always)]
pub(super) fn timer_wait() -> Option<Duration> {
    let wait = extensions::hook(extensions::TIMERS, WAIT)?;
    let left = Value::from_bits(wait(0, 0, 0, 0, std::ptr::null())).as_number()?;
    // Whole microseconds: a saturating cast, where `from_secs_f64` could panic.
    Some(Duration::from_micros((left * 1000.0) as u64))
}

/// `crisol_run_event_loop(result)` — the entry point's [`crate::crisol_run_microtasks`] for a program
/// that names a timer, `queueMicrotask` or an animation frame global: [`event_loop_turn`] until
/// nothing is pending, sleeping whenever it says to. `result` is rooted throughout and handed back —
/// or the exception signal, with the error pending, when a callback threw.
///
/// A program whose script threw (`result` is the signal) drains its microtasks, as it always has,
/// and runs no timer and no frame: it is over.
#[unsafe(no_mangle)]
#[must_use]
pub extern "C" fn crisol_run_event_loop(result: u64) -> u64 {
    if Value::from_bits(result).is_exception() {
        // The drain itself is reached only through `crisol_run_microtasks`, which roots what it is
        // handed: a second caller would have it outlined into every binary (hello world's included).
        let thrown = crisol_run_microtasks(crisol_pending_exception());
        return crisol_throw(take_failure().unwrap_or(thrown));
    }
    with_rooted(&[result], || {
        loop {
            match event_loop_turn() {
                Turn::Ran => {}
                Turn::WaitUntil(until) => {
                    std::thread::sleep(until.saturating_duration_since(Instant::now()));
                }
                Turn::Idle => return result,
                Turn::Threw => return Value::EXCEPTION.to_bits(),
            }
        }
    })
}

/// What one turn of the event loop did, and what it wants next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// It ran a timer or a frame: turn again (a windowed host lets its own events in first).
    Ran,
    /// Nothing is due before this instant: the next timer, or the next frame of a clock source.
    /// Sleep until then, or until something else (a window's event) arrives.
    WaitUntil(Instant),
    /// Nothing is pending. A command-line program is over; a window waits for its events.
    Idle,
    /// A callback threw: the program's uncaught error, which is pending.
    Threw,
}

/// One turn of the event loop, HTML's processing model (§8.1.7.3) with the timers as its one task
/// source: the microtasks; then the oldest due timer, if one is, and the microtasks it queued; then
/// "update the rendering", if a frame is due on a clock source (D-465). So a due timer runs before a
/// due frame, and a frame runs between two due timers.
///
/// A windowed host calls this from `winit`'s `about_to_wait`: [`Turn::Ran`] is
/// `ControlFlow::WaitUntil(now)` (its own events first, no sleep), [`Turn::WaitUntil`] is
/// `ControlFlow::WaitUntil`, [`Turn::Idle`] is `ControlFlow::Wait`. Its frames come from its redraw,
/// through [`crate::run_animation_frame`]. Nothing here spins: a turn with nothing due returns the
/// time something will be.
pub fn event_loop_turn() -> Turn {
    let _ = crisol_run_microtasks(Value::UNDEFINED.to_bits());
    if let Some(reason) = take_failure() {
        let _ = crisol_throw(reason);
        return Turn::Threw;
    }
    let next = LOOP.with(|state| {
        let mut state = state.borrow_mut();
        let (id, due) = state.next()?;
        if due > state.now() {
            return Some(Err(state.instant(due)));
        }
        Some(Ok(take_due(&mut state, id)))
    });
    let mut ran = false;
    let mut timer_at = None;
    match next {
        Some(Err(until)) => timer_at = Some(until),
        Some(Ok(Some(run))) => {
            if Value::from_bits(run_timer(run)).is_exception() {
                return Turn::Threw;
            }
            let _ = crisol_run_microtasks(Value::UNDEFINED.to_bits());
            if let Some(reason) = take_failure() {
                let _ = crisol_throw(reason);
                return Turn::Threw;
            }
            ran = true;
        }
        // Gone while queued: nothing ran, but the queue moved.
        Some(Ok(None)) => ran = true,
        None => {}
    }
    // "Update the rendering": a frame of a clock source, when one is due (and linked).
    if let Some(run_due) = extensions::hook(extensions::ANIMATION_FRAMES, frames::RUN_DUE) {
        let outcome = Value::from_bits(run_due(0, 0, 0, 0, std::ptr::null()));
        if outcome.is_exception() {
            return Turn::Threw;
        }
        ran |= outcome == Value::TRUE;
    }
    if ran {
        return Turn::Ran;
    }
    let frame_at = frames::frame_wait().map(|wait| Instant::now() + wait);
    match (timer_at, frame_at) {
        (Some(timer), Some(frame)) => Turn::WaitUntil(timer.min(frame)),
        (Some(at), None) | (None, Some(at)) => Turn::WaitUntil(at),
        (None, None) => Turn::Idle,
    }
}

/// A due timer, taken off the queue to run.
struct DueTimer {
    id: u64,
    callback: u64,
    arguments: Vec<u64>,
    /// When its callback started, for an interval's next due time.
    started: f64,
    repeat: Option<f64>,
}

/// Takes timer `id` off the queue to run: a timeout leaves the table (clearing it in its own
/// callback does nothing), an interval stays (so clearing it there stops it).
fn take_due(state: &mut Loop, id: u64) -> Option<DueTimer> {
    state.queue.pop_first();
    let started = state.now();
    let repeat = state.timers.get(&id)?.repeat;
    let (callback, arguments) = if repeat.is_some() {
        let timer = state.timers.get(&id)?;
        (timer.callback, timer.arguments.clone())
    } else {
        let timer = state.timers.remove(&id)?;
        (timer.callback, timer.arguments)
    };
    Some(DueTimer {
        id,
        callback,
        arguments,
        started,
        repeat,
    })
}

/// Calls a due timer's callback with the global object as `this`, then reschedules an interval that
/// is still pending. Answers what the call answered.
fn run_timer(timer: DueTimer) -> u64 {
    let this_value = crisol_global_object();
    let mut held = vec![timer.callback, this_value];
    held.extend(&timer.arguments);
    let outcome = with_rooted(&held, || {
        call_value(timer.callback, this_value, &timer.arguments)
    });
    if let Some(repeat) = timer.repeat
        && !Value::from_bits(outcome).is_exception()
    {
        LOOP.with(|state| {
            let mut state = state.borrow_mut();
            if state.timers.contains_key(&timer.id) {
                state.schedule(timer.id, timer.started + repeat);
            }
        });
    }
    outcome
}

/// What a `queueMicrotask` callback threw, taken.
pub(super) fn take_failure() -> Option<u64> {
    LOOP.with(|state| state.borrow_mut().failure.take())
}

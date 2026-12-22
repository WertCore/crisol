//! `requestAnimationFrame` and `cancelAnimationFrame` (D-465, §M15), and the frames the event loop
//! runs them in.
//!
//! **HTML's semantics** (§8.10 "Animation frames", and the event loop's "update the rendering",
//! §8.1.7.3). Node has none of this, so the reference is the specification:
//! - `requestAnimationFrame(callback)` adds `callback` to the map of animation frame callbacks under
//!   the next identifier (1, 2, …, a counter of its own, not the timers') and returns it.
//! - A frame runs "the animation frame callbacks": it takes the map's keys *as they are when the
//!   frame starts*, and for each one still in the map removes it and invokes its callback with the
//!   frame's timestamp and `this` undefined. So every callback requested before a frame runs in that
//!   frame, in the order requested, all with the same timestamp; one requested during the frame runs
//!   in the next; one cancelled during the frame, before its turn, does not run.
//! - Each invocation is followed by "clean up after running script", whose microtask checkpoint
//!   drains the microtasks before the next callback.
//! - The callbacks run before the frame is presented: [`FrameSource::present`] comes after them.
//! - The timestamp is the frame's time on the time origin's clock, in milliseconds (a
//!   `DOMHighResTimeStamp`). The time origin is when the program started, so the first frame's is
//!   small and positive.
//!
//! **Where frames come from** is a [`FrameSource`]. A command-line program has [`FixedRate`], a
//! 60 Hz clock the event loop sleeps on: a frame is due at the first tick at or after the moment it
//! was asked for (and after the last frame's tick), and its timestamp is that tick. A windowed host
//! installs a source that asks the window for a redraw instead ([`HostFrames`]) and calls
//! [`run_animation_frame`] when the redraw comes (see [`crate::event_loop_turn`] for the loop).
//!
//! **Linked on use** (D-433, as the timers are, D-461): naming either global links this slot and the
//! timers' event loop, which reaches it only through the slot's hooks.
//!
//! **Rooting.** The pending callbacks live in [`Frames`], which the timers' root walk visits through
//! this slot's [`ROOTS`] hook.

use super::*;

use std::cell::RefCell;
use std::time::{Duration, Instant};

/// The slot's natives: the two globals, then the hooks the event loop reaches them by.
pub(super) static NATIVES: &[Native] = &[
    request_animation_frame,
    cancel_animation_frame,
    roots,
    wait,
    run_due,
];

/// The globals, their natives' indices and their `length`s (WebIDL's: one required argument each).
const GLOBALS_INSTALLED: [(&str, usize, f64); 2] = [
    ("requestAnimationFrame", 0, 1.0),
    ("cancelAnimationFrame", 1, 1.0),
];

/// The collector's walk over the pending callbacks (`(roots: &mut Vec<GcRef>)`).
pub(super) const ROOTS: usize = 2;
/// Milliseconds until the next frame is due on a clock source, or `undefined` when no callback is
/// pending (or the host delivers frames itself).
pub(super) const WAIT: usize = 3;
/// Runs the frame if one is due on a clock source: answers `true` when it ran, `false` when none
/// was due, or the exception signal when a callback threw.
pub(super) const RUN_DUE: usize = 4;

/// Where a program's frames come from: when the event loop has a rendering opportunity, and what
/// happens after a frame's callbacks.
pub trait FrameSource {
    /// A frame has been asked for: the first `requestAnimationFrame` since the last frame started.
    /// `now` is the time origin's clock, in milliseconds. A clock answers the time the frame is
    /// due, which the event loop sleeps until and passes to the callbacks; a host that delivers
    /// frames itself (a window's redraw) asks for one and answers `None`, then calls
    /// [`run_animation_frame`] when it comes.
    fn request_frame(&mut self, now: f64) -> Option<f64>;

    /// The frame's callbacks, and the microtasks each queued, have run: style, layout and paint go
    /// here, after them, as HTML's "update the rendering" orders it. A command-line program has
    /// nothing to present.
    fn present(&mut self, _timestamp: f64) {}
}

/// A clock that ticks at a fixed rate from the time origin: the frame source of a program with no
/// window, 60 Hz unless built otherwise.
#[derive(Clone, Debug)]
pub struct FixedRate {
    /// Milliseconds between ticks.
    period: f64,
    /// The last tick a frame was scheduled at.
    last: Option<u64>,
}

impl FixedRate {
    /// A clock ticking `hertz` times a second.
    #[must_use]
    pub fn new(hertz: f64) -> Self {
        Self {
            period: 1000.0 / hertz,
            last: None,
        }
    }

    /// The display rate every command-line program has: 60 Hz.
    #[must_use]
    pub fn sixty_hertz() -> Self {
        Self::new(60.0)
    }
}

impl FrameSource for FixedRate {
    /// The first tick after `now`, and after the last frame's: a frame is never earlier than it was
    /// asked for, and two frames are never at one tick.
    fn request_frame(&mut self, now: f64) -> Option<f64> {
        // Saturating casts: `now` is a non-negative finite number of milliseconds.
        let at = (now / self.period).floor() as u64 + 1;
        let tick = match self.last {
            Some(last) if at <= last => last + 1,
            _ => at,
        };
        self.last = Some(tick);
        Some(tick as f64 * self.period)
    }
}

/// The frame source of a host that delivers frames itself — a window: asking for a frame calls
/// `redraw` (`winit`'s `Window::request_redraw`), and the host calls [`run_animation_frame`] when the
/// redraw comes, then lays out and paints.
pub struct HostFrames<F: FnMut()> {
    redraw: F,
}

impl<F: FnMut()> HostFrames<F> {
    /// A source that calls `redraw` whenever a frame is wanted.
    pub const fn new(redraw: F) -> Self {
        Self { redraw }
    }
}

impl<F: FnMut()> FrameSource for HostFrames<F> {
    fn request_frame(&mut self, _now: f64) -> Option<f64> {
        (self.redraw)();
        None
    }
}

/// This thread's animation frame callbacks.
struct Frames {
    /// The time origin: when the program started (when the slot was enabled).
    origin: Instant,
    /// The last identifier handed out.
    last_id: u32,
    /// The map of animation frame callbacks, in the order they were requested.
    callbacks: Vec<(u32, u64)>,
    /// When the requested frame is due on a clock source; `None` when no frame has been asked for
    /// since the last one started, or the host delivers it.
    due: Option<f64>,
    /// Whether a frame has been asked for since the last one started.
    requested: bool,
    /// Whether the document needs rendering (D-468): a frame is wanted with no callback pending.
    render_wanted: bool,
    /// Whether a frame is running: the document changing during one is rendered at its end.
    in_frame: bool,
    /// Where frames come from.
    source: Box<dyn FrameSource>,
}

impl Frames {
    /// The time origin's clock, in milliseconds.
    fn now(&self) -> f64 {
        self.origin.elapsed().as_secs_f64() * 1000.0
    }
}

thread_local! {
    static FRAMES: RefCell<Option<Frames>> = const { RefCell::new(None) };
}

/// Runs `body` on this thread's frames, made on first use with the 60 Hz clock.
fn with_frames<R>(body: impl FnOnce(&mut Frames) -> R) -> R {
    FRAMES.with(|frames| {
        let mut frames = frames.borrow_mut();
        let frames = frames.get_or_insert_with(|| Frames {
            origin: Instant::now(),
            last_id: 0,
            callbacks: Vec::new(),
            due: None,
            requested: false,
            render_wanted: false,
            in_frame: false,
            source: Box::new(FixedRate::sixty_hertz()),
        });
        body(frames)
    })
}

/// Installs `requestAnimationFrame` and `cancelAnimationFrame` and their hooks, and starts the time
/// origin's clock. Called by the entry point of a program that names one of them (which also links
/// and enables the timers' event loop); idempotent.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_animation_frames() {
    let _ = extensions::EXTENSIONS[extensions::ANIMATION_FRAMES].set(extensions::ExtensionHooks {
        natives: NATIVES,
        constructors: &[],
        install,
        date_parse: None,
    });
    with_frames(|_| ());
}

/// Replaces this thread's frame source — a windowed host's [`HostFrames`] — keeping the callbacks.
/// A frame already asked for is asked for again from the new source.
pub fn set_frame_source(source: Box<dyn FrameSource>) {
    with_frames(|frames| {
        frames.source = source;
        frames.due = None;
        if frames.requested {
            let now = frames.now();
            frames.due = frames.source.request_frame(now);
        }
    });
}

/// The time origin's clock, in milliseconds: the timestamp a host that delivers its own frames
/// passes to [`run_animation_frame`].
#[must_use]
pub fn animation_frame_clock() -> f64 {
    with_frames(|frames| frames.now())
}

/// The document changed (D-468): a frame is wanted to render it, as if a callback had been requested.
/// A change during a frame is rendered at that frame's end, so asks for nothing.
pub(super) fn request_rendering() {
    with_frames(|frames| {
        frames.render_wanted = true;
        if !frames.requested && !frames.in_frame {
            frames.requested = true;
            let now = frames.now();
            frames.due = frames.source.request_frame(now);
        }
    });
}

/// Whether a frame has anything to do: a callback, or a document to render.
fn frame_pending(frames: &Frames) -> bool {
    !frames.callbacks.is_empty() || frames.render_wanted
}

/// Defines the globals on the realm being built: writable, enumerable and configurable, as WebIDL
/// defines a `Window` operation.
fn install(runtime: &Runtime) {
    let Some(globals) = GLOBALS.with(std::cell::Cell::get) else {
        return;
    };
    for (name, index, length) in GLOBALS_INSTALLED {
        let function = extensions::function(runtime, extensions::ANIMATION_FRAMES, index);
        // Stored first: `native_function` answers an unrooted handle.
        runtime.define(globals, name, function.to_value());
        runtime.define_named(function, "length", Value::number(length));
        let text = runtime.string(name);
        runtime.define_named(function, "name", text);
    }
}

/// `requestAnimationFrame(callback)`: the callback under the next identifier, and a frame asked for
/// if none is.
extern "C" fn request_animation_frame(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let callback = unsafe { argument(argc, argv, 0) };
    // WebIDL: a missing argument, or one that is not a callback function, is a `TypeError`.
    if !is_callable(callback) {
        return raise(
            "requestAnimationFrame: the callback is not a function",
            "TypeError",
        );
    }
    let id = with_frames(|frames| {
        // An `unsigned long` counter. Wrapping past 2^32 − 1 is what a browser's does.
        frames.last_id = frames.last_id.wrapping_add(1);
        let id = frames.last_id;
        frames.callbacks.push((id, callback));
        if !frames.requested {
            frames.requested = true;
            let now = frames.now();
            frames.due = frames.source.request_frame(now);
        }
        id
    });
    Value::number(f64::from(id)).to_bits()
}

/// `cancelAnimationFrame(handle)`: removes the callback `handle` names, if it is pending. The handle
/// is converted as WebIDL converts an `unsigned long` (`ToNumber`, then modulo 2^32), so a missing
/// one, a symbol or a BigInt is a `TypeError`.
extern "C" fn cancel_animation_frame(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    if argc == 0 {
        return raise(
            "cancelAnimationFrame: 1 argument required, but only 0 present",
            "TypeError",
        );
    }
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let handle = unsafe { argument(argc, argv, 0) };
    let handle = match with_rooted(&[handle], || coerce_number_strict(handle)) {
        Ok(number) => to_uint32(number),
        Err(thrown) => return thrown,
    };
    with_frames(|frames| frames.callbacks.retain(|&(id, _)| id != handle));
    Value::UNDEFINED.to_bits()
}

/// The collector's walk: every pending callback. The first operand is the collector's
/// `&mut Vec<GcRef>`.
extern "C" fn roots(into: u64, _: u64, _: u64, _: u64, _: *const u64) -> u64 {
    // SAFETY: the collector passes its own live, exclusively borrowed root list.
    let into = unsafe { &mut *(into as *mut Vec<GcRef>) };
    FRAMES.with(|frames| {
        // `try_borrow`: no allocation happens while the state is borrowed, but failing to root
        // beats panicking in the collector.
        let Ok(frames) = frames.try_borrow() else {
            return;
        };
        let Some(frames) = frames.as_ref() else {
            return;
        };
        into.extend(
            frames
                .callbacks
                .iter()
                .filter_map(|&(_, callback)| Value::from_bits(callback).as_address())
                .map(GcRef::from_address),
        );
    });
    // The DOM's (D-468), whose slot is linked only with this one.
    if let Some(walk) = extensions::hook(extensions::DOM, dom::ROOTS) {
        walk(std::ptr::from_mut(into) as u64, 0, 0, 0, std::ptr::null());
    }
    0
}

/// [`WAIT`]: milliseconds until the next frame is due (zero when it is), or `undefined`.
extern "C" fn wait(_: u64, _: u64, _: u64, _: u64, _: *const u64) -> u64 {
    with_frames(|frames| match frames.due {
        Some(due) if frame_pending(frames) => {
            Value::number((due - frames.now()).max(0.0)).to_bits()
        }
        _ => Value::UNDEFINED.to_bits(),
    })
}

/// [`RUN_DUE`]: runs the frame if a clock source's is due.
extern "C" fn run_due(_: u64, _: u64, _: u64, _: u64, _: *const u64) -> u64 {
    let due = with_frames(|frames| match frames.due {
        Some(due) if frame_pending(frames) && frames.now() >= due => Some(due),
        _ => None,
    });
    let Some(timestamp) = due else {
        return Value::FALSE.to_bits();
    };
    if run_animation_frame(timestamp) {
        Value::TRUE.to_bits()
    } else {
        Value::EXCEPTION.to_bits()
    }
}

/// How long until the next frame is due on a clock source, `None` with none pending (or none
/// linked): what the event loop sleeps until, beside the next timer.
#[inline(always)]
pub(super) fn frame_wait() -> Option<Duration> {
    let wait = extensions::hook(extensions::ANIMATION_FRAMES, WAIT)?;
    let left = Value::from_bits(wait(0, 0, 0, 0, std::ptr::null())).as_number()?;
    // Whole microseconds, rounded up so the loop never wakes just before the tick.
    Some(Duration::from_micros((left * 1000.0).ceil() as u64))
}

/// Runs one frame: HTML's "run the animation frame callbacks" with `timestamp`, a microtask
/// checkpoint after each callback, then the source's [`FrameSource::present`]. Answers `false` when
/// a callback (or a `queueMicrotask` callback it queued) threw: the program's uncaught error, which
/// is left pending, and nothing more of the frame runs.
///
/// A windowed host calls this when its redraw comes, with [`animation_frame_clock`]'s time; a clock
/// source's frames are run by the event loop.
pub fn run_animation_frame(timestamp: f64) -> bool {
    // "Let callbackHandles be the result of getting the keys of callbacks." A frame asked for from
    // here on is the next one.
    let handles: Vec<u32> = with_frames(|frames| {
        frames.requested = false;
        frames.due = None;
        frames.in_frame = true;
        frames.callbacks.iter().map(|&(id, _)| id).collect()
    });
    let ran = run_frame_callbacks(handles, timestamp);
    // The document is rendered after the callbacks (D-468): once, whatever they and everything
    // before the frame changed. A frame whose callback threw renders nothing: the program is over.
    let render = with_frames(|frames| {
        frames.in_frame = false;
        std::mem::take(&mut frames.render_wanted)
    });
    if !ran {
        return false;
    }
    if render && let Some(render) = extensions::hook(extensions::DOM, dom::RENDER) {
        render(
            Value::number(timestamp).to_bits(),
            0,
            0,
            0,
            std::ptr::null(),
        );
    }
    // Presenting after the render. The source is taken out while it runs, so a host's `present`
    // can reach this state (a callback it runs could request a frame).
    let mut source: Box<dyn FrameSource> = with_frames(|frames| {
        std::mem::replace(&mut frames.source, Box::new(FixedRate::sixty_hertz()))
    });
    source.present(timestamp);
    with_frames(|frames| frames.source = source);
    true
}

/// HTML's "run the animation frame callbacks" over `handles`, each followed by a microtask
/// checkpoint. Answers `false` when one threw (its error left pending).
fn run_frame_callbacks(handles: Vec<u32>, timestamp: f64) -> bool {
    let stamp = Value::number(timestamp).to_bits();
    for handle in handles {
        // "If handle exists in callbacks": one cancelled by an earlier callback is gone.
        let callback = with_frames(|frames| {
            let at = frames.callbacks.iter().position(|&(id, _)| id == handle)?;
            Some(frames.callbacks.remove(at).1)
        });
        let Some(callback) = callback else {
            continue;
        };
        // "Invoke callback with « now » and 'report'": `this` is undefined.
        let outcome = with_rooted(&[callback], || {
            call_value(callback, Value::UNDEFINED.to_bits(), &[stamp])
        });
        if Value::from_bits(outcome).is_exception() {
            return false;
        }
        // "Clean up after running script": the microtask checkpoint.
        let _ = crisol_run_microtasks(Value::UNDEFINED.to_bits());
        if let Some(reason) = timers::take_failure() {
            let _ = crisol_throw(reason);
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: f64 = 1000.0 / 60.0;

    #[test]
    fn a_fixed_rate_clock_answers_the_next_tick_never_earlier_and_never_twice() {
        let mut clock = FixedRate::sixty_hertz();
        // Asked for at 5 ms: the first tick after it.
        assert_eq!(clock.request_frame(5.0), Some(PERIOD));
        // Asked for again during that frame (at its tick): the next one, not the same.
        assert_eq!(clock.request_frame(PERIOD), Some(2.0 * PERIOD));
        // Asked for long after: the tick after then, skipping the ones that passed.
        assert_eq!(clock.request_frame(110.0), Some(7.0 * PERIOD));
        // At exactly a tick, the next: a frame asked for at vsync waits for the next vsync.
        let mut clock = FixedRate::new(10.0);
        assert_eq!(clock.request_frame(0.0), Some(100.0));
        // Asked for again before that frame ran (no new frame is asked for then, but the clock
        // still never answers a tick twice).
        assert_eq!(clock.request_frame(0.0), Some(200.0));
        assert_eq!(clock.request_frame(250.0), Some(300.0));
    }

    #[test]
    fn a_host_source_asks_for_a_redraw_and_names_no_time() {
        let asked = std::cell::Cell::new(0);
        let mut source = HostFrames::new(|| asked.set(asked.get() + 1));
        assert_eq!(source.request_frame(3.0), None);
        assert_eq!(source.request_frame(4.0), None);
        assert_eq!(asked.get(), 2);
    }
}

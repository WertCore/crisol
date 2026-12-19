//! The windowed host's side of the event loop (D-465), driven the way a `winit` application drives
//! it: [`event_loop_turn`] from `about_to_wait`, and [`run_animation_frame`] when the window's redraw
//! comes. No window is opened: the "window" here is a flag the frame source sets where a real host
//! calls `Window::request_redraw`, and its redraw is delivered as soon as the loop would wait.
//!
//! The program is compiled at run time (`eval`, D-381), since a compiled program cannot be linked
//! into a test, and it reports through a global the test reads back with `eval`.

#![cfg(feature = "jit")]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crisol_abi::{
    FrameSource, Turn, animation_frame_clock, crisol_apply, crisol_array_initialize,
    crisol_create_array, crisol_create_string, crisol_enable_animation_frames,
    crisol_enable_dynamic_code, crisol_enable_timers, crisol_global_object, crisol_property_load,
    event_loop_turn, run_animation_frame, set_frame_source,
};
use crisol_value::Value;

/// Runs `source` as an indirect `eval` (global code) and answers its completion value.
fn eval(source: &str) -> Value {
    let global = crisol_global_object();
    // SAFETY: a live Rust string, so the pointer and length describe readable UTF-8.
    let function = unsafe { crisol_property_load(global, "eval".as_ptr(), 4) };
    // SAFETY: as above.
    let text = unsafe { crisol_create_string(source.as_ptr(), source.len() as u64) };
    let arguments = crisol_create_array(1);
    let _ = crisol_array_initialize(arguments, 0, text);
    let result = Value::from_bits(crisol_apply(
        function,
        Value::UNDEFINED.to_bits(),
        arguments,
    ));
    assert!(!result.is_exception(), "{source} threw");
    result
}

/// A window: asking for a frame requests a redraw; presenting records the frame's timestamp and how
/// many callbacks had run by then.
struct Window {
    redraw: Rc<Cell<bool>>,
    presented: Rc<RefCell<Vec<f64>>>,
}

impl FrameSource for Window {
    fn request_frame(&mut self, _now: f64) -> Option<f64> {
        self.redraw.set(true);
        None
    }

    fn present(&mut self, timestamp: f64) {
        self.presented.borrow_mut().push(timestamp);
    }
}

#[test]
fn a_windowed_host_runs_frames_on_redraw_and_sleeps_until_the_next_timer() {
    crisol_enable_dynamic_code();
    crisol_enable_timers();
    crisol_enable_animation_frames();
    let redraw = Rc::new(Cell::new(false));
    let presented = Rc::new(RefCell::new(Vec::new()));
    set_frame_source(Box::new(Window {
        redraw: Rc::clone(&redraw),
        presented: Rc::clone(&presented),
    }));

    let _ = eval(
        "var log = []; \
         requestAnimationFrame(function (t) { \
           log.push('raf 1 ' + typeof t); \
           Promise.resolve().then(function () { log.push('raf 1 microtask'); }); \
           requestAnimationFrame(function () { log.push('raf 2'); }); \
         }); \
         requestAnimationFrame(function () { log.push('raf 1b'); }); \
         setTimeout(function () { log.push('timer'); }, 60); \
         log.push('script');",
    );
    assert!(
        redraw.get(),
        "the first request asks the window for a redraw"
    );

    let started = Instant::now();
    let mut turns = 0;
    let mut waits = Vec::new();
    loop {
        turns += 1;
        assert!(turns < 50, "the loop spins");
        // `about_to_wait`.
        let turn = event_loop_turn();
        match turn {
            Turn::Ran => continue,
            Turn::Threw => panic!("a callback threw"),
            Turn::WaitUntil(_) | Turn::Idle => {}
        }
        // The redraw the window was asked for arrives before the wait ends.
        if redraw.replace(false) {
            assert!(run_animation_frame(animation_frame_clock()));
            continue;
        }
        match turn {
            Turn::WaitUntil(until) => {
                waits.push(until.saturating_duration_since(Instant::now()));
                std::thread::sleep(until.saturating_duration_since(Instant::now()));
            }
            _ => break,
        }
    }

    // Frames on redraw, microtasks after each callback, presenting after the callbacks, and the
    // timer after a real wait.
    assert_eq!(
        eval("log.join() === 'script,raf 1 number,raf 1 microtask,raf 1b,raf 2,timer'"),
        Value::TRUE,
    );
    let frames = presented.borrow();
    assert_eq!(frames.len(), 2, "one frame each for the two redraws");
    assert!(frames[1] > frames[0]);
    assert!(started.elapsed() >= Duration::from_millis(55));
    assert!(
        waits.iter().any(|wait| *wait >= Duration::from_millis(30)),
        "the loop slept towards the timer: {waits:?}"
    );
    assert!(
        turns < 12,
        "a turn for each thing done, not a spin: {turns}"
    );
}

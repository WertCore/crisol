//! A compiled program's DOM rendered by the real UI engine, one restyle, layout and paint per frame
//! (D-468), and a click hit-tested against the laid-out document and dispatched back into the
//! program — the windowed host's loop with the window taken out.
//!
//! The program is compiled at run time (`eval`, D-381), since a compiled program cannot be linked
//! into a test; the DOM's prelude is evaluated first, as the build compiles it in first.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crisol_abi::{
    FrameSource, Turn, animation_frame_clock, crisol_apply, crisol_array_initialize,
    crisol_create_array, crisol_create_string, crisol_enable_animation_frames, crisol_enable_dom,
    crisol_enable_dynamic_code, crisol_enable_timers, crisol_global_object, crisol_property_load,
    dispatch_dom_event, event_loop_turn, run_animation_frame, set_dom_renderer, set_frame_source,
    with_dom_document,
};
use crisol_host::ui::{FrameReport, UiRenderer, hit_test};
use crisol_ui::display_list::{Point, Size};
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
    assert!(!result.is_exception(), "threw: {source}");
    result
}

/// A window: asking for a frame requests a redraw.
struct Window {
    redraw: Rc<Cell<bool>>,
}

impl FrameSource for Window {
    fn request_frame(&mut self, _now: f64) -> Option<f64> {
        self.redraw.set(true);
        None
    }
}

/// Turns the loop as a `winit` host does until it is idle, delivering a redraw whenever one was
/// asked for. Answers how many frames ran.
fn settle(redraw: &Cell<bool>) -> usize {
    let mut frames = 0;
    for _ in 0..1000 {
        match event_loop_turn() {
            Turn::Ran => {}
            Turn::Threw => panic!("the program threw"),
            Turn::WaitUntil(_) | Turn::Idle => {
                if redraw.replace(false) {
                    assert!(run_animation_frame(animation_frame_clock()));
                    frames += 1;
                } else {
                    return frames;
                }
            }
        }
    }
    panic!("the loop did not settle");
}

#[test]
fn a_programs_dom_is_restyled_laid_out_and_painted_once_per_frame_and_takes_clicks() {
    crisol_enable_dynamic_code();
    crisol_enable_timers();
    crisol_enable_animation_frames();
    crisol_enable_dom();
    let redraw = Rc::new(Cell::new(false));
    set_frame_source(Box::new(Window {
        redraw: Rc::clone(&redraw),
    }));
    let reports: Rc<RefCell<Vec<FrameReport>>> = Rc::default();
    set_dom_renderer(Box::new(UiRenderer::new(
        Size {
            width: 400.0,
            height: 1200.0,
        },
        Rc::clone(&reports),
    )));

    let _ = eval(crisol_dom::PRELUDE);
    // Fifty 20 px rows in a column, styled through `element.style`; a click on one doubles it.
    let _ = eval(
        "document.body.style.margin = '0px'; \
         var list = document.createElement('div'); \
         list.style.cssText = 'display: flex; flex-direction: column; width: 200px'; \
         for (var i = 0; i < 50; i++) { \
           var row = document.createElement('div'); \
           row.style.height = '20px'; row.style.flexShrink = '0'; \
           row.style.backgroundColor = i % 2 ? 'gray' : 'white'; row.className = 'row'; \
           list.appendChild(row); \
         } \
         document.body.appendChild(list); \
         var clicked = []; \
         list.addEventListener('click', function (e) { \
           var row = e.target; \
           clicked.push(Array.prototype.indexOf.call(list.children, row)); \
           row.style.height = '40px'; \
         });",
    );
    assert_eq!(settle(&redraw), 1, "one frame for the whole build");
    let first = reports.borrow()[0];
    assert!(first.mutations >= 150, "{first:?}");
    assert!(first.laid_out >= 50, "{first:?}");
    assert!(first.painted >= 50, "{first:?}");

    // Row 3 spans 60..80 px: a click at y = 70 lands on it.
    let row = hit_test(Point { x: 10.0, y: 70.0 }).expect("a row under the point");
    let third = with_dom_document(|document| {
        let tree = document.tree();
        let list = tree.first_child(document.body()).expect("the list");
        tree.children(list).nth(3).expect("row 3")
    });
    assert_eq!(row, third);
    assert_eq!(dispatch_dom_event(row, "click"), Some(true));
    assert_eq!(eval("clicked.join() === '3'"), Value::TRUE);

    // The click's one mutation is one frame, and an incremental one: one element restyled. Layout
    // is not yet as narrow: a `style` write marks the row's following siblings as a class change
    // does (D-38), and their layout caches go with them — 104 of 154 nodes here (D-468 records it).
    assert_eq!(settle(&redraw), 1);
    let second = reports.borrow()[1];
    assert_eq!(second.mutations, 1, "{second:?}");
    assert_eq!(second.restyled, 1, "{second:?}");
    assert!(
        second.laid_out > 0 && second.laid_out < first.laid_out,
        "{second:?} after {first:?}"
    );
    let height = with_dom_document(|document| {
        document
            .tree()
            .absolute_rect(third)
            .map(|rect| rect.size.height)
    });
    assert_eq!(height, Some(40.0));
    // And the row below it moved down: y = 90 is still row 3, y = 110 is row 4.
    assert_eq!(hit_test(Point { x: 10.0, y: 90.0 }), Some(third));
    assert_ne!(hit_test(Point { x: 10.0, y: 110.0 }), Some(third));
    assert_eq!(reports.borrow().len(), 2);
}

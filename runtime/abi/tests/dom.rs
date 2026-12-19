//! The DOM's two halves (D-468) — the prelude and the runtime's native — driven the way a host
//! drives them: the prelude and a program compiled at run time (`eval`, D-381), frames run on a
//! window's redraw, a renderer that sees one pass per frame, and an event a host dispatches at a
//! node it hit-tested.
//!
//! Every test is in one function: the runtime, its document and its frame source are per thread,
//! and the harness runs tests on threads it reuses.

#![cfg(feature = "jit")]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crisol_abi::{
    DomDocument, DomRenderer, FrameSource, Turn, animation_frame_clock, crisol_apply,
    crisol_array_initialize, crisol_create_array, crisol_create_string,
    crisol_enable_animation_frames, crisol_enable_dom, crisol_enable_dynamic_code,
    crisol_enable_timers, crisol_global_object, crisol_print, crisol_property_load,
    dispatch_dom_event, event_loop_turn, run_animation_frame, set_dom_renderer, set_frame_source,
    with_dom_document,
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
    assert!(!result.is_exception(), "threw: {source}");
    result
}

/// Asserts that `String(source)` in the program is `expected`. On a mismatch the program's value is
/// printed by the runtime's own printer, beside the expectation.
fn expect(source: &str, expected: &str) {
    let quoted: String = expected
        .chars()
        .map(|c| format!("\\u{{{:x}}}", u32::from(c)))
        .collect();
    let same = eval(&format!("String({source}) === \"{quoted}\""));
    if same != Value::TRUE {
        crisol_print(eval(&format!("String({source})")).to_bits());
        panic!("{source}: expected {expected:?}; what it was is printed above");
    }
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

/// A renderer that records what each pass saw.
struct Recorder {
    passes: Rc<RefCell<Vec<(u64, usize)>>>,
}

impl DomRenderer for Recorder {
    fn render(&mut self, document: &mut DomDocument, _timestamp: f64) {
        let tree = document.tree();
        let mut dirty = 0;
        let mut stack = vec![document.html()];
        while let Some(node) = stack.pop() {
            if !tree.dirty(node).is_empty() {
                dirty += 1;
            }
            stack.extend(tree.children(node));
        }
        self.passes
            .borrow_mut()
            .push((document.pending_mutations(), dirty));
        document.tree_mut().clear_all_dirty();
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
fn the_dom_binds_renders_once_per_frame_and_takes_host_events() {
    crisol_enable_dynamic_code();
    crisol_enable_timers();
    crisol_enable_animation_frames();
    crisol_enable_dom();
    let redraw = Rc::new(Cell::new(false));
    set_frame_source(Box::new(Window {
        redraw: Rc::clone(&redraw),
    }));
    let passes = Rc::new(RefCell::new(Vec::new()));
    set_dom_renderer(Box::new(Recorder {
        passes: Rc::clone(&passes),
    }));

    let _ = eval(crisol_dom::PRELUDE);
    expect("typeof document", "object");
    expect("typeof __crisol_dom", "undefined");

    // A burst of mutations: one frame asked for, one render with all of them.
    let _ = eval(
        "var list = document.createElement('ul'); \
         for (var i = 0; i < 100; i++) { \
           var item = document.createElement('li'); \
           item.textContent = 'item ' + i; \
           list.appendChild(item); \
         } \
         document.body.appendChild(list);",
    );
    assert!(redraw.get(), "a mutation asks for a frame");
    assert_eq!(settle(&redraw), 1);
    assert_eq!(passes.borrow().len(), 1, "one render for a hundred appends");
    let (mutations, dirty) = passes.borrow()[0];
    assert!(mutations >= 201, "{mutations}");
    assert!(dirty > 200, "{dirty}");
    expect(
        "document.body.innerHTML.slice(0, 40)",
        "<ul><li>item 0</li><li>item 1</li><li>it",
    );

    // The tree the renderer saw is the one the program built.
    let children = with_dom_document(|document| document.tree().children(document.body()).count());
    assert_eq!(children, 1);

    // A host-dispatched click reaches the listeners, capture before bubble.
    let _ = eval(
        "var log = []; \
         var target = list.children[3]; \
         document.addEventListener('click', function (e) { log.push('doc capture ' + e.eventPhase); }, true); \
         list.addEventListener('click', function (e) { log.push('ul bubble ' + e.eventPhase + ' ' + (e.target === target) + ' ' + (this === list)); }); \
         target.addEventListener('click', function (e) { log.push('li ' + e.isTrusted); e.target.textContent = 'clicked'; });",
    );
    let node = with_dom_document(|document| {
        let list = document.tree().first_child(document.body()).unwrap();
        document.tree().children(list).nth(3).unwrap()
    });
    assert_eq!(dispatch_dom_event(node, "click"), Some(true));
    expect(
        "log.join('; ')",
        "doc capture 1; li true; ul bubble 3 true true",
    );
    assert_eq!(settle(&redraw), 1);
    assert_eq!(passes.borrow().len(), 2);
    expect("list.children[3].outerHTML", "<li>clicked</li>");
}

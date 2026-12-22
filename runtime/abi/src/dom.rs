//! The DOM host API's native half (M16, D-468): the document tree a compiled program's `document`
//! drives, the frame its mutations are rendered in, and the seam a windowed host plugs into.
//!
//! **Two halves.** The DOM a program sees — `document`, `Node`, `Element`, `Text`, `Event`,
//! `style`, `classList`, listeners and dispatch — is JavaScript, `crisol_dom::PRELUDE`, which the
//! build compiles into a program that names `document`. It holds every JavaScript value the DOM
//! needs (wrappers, listeners, expandos), so the collector sees all of them as ordinary objects.
//! What it stands on is here: one native, reached by the prelude alone (it takes the native off the
//! global object before the program runs), that operates on the `crisol-tree` document by opaque
//! integer handles, per ROADMAP §3.1. JavaScript never holds a pointer: a handle is
//! [`NodeId::to_bits`] as a number, and a stale one fails the tree's liveness check rather than
//! reaching whatever took its slot.
//!
//! **Frames.** A mutation marks the tree dirty (the tree's own D-38 marking) and asks for a frame
//! ([`frames::request_rendering`]); the frame runs the animation frame callbacks and then one
//! render of whatever they and everything before them dirtied, through the [`DomRenderer`] the host
//! installed. So a hundred `appendChild`s cost one render, in the next frame, as §M16 asks. A
//! command-line program has [`Headless`]: it counts the pass and clears the dirty bits. A windowed
//! host installs one that restyles, lays out and paints.
//!
//! **Linked on use** (D-433): an extension slot. Naming `document` links it with the timers' event
//! loop and the animation frames it renders in; every other program references none of it.
//!
//! **Rooting.** The only JavaScript value held here is the host dispatcher the prelude registers,
//! walked by [`ROOTS`] (reached through the animation frames' walk, which the timers' reaches).

use super::*;

use std::cell::RefCell;

use crisol_tree::{NodeId, NodeKind, Tree};

/// The slot's natives: the operation the prelude calls, then the hooks.
pub(super) static NATIVES: &[Native] = &[operation, roots, render];

/// The collector's walk over the host dispatcher (`(roots: &mut Vec<GcRef>)`).
pub(super) const ROOTS: usize = 1;
/// Renders the document after a frame's callbacks (`(timestamp)`).
pub(super) const RENDER: usize = 2;

/// The global the prelude takes the operation from, and deletes.
const BINDING: &str = "__crisol_dom";

/// The operations, by the number the prelude passes first. Kept in step with `dom/src/prelude.js`.
mod op {
    pub(super) const DOCUMENT: u32 = 0;
    pub(super) const CREATE_ELEMENT: u32 = 1;
    pub(super) const CREATE_TEXT: u32 = 2;
    pub(super) const KIND: u32 = 3;
    pub(super) const TAG: u32 = 4;
    pub(super) const PARENT: u32 = 5;
    pub(super) const FIRST: u32 = 6;
    pub(super) const LAST: u32 = 7;
    pub(super) const NEXT: u32 = 8;
    pub(super) const PREVIOUS: u32 = 9;
    pub(super) const APPEND: u32 = 10;
    pub(super) const INSERT_BEFORE: u32 = 11;
    pub(super) const REMOVE: u32 = 12;
    pub(super) const TEXT: u32 = 13;
    pub(super) const SET_TEXT: u32 = 14;
    pub(super) const ATTRIBUTE: u32 = 15;
    pub(super) const SET_ATTRIBUTE: u32 = 16;
    pub(super) const REMOVE_ATTRIBUTE: u32 = 17;
    pub(super) const SET_DISPATCHER: u32 = 18;
    pub(super) const NOW: u32 = 19;
}

/// A structural operation's answer when the tree refused it: the DOM exception the prelude throws.
const HIERARCHY_REQUEST: f64 = 1.0;
/// The reference or child is not a child of the parent: `NotFoundError`.
const NOT_FOUND: f64 = 2.0;

/// The document a program drives: the tree, its three fixed elements, and what happened since the
/// last render.
#[derive(Debug)]
pub struct DomDocument {
    tree: Tree,
    html: NodeId,
    head: NodeId,
    body: NodeId,
    /// Mutations since the last render.
    mutations: u64,
    /// Renders so far.
    renders: u64,
}

impl DomDocument {
    /// `<html><head></head><body></body></html>`, as a browser makes an empty document.
    fn new() -> Self {
        let mut tree = Tree::new();
        let html = tree.create_element("html");
        let head = tree.create_element("head");
        let body = tree.create_element("body");
        let _ = tree.set_root(html);
        let _ = tree.append_child(html, head);
        let _ = tree.append_child(html, body);
        Self {
            tree,
            html,
            head,
            body,
            mutations: 0,
            renders: 0,
        }
    }

    /// The tree, for reading.
    #[must_use]
    pub const fn tree(&self) -> &Tree {
        &self.tree
    }

    /// The tree, for a renderer: restyle, lay out and paint write into it.
    pub const fn tree_mut(&mut self) -> &mut Tree {
        &mut self.tree
    }

    /// `document.documentElement`.
    #[must_use]
    pub const fn html(&self) -> NodeId {
        self.html
    }

    /// `document.head`.
    #[must_use]
    pub const fn head(&self) -> NodeId {
        self.head
    }

    /// `document.body`.
    #[must_use]
    pub const fn body(&self) -> NodeId {
        self.body
    }

    /// Mutations since the last render: what this frame's render is for.
    #[must_use]
    pub const fn pending_mutations(&self) -> u64 {
        self.mutations
    }

    /// Renders so far.
    #[must_use]
    pub const fn renders(&self) -> u64 {
        self.renders
    }
}

/// What a frame does with the document after its callbacks: style, layout and paint, once.
pub trait DomRenderer {
    /// Renders whatever was dirtied since the last call. `timestamp` is the frame's. The document
    /// is borrowed for the call: a renderer must not reach it again through [`with_dom_document`],
    /// nor run JavaScript.
    fn render(&mut self, document: &mut DomDocument, timestamp: f64);
}

/// The renderer of a program with no window: it renders nothing, but it is still the one pass per
/// frame — it counts the dirty nodes the pass would visit and clears them. With `CRISOL_DOM_TRACE`
/// set it writes one line per frame to standard error, which is how the acceptance tests see that
/// a burst of mutations costs one pass.
#[derive(Debug, Default)]
pub struct Headless {
    trace: Option<bool>,
}

impl DomRenderer for Headless {
    fn render(&mut self, document: &mut DomDocument, timestamp: f64) {
        let trace = *self
            .trace
            .get_or_insert_with(|| std::env::var_os("CRISOL_DOM_TRACE").is_some());
        if trace {
            let tree = document.tree();
            let mut dirty = 0usize;
            let mut stack = vec![document.html()];
            while let Some(node) = stack.pop() {
                if !tree.dirty(node).is_empty() {
                    dirty += 1;
                }
                stack.extend(tree.children(node));
            }
            eprintln!(
                "crisol-dom: render {} at {:.0} ms: {} mutations, {} dirty nodes",
                document.renders(),
                timestamp,
                document.pending_mutations(),
                dirty
            );
        }
        document.tree_mut().clear_all_dirty();
    }
}

/// This thread's document, its renderer, and the dispatcher the prelude registered.
struct Dom {
    document: Option<DomDocument>,
    renderer: Option<Box<dyn DomRenderer>>,
    /// The prelude's `(handle, type) => boolean` for events a host delivers, or `undefined`.
    dispatcher: u64,
}

thread_local! {
    static DOM: RefCell<Dom> = RefCell::new(Dom {
        document: None,
        renderer: None,
        dispatcher: Value::UNDEFINED.to_bits(),
    });
}

/// Runs `body` on this thread's document, made on first use.
fn with_document<R>(body: impl FnOnce(&mut DomDocument) -> R) -> R {
    DOM.with(|dom| {
        let mut dom = dom.borrow_mut();
        body(dom.document.get_or_insert_with(DomDocument::new))
    })
}

/// Runs `body` on this thread's document — what a windowed host reads to hit-test, and what a test
/// reads back.
pub fn with_dom_document<R>(body: impl FnOnce(&mut DomDocument) -> R) -> R {
    with_document(body)
}

/// Replaces the renderer frames run the document through: a windowed host's style, layout and
/// paint. A command-line program keeps [`Headless`].
pub fn set_dom_renderer(renderer: Box<dyn DomRenderer>) {
    DOM.with(|dom| dom.borrow_mut().renderer = Some(renderer));
}

/// Dispatches an event of type `event_type` at `target` through the program's DOM, as a host does
/// for a click it hit-tested to a node: the listeners run with real capture, target and bubble
/// phases, and the answer is `dispatchEvent`'s (`false` when a listener cancelled it). `None` when
/// the program has no DOM, or a listener threw: its error is the program's pending exception.
pub fn dispatch_dom_event(target: NodeId, event_type: &str) -> Option<bool> {
    let dispatcher = DOM.with(|dom| dom.borrow().dispatcher);
    if !is_callable(dispatcher) {
        return None;
    }
    let handle = handle_value(target);
    let kind = new_string(event_type);
    let outcome = with_rooted(&[dispatcher, kind], || {
        call_value(dispatcher, Value::UNDEFINED.to_bits(), &[handle, kind])
    });
    let outcome = Value::from_bits(outcome);
    if outcome.is_exception() {
        return None;
    }
    outcome.as_boolean()
}

/// Installs the DOM's native half. Called by the entry point of a program that names `document`
/// (which also links and enables the timers' event loop and the animation frames); idempotent.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_dom() {
    let _ = extensions::EXTENSIONS[extensions::DOM].set(extensions::ExtensionHooks {
        natives: NATIVES,
        constructors: &[],
        install,
        date_parse: None,
    });
}

/// Defines the hidden binding the prelude takes: writable, not enumerable, configurable, so the
/// prelude can delete it.
fn install(runtime: &Runtime) {
    let Some(globals) = GLOBALS.with(std::cell::Cell::get) else {
        return;
    };
    let function = extensions::function(runtime, extensions::DOM, 0);
    // Stored first: `native_function` answers an unrooted handle.
    runtime.define_linking(globals, BINDING, function.to_value());
}

/// A node's handle as JavaScript holds it: [`NodeId::to_bits`] as a number. Exact while the
/// generation stays below 2^21, which is two million reuses of one slot.
fn handle_value(node: NodeId) -> u64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "exact below 2^53, which the generation bound keeps it under"
    )]
    Value::number(node.to_bits() as f64).to_bits()
}

/// The node a handle names, if it is one and still alive.
fn node_of(tree: &Tree, bits: u64) -> Option<NodeId> {
    let number = Value::from_bits(bits).as_number()?;
    if !(1.0..9_007_199_254_740_992.0).contains(&number) || number.fract() != 0.0 {
        return None;
    }
    // In range and integral, so the cast is exact.
    let id = NodeId::from_bits(number as u64)?;
    tree.is_alive(id).then_some(id)
}

/// A node handle answer: the handle, or `0` for none.
fn optional_handle(node: Option<NodeId>) -> u64 {
    node.map_or_else(|| Value::number(0.0).to_bits(), handle_value)
}

/// `__crisol_dom(operation, a, b, c)`: one tree operation. The prelude is the only caller, and
/// passes numbers and strings it has already converted; anything else answers `undefined`.
extern "C" fn operation(
    _closure: u64,
    _this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (code, a, b, c) = unsafe {
        (
            argument(argc, argv, 0),
            argument(argc, argv, 1),
            argument(argc, argv, 2),
            argument(argc, argv, 3),
        )
    };
    let Some(code) = Value::from_bits(code).as_number() else {
        return Value::UNDEFINED.to_bits();
    };
    // The prelude's operation numbers are small integers.
    let code = code as u32;
    if code == op::SET_DISPATCHER {
        DOM.with(|dom| dom.borrow_mut().dispatcher = a);
        return Value::UNDEFINED.to_bits();
    }
    if code == op::NOW {
        // An event's `timeStamp`: the time origin's clock, which frame timestamps share.
        return Value::number(animation_frame_clock()).to_bits();
    }
    // Strings are read before the document is borrowed: reading one never runs code, but keeping
    // the borrow short costs nothing.
    let text_a = text_of(a);
    let text_b = text_of(b);
    let text_c = text_of(c);
    enum Answer {
        Value(u64),
        Text(String),
        Mutated(u64),
    }
    let answer = with_document(|document| {
        let tree = &mut document.tree;
        let node = node_of(tree, a);
        let undefined = Answer::Value(Value::UNDEFINED.to_bits());
        let structural = |result: Result<(), crisol_tree::TreeError>| match result {
            Ok(()) => Answer::Mutated(Value::number(0.0).to_bits()),
            Err(crisol_tree::TreeError::NotAChild { .. }) => {
                Answer::Value(Value::number(NOT_FOUND).to_bits())
            }
            Err(_) => Answer::Value(Value::number(HIERARCHY_REQUEST).to_bits()),
        };
        match code {
            op::DOCUMENT => Answer::Value(handle_value(document.html)),
            op::CREATE_ELEMENT => text_a.map_or(undefined, |tag| {
                Answer::Value(handle_value(tree.create_element(&tag)))
            }),
            op::CREATE_TEXT => text_a.map_or(undefined, |data| {
                Answer::Value(handle_value(tree.create_text(data)))
            }),
            op::KIND => Answer::Value(
                Value::number(
                    match node.and_then(|node| tree.get(node)).map(|n| &n.kind) {
                        Some(NodeKind::Element(_) | NodeKind::Custom(_)) => 1.0,
                        Some(NodeKind::Text(_)) => 3.0,
                        None => 0.0,
                    },
                )
                .to_bits(),
            ),
            op::TAG => node
                .and_then(|node| tree.get(node)?.kind.tag())
                .map_or(undefined, |tag| Answer::Text(tag.to_owned())),
            op::PARENT => Answer::Value(optional_handle(node.and_then(|n| tree.parent(n)))),
            op::FIRST => Answer::Value(optional_handle(node.and_then(|n| tree.first_child(n)))),
            op::LAST => Answer::Value(optional_handle(
                node.and_then(|n| tree.get(n)?.last_child()),
            )),
            op::NEXT => Answer::Value(optional_handle(node.and_then(|n| tree.next_sibling(n)))),
            op::PREVIOUS => Answer::Value(optional_handle(
                node.and_then(|n| tree.get(n)?.prev_sibling()),
            )),
            op::APPEND => match (node, node_of(tree, b)) {
                (Some(parent), Some(child)) => {
                    structural(crisol_dom::Dom::new(tree).append_child(parent, child))
                }
                _ => Answer::Value(Value::number(HIERARCHY_REQUEST).to_bits()),
            },
            op::INSERT_BEFORE => match (node, node_of(tree, b), node_of(tree, c)) {
                (Some(parent), Some(child), Some(reference)) => {
                    structural(crisol_dom::Dom::new(tree).insert_before(parent, child, reference))
                }
                _ => Answer::Value(Value::number(HIERARCHY_REQUEST).to_bits()),
            },
            op::REMOVE => match (node, node_of(tree, b)) {
                (Some(parent), Some(child)) => {
                    structural(crisol_dom::Dom::new(tree).remove_child(parent, child))
                }
                _ => Answer::Value(Value::number(NOT_FOUND).to_bits()),
            },
            op::TEXT => node
                .and_then(|node| tree.get(node)?.kind.text())
                .map_or(undefined, |text| Answer::Text(text.to_owned())),
            op::SET_TEXT => match (node, text_b) {
                (Some(node), Some(text)) => {
                    if crisol_dom::Dom::new(tree).set_text(node, &text) {
                        Answer::Mutated(Value::UNDEFINED.to_bits())
                    } else {
                        undefined
                    }
                }
                _ => undefined,
            },
            op::ATTRIBUTE => match (node, text_b) {
                (Some(node), Some(name)) => crisol_dom::Dom::new(tree)
                    .attribute(node, &name)
                    .map_or(Answer::Value(Value::NULL.to_bits()), Answer::Text),
                _ => Answer::Value(Value::NULL.to_bits()),
            },
            op::SET_ATTRIBUTE => match (node, text_b, text_c) {
                (Some(node), Some(name), Some(value)) => {
                    if crisol_dom::Dom::new(tree).set_attribute(node, &name, &value) {
                        Answer::Mutated(Value::UNDEFINED.to_bits())
                    } else {
                        undefined
                    }
                }
                _ => undefined,
            },
            op::REMOVE_ATTRIBUTE => match (node, text_b) {
                (Some(node), Some(name)) => {
                    if crisol_dom::Dom::new(tree).remove_attribute(node, &name) {
                        Answer::Mutated(Value::TRUE.to_bits())
                    } else {
                        Answer::Value(Value::FALSE.to_bits())
                    }
                }
                _ => Answer::Value(Value::FALSE.to_bits()),
            },
            _ => undefined,
        }
    });
    match answer {
        Answer::Value(bits) => bits,
        Answer::Text(text) => new_string(&text),
        Answer::Mutated(bits) => {
            with_document(|document| document.mutations += 1);
            // A frame renders it, with everything else changed before then (§M16: never a pass
            // per mutation).
            frames::request_rendering();
            bits
        }
    }
}

/// The collector's walk: the host dispatcher. The first operand is the collector's
/// `&mut Vec<GcRef>`.
extern "C" fn roots(into: u64, _: u64, _: u64, _: u64, _: *const u64) -> u64 {
    // SAFETY: the collector passes its own live, exclusively borrowed root list.
    let into = unsafe { &mut *(into as *mut Vec<GcRef>) };
    DOM.with(|dom| {
        // `try_borrow`: failing to root beats panicking in the collector.
        if let Ok(dom) = dom.try_borrow() {
            into.extend(
                Value::from_bits(dom.dispatcher)
                    .as_address()
                    .map(GcRef::from_address),
            );
        }
    });
    0
}

/// [`RENDER`]: one render of the document, with the frame's timestamp (the first operand, a number).
extern "C" fn render(timestamp: u64, _: u64, _: u64, _: u64, _: *const u64) -> u64 {
    let timestamp = Value::from_bits(timestamp).as_number().unwrap_or(0.0);
    DOM.with(|dom| {
        let mut dom = dom.borrow_mut();
        let dom = &mut *dom;
        let renderer = dom
            .renderer
            .get_or_insert_with(|| Box::new(Headless::default()));
        let document = dom.document.get_or_insert_with(DomDocument::new);
        renderer.render(document, timestamp);
        document.mutations = 0;
        document.renders += 1;
    });
    0
}

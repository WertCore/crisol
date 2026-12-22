//! The UI engine behind a compiled program's DOM (M16, D-468): a [`DomRenderer`] that restyles,
//! lays out and paints the document once per frame, and the hit test a window turns a click into a
//! DOM event with.
//!
//! This is the windowed host's half that needs no window. A window adds a surface to draw the
//! display list on and an event loop that drives [`crisol_abi::event_loop_turn`] from
//! `about_to_wait` and [`crisol_abi::run_animation_frame`] from `RedrawRequested` (D-465); what it
//! draws, and which node a click lands on, are decided here.

use std::cell::RefCell;
use std::rc::Rc;

use crisol_abi::{DomDocument, DomRenderer, with_dom_document};
use crisol_ui::display_list::{Point, Size};
use crisol_ui::layout::{LayoutCache, LayoutContext};
use crisol_ui::paint::{PaintOptions, paint_with_stats};
use crisol_ui::style::{StyleEngine, StyleMap};
use crisol_ui::text::FontSystem;
use crisol_ui::tree::NodeId;

/// What one frame's render did: the passes §M16 asks to run once per frame, and their sizes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameReport {
    /// DOM mutations the frame rendered.
    pub mutations: u64,
    /// Elements the incremental restyle computed.
    pub restyled: usize,
    /// Nodes layout computed (cache misses only).
    pub laid_out: usize,
    /// Boxes paint emitted into the frame's display list.
    pub painted: usize,
}

/// Restyle, layout and paint of the program's document, once per frame, incrementally: the style
/// map and the layout cache persist between frames, so a frame costs what its mutations dirtied.
pub struct UiRenderer {
    engine: StyleEngine,
    styles: StyleMap,
    fonts: FontSystem,
    cache: LayoutCache,
    viewport: Size,
    reports: Rc<RefCell<Vec<FrameReport>>>,
}

impl UiRenderer {
    /// A renderer for a `viewport`-sized window with the user-agent stylesheet. Each frame's
    /// [`FrameReport`] is appended to `reports`.
    #[must_use]
    pub fn new(viewport: Size, reports: Rc<RefCell<Vec<FrameReport>>>) -> Self {
        Self {
            engine: StyleEngine::new(),
            styles: StyleMap::default(),
            fonts: FontSystem::new(),
            cache: LayoutCache::new(),
            viewport,
            reports,
        }
    }
}

impl DomRenderer for UiRenderer {
    fn render(&mut self, document: &mut DomDocument, _timestamp: f64) {
        let mutations = document.pending_mutations();
        let tree = document.tree_mut();
        // Once per frame: the pass consumes the style flags it acted on.
        let (styles, style_stats) = self.engine.restyle_incremental(tree, &self.styles);
        self.styles = styles;
        let laid_out = {
            let mut context =
                LayoutContext::new(tree, &self.styles, &mut self.fonts, &mut self.cache);
            context.run(self.viewport);
            context.stats().nodes_laid_out
        };
        let (_list, paint_stats) = paint_with_stats(tree, &PaintOptions::new(self.viewport));
        tree.clear_all_dirty();
        self.reports.borrow_mut().push(FrameReport {
            mutations,
            restyled: style_stats.elements,
            laid_out,
            painted: paint_stats.boxes_emitted,
        });
    }
}

/// The node under `point` (window coordinates) in the program's laid-out document: what a window
/// dispatches a click at, with [`crisol_abi::dispatch_dom_event`].
#[must_use]
pub fn hit_test(point: Point) -> Option<NodeId> {
    with_dom_document(|document| crisol_ui::events::hit_test(document.tree(), point))
        .map(|hit| hit.node)
}

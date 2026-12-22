//! fetch, fs, storage, clipboard, timers — and the UI host a compiled program's DOM renders through.
//!
//! Mostly scheduled for **M19**. See `ROADMAP.md` and `STATE.md` for the current position. What is
//! here now is M16's: [`ui`], the restyle, layout and paint a frame runs the program's document
//! through, and the hit test that turns a click into a DOM event (D-468).

#![doc(html_root_url = "https://docs.rs/crisol-host/0.0.0")]

pub mod ui;

//! Allocation in generated code (D-480).
//!
//! V8 allocates a young object with a bump of a pointer in the code that makes it, and calls the
//! runtime only when the space runs out. Crisol's cells never move and are found by slot, so the
//! counterpart here is a **run of free cells handed to generated code**: the heap that owns the run
//! links up to [`INLINE_RUN`] free cells through their bodies, and generated code takes the first
//! one with a few loads and stores — no call, no thread-local, no root pushed and popped. When the
//! run is empty it calls the runtime, which allocates the general way (collecting first if a
//! collection is due, exactly as before) and then hands over a fresh run.
//!
//! A free cell of the run holds, in its body:
//!
//! ```text
//! body[0]   the address of the next free cell of the run, or zero
//! body[1]   the object value a cell allocated here is named by (tag, generation, slot)
//! ```
//!
//! and its header is its generation alone, as every free cell's is. So generated code allocates by
//! reading [`INLINE_FREE`], loading the two words, storing the next address back, and writing the
//! header (`generation | template`), the prototype word and the five body words.
//!
//! **One owner.** The run is a process-wide word, not a thread-local, so only one heap may use it:
//! the first runtime's (`crisol_sole_runtime`, D-476), whose thread alone ever reads or writes it.
//! Generated code tests that gate before it touches the run, and a second runtime clears the gate
//! for good before its thread runs anything. A collection gives the run back to the free list
//! before it marks, so the collector never sees a cell that is neither live nor free; under GC
//! stress no run is handed out at all, so every allocation still collects.

use std::sync::atomic::AtomicU64;

use crate::cell::BODY_OFFSET;

/// The address of the first cell of the run generated code allocates from, or zero when it is
/// empty (D-480). Written only by the thread of the heap that owns it.
#[unsafe(export_name = "crisol_alloc_free")]
pub static INLINE_FREE: AtomicU64 = AtomicU64::new(0);

/// Where, in a free cell of the run, the next cell's address is: body word 0.
pub const FREE_NEXT_OFFSET: usize = BODY_OFFSET;
/// Where, in a free cell of the run, the value naming it once allocated is: body word 1.
pub const FREE_VALUE_OFFSET: usize = BODY_OFFSET + 8;
/// The header bits a free cell keeps — its generation — which an allocation keeps too.
pub const GENERATION_BITS: u64 = 0xFFFF << 48;
/// How many cells one run holds. Small enough that the trigger is checked often (a run is 16 KiB of
/// cells), large enough that the call to refill it is rare.
pub const INLINE_RUN: usize = 256;

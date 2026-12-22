//! The stack limit: deep recursion is a catchable `RangeError`, not a crash (D-435).
//!
//! Each thread that runs JavaScript knows the lowest address its stack may reach, from the
//! operating system — `pthread_get_stackaddr_np`/`pthread_get_stacksize_np` on macOS,
//! `pthread_getattr_np` on Linux, `GetCurrentThreadStackLimits` on Windows — and keeps a *limit*
//! a margin above it. Every compiled function's prologue compares the stack pointer with the limit
//! (one load, one compare, a branch to a cold call of [`crisol_stack_overflow`]), and the runtime's
//! own recursion that a program controls the depth of asks [`exhausted`] the same question. The
//! margin is what the native code between two checks — a runtime call, the throw itself, a
//! collection — has to run in.
//!
//! **Where compiled code reads it.** Ahead-of-time code runs only on the main thread and reads the
//! exported [`STACK_LIMIT`] symbol; code compiled at run time is compiled on the thread that runs
//! it (the JIT is per thread), so its `crisol_stack_limit` symbol is resolved to that thread's own
//! cell ([`thread_limit_address`]). A thread nobody set up reads zero, and zero never trips.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The main thread's limit, which every ahead-of-time compiled function's prologue reads.
///
/// Zero until the program registers its stack maps (`crisol_register_stack_maps`), and zero never trips: an embedder that calls compiled
/// code without setting it up loses the guard, not correctness.
#[unsafe(export_name = "crisol_stack_limit")]
pub static STACK_LIMIT: AtomicUsize = AtomicUsize::new(0);

/// How far above [`STACK_LIMIT`] the main thread's stack reaches: generated code takes the cold
/// path when `sp - limit` is not below this (D-472). A stack pointer below the limit wraps to a huge
/// difference; one above the main stack — another thread's, wherever the system put it — is past
/// the span. Either way `crisol_stack_overflow` decides with the thread's own limit. All ones until
/// the main thread knows its stack, which checks nothing, as a zero limit did.
#[unsafe(export_name = "crisol_stack_span")]
pub static STACK_SPAN: AtomicUsize = AtomicUsize::new(usize::MAX);

thread_local! {
    /// This thread's limit — what [`exhausted`] compares against, and what code this thread
    /// compiles at run time reads.
    static THREAD_LIMIT: Cell<usize> = const { Cell::new(0) };
    /// The highest address of this thread's stack, zero when unknown — where the collector's frame
    /// walk ends at the latest.
    static THREAD_TOP: Cell<usize> = const { Cell::new(0) };
    /// This thread's top less its limit: what code this thread compiles at run time reads as its
    /// span (D-472).
    static THREAD_SPAN: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// The least room left below the limit, and the most: a hundred-and-twenty-eighth of the stack,
/// between the two.
///
/// The margin is what the native code below the deepest compiled frame runs in — a runtime call,
/// the `RangeError`'s construction, a collection (whose walk and marking use the heap, not the
/// stack) — and every native recursion the program controls checks the same limit. **It is stack
/// the program loses**: an eighth (a megabyte of a main thread's eight) cut the depth a recursion
/// reached by an eighth, and `tco-*` tests that ran 100,000 frames deep before the guard existed
/// threw instead. 64 KiB of 8 MiB keeps all but 0.8 % of it.
const MIN_MARGIN: usize = 32 << 10;
const MAX_MARGIN: usize = 256 << 10;

/// Sets this thread's limit from its stack, unless it already has one. Called when a thread's
/// runtime is made — the main thread's, an agent's, a test's.
pub(crate) fn enter_thread() {
    if THREAD_LIMIT.with(Cell::get) != 0 {
        return;
    }
    if let Some((limit, top)) = compute_limit() {
        THREAD_LIMIT.with(|cell| cell.set(limit));
        THREAD_TOP.with(|cell| cell.set(top));
        THREAD_SPAN.with(|cell| cell.set(top - limit));
    }
}

/// Sets the limit ahead-of-time code reads to this thread's — the program's main thread, before it
/// runs anything.
pub(crate) fn enter_main_thread() {
    enter_thread();
    STACK_LIMIT.store(THREAD_LIMIT.with(Cell::get), Ordering::Relaxed);
    STACK_SPAN.store(THREAD_SPAN.with(Cell::get), Ordering::Relaxed);
}

/// The address of this thread's limit, for code compiled at run time on it to read.
#[cfg_attr(
    not(feature = "jit"),
    expect(dead_code, reason = "only the JIT reads it")
)]
pub(crate) fn thread_limit_address() -> *const u8 {
    THREAD_LIMIT.with(|cell| cell.as_ptr().cast_const().cast::<u8>())
}

/// Where this thread's span is, for code it compiles at run time (D-472).
#[cfg_attr(
    not(feature = "jit"),
    expect(dead_code, reason = "only the JIT reads it")
)]
pub(crate) fn thread_span_address() -> *const u8 {
    THREAD_SPAN.with(|cell| cell.as_ptr().cast_const().cast::<u8>())
}

/// Whether the stack has run past this thread's limit — the question a native recursion the
/// program controls the depth of asks before it goes one level deeper.
#[inline]
pub(crate) fn exhausted() -> bool {
    let probe = 0u8;
    let here = std::hint::black_box(std::ptr::from_ref(&probe)) as usize;
    here < THREAD_LIMIT.with(Cell::get)
}

/// `crisol_stack_overflow()` — the stack guard's cold path: raises `RangeError` and returns the
/// exception signal, which the prologue that called it returns in turn — **when this thread's own
/// limit says so** (D-472). Otherwise it answers `undefined` and the function runs.
///
/// Code compiled ahead of time compares against the main thread's limit and span, because it is
/// shared by every thread; a function running on another thread (an agent, a worker) is outside
/// that range wherever the system placed its stack, and lands here on every call. On Linux thread
/// stacks sit below the main one, so before this every such call was a false `RangeError` — two
/// agent tests hung waiting for a report their agents never sent.
#[unsafe(no_mangle)]
#[must_use]
pub extern "C" fn crisol_stack_overflow() -> u64 {
    if exhausted() {
        overflow()
    } else {
        super::Value::UNDEFINED.to_bits()
    }
}

/// Raises the `RangeError` deep recursion is, returning the exception signal.
pub(crate) fn overflow() -> u64 {
    super::raise("Maximum call stack size exceeded", "RangeError")
}

/// The limit for the current thread: its stack's lowest address plus a margin, or `None` when the
/// platform cannot say (and then nothing is checked).
fn compute_limit() -> Option<(usize, usize)> {
    let (low, high) = stack_bounds()?;
    let probe = 0u8;
    let here = std::hint::black_box(std::ptr::from_ref(&probe)) as usize;
    // An answer that does not contain the stack this is running on is not believed.
    if !(low < here && here <= high) {
        return None;
    }
    let margin = ((high - low) / 128).clamp(MIN_MARGIN, MAX_MARGIN);
    let limit = low.checked_add(margin)?;
    (limit < here).then_some((limit, high))
}

/// The highest address of this thread's stack, when it is known.
///
/// A frame pointer above it is not a frame of this stack, so the collector's walk stops there —
/// which is what lets the walk follow a recursion as deep as the stack allows (D-435).
pub(crate) fn stack_top() -> Option<usize> {
    Some(THREAD_TOP.with(Cell::get)).filter(|top| *top != 0)
}

/// The current thread's stack, as `(lowest address, highest address)`.
#[cfg(target_os = "macos")]
fn stack_bounds() -> Option<(usize, usize)> {
    use std::ffi::c_void;
    unsafe extern "C" {
        fn pthread_self() -> *mut c_void;
        fn pthread_get_stackaddr_np(thread: *mut c_void) -> *mut c_void;
        fn pthread_get_stacksize_np(thread: *mut c_void) -> usize;
    }
    // SAFETY: plain queries about the calling thread.
    let (top, size) = unsafe {
        let thread = pthread_self();
        (
            pthread_get_stackaddr_np(thread) as usize,
            pthread_get_stacksize_np(thread),
        )
    };
    Some((top.checked_sub(size)?, top))
}

/// The current thread's stack, as `(lowest address, highest address)`.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn stack_bounds() -> Option<(usize, usize)> {
    use std::ffi::c_void;
    /// `pthread_attr_t`: 56 bytes on x86-64, 64 on aarch64 — this is the larger, aligned.
    #[repr(C, align(16))]
    struct Attributes([u8; 64]);
    unsafe extern "C" {
        fn pthread_self() -> usize;
        fn pthread_getattr_np(thread: usize, attributes: *mut Attributes) -> i32;
        fn pthread_attr_getstack(
            attributes: *const Attributes,
            address: *mut *mut c_void,
            size: *mut usize,
        ) -> i32;
        fn pthread_attr_destroy(attributes: *mut Attributes) -> i32;
    }
    let mut attributes = Attributes([0; 64]);
    let mut address: *mut c_void = std::ptr::null_mut();
    let mut size = 0usize;
    // SAFETY: `attributes` is large enough for the platform's `pthread_attr_t`, is initialised by
    // `pthread_getattr_np` before it is read, and destroyed after.
    unsafe {
        if pthread_getattr_np(pthread_self(), &raw mut attributes) != 0 {
            return None;
        }
        let read = pthread_attr_getstack(&raw const attributes, &raw mut address, &raw mut size);
        pthread_attr_destroy(&raw mut attributes);
        if read != 0 {
            return None;
        }
    }
    let low = address as usize;
    Some((low, low.checked_add(size)?))
}

/// The current thread's stack, as `(lowest address, highest address)`.
#[cfg(windows)]
fn stack_bounds() -> Option<(usize, usize)> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: writes two `ULONG_PTR`s describing the calling thread's stack.
    unsafe { GetCurrentThreadStackLimits(&raw mut low, &raw mut high) };
    // The lowest pages are the guard region the stack grows into; the margin stays clear of it.
    (high > low).then_some((low, high))
}

/// The current thread's stack, as `(lowest address, highest address)` — unknown here, so nothing
/// is checked.
#[cfg(not(any(
    target_os = "macos",
    all(target_os = "linux", target_env = "gnu"),
    windows
)))]
fn stack_bounds() -> Option<(usize, usize)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_has_a_limit_below_where_it_runs() {
        enter_thread();
        let limit = THREAD_LIMIT.with(Cell::get);
        assert!(stack_top().is_none_or(|top| top > limit));
        if stack_bounds().is_some() {
            assert_ne!(limit, 0);
        }
        assert!(!exhausted());
    }

    #[test]
    fn deep_native_recursion_reaches_the_limit() {
        fn descend(depth: u64) -> u64 {
            if exhausted() {
                return depth;
            }
            let pad = std::hint::black_box([depth; 32]);
            descend(depth + 1) + pad[0] - depth
        }
        if stack_bounds().is_none() {
            return;
        }
        let depth = std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(|| {
                enter_thread();
                descend(0)
            })
            .expect("a thread")
            .join()
            .expect("no overflow");
        assert!(depth > 100);
    }
}

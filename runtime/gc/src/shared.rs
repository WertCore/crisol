//! A byte store more than one agent can see — a `SharedArrayBuffer`'s data block once it has been
//! handed to another thread (D-422).
//!
//! Every other byte store lives inside its object, in the heap of the one thread that made it. A
//! shared one cannot: two agents run on two threads with a heap each, and both must read and write
//! the same bytes. So the bytes live here, reference-counted, outside either heap, and each heap
//! keeps an [`std::sync::Arc`] to it beside the object that names it (see `Heap::share_bytes`).
//!
//! **Every access is atomic.** Two threads touching the same byte at once is a data race, which
//! Rust (like C++) leaves undefined — and JavaScript defines, as "you read some byte that was
//! written". Relaxed byte-wise atomics give exactly JavaScript's guarantee for the plain reads and
//! writes, and the element-wide operations ([`SharedBytes::load`], [`SharedBytes::store`],
//! [`SharedBytes::update`]) are sequentially consistent, which is what `Atomics` promises.

use std::alloc::Layout;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// The alignment of a shared block: enough for the widest element, so an element-aligned offset
/// is an atomically addressable one.
const ALIGN: usize = 16;

/// A fixed-capacity block of bytes shared between threads, of which the first [`len`] are in
/// use — a growable `SharedArrayBuffer` grows by raising that, never by moving the block, so a
/// view another thread holds stays valid.
///
/// [`len`]: SharedBytes::len
#[derive(Debug)]
pub struct SharedBytes {
    pointer: NonNull<u8>,
    capacity: usize,
    len: AtomicUsize,
}

// SAFETY: the block is only ever touched through atomics, so any number of threads may hold and
// use it at once; the pointer is owned and freed exactly once, by `Drop`.
unsafe impl Send for SharedBytes {}
// SAFETY: as above.
unsafe impl Sync for SharedBytes {}

impl SharedBytes {
    /// A zeroed block of `len` bytes in use, able to grow to `capacity` (at least `len`).
    ///
    /// # Panics
    ///
    /// When the allocator cannot provide the block.
    #[must_use]
    pub fn new(len: usize, capacity: usize) -> Self {
        let capacity = capacity.max(len);
        let layout = Self::layout(capacity);
        // SAFETY: the layout has a non-zero size (`layout` rounds zero up to one byte).
        let raw = unsafe { std::alloc::alloc_zeroed(layout) };
        let Some(pointer) = NonNull::new(raw) else {
            std::alloc::handle_alloc_error(layout)
        };
        Self {
            pointer,
            capacity,
            len: AtomicUsize::new(len),
        }
    }

    fn layout(capacity: usize) -> Layout {
        Layout::from_size_align(capacity.max(1), ALIGN).expect("a shared block fits a layout")
    }

    /// The bytes in use now.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len.load(Ordering::SeqCst)
    }

    /// Whether no byte is in use.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The most bytes the block can grow to.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Grows the bytes in use to `len`; `false` when that is past the capacity. Never shrinks:
    /// another thread may be reading the end.
    pub fn grow(&self, len: usize) -> bool {
        if len > self.capacity {
            return false;
        }
        self.len.fetch_max(len, Ordering::SeqCst);
        true
    }

    fn byte(&self, at: usize) -> &AtomicU8 {
        debug_assert!(at < self.capacity);
        // SAFETY: `at` is inside the allocation, and an `AtomicU8` has a `u8`'s layout.
        unsafe { &*self.pointer.as_ptr().add(at).cast::<AtomicU8>() }
    }

    /// The in-use range `offset..offset + count`, when it is one.
    fn range(&self, offset: usize, count: usize) -> Option<std::ops::Range<usize>> {
        let end = offset.checked_add(count)?;
        (end <= self.len()).then_some(offset..end)
    }

    /// Copies out `count` bytes at `offset`, or `None` past the bytes in use.
    #[must_use]
    pub fn read(&self, offset: usize, count: usize) -> Option<Vec<u8>> {
        let range = self.range(offset, count)?;
        Some(
            range
                .map(|at| self.byte(at).load(Ordering::Relaxed))
                .collect(),
        )
    }

    /// Writes `data` at `offset`; `false` when it does not fit the bytes in use.
    pub fn write(&self, offset: usize, data: &[u8]) -> bool {
        let Some(range) = self.range(offset, data.len()) else {
            return false;
        };
        for (at, byte) in range.zip(data) {
            self.byte(at).store(*byte, Ordering::Relaxed);
        }
        true
    }

    /// Whether a `width`-byte element at `offset` is in use and can be addressed atomically.
    fn element(&self, offset: usize, width: usize) -> bool {
        matches!(width, 1 | 2 | 4 | 8)
            && offset.is_multiple_of(width)
            && self.range(offset, width).is_some()
    }

    /// The `width`-byte little-endian element at `offset`, read atomically and zero-extended.
    #[must_use]
    pub fn load(&self, offset: usize, width: usize) -> Option<u64> {
        self.update(offset, width, |old| old)
    }

    /// Stores the low `width` bytes of `bits` at `offset`, atomically.
    pub fn store(&self, offset: usize, width: usize, bits: u64) -> bool {
        self.update(offset, width, |_| bits).is_some()
    }

    /// Replaces the `width`-byte element at `offset` with `change(old)` in one atomic step,
    /// answering `old` — every `Atomics` read-modify-write. `None` when the element is not in use.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "each element is truncated to its own width, as storing into it does"
    )]
    pub fn update(&self, offset: usize, width: usize, change: impl Fn(u64) -> u64) -> Option<u64> {
        if !self.element(offset, width) {
            return None;
        }
        let at = self.pointer.as_ptr().wrapping_add(offset);
        // For each width below: `element` checked the offset is in the allocation and a multiple
        // of the width, and the block is `ALIGN`-aligned, so `at` is a valid, aligned atomic of
        // that width, and the block outlives `self`'s borrow.
        let old = match width {
            1 => {
                // SAFETY: as above, for one byte.
                let cell = unsafe { &*at.cast::<AtomicU8>() };
                u64::from(
                    cell.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |old| {
                        Some(change(u64::from(old)) as u8)
                    })
                    .unwrap_or_default(),
                )
            }
            2 => {
                // SAFETY: as above, for two bytes.
                let cell = unsafe { &*at.cast::<AtomicU16>() };
                u64::from(
                    cell.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |old| {
                        Some((change(u64::from(u16::from_le(old))) as u16).to_le())
                    })
                    .map(u16::from_le)
                    .unwrap_or_default(),
                )
            }
            4 => {
                // SAFETY: as above, for four bytes.
                let cell = unsafe { &*at.cast::<AtomicU32>() };
                u64::from(
                    cell.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |old| {
                        Some((change(u64::from(u32::from_le(old))) as u32).to_le())
                    })
                    .map(u32::from_le)
                    .unwrap_or_default(),
                )
            }
            _ => {
                // SAFETY: as above, for eight bytes.
                let cell = unsafe { &*at.cast::<AtomicU64>() };
                cell.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |old| {
                    Some(change(u64::from_le(old)).to_le())
                })
                .map(u64::from_le)
                .unwrap_or_default()
            }
        };
        Some(old)
    }
}

impl Drop for SharedBytes {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` with this very layout, and freed only here.
        unsafe { std::alloc::dealloc(self.pointer.as_ptr(), Self::layout(self.capacity)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_writes_and_grows_within_its_capacity() {
        let block = SharedBytes::new(4, 8);
        assert!(block.write(0, &[1, 2, 3, 4]));
        assert!(!block.write(2, &[0, 0, 0]));
        assert_eq!(block.read(1, 2), Some(vec![2, 3]));
        assert!(block.grow(8));
        assert!(!block.grow(9));
        assert_eq!(block.read(4, 4), Some(vec![0; 4]));
    }

    #[test]
    fn updates_an_element_atomically_and_little_endian() {
        let block = SharedBytes::new(16, 16);
        assert!(block.store(4, 4, 0x0102_0304));
        assert_eq!(block.read(4, 4), Some(vec![4, 3, 2, 1]));
        assert_eq!(block.update(4, 4, |old| old + 1), Some(0x0102_0304));
        assert_eq!(block.load(4, 4), Some(0x0102_0305));
        assert_eq!(block.update(8, 8, |_| u64::MAX), Some(0));
        assert_eq!(block.load(8, 2), Some(0xFFFF));
        assert_eq!(block.load(3, 2), None);
        let shared = std::sync::Arc::new(block);
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let shared = std::sync::Arc::clone(&shared);
                std::thread::spawn(move || {
                    for _ in 0..1000 {
                        shared.update(0, 4, |old| old + 1);
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("a counting thread");
        }
        assert_eq!(shared.load(0, 4), Some(4000));
    }
}

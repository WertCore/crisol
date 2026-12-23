//! The process's memory ceiling (D-439).
//!
//! A compiled program had none: the collector ran only under `CRISOL_GC_STRESS` or `$262.gc()`, so a
//! program that allocated in a loop grew until the machine ran out — three test programs reached
//! 10–21 GB resident within a second of CPU time and took the host down with them. Two things fix
//! that, both here:
//!
//! * [`Counting`] is the program's global allocator: the system allocator, with every byte it hands
//!   out counted in one relaxed atomic (an add on allocation, a subtract on free — the whole cost).
//!   Past the [limit] an allocation is a fatal out-of-memory: a message on standard error and
//!   exit code [`OUT_OF_MEMORY_EXIT`], as V8's fatal OOM is — never a machine brought to its knees.
//! * The heap collects on its own once the bytes in use pass a trigger ([`collection_due`]), which
//!   doubles from the live size after each collection — so a garbage-producing loop runs in bounded
//!   memory, and the hard limit is reached only by memory that is really live.
//!
//! The limit is the smaller of 4 GiB and half the machine's memory, or `CRISOL_MAX_MEMORY` (MiB)
//! when set; it applies once the program starts ([`configure`]), to every thread — agents count
//! toward the one total. Before that (the compiler, a test harness) nothing is limited.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The exit code of a program that ran out of its memory limit.
pub const OUT_OF_MEMORY_EXIT: i32 = 75;

/// The bytes the allocator has handed out and not taken back.
static IN_USE: AtomicUsize = AtomicUsize::new(0);
/// The ceiling on [`IN_USE`]; unlimited until [`configure`] runs.
static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);
/// The bytes in use past which the next heap allocation collects first.
static TRIGGER: AtomicUsize = AtomicUsize::new(MIN_TRIGGER);

/// The least the heap grows to before it collects: below this a collection costs more than it saves.
///
/// **8 MiB, not the 64 it was** (D-467). Small-heap programs never reached 64 MiB of garbage
/// before their first collection, so their peak RSS was the floor — `arrays` and `numeric` peaked
/// at 63 and 69 MiB with about 1 MiB live. At 8 MiB they peak at 12 and 11 MiB, and no bench
/// program's CPU time moved beyond its noise.
///
/// **4 MiB since D-478**: `arrays`, `numeric` and `strings` peak at 8, 7 and 14 MiB instead of 12,
/// 11 and 16, and again no program's CPU time moved beyond its noise. At 2 MiB `objects` and
/// `arrays` spent 6–10% more CPU collecting, so the floor stops here.
const MIN_TRIGGER: usize = 4 << 20;
/// The default ceiling, when the machine has more than twice it.
const DEFAULT_LIMIT: usize = 4 << 30;

/// The system allocator, counted. Installed as the `#[global_allocator]` of the runtime archive.
pub struct Counting;

// SAFETY: every method forwards to `System` with the caller's arguments unchanged; the count is
// bookkeeping beside it.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        charge(layout.size());
        // SAFETY: forwarded unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        charge(layout.size());
        // SAFETY: forwarded unchanged.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        IN_USE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: forwarded unchanged.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() {
            charge(new_size - layout.size());
        } else {
            IN_USE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        // SAFETY: forwarded unchanged.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

/// Counts `size` more bytes, and stops the program if that passes the limit.
#[inline]
fn charge(size: usize) {
    let now = IN_USE
        .fetch_add(size, Ordering::Relaxed)
        .saturating_add(size);
    if now > LIMIT.load(Ordering::Relaxed) {
        out_of_memory();
    }
}

/// The bytes in use now.
#[must_use]
pub fn in_use() -> usize {
    IN_USE.load(Ordering::Relaxed)
}

/// The limit, in bytes; `usize::MAX` when none is set.
#[must_use]
pub fn limit() -> usize {
    LIMIT.load(Ordering::Relaxed)
}

/// Sets the limit from `CRISOL_MAX_MEMORY` (MiB) or the default. Called once, when the program
/// starts.
pub fn configure() {
    let limit = std::env::var("CRISOL_MAX_MEMORY")
        .ok()
        .and_then(|text| text.trim().parse::<usize>().ok())
        .filter(|mib| *mib > 0)
        .map_or_else(
            || physical_memory().map_or(DEFAULT_LIMIT, |bytes| (bytes / 2).min(DEFAULT_LIMIT)),
            |mib| mib.saturating_mul(1 << 20),
        );
    LIMIT.store(limit, Ordering::Relaxed);
    TRIGGER.store(MIN_TRIGGER.min(limit / 2), Ordering::Relaxed);
}

/// Whether the heap should collect before its next allocation: the bytes in use passed the trigger.
#[must_use]
pub fn collection_due() -> bool {
    in_use() > TRIGGER.load(Ordering::Relaxed) && limit() != usize::MAX
}

/// After a collection: the next one is due when the bytes in use have doubled from what survived
/// (at least `MIN_TRIGGER`), and never later than seven eighths of the limit — but always at least
/// half the remaining headroom later than now (D-467).
///
/// **A collection that leaves less than an eighth of the limit free is ineffective, and the third
/// in a row is the out-of-memory exit.** Before, the trigger was simply capped at seven eighths of
/// the limit, so a program whose live data sat between that and the limit collected on *every*
/// allocation and freed nothing — `alloc` under a 24 MiB limit spent twenty minutes of CPU that way
/// instead of failing. The floor of half the headroom bounds the work: between two collections at
/// least that much is allocated, so collecting can never become the program's whole run.
pub fn collected() {
    let limit = limit();
    if limit == usize::MAX {
        return;
    }
    let live = in_use();
    let headroom = limit.saturating_sub(live);
    if headroom < limit / 8 {
        if INEFFECTIVE.fetch_add(1, Ordering::Relaxed) + 1 >= INEFFECTIVE_LIMIT {
            out_of_memory();
        }
    } else {
        INEFFECTIVE.store(0, Ordering::Relaxed);
    }
    let ceiling = limit - limit / 8;
    // Doubled from what survived, at least the floor, at most the ceiling — unless what survived
    // is already past the ceiling, when the next collection waits for half the headroom instead.
    let next = live
        .saturating_mul(2)
        .max(MIN_TRIGGER)
        .min(ceiling.max(live.saturating_add(headroom / 2)));
    TRIGGER.store(next, Ordering::Relaxed);
}

/// Collections in a row that left less than an eighth of the limit free (D-467).
static INEFFECTIVE: AtomicUsize = AtomicUsize::new(0);
/// How many such collections in a row end the program.
const INEFFECTIVE_LIMIT: usize = 3;

/// Stops the program: the limit is spent. Writes without allocating — the allocator is what failed.
#[cold]
#[inline(never)]
pub fn out_of_memory() -> ! {
    let mut message = *b"crisol: out of memory (heap limit 00000000 MiB)\n";
    let mut mib = limit() >> 20;
    let digits = &mut message[34..42];
    for digit in digits.iter_mut().rev() {
        *digit = b'0' + u8::try_from(mib % 10).unwrap_or(0);
        mib /= 10;
    }
    // Leading zeros become nothing: shift the number left over them.
    let first = digits.iter().position(|digit| *digit != b'0').unwrap_or(7);
    let length = message.len() - first;
    message.copy_within(34 + first.., 34);
    // SAFETY: writes `length` bytes of a live buffer to standard error, then ends the process.
    unsafe {
        write(2, message.as_ptr(), length);
        _exit(OUT_OF_MEMORY_EXIT)
    }
}

unsafe extern "C" {
    #[cfg_attr(windows, link_name = "_write")]
    fn write(fd: i32, buf: *const u8, count: usize) -> isize;
    fn _exit(code: i32) -> !;
}

/// The machine's physical memory, when the platform says.
fn physical_memory() -> Option<usize> {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn sysctlbyname(
                name: *const u8,
                old: *mut std::ffi::c_void,
                old_length: *mut usize,
                new: *const std::ffi::c_void,
                new_length: usize,
            ) -> i32;
        }
        let mut bytes: u64 = 0;
        let mut length = size_of::<u64>();
        // SAFETY: a NUL-terminated name and an out-buffer of the size passed.
        let status = unsafe {
            sysctlbyname(
                c"hw.memsize".as_ptr().cast(),
                std::ptr::from_mut(&mut bytes).cast(),
                &raw mut length,
                std::ptr::null(),
                0,
            )
        };
        (status == 0).then(|| usize::try_from(bytes).unwrap_or(usize::MAX))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        unsafe extern "C" {
            fn sysconf(name: i32) -> i64;
        }
        // `_SC_PHYS_PAGES` and `_SC_PAGESIZE` on Linux.
        // SAFETY: `sysconf` reads a system constant.
        let (pages, size) = unsafe { (sysconf(85), sysconf(30)) };
        (pages > 0 && size > 0).then(|| {
            usize::try_from(pages)
                .unwrap_or(0)
                .saturating_mul(usize::try_from(size).unwrap_or(0))
        })
    }
    #[cfg(not(unix))]
    {
        None
    }
}

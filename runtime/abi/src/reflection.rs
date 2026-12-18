//! `f.caller` and `f.arguments` of an active call (D-450) — the legacy function reflection
//! (`es-legacy-function-reflection`), linked on use.
//!
//! **Only a program that reads `caller` or `arguments` off something pays for it.** Its build compiles
//! every sloppy ordinary function (the only kind whose `caller`/`arguments` do not throw) with two
//! extra calls: [`crisol_call_enter`] on entry, with the closure, the arguments and the frame pointer,
//! and [`crisol_call_leave`] at every `return` — a thrown exception is a returned signal, so that is
//! every way out. The records form a stack in this thread. Every other program compiles no call, and
//! its entry point never calls [`crisol_enable_call_reflection`], so none of this is linked.
//!
//! **Who called whom is read off the frame chain, not guessed.** A record's frame pointer `fp` holds
//! the caller's frame pointer at `[fp]`. The record below a function's is its caller only when that
//! record's frame *is* `[fp]`: a strict function, a generator, an arrow, global code, eval code or a
//! built-in (`Reflect.apply`, `Array.prototype.map`) in between records nothing, so the frames do not
//! match and the answer is `null` — what the proposal asks for every caller that is not a sloppy
//! ordinary function. Only sloppy functions record, so a program pays the two calls only on those.
//!
//! **A missed `leave` cannot corrupt the stack.** Stacks grow down, so a record whose frame is at or
//! below a new activation's belongs to a call that has returned: `enter` and `leave` drop every such
//! record first.

use super::*;

/// One recorded activation of a sloppy function.
#[derive(Clone, Copy)]
struct Activation {
    /// The function's closure.
    callee: u64,
    /// How many arguments it was called with, and where they are (the caller's frame, or a runtime
    /// buffer that lives as long as the call).
    argc: u64,
    argv: *const u64,
    /// Its frame pointer.
    frame: usize,
}

/// The activations of one thread, outermost first: a buffer grown by hand rather than a `Vec`, so
/// a program that never tracks calls carries no instantiation of the vector's growth for this type
/// (identical-code folding keeps the name of every folded copy in the binary) and the thread-local
/// needs no destructor. A thread's buffer lives as long as the thread.
#[derive(Clone, Copy)]
struct Activations {
    records: *mut Activation,
    length: usize,
    capacity: usize,
}

impl Activations {
    /// The live records.
    fn records(&self) -> &[Activation] {
        if self.records.is_null() {
            return &[];
        }
        // SAFETY: `records` holds `length` initialised records (`push`).
        unsafe { std::slice::from_raw_parts(self.records, self.length) }
    }

    /// Appends `record`, doubling the buffer when full.
    fn push(&mut self, record: Activation) {
        if self.length == self.capacity {
            let capacity = (self.capacity * 2).max(64);
            let Ok(layout) = std::alloc::Layout::array::<Activation>(capacity) else {
                return;
            };
            // SAFETY: a non-zero layout; the old buffer, when there is one, was allocated with the
            // layout of its own capacity.
            let grown = unsafe {
                if self.records.is_null() {
                    std::alloc::alloc(layout)
                } else {
                    let old =
                        std::alloc::Layout::array::<Activation>(self.capacity).unwrap_or(layout);
                    std::alloc::realloc(self.records.cast(), old, layout.size())
                }
            };
            if grown.is_null() {
                return;
            }
            self.records = grown.cast();
            self.capacity = capacity;
        }
        // SAFETY: `length < capacity`, inside the buffer.
        unsafe { self.records.add(self.length).write(record) };
        self.length += 1;
    }

    /// Drops every record of a frame at or below `frame`: calls that have returned. Stacks grow
    /// down, so those are the top of the stack.
    fn unwind(&mut self, frame: usize) {
        while self.length > 0 && self.records()[self.length - 1].frame <= frame {
            self.length -= 1;
        }
    }
}

thread_local! {
    /// This thread's activations.
    static ACTIVATIONS: std::cell::Cell<Activations> = const {
        std::cell::Cell::new(Activations {
            records: std::ptr::null_mut(),
            length: 0,
            capacity: 0,
        })
    };
}

/// Runs `body` over this thread's activations, storing back what it changed.
fn with_activations<R>(body: impl FnOnce(&mut Activations) -> R) -> R {
    ACTIVATIONS.with(|cell| {
        let mut activations = cell.get();
        let answer = body(&mut activations);
        cell.set(activations);
        answer
    })
}

/// Turns the legacy reflection on (D-450): called by the entry point of a program built tracking
/// calls, before any of its code runs. The run-time compiler then tracks the functions it compiles
/// too. Idempotent.
///
/// It is an extension slot (D-433) whose two "natives" are never installed as functions: the
/// answer the property load asks for ([`ANSWER`]) and the roots the collector adds ([`ROOTS`]).
/// Riding on the existing table keeps every other program free of even a static of its own.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_call_reflection() {
    let _ = extensions::EXTENSIONS[extensions::CALL_REFLECTION].set(extensions::ExtensionHooks {
        natives: &[answer, roots],
        constructors: &[],
        install: |_| {},
        date_parse: None,
    });
}

/// The index of the property-load answer among the slot's natives.
pub(super) const ANSWER: usize = 0;
/// The index of the roots walk among the slot's natives.
pub(super) const ROOTS: usize = 1;

/// One of the slot's two entry points, when the program tracks calls.
pub(super) fn hook(index: usize) -> Option<Native> {
    extensions::EXTENSIONS[extensions::CALL_REFLECTION]
        .get()
        .and_then(|hooks| hooks.natives.get(index).copied())
}

/// Whether calls are tracked — the run-time compiler asks before compiling a unit.
pub(super) fn tracking() -> bool {
    hook(ANSWER).is_some()
}

/// [`legacy_get`] in the slot's calling convention: `(getter, receiver, key, key length)`, answering
/// the hole when it has nothing to say.
extern "C" fn answer(getter: u64, receiver: u64, key: u64, length: u64, _: *const u64) -> u64 {
    // SAFETY: the property load passes a live `&str`'s pointer and length.
    let bytes = unsafe { std::slice::from_raw_parts(key as *const u8, length as usize) };
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|key| legacy_get(getter, receiver, key))
        .unwrap_or(Value::EMPTY.to_bits())
}

/// [`activation_roots`] in the slot's calling convention: the first operand is the collector's
/// `&mut Vec<GcRef>`.
extern "C" fn roots(into: u64, _: u64, _: u64, _: u64, _: *const u64) -> u64 {
    // SAFETY: the collector passes its own live, exclusively borrowed root list.
    let into = unsafe { &mut *(into as *mut Vec<GcRef>) };
    activation_roots(into);
    0
}

/// Records an activation of a sloppy function: its closure, `argc`/`argv` as it received them, and
/// its frame pointer. Allocates nothing collected, so it is no safepoint.
///
/// # Safety
///
/// `argv` must stay readable for `argc` values until the matching [`crisol_call_leave`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crisol_call_enter(callee: u64, argc: u64, argv: *const u64, frame: usize) {
    with_activations(|activations| {
        activations.unwind(frame);
        activations.push(Activation {
            callee,
            argc,
            argv,
            frame,
        });
    });
}

/// Drops the activation of the frame at `frame`, on its way out.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_call_leave(frame: usize) {
    with_activations(|activations| activations.unwind(frame));
}

/// The closures and arguments of every live activation. `arguments` is built from `argv` when read,
/// and a parameter nothing uses after the prologue is in no stack map, so the values are rooted here.
fn activation_roots(roots: &mut Vec<GcRef>) {
    with_activations(|activations| {
        for activation in activations.records() {
            roots.extend(
                Value::from_bits(activation.callee)
                    .as_address()
                    .map(GcRef::from_address),
            );
            for index in 0..activation.argc as usize {
                // SAFETY: a live activation's `argv` holds `argc` values (`crisol_call_enter`).
                let value = unsafe { *activation.argv.add(index) };
                roots.extend(
                    Value::from_bits(value)
                        .as_address()
                        .map(GcRef::from_address),
                );
            }
        }
    });
}

/// `get Function.prototype.caller` / `arguments` for a sloppy function `receiver`, reached through
/// `%ThrowTypeError%` (which every other receiver still finds throwing): `null` unless the function is
/// active; else its caller — when that is a sloppy function called directly — or a fresh unmapped
/// arguments object over the arguments of its most recent activation.
fn legacy_get(getter: u64, receiver: u64, key: &str) -> Option<u64> {
    if !matches!(key, "caller" | "arguments")
        || THROW_TYPE_ERROR
            .with(std::cell::Cell::get)
            .map(|thrower| thrower.to_value().to_bits())
            != Some(getter)
        || !is_sloppy_function(receiver)
    {
        return None;
    }
    // A local of this frame lies below every live activation's frame.
    let here = std::ptr::addr_of!(key) as usize;
    let found = with_activations(|activations| {
        activations.unwind(here);
        let records = activations.records();
        let index = records
            .iter()
            .rposition(|activation| activation.callee == receiver)?;
        let below = index.checked_sub(1).map(|below| records[below]);
        Some((records[index], below))
    });
    let Some((activation, below)) = found else {
        return Some(Value::NULL.to_bits());
    };
    if key == "caller" {
        // SAFETY: `activation.frame` is a live frame's pointer; its first word is the caller's.
        let parent = unsafe { *(activation.frame as *const usize) };
        let caller = below
            .filter(|below| below.frame == parent && is_sloppy_function(below.callee))
            .map_or(Value::NULL.to_bits(), |below| below.callee);
        return Some(caller);
    }
    // SAFETY: a live activation's `argv` holds `argc` values; they and the callee are rooted by
    // `activation_roots` while the object is made.
    Some(unsafe { crisol_create_arguments(activation.argc, activation.argv, activation.callee, 0) })
}

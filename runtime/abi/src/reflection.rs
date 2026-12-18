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

thread_local! {
    /// The activations of this thread, outermost first.
    static ACTIVATIONS: RefCell<Vec<Activation>> =
        const { RefCell::new(Vec::new()) };
}

/// What [`crisol_enable_call_reflection`] installs: the `caller`/`arguments` answer the property load
/// asks for, and the roots the collector adds.
pub(super) struct Hooks {
    /// `getter`'s answer for `key` on `receiver`, when it is `%ThrowTypeError%` reached as a sloppy
    /// function's `caller` or `arguments`.
    pub(super) get: fn(u64, u64, &str) -> Option<u64>,
    /// Every closure and argument a live activation holds.
    pub(super) roots: fn(&mut Vec<GcRef>),
}

/// Empty until a program that reads `caller` or `arguments` starts.
pub(super) static HOOKS: std::sync::OnceLock<Hooks> = std::sync::OnceLock::new();

/// Turns the legacy reflection on (D-450): called by the entry point of a program built tracking
/// calls, before any of its code runs. The run-time compiler then tracks the functions it compiles
/// too. Idempotent.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_enable_call_reflection() {
    let _ = HOOKS.set(Hooks {
        get: legacy_get,
        roots: activation_roots,
    });
}

/// Whether calls are tracked — the run-time compiler asks before compiling a unit.
pub(super) fn tracking() -> bool {
    HOOKS.get().is_some()
}

/// Drops every record of a frame at or below `frame`: calls that have returned.
fn unwind(activations: &mut Vec<Activation>, frame: usize) {
    while activations
        .last()
        .is_some_and(|activation| activation.frame <= frame)
    {
        activations.pop();
    }
}

/// Records an activation of a sloppy function: its closure, `argc`/`argv` as it received them, and
/// its frame pointer. Allocates nothing collected, so it is no safepoint.
///
/// # Safety
///
/// `argv` must stay readable for `argc` values until the matching [`crisol_call_leave`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crisol_call_enter(callee: u64, argc: u64, argv: *const u64, frame: usize) {
    ACTIVATIONS.with(|activations| {
        if let Ok(mut activations) = activations.try_borrow_mut() {
            unwind(&mut activations, frame);
            activations.push(Activation {
                callee,
                argc,
                argv,
                frame,
            });
        }
    });
}

/// Drops the activation of the frame at `frame`, on its way out.
#[unsafe(no_mangle)]
pub extern "C" fn crisol_call_leave(frame: usize) {
    ACTIVATIONS.with(|activations| {
        if let Ok(mut activations) = activations.try_borrow_mut() {
            unwind(&mut activations, frame);
        }
    });
}

/// The closures and arguments of every live activation. `arguments` is built from `argv` when read,
/// and a parameter nothing uses after the prologue is in no stack map, so the values are rooted here.
fn activation_roots(roots: &mut Vec<GcRef>) {
    ACTIVATIONS.with(|activations| {
        let Ok(activations) = activations.try_borrow() else {
            return;
        };
        for activation in activations.iter() {
            roots.extend(
                Value::from_bits(activation.callee)
                    .as_address()
                    .map(GcRef::from_address),
            );
            for index in 0..activation.argc as usize {
                // SAFETY: a live activation's `argv` holds `argc` values (`crisol_call_enter`).
                let value = unsafe { *activation.argv.add(index) };
                roots.extend(Value::from_bits(value).as_address().map(GcRef::from_address));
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
        || THROW_TYPE_ERROR.with(std::cell::Cell::get).map(|thrower| thrower.to_value().to_bits())
            != Some(getter)
        || !is_sloppy_function(receiver)
    {
        return None;
    }
    // A local of this frame lies below every live activation's frame.
    let here = std::ptr::addr_of!(key) as usize;
    let found = ACTIVATIONS.with(|activations| {
        let mut activations = activations.try_borrow_mut().ok()?;
        unwind(&mut activations, here);
        let index = activations
            .iter()
            .rposition(|activation| activation.callee == receiver)?;
        let below = index
            .checked_sub(1)
            .map(|below| activations[below]);
        Some((activations[index], below))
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
    Some(unsafe {
        crisol_create_arguments(activation.argc, activation.argv, activation.callee, 0)
    })
}

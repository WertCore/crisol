//! Allocation and element fast paths generated code calls (D-476).
//!
//! - **Object literals at their final shape.** `{ l: a, r: b }` made only of plain data properties
//!   is one call that allocates the object already at the shape `{l, r}` with every slot present;
//!   generated code then writes the values straight into the body. Before, it was an empty object
//!   and one `crisol_property_define` per property, each a lookup and a transition.

use std::cell::RefCell;

use crisol_value::{ShapeId, Value};

use super::{Runtime, named_key, with_runtime};

/// How many literal shapes a runtime remembers (a power of two).
const LITERAL_SHAPES: usize = 64;

/// The per-runtime memo of literal shapes: by the address of a literal's key table (interned text in
/// the program's data, never freed), the shape the literal ends at. Per runtime because shape
/// numbers are (D-469).
#[derive(Debug, Default)]
pub(super) struct LiteralShapes(RefCell<Vec<(usize, Option<ShapeId>)>>);

/// The names a literal's key table spells: `<length>:<bytes>` per key, in order (D-476). `None` for a
/// malformed table, which the compiler never makes.
fn literal_keys(table: &[u8]) -> Option<Vec<&str>> {
    let mut keys = Vec::new();
    let mut rest = table;
    while !rest.is_empty() {
        let colon = rest.iter().position(|byte| *byte == b':')?;
        let length: usize = std::str::from_utf8(&rest[..colon]).ok()?.parse().ok()?;
        let start = colon + 1;
        let key = rest.get(start..start + length)?;
        keys.push(std::str::from_utf8(key).ok()?);
        rest = &rest[start + length..];
    }
    Some(keys)
}

impl Runtime {
    /// The shape an object literal with the keys `table` spells ends at — `{}`'s root with each key
    /// added in order — remembered by the table's address.
    fn literal_shape(&self, table: &'static [u8]) -> Option<ShapeId> {
        let address = table.as_ptr() as usize;
        let at = (address.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) & (LITERAL_SHAPES - 1);
        if let Ok(memo) = self.literal_shapes.0.try_borrow()
            && let Some((seen, Some(shape))) = memo.get(at)
            && *seen == address
        {
            return Some(*shape);
        }
        let keys = literal_keys(table)?;
        let shape = {
            let mut shapes = self.shapes.try_borrow_mut().ok()?;
            let mut shape = shapes.root();
            for (slot, name) in keys.iter().enumerate() {
                let key = named_key(name);
                shape = shapes.add(shape, &key);
                // Distinct plain names, so each lands in the next slot. Anything else is a table
                // the compiler did not make: refuse rather than write the wrong slots.
                if shapes
                    .lookup(shape, &key)
                    .map(|found| found.index() as usize)
                    != Some(slot)
                {
                    return None;
                }
            }
            if shapes.len(shape) as usize != keys.len() {
                return None;
            }
            shape
        };
        if let Ok(mut memo) = self.literal_shapes.0.try_borrow_mut() {
            if memo.is_empty() {
                memo.resize(LITERAL_SHAPES, (0, None));
            }
            memo[at] = (address, Some(shape));
        }
        Some(shape)
    }
}

/// `{ k1: …, kN: … }` of plain data properties (D-476): a fresh ordinary object inheriting from
/// `%Object.prototype%`, already at the shape its keys end at, every slot `undefined`. Generated code
/// writes the values next — into the body itself for the first five, through
/// [`crisol_literal_fill`] past that — before anything else can see the object.
///
/// # Safety
///
/// `table` must point to `length` readable bytes of a key table the compiler interned, which live as
/// long as the program.
#[unsafe(no_mangle)]
#[must_use]
pub unsafe extern "C" fn crisol_create_literal(table: *const u8, length: u64) -> u64 {
    // SAFETY: the caller's promise; the table is in the program's data, never freed.
    let table: &'static [u8] =
        unsafe { std::slice::from_raw_parts(table, usize::try_from(length).unwrap_or(0)) };
    with_runtime(|runtime| {
        // Generated code writes the slots next, so a shape that did not name them would lose them:
        // the compiler only makes tables of distinct plain names, which always resolve.
        let shape = runtime
            .literal_shape(table)
            .expect("an object literal's key table names distinct plain keys");
        let count = runtime.shapes.borrow().len(shape) as usize;
        let scope = runtime.heap.scope();
        let object = scope.alloc(shape, count);
        runtime.inherit_from_object(object.handle());
        object.to_value().to_bits()
    })
}

/// Writes `count` values from `values` into slots `0..count` of a literal [`crisol_create_literal`]
/// just made (D-476). Allocates nothing, so it is no safepoint.
///
/// # Safety
///
/// `values` must point to `count` readable words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crisol_literal_fill(object: u64, values: *const u64, count: u64) {
    let Some(handle) = super::handle_of(object) else {
        return;
    };
    // SAFETY: the caller's promise.
    let values = unsafe { std::slice::from_raw_parts(values, usize::try_from(count).unwrap_or(0)) };
    with_runtime(|runtime| {
        for (slot, value) in values.iter().enumerate() {
            runtime.heap.set(
                handle,
                u32::try_from(slot).unwrap_or(u32::MAX),
                Value::from_bits(*value),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::literal_keys;

    #[test]
    fn key_tables_spell_their_keys() {
        assert_eq!(literal_keys(b"1:l1:r"), Some(vec!["l", "r"]));
        assert_eq!(literal_keys(b"3:a:b2:cd"), Some(vec!["a:b", "cd"]));
        assert_eq!(literal_keys(b""), Some(vec![]));
        assert_eq!(literal_keys(b"5:ab"), None);
        assert_eq!(literal_keys(b"x:ab"), None);
    }
}

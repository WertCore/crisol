//! Allocation and element fast paths (D-476): object literals made at their final shape, with their
//! values written straight into the cell.

use cranelift_codegen::ir::{InstBuilder, MemFlagsData, Value as ClifValue, types};
use crisol_gc::cell::{BODY_OFFSET, BODY_WORDS, CELL_BYTES, CHUNK_BITS, CHUNK_CELLS};

use super::{CodegenError, Lowering};

/// `crisol_create_literal`, in `crisol-abi`'s `SYMBOLS`.
pub(super) const CREATE_LITERAL_SYMBOL: &str = "crisol_create_literal";
/// `crisol_literal_fill`, in `crisol-abi`'s `SYMBOLS`.
pub(super) const LITERAL_FILL_SYMBOL: &str = "crisol_literal_fill";

/// The handle bits of an object value: its slot.
const SLOT_MASK: i64 = 0x7FFF_FFFF;

impl Lowering<'_> {
    /// The address of the cell an object value names, which the caller knows is a live object of
    /// this thread's heap (one it just allocated): the chunk directory's entry plus the index.
    pub(super) fn known_cell(&mut self, object: ClifValue) -> ClifValue {
        let flags = MemFlagsData::trusted();
        let slot = self.builder.ins().band_imm_u(object, SLOT_MASK);
        let chunk_number = self.builder.ins().ushr_imm_u(slot, i64::from(CHUNK_BITS));
        let entry_offset = self.builder.ins().ishl_imm_u(chunk_number, 3);
        let directory = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.chunks);
        let entry = self.builder.ins().iadd(directory, entry_offset);
        let chunk = self.builder.ins().load(types::I64, flags, entry, 0);
        let index = self
            .builder
            .ins()
            .band_imm_u(slot, (CHUNK_CELLS - 1) as i64);
        let cell_offset = self
            .builder
            .ins()
            .ishl_imm_u(index, i64::from(CELL_BYTES.trailing_zeros()));
        self.builder.ins().iadd(chunk, cell_offset)
    }

    /// `Op::CreateLiteral` (D-476): one call makes the object at its final shape, every slot
    /// `undefined`; the first five values are then stored into the body, the rest through
    /// `crisol_literal_fill`.
    ///
    /// **Why the stores need no rooting.** The values are SSA values used *after* the allocating
    /// call, so they are live across it and in its stack map; nothing between the call and the
    /// stores allocates; and the collector neither moves cells nor runs concurrently, so the fresh
    /// object needs no barrier — it is reached from this frame like any call result.
    pub(super) fn create_literal(
        &mut self,
        keys: &[crisol_value::PropertyKey],
        values: &[crisol_ir::ValueId],
    ) -> Result<ClifValue, CodegenError> {
        let table = crisol_ir::literal_key_table(keys);
        let (pointer, length) = self.text_operands(&table)?;
        let call = self
            .builder
            .ins()
            .call(self.caches.helpers.create_literal, &[pointer, length]);
        let object = self.builder.inst_results(call)[0];

        let inline = values.len().min(BODY_WORDS);
        if inline > 0 {
            let cell = self.known_cell(object);
            for (slot, value) in values[..inline].iter().enumerate() {
                let value = self.value(*value);
                let offset = i32::try_from(BODY_OFFSET + 8 * slot).unwrap_or(i32::MAX);
                self.builder
                    .ins()
                    .store(MemFlagsData::trusted(), value, cell, offset);
            }
        }
        if values.len() > BODY_WORDS {
            // The whole list, from slot zero: the runtime writes each through the heap, which
            // knows where an overflow slot lives.
            let (argv, _) = self.build_arguments(values);
            let count = i64::try_from(values.len()).unwrap_or(i64::MAX);
            let count = self.builder.ins().iconst(types::I64, count);
            self.builder
                .ins()
                .call(self.caches.helpers.literal_fill, &[object, argv, count]);
        }
        Ok(object)
    }
}

//! Allocation in generated code (D-480): object literals of up to five properties and captured
//! variables' cells take a cell from the run of free cells the heap hands generated code
//! (`crisol_gc::inline`), with no call. The site's record, filled by the runtime the first time the
//! site allocates through it, holds the header and prototype word every object made there carries.
//!
//! The fast path, V8's inline bump allocation adapted to cells that never move:
//!
//! ```text
//! sole runtime?  record filled?  run not empty?      (otherwise: the runtime, cold)
//! cell  = run head;  run head = cell.body[0];  value = cell.body[1]
//! cell.header = (cell.header & generation) | record.template
//! cell.prototype = record.prototype
//! cell.body[k..5] = undefined                         (the caller writes body[0..k])
//! ```
//!
//! **No safepoint and no barrier.** Nothing here calls, so a collection cannot happen between
//! taking the cell and writing it; the operands the caller stores next are SSA values in the stack
//! map of the slow path's call, as they were in D-476's. The collector neither moves cells nor runs
//! concurrently, and a fresh cell is reached only from this frame.

use cranelift_codegen::ir::{
    BlockArg, GlobalValue, InstBuilder, MemFlagsData, Value as ClifValue, types,
};
use crisol_gc::cell::{BODY_OFFSET, BODY_WORDS, PROTOTYPE_OFFSET};
use crisol_gc::inline::{FREE_NEXT_OFFSET, FREE_VALUE_OFFSET, GENERATION_BITS};

use super::{CodegenError, Lowering};

/// `crisol_alloc_free`, the run of free cells (`crisol_gc::inline::INLINE_FREE`).
pub(super) const ALLOC_FREE_SYMBOL: &str = "crisol_alloc_free";
/// `crisol_create_literal_at(table, length, site) -> object`, in `crisol-abi`'s `SYMBOLS`.
pub(super) const CREATE_LITERAL_AT_SYMBOL: &str = "crisol_create_literal_at";
/// `crisol_create_cell_at(site) -> cell`, in `crisol-abi`'s `SYMBOLS`.
pub(super) const CREATE_CELL_AT_SYMBOL: &str = "crisol_create_cell_at";
/// `crisol_create_array_of(values, count) -> array`, in `crisol-abi`'s `SYMBOLS`.
pub(super) const CREATE_ARRAY_OF_SYMBOL: &str = "crisol_create_array_of";
/// `crisol_write_barrier(object, value)`, in `crisol-abi`'s `SYMBOLS`.
pub(super) const WRITE_BARRIER_SYMBOL: &str = "crisol_write_barrier";
/// The tag bits (a value shifted right by 47) of the first kind of value that names a cell — an
/// object; a string, a symbol and a BigInt follow it.
const FIRST_CELL_TAG: i64 = 0xFFF9;
/// The bytes of an allocation site's record: the header template, then the prototype word.
pub(super) const ALLOC_SITE_BYTES: usize = 16;

/// Byte offsets as Cranelift takes them.
fn offset(bytes: usize) -> i32 {
    i32::try_from(bytes).unwrap_or(i32::MAX)
}

impl Lowering<'_> {
    /// Allocates a cell at `site` inline when the run has one, or through `slow` (a runtime call
    /// that answers the object, every body word `undefined`) when it does not; answers the object
    /// value and its cell's address. Body words `filled..5` are `undefined` on both paths; the
    /// caller writes the first `filled`.
    fn allocate_at(
        &mut self,
        site: GlobalValue,
        filled: usize,
        slow: impl FnOnce(&mut Self, ClifValue) -> ClifValue,
    ) -> (ClifValue, ClifValue) {
        let flags = MemFlagsData::trusted();
        let gated = self.builder.create_block();
        let known = self.builder.create_block();
        let fast = self.builder.create_block();
        let slow_block = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(slow_block);

        let sole_address = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.sole);
        let sole = self.builder.ins().load(types::I8, flags, sole_address, 0);
        self.builder.ins().brif(sole, gated, &[], slow_block, &[]);

        self.builder.switch_to_block(gated);
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let template = self.builder.ins().load(types::I64, flags, record, 0);
        self.builder
            .ins()
            .brif(template, known, &[], slow_block, &[]);

        self.builder.switch_to_block(known);
        let run = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.alloc_free);
        let cell = self.builder.ins().load(types::I64, flags, run, 0);
        self.builder.ins().brif(cell, fast, &[], slow_block, &[]);

        self.builder.switch_to_block(fast);
        let next = self
            .builder
            .ins()
            .load(types::I64, flags, cell, offset(FREE_NEXT_OFFSET));
        let value = self
            .builder
            .ins()
            .load(types::I64, flags, cell, offset(FREE_VALUE_OFFSET));
        self.builder.ins().store(flags, next, run, 0);
        let header = self.builder.ins().load(types::I64, flags, cell, 0);
        let generation = self
            .builder
            .ins()
            .band_imm_u(header, GENERATION_BITS.cast_signed());
        let header = self.builder.ins().bor(generation, template);
        self.builder.ins().store(flags, header, cell, 0);
        let prototype = self.builder.ins().load(types::I64, flags, record, 8);
        self.builder
            .ins()
            .store(flags, prototype, cell, offset(PROTOTYPE_OFFSET));
        if filled < BODY_WORDS {
            let undefined = self.undefined();
            for word in filled..BODY_WORDS {
                self.builder
                    .ins()
                    .store(flags, undefined, cell, offset(BODY_OFFSET + 8 * word));
            }
        }
        self.builder
            .ins()
            .jump(join, &[BlockArg::Value(value), BlockArg::Value(cell)]);

        self.builder.switch_to_block(slow_block);
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let object = slow(self, record);
        let cell = self.known_cell(object);
        self.builder
            .ins()
            .jump(join, &[BlockArg::Value(object), BlockArg::Value(cell)]);

        self.builder.switch_to_block(join);
        let parameters = self.builder.block_params(join);
        (parameters[0], parameters[1])
    }

    /// `Op::CreateLiteral` (D-476, D-480): a literal of at most five properties is allocated inline
    /// at `site` and its values stored into the body; a longer one takes D-476's call.
    pub(super) fn create_literal_at(
        &mut self,
        instruction: &crisol_ir::Instruction,
        keys: &[crisol_value::PropertyKey],
        values: &[crisol_ir::ValueId],
    ) -> Result<ClifValue, CodegenError> {
        let Some(site) = self
            .caches
            .sites
            .get(&(std::ptr::from_ref(instruction) as usize))
            .copied()
        else {
            return self.create_literal(keys, values);
        };
        let table = crisol_ir::literal_key_table(keys);
        let (pointer, length) = self.text_operands(&table)?;
        let helper = self.caches.helpers.create_literal_at;
        let (object, cell) = self.allocate_at(site, values.len(), |this, record| {
            let call = this.builder.ins().call(helper, &[pointer, length, record]);
            this.builder.inst_results(call)[0]
        });
        for (slot, value) in values.iter().enumerate() {
            let value = self.value(*value);
            self.builder.ins().store(
                MemFlagsData::trusted(),
                value,
                cell,
                offset(BODY_OFFSET + 8 * slot),
            );
        }
        Ok(object)
    }

    /// `Op::CreateArray` of at least one element (D-480): one call makes the array holding them,
    /// where it was a call to make it all holes and a call per element to define each. A hole
    /// element is the hole marker's bits, which the array stores as a hole, as the element call did.
    ///
    /// The elements are laid out in this frame, which no stack map covers; the runtime roots them
    /// before it allocates.
    pub(super) fn create_array_of(&mut self, elements: &[crisol_ir::ValueId]) -> ClifValue {
        let (argv, count) = self.build_arguments(elements);
        let call = self
            .builder
            .ins()
            .call(self.caches.helpers.create_array_of, &[argv, count]);
        self.builder.inst_results(call)[0]
    }

    /// `Op::CellCreate` (D-478, D-480): a captured variable's cell, allocated inline at `site`.
    pub(super) fn create_cell_at(&mut self, instruction: &crisol_ir::Instruction) -> ClifValue {
        let site = self.caches.sites[&(std::ptr::from_ref(instruction) as usize)];
        let helper = self.caches.helpers.create_cell_at;
        let (object, _) = self.allocate_at(site, 0, |this, record| {
            let call = this.builder.ins().call(helper, &[record]);
            this.builder.inst_results(call)[0]
        });
        object
    }
}

impl Lowering<'_> {
    /// The write barrier (D-480), after generated code stored `value` into the cell of `object`
    /// whose header word was `header`: when the cell is marked — old, to the generational
    /// collector — and `value` names a cell, `crisol_write_barrier` records the cell if the value
    /// is young. A store into a young cell (every fresh one) costs a test and a branch.
    ///
    /// The call allocates nothing, so it collects nothing; the builder continues in a fresh block.
    pub(super) fn write_barrier(&mut self, header: ClifValue, object: ClifValue, value: ClifValue) {
        use cranelift_codegen::ir::condcodes::IntCC;
        let check = self.builder.create_block();
        let call = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(check);
        self.builder.set_cold_block(call);
        let old = self
            .builder
            .ins()
            .band_imm_u(header, crisol_gc::cell::MARKED.cast_signed());
        self.builder.ins().brif(old, check, &[], done, &[]);

        self.builder.switch_to_block(check);
        let tag = self.builder.ins().ushr_imm_u(value, 47);
        let kind = self.builder.ins().iadd_imm_s(tag, -FIRST_CELL_TAG);
        let names_a_cell = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, kind, 4);
        self.builder.ins().brif(names_a_cell, call, &[], done, &[]);

        self.builder.switch_to_block(call);
        self.builder
            .ins()
            .call(self.caches.helpers.write_barrier, &[object, value]);
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(done);
    }
}

/// Whether `op` gets an allocation site's record (D-480).
pub(super) fn has_alloc_site(op: &crisol_ir::Op) -> bool {
    match op {
        crisol_ir::Op::CreateLiteral { values, .. } => values.len() <= BODY_WORDS,
        crisol_ir::Op::CellCreate => true,
        _ => false,
    }
}

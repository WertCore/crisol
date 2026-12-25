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
//! **No safepoint, and no barrier for the stores that fill the new object.** Nothing on the fast
//! path calls, so a collection cannot happen between taking the cell and writing it; the operands
//! the caller stores next are SSA values in the stack map of the slow path's call, as they were in
//! D-476's. Either way the object is young when it is filled: the run's cells are in the young log
//! from the moment the runtime links them into the run, unmarked, and the slow paths whose result
//! is filled here (`crisol_create_literal_at`, `crisol_create_cell_at`) allocate the object as
//! their last allocation, so no collection comes between that and the caller's stores (a debug
//! build asserts it). A `new` receiver is filled by the constructor's own stores, which carry the
//! barrier. The write barrier is needed for a store into a cell that may be old: any other store,
//! and a store into what a helper returned after allocating more than once (closure captures).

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
pub(super) const ALLOC_SITE_BYTES: usize = 24;
/// `crisol_construct_this_at(callee, site) -> receiver`, in `crisol-abi`'s `SYMBOLS`.
pub(super) const CONSTRUCT_THIS_AT_SYMBOL: &str = "crisol_construct_this_at";

/// Byte offsets as Cranelift takes them.
fn offset(bytes: usize) -> i32 {
    i32::try_from(bytes).unwrap_or(i32::MAX)
}

impl Lowering<'_> {
    /// Allocates a cell at `site` inline when the run has one, or through `slow` (a runtime call
    /// that answers the object, every body word `undefined`) when it does not; answers the object
    /// value and its cell's address. Body words `filled..5` are `undefined` on both paths; the
    /// caller writes the first `filled`.
    ///
    /// `guard` runs once the record is known filled, with the record's address and the slow
    /// block: it may branch to the slow block, and answers the prototype word when it is not the
    /// record's second word.
    fn allocate_at(
        &mut self,
        site: GlobalValue,
        filled: usize,
        guard: impl FnOnce(&mut Self, ClifValue, cranelift_codegen::ir::Block) -> Option<ClifValue>,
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
        let prototype = guard(self, record, slow_block);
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
        let prototype =
            prototype.unwrap_or_else(|| self.builder.ins().load(types::I64, flags, record, 8));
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
        let (object, cell) = self.allocate_at(
            site,
            values.len(),
            |_, _, _| None,
            |this, record| {
                let call = this.builder.ins().call(helper, &[pointer, length, record]);
                this.builder.inst_results(call)[0]
            },
        );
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
        let (object, _) = self.allocate_at(
            site,
            0,
            |_, _, _| None,
            |this, record| {
                let call = this.builder.ins().call(helper, &[record]);
                this.builder.inst_results(call)[0]
            },
        );
        object
    }
}

impl Lowering<'_> {
    /// A named store that adds its property, made inline from the site's add record (D-480): the
    /// five words at `IC_CHAIN_OFFSET` of a store site, which loads alone use for chain records —
    /// the receiver's masked header before, its prototype word, the prototype epoch, the masked
    /// header after, and the new slot's byte offset. The runtime fills them where it publishes an
    /// `ADD` entry, only when the transition changes nothing but the shape and the body's slot
    /// count, the new slot is the next body word, and the receiver is no prototype; the prototype
    /// word and the epoch say nothing up the chain has a setter or a read-only property of that
    /// name, as the `ADD` entry's do. A hit writes the header (keeping the generation and mark
    /// bits) and the value, then the barrier, and jumps to `join`; anything else goes to `miss`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the pieces of the store the caller already has"
    )]
    pub(super) fn add_store(
        &mut self,
        cell: ClifValue,
        header: ClifValue,
        masked: ClifValue,
        object: ClifValue,
        value: ClifValue,
        site: GlobalValue,
        join: cranelift_codegen::ir::Block,
        miss: cranelift_codegen::ir::Block,
    ) {
        use cranelift_codegen::ir::condcodes::IntCC;
        let flags = MemFlagsData::trusted();
        let word = |name: usize| offset(crisol_gc::cell::IC_CHAIN_OFFSET + 8 * name);
        let gated = self.builder.create_block();
        let same_header = self.builder.create_block();
        let same_chain = self.builder.create_block();
        let hit = self.builder.create_block();

        let sole_address = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.sole);
        let sole = self.builder.ins().load(types::I8, flags, sole_address, 0);
        self.builder.ins().brif(sole, gated, &[], miss, &[]);

        self.builder.switch_to_block(gated);
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let before = self.builder.ins().load(types::I64, flags, record, word(0));
        let same = self.builder.ins().icmp(IntCC::Equal, masked, before);
        self.builder.ins().brif(same, same_header, &[], miss, &[]);

        self.builder.switch_to_block(same_header);
        let prototype = self
            .builder
            .ins()
            .load(types::I64, flags, cell, offset(PROTOTYPE_OFFSET));
        let recorded = self.builder.ins().load(types::I64, flags, record, word(1));
        let same = self.builder.ins().icmp(IntCC::Equal, prototype, recorded);
        self.builder.ins().brif(same, same_chain, &[], miss, &[]);

        self.builder.switch_to_block(same_chain);
        let epoch_address = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.epoch);
        let epoch = self.builder.ins().load(types::I64, flags, epoch_address, 0);
        let recorded = self.builder.ins().load(types::I64, flags, record, word(2));
        let same = self.builder.ins().icmp(IntCC::Equal, epoch, recorded);
        self.builder.ins().brif(same, hit, &[], miss, &[]);

        self.builder.switch_to_block(hit);
        let after = self.builder.ins().load(types::I64, flags, record, word(3));
        let slot = self.builder.ins().load(types::I64, flags, record, word(4));
        let kept = self.builder.ins().band_imm_u(
            header,
            (GENERATION_BITS | crisol_gc::cell::MARKED).cast_signed(),
        );
        let moved = self.builder.ins().bor(kept, after);
        self.builder.ins().store(flags, moved, cell, 0);
        let address = self.builder.ins().iadd(cell, slot);
        self.builder.ins().store(flags, value, address, 0);
        self.write_barrier(header, object, value);
        let undefined = self.undefined();
        self.builder.ins().jump(join, &[BlockArg::Value(undefined)]);
    }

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

impl Lowering<'_> {
    /// The receiver of `new callee(…)` (D-476, D-480), allocated inline when `callee` is the
    /// compiled constructor the site's record names: `[template, callee, offset]` — the receiver's
    /// header, the constructor's value, and the byte offset of its `prototype` slot in its body.
    /// The runtime fills the record only when `crisol_construct_this` would have taken D-476's
    /// short way for that constructor (a compiled constructor, no accessor or tombstone, `prototype`
    /// an own data property in the body) — which stays so for the constructor's life: `prototype`
    /// of a function is non-configurable, so it stays a data property in that slot. Its value is
    /// read here every time, and must be an object, as there.
    pub(super) fn construct_receiver_at(
        &mut self,
        instruction: &crisol_ir::Instruction,
        callee: ClifValue,
    ) -> ClifValue {
        use cranelift_codegen::ir::condcodes::IntCC;
        let site = self.caches.sites[&(std::ptr::from_ref(instruction) as usize)];
        let helper = self.caches.helpers.construct_this_at;
        let (object, _) = self.allocate_at(
            site,
            0,
            |this, record, slow| {
                let flags = MemFlagsData::trusted();
                let same_callee = this.builder.create_block();
                let object_prototype = this.builder.create_block();
                let recorded = this.builder.ins().load(types::I64, flags, record, 8);
                let same = this.builder.ins().icmp(IntCC::Equal, callee, recorded);
                this.builder.ins().brif(same, same_callee, &[], slow, &[]);

                this.builder.switch_to_block(same_callee);
                let cell = this.known_cell(callee);
                let slot = this.builder.ins().load(types::I64, flags, record, 16);
                let address = this.builder.ins().iadd(cell, slot);
                let prototype = this.builder.ins().load(types::I64, flags, address, 0);
                let tag = this.builder.ins().ushr_imm_u(prototype, 47);
                let is_object = this
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::Equal, tag, FIRST_CELL_TAG);
                let flagged = this.builder.create_block();
                this.builder.ins().brif(is_object, flagged, &[], slow, &[]);

                // Every object in a prototype word carries `PROTO`, so that a change to it moves
                // the epoch chain and add records are checked against (D-463). The runtime's
                // `set_prototype` sets it; an object not yet flagged — a fresh `F.prototype = {}`
                // — takes the slow path once, which flags it.
                this.builder.switch_to_block(flagged);
                let holder = this.known_cell(prototype);
                let header = this.builder.ins().load(types::I64, flags, holder, 0);
                let proto_flag = this
                    .builder
                    .ins()
                    .band_imm_u(header, crisol_gc::cell::PROTO.cast_signed());
                this.builder
                    .ins()
                    .brif(proto_flag, object_prototype, &[], slow, &[]);

                this.builder.switch_to_block(object_prototype);
                Some(
                    this.builder
                        .ins()
                        .band_imm_u(prototype, PAYLOAD_MASK.cast_signed()),
                )
            },
            |this, record| {
                let call = this.builder.ins().call(helper, &[callee, record]);
                this.builder.inst_results(call)[0]
            },
        );
        object
    }
}

/// The bits of an object value that are its packed handle — what a prototype word holds.
const PAYLOAD_MASK: u64 = (1 << 47) - 1;

/// Whether `op` gets an allocation site's record (D-480).
pub(super) fn has_alloc_site(op: &crisol_ir::Op) -> bool {
    match op {
        crisol_ir::Op::Construct { .. } | crisol_ir::Op::ConstructThis { .. } => true,
        crisol_ir::Op::CreateLiteral { values, .. } => values.len() <= BODY_WORDS,
        crisol_ir::Op::CellCreate => true,
        _ => false,
    }
}

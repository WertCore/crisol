//! Allocation and element fast paths (D-476): object literals made at their final shape, with their
//! values written straight into the cell, and element loads and stores that read and write a
//! present element without a call.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    BlockArg, GlobalValue, InstBuilder, MemFlagsData, Value as ClifValue, types,
};
use crisol_gc::cell::{
    BODY_OFFSET, BODY_WORDS, CACHE_MASK, CELL_BYTES, CHUNK_BITS, CHUNK_CELLS,
    ELEMENTS_ARRAY_OFFSET, ELEMENTS_DATA_OFFSET, ELEMENTS_LENGTH_OFFSET, IC_CHAIN_OFFSET,
    PROTOTYPE_OFFSET,
};

use super::{CodegenError, Lowering};

/// `crisol_create_literal`, in `crisol-abi`'s `SYMBOLS`.
pub(super) const CREATE_LITERAL_SYMBOL: &str = "crisol_create_literal";
/// `crisol_literal_fill`, in `crisol-abi`'s `SYMBOLS`.
pub(super) const LITERAL_FILL_SYMBOL: &str = "crisol_literal_fill";

/// `crisol_computed_store_ic`, in `crisol-abi`'s `SYMBOLS`.
pub(super) const ELEMENT_STORE_SYMBOL: &str = "crisol_computed_store_ic";
/// `crisol_computed_store_strict_ic`, in `crisol-abi`'s `SYMBOLS`.
pub(super) const ELEMENT_STORE_STRICT_SYMBOL: &str = "crisol_computed_store_strict_ic";
/// An element store's site: an inline-cache record, of which generated code reads only the first
/// word — the masked header of a receiver whose present elements may be overwritten in place.
pub(super) const ELEMENT_SITE_BYTES: usize = crisol_gc::cell::IC_SITE_BYTES;

/// `crisol_sole_runtime`: whether the process has made one runtime only (D-476).
pub(super) const SOLE_RUNTIME_SYMBOL: &str = "crisol_sole_runtime";
/// `crisol_proto_epoch`: what moves when any prototype changes.
pub(super) const PROTO_EPOCH_SYMBOL: &str = "crisol_proto_epoch";
/// `crisol_watch_epoch`: what moves when a cell a watched-slot record reads changes (D-483).
pub(super) const WATCH_EPOCH_SYMBOL: &str = "crisol_watch_epoch";

/// The handle bits of an object value: its slot.
const SLOT_MASK: i64 = 0x7FFF_FFFF;
/// The tag of an object value, in the bits above 47.
const OBJECT_TAG: u64 = 0x7FFC_8000_0000_0000;
/// The external record's address, in a cell's third word.
const EXT_OFFSET: i32 = 16;
/// Every non-negative finite number's bits are below this; anything else is not an index.
const FINITE_LIMIT: u64 = 0x7FF0_0000_0000_0000;

/// An element key as the fast path reads it (D-487).
#[derive(Clone, Copy)]
pub(super) enum ElementKey {
    /// A boxed value: anything.
    Boxed(ClifValue),
    /// An `f64` the typer proved the key is.
    Float(ClifValue),
    /// An `i32` the typer proved the key is.
    Int32(ClifValue),
}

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
    /// **Why the stores need no rooting and no barrier.** The values are SSA values used *after*
    /// the allocating call, so they are live across it and in its stack map; nothing between the
    /// call and the stores allocates. The barrier (D-480) is for a store into an old cell, and this
    /// one is young: `crisol_create_literal` allocates exactly one cell, any collection it causes
    /// runs before that allocation, and a freshly allocated cell is unmarked and in the young log
    /// until the next collection — which cannot come before these stores. A helper that allocated
    /// more than once could hand back a cell a collection in its later allocations promoted; a
    /// store into such a cell needs the barrier (closure captures, `Op::CreateClosure`).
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

    /// The cell of `object` if it is an object of this thread's heap, branching to `miss`
    /// otherwise: the tag, then a chunk directory entry that exists.
    pub(super) fn object_cell(
        &mut self,
        object: ClifValue,
        miss: cranelift_codegen::ir::Block,
    ) -> ClifValue {
        let tagged = self.builder.create_block();
        let found = self.builder.create_block();
        let tag = self.builder.ins().ushr_imm_u(object, 47);
        let is_object = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, tag, (OBJECT_TAG >> 47) as i64);
        self.builder.ins().brif(is_object, tagged, &[], miss, &[]);
        self.builder.switch_to_block(tagged);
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
        let cell = self.builder.ins().iadd(chunk, cell_offset);
        self.builder.ins().brif(chunk, found, &[], miss, &[]);
        self.builder.switch_to_block(found);
        cell
    }

    /// The address of element `key` of the cell at `cell` when `key` is a number naming an index
    /// below the element count, branching to `miss` otherwise: a non-negative finite number whose
    /// conversion to an integer is exact, an external record with an element run, and the bound.
    /// A key the typer proved a number skips the tag test, and one held as an `i32` the conversion
    /// too: sign-extended, a negative one is past any count (D-487).
    fn element_address(
        &mut self,
        cell: ClifValue,
        key: ElementKey,
        miss: cranelift_codegen::ir::Block,
    ) -> ClifValue {
        let flags = MemFlagsData::trusted();
        let index = match key {
            ElementKey::Int32(index) => self.builder.ins().sextend(types::I64, index),
            ElementKey::Boxed(boxed) => {
                let numeric = self.builder.create_block();
                let is_number = self.builder.ins().icmp_imm_u(
                    IntCC::UnsignedLessThan,
                    boxed,
                    FINITE_LIMIT as i64,
                );
                self.builder.ins().brif(is_number, numeric, &[], miss, &[]);
                self.builder.switch_to_block(numeric);
                let number = self
                    .builder
                    .ins()
                    .bitcast(types::F64, MemFlagsData::new(), boxed);
                self.exact_index(number, miss)
            }
            ElementKey::Float(number) => self.exact_index(number, miss),
        };
        let stored = self.builder.create_block();
        let inside = self.builder.create_block();
        let ext = self.builder.ins().load(types::I64, flags, cell, EXT_OFFSET);
        self.builder.ins().brif(ext, stored, &[], miss, &[]);

        self.builder.switch_to_block(stored);
        let length = self.builder.ins().load(
            types::I64,
            flags,
            ext,
            i32::try_from(ELEMENTS_LENGTH_OFFSET).unwrap_or(i32::MAX),
        );
        let below = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, index, length);
        self.builder.ins().brif(below, inside, &[], miss, &[]);

        self.builder.switch_to_block(inside);
        let data = self.builder.ins().load(
            types::I64,
            flags,
            ext,
            i32::try_from(ELEMENTS_DATA_OFFSET).unwrap_or(i32::MAX),
        );
        let offset = self.builder.ins().ishl_imm_u(index, 3);
        self.builder.ins().iadd(data, offset)
    }

    /// `number` as an index when its conversion to an unsigned integer is exact, branching to
    /// `miss` otherwise (a fraction, a negative number, `-0` aside, `NaN`, an infinity).
    fn exact_index(&mut self, number: ClifValue, miss: cranelift_codegen::ir::Block) -> ClifValue {
        let integral = self.builder.create_block();
        let index = self.builder.ins().fcvt_to_uint_sat(types::I64, number);
        let back = self.builder.ins().fcvt_from_uint(types::F64, index);
        let exact = self.builder.ins().fcmp(FloatCC::Equal, back, number);
        self.builder.ins().brif(exact, integral, &[], miss, &[]);
        self.builder.switch_to_block(integral);
        index
    }

    /// `object[key]` (D-476): a present element of an object's element run is read inline — the
    /// same answer `crisol_computed_load` gives, which reads the run first for any numeric index
    /// and falls back only on a hole or an absent index. Anything else calls it.
    pub(super) fn element_load(
        &mut self,
        object: ClifValue,
        key: ClifValue,
        form: Option<ElementKey>,
    ) -> ClifValue {
        let miss = self.builder.create_block();
        let hit = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(miss);

        let cell = self.object_cell(object, miss);
        let address = self.element_address(cell, form.unwrap_or(ElementKey::Boxed(key)), miss);
        let value = self
            .builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), address, 0);
        let hole = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            value,
            crisol_value::Value::EMPTY.to_bits().cast_signed(),
        );
        self.builder.ins().brif(hole, miss, &[], hit, &[]);

        self.builder.switch_to_block(hit);
        self.builder.ins().jump(join, &[BlockArg::Value(value)]);

        self.builder.switch_to_block(miss);
        let call = self
            .builder
            .ins()
            .call(self.objects.computed_load, &[object, key]);
        let result = self.builder.inst_results(call)[0];
        self.builder.ins().jump(join, &[BlockArg::Value(result)]);

        self.builder.switch_to_block(join);
        self.builder.block_params(join)[0]
    }

    /// `object[key] = value` (D-476): overwriting a present element of a receiver whose masked
    /// header the site holds is a store into the run, with no call. The runtime fills the site
    /// only for a header whose objects have no element rules (so every element is writable), are
    /// no proxy and no typed array — the cases in which `crisol_computed_store` itself does
    /// exactly this store for a present element. Anything else calls the site's runtime entry,
    /// which stores the general way and fills the site.
    pub(super) fn element_store(
        &mut self,
        object: ClifValue,
        key: ClifValue,
        value: ClifValue,
        strict: bool,
        site: GlobalValue,
        form: Option<ElementKey>,
    ) -> ClifValue {
        let flags = MemFlagsData::trusted();
        let miss = self.builder.create_block();
        let known = self.builder.create_block();
        let hit = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(miss);

        let cell = self.object_cell(object, miss);
        let header = self.builder.ins().load(types::I64, flags, cell, 0);
        let masked = self.builder.ins().band_imm_u(header, CACHE_MASK as i64);
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let expected = self.builder.ins().load(types::I64, flags, record, 0);
        let same = self.builder.ins().icmp(IntCC::Equal, masked, expected);
        self.builder.ins().brif(same, known, &[], miss, &[]);

        self.builder.switch_to_block(known);
        let address = self.element_address(cell, form.unwrap_or(ElementKey::Boxed(key)), miss);
        let current = self.builder.ins().load(types::I64, flags, address, 0);
        let hole = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            current,
            crisol_value::Value::EMPTY.to_bits().cast_signed(),
        );
        self.builder.ins().brif(hole, miss, &[], hit, &[]);

        self.builder.switch_to_block(hit);
        self.builder.ins().store(flags, value, address, 0);
        self.write_barrier(header, object, value);
        let undefined = self.undefined();
        self.builder.ins().jump(join, &[BlockArg::Value(undefined)]);

        self.builder.switch_to_block(miss);
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let helper = if strict {
            self.caches.helpers.element_store_strict
        } else {
            self.caches.helpers.element_store
        };
        let call = self
            .builder
            .ins()
            .call(helper, &[object, key, value, record]);
        let result = self.builder.inst_results(call)[0];
        self.builder.ins().jump(join, &[BlockArg::Value(result)]);

        self.builder.switch_to_block(join);
        self.builder.block_params(join)[0]
    }

    /// The element count of the cell at `cell` as a number, branching to `miss` when it has no
    /// element store: what a `length` site's runtime entry answers for a header it recorded
    /// (D-476). Two objects with one header need not both have a store, so it is checked here.
    pub(super) fn element_length(
        &mut self,
        cell: ClifValue,
        miss: cranelift_codegen::ir::Block,
    ) -> ClifValue {
        let flags = MemFlagsData::trusted();
        let stored = self.builder.create_block();
        let array = self.builder.create_block();
        let ext = self.builder.ins().load(types::I64, flags, cell, EXT_OFFSET);
        self.builder.ins().brif(ext, stored, &[], miss, &[]);
        self.builder.switch_to_block(stored);
        let present = self.builder.ins().load(
            types::I8,
            flags,
            ext,
            i32::try_from(ELEMENTS_ARRAY_OFFSET).unwrap_or(i32::MAX),
        );
        self.builder.ins().brif(present, array, &[], miss, &[]);
        self.builder.switch_to_block(array);
        let length = self.builder.ins().load(
            types::I64,
            flags,
            ext,
            i32::try_from(ELEMENTS_LENGTH_OFFSET).unwrap_or(i32::MAX),
        );
        let number = self.builder.ins().fcvt_from_uint(types::F64, length);
        self.builder
            .ins()
            .bitcast(types::I64, MemFlagsData::new(), number)
    }

    /// A named load found up the prototype chain, read from the site's chain record (D-476): the
    /// receiver's masked header `masked` and prototype word, and the prototype epoch, as when the
    /// record was filled — so the chain is the one the runtime walked — then the holder's masked
    /// header, so the property is still in the body slot recorded. A hit jumps to `join` with the
    /// value; anything else, or a process with more than one runtime, goes to `miss`.
    ///
    /// The V8 shape of a prototype-chain load: map check, prototype validity, constant holder.
    pub(super) fn chain_load(
        &mut self,
        cell: ClifValue,
        masked: ClifValue,
        site: GlobalValue,
        join: cranelift_codegen::ir::Block,
        miss: cranelift_codegen::ir::Block,
    ) {
        let flags = MemFlagsData::trusted();
        let chain = |name: usize| i32::try_from(IC_CHAIN_OFFSET + 8 * name).unwrap_or(i32::MAX);
        let gated = self.builder.create_block();
        let same_header = self.builder.create_block();
        let same_chain = self.builder.create_block();
        let same_epoch = self.builder.create_block();
        let same_holder = self.builder.create_block();

        let sole_address = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.sole);
        let sole = self.builder.ins().load(types::I8, flags, sole_address, 0);
        self.builder.ins().brif(sole, gated, &[], miss, &[]);

        self.builder.switch_to_block(gated);
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let expected = self.builder.ins().load(types::I64, flags, record, chain(0));
        let same = self.builder.ins().icmp(IntCC::Equal, masked, expected);
        self.builder.ins().brif(same, same_header, &[], miss, &[]);

        self.builder.switch_to_block(same_header);
        let prototype = self.builder.ins().load(
            types::I64,
            flags,
            cell,
            i32::try_from(PROTOTYPE_OFFSET).unwrap_or(i32::MAX),
        );
        let recorded = self.builder.ins().load(types::I64, flags, record, chain(1));
        let same = self.builder.ins().icmp(IntCC::Equal, prototype, recorded);
        self.builder.ins().brif(same, same_chain, &[], miss, &[]);

        self.builder.switch_to_block(same_chain);
        let epoch_address = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.epoch);
        let epoch = self.builder.ins().load(types::I64, flags, epoch_address, 0);
        let recorded = self.builder.ins().load(types::I64, flags, record, chain(2));
        let same = self.builder.ins().icmp(IntCC::Equal, epoch, recorded);
        self.builder.ins().brif(same, same_epoch, &[], miss, &[]);

        self.builder.switch_to_block(same_epoch);
        let holder = self.builder.ins().load(types::I64, flags, record, chain(3));
        let holder_word = self.builder.ins().load(types::I64, flags, record, chain(4));
        let header = self.builder.ins().load(types::I64, flags, holder, 0);
        let holder_masked = self.builder.ins().band_imm_u(header, CACHE_MASK as i64);
        let holder_expected = self.builder.ins().band_imm_u(holder_word, 0xFFFF_FFFF_FFFF);
        let same = self
            .builder
            .ins()
            .icmp(IntCC::Equal, holder_masked, holder_expected);
        self.builder.ins().brif(same, same_holder, &[], miss, &[]);

        self.builder.switch_to_block(same_holder);
        let offset = self.builder.ins().ushr_imm_u(holder_word, 48);
        let address = self.builder.ins().iadd(holder, offset);
        let value = self.builder.ins().load(types::I64, flags, address, 0);
        self.builder.ins().jump(join, &[BlockArg::Value(value)]);
    }

    /// A named load whose receiver neither the site's own word nor its chain record describes, read
    /// through the runtime channel's entries (D-486) — V8's polymorphic inline cache: up to four
    /// receiver headers, each with where its property is. An `OWN` entry for the receiver's masked
    /// header carries the property's byte offset in the body; a `CHAIN` entry, when the receiver's
    /// prototype word and the prototype epoch are still the ones it was filled with, the address of
    /// the holder's slot. These are the runtime's own tests for those entries (`load_hit`). An
    /// entry with no place, or none matching, goes to `miss`.
    ///
    /// **The entries are read under the site's sequence lock, as `Site::channel` reads them.**
    /// `Site::publish` fills an entry from whichever thread missed, with `seq` odd while it writes;
    /// the one-runtime flag read first is no protection, since a worker's runtime can be made the
    /// moment after it is read. So the sequence word is read first with an acquire load (`ldar`),
    /// an odd one goes to `miss`, and on a match — before the place is used — a full fence orders
    /// every entry read before a second read of `seq`, which must be unchanged: the words used are
    /// one fill's. A fill by another runtime can then be consistent but never matches: no two live
    /// runtimes share a shape number (D-469), so its header is never this receiver's.
    pub(super) fn poly_load(
        &mut self,
        cell: ClifValue,
        masked: ClifValue,
        site: GlobalValue,
        join: cranelift_codegen::ir::Block,
        miss: cranelift_codegen::ir::Block,
    ) {
        use crisol_gc::cell::{
            IC_ENTRIES_OFFSET, IC_ENTRY_BYTES, IC_ENTRY_PLACE_OFFSET, IC_KIND_CHAIN, IC_KIND_OWN,
            IC_SEQUENCE_OFFSET, IC_WAYS,
        };
        let flags = MemFlagsData::trusted();
        let word = |offset: usize| i32::try_from(offset).unwrap_or(i32::MAX);
        let head = self.builder.create_block();
        let probe = self.builder.create_block();
        let matched = self.builder.create_block();
        let placed = self.builder.create_block();
        let own = self.builder.create_block();
        let not_own = self.builder.create_block();
        let chain = self.builder.create_block();
        let same_chain = self.builder.create_block();
        let next = self.builder.create_block();
        for block in [
            head, probe, matched, placed, own, not_own, chain, same_chain, next,
        ] {
            self.builder.set_cold_block(block);
        }
        self.builder.append_block_param(head, types::I64);
        self.builder.append_block_param(next, types::I64);

        let sole_address = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.sole);
        let sole = self.builder.ins().load(types::I8, flags, sole_address, 0);
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let first = self
            .builder
            .ins()
            .iadd_imm_s(record, i64::try_from(IC_ENTRIES_OFFSET).unwrap_or(0));
        let unlocked = self.builder.create_block();
        self.builder.set_cold_block(unlocked);
        self.builder.ins().brif(sole, unlocked, &[], miss, &[]);

        // The sequence word, acquired: no entry read below can be satisfied before it.
        self.builder.switch_to_block(unlocked);
        let sequence_address = self
            .builder
            .ins()
            .iadd_imm_s(record, i64::try_from(IC_SEQUENCE_OFFSET).unwrap_or(0));
        let before =
            self.builder
                .ins()
                .atomic_load(types::I64, MemFlagsData::trusted(), sequence_address);
        let writing = self.builder.ins().band_imm_u(before, 1);
        self.builder
            .ins()
            .brif(writing, miss, &[], head, &[BlockArg::Value(first)]);

        // `entry` walks the four entries; past the last, the runtime.
        self.builder.switch_to_block(head);
        let entry = self.builder.block_params(head)[0];
        let end = self.builder.ins().iadd_imm_s(
            record,
            i64::try_from(IC_ENTRIES_OFFSET + IC_WAYS * IC_ENTRY_BYTES).unwrap_or(0),
        );
        let done = self.builder.ins().icmp(IntCC::Equal, entry, end);
        self.builder.ins().brif(done, miss, &[], probe, &[]);

        self.builder.switch_to_block(probe);
        let expected = self.builder.ins().load(types::I64, flags, entry, 0);
        let same = self.builder.ins().icmp(IntCC::Equal, expected, masked);
        self.builder
            .ins()
            .brif(same, matched, &[], next, &[BlockArg::Value(entry)]);

        self.builder.switch_to_block(matched);
        let place = self
            .builder
            .ins()
            .load(types::I64, flags, entry, word(IC_ENTRY_PLACE_OFFSET));
        self.builder
            .ins()
            .brif(place, placed, &[], next, &[BlockArg::Value(entry)]);

        self.builder.switch_to_block(placed);
        let kind_slot = self.builder.ins().load(types::I64, flags, entry, 8);
        let kind = self.builder.ins().band_imm_u(kind_slot, 0xFFFF);
        let is_own = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, kind, IC_KIND_OWN.cast_signed());
        self.builder.ins().brif(is_own, own, &[], not_own, &[]);

        self.builder.switch_to_block(own);
        self.sequence_unchanged(sequence_address, before, miss);
        let address = self.builder.ins().iadd(cell, place);
        let value = self.builder.ins().load(types::I64, flags, address, 0);
        self.builder.ins().jump(join, &[BlockArg::Value(value)]);

        self.builder.switch_to_block(not_own);
        let is_chain =
            self.builder
                .ins()
                .icmp_imm_u(IntCC::Equal, kind, IC_KIND_CHAIN.cast_signed());
        self.builder
            .ins()
            .brif(is_chain, chain, &[], next, &[BlockArg::Value(entry)]);

        // The receiver's prototype and the epoch as when the entry was filled: the chain is the
        // one the runtime walked, so the holder's slot is where it was.
        self.builder.switch_to_block(chain);
        let prototype = self
            .builder
            .ins()
            .load(types::I64, flags, cell, word(PROTOTYPE_OFFSET));
        let recorded = self.builder.ins().load(types::I64, flags, entry, 16);
        let same_prototype = self.builder.ins().icmp(IntCC::Equal, prototype, recorded);
        let epoch_address = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.epoch);
        let epoch = self.builder.ins().load(types::I64, flags, epoch_address, 0);
        let recorded = self.builder.ins().load(types::I64, flags, entry, 32);
        let same_epoch = self.builder.ins().icmp(IntCC::Equal, epoch, recorded);
        let both = self.builder.ins().band(same_prototype, same_epoch);
        self.builder
            .ins()
            .brif(both, same_chain, &[], next, &[BlockArg::Value(entry)]);

        self.builder.switch_to_block(same_chain);
        self.sequence_unchanged(sequence_address, before, miss);
        let value = self.builder.ins().load(types::I64, flags, place, 0);
        self.builder.ins().jump(join, &[BlockArg::Value(value)]);

        self.builder.switch_to_block(next);
        let entry = self.builder.block_params(next)[0];
        let following = self
            .builder
            .ins()
            .iadd_imm_s(entry, i64::try_from(IC_ENTRY_BYTES).unwrap_or(0));
        self.builder.ins().jump(head, &[BlockArg::Value(following)]);
    }

    /// The second half of a sequence-lock read (D-486): a full fence, so every entry word read
    /// before it is complete, then `seq` again — unchanged since `before`, or `miss`.
    fn sequence_unchanged(
        &mut self,
        sequence_address: ClifValue,
        before: ClifValue,
        miss: cranelift_codegen::ir::Block,
    ) {
        let consistent = self.builder.create_block();
        self.builder.set_cold_block(consistent);
        self.builder.ins().fence();
        let after =
            self.builder
                .ins()
                .load(types::I64, MemFlagsData::trusted(), sequence_address, 0);
        let same = self.builder.ins().icmp(IntCC::Equal, before, after);
        self.builder.ins().brif(same, consistent, &[], miss, &[]);
        self.builder.switch_to_block(consistent);
    }

    /// A read through a watched-slot record (D-479): a global (`receiver` is `None`) or a member
    /// of a namespace global. While the watch epoch (D-483) is the one the record was filled under
    /// — which also says the process still has one runtime and one realm, since a second of either
    /// moves it (D-487) — and (for a member) the receiver is the object the record names, the
    /// property is an own data property in the slot whose address the record holds — one load, no
    /// call, so no safepoint. Anything else calls the runtime, which reads it the general way and
    /// fills the record.
    pub(super) fn watched_load(
        &mut self,
        receiver: Option<ClifValue>,
        name: &crisol_value::PropertyKey,
        site: GlobalValue,
    ) -> Result<ClifValue, CodegenError> {
        let flags = MemFlagsData::trusted();
        let current = self.builder.create_block();
        let hit = self.builder.create_block();
        let miss = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(miss);

        let record = self.builder.ins().symbol_value(self.pointer, site);
        match receiver {
            // An empty record's epoch word is zero, which the epoch never is.
            None => {
                self.builder.ins().jump(current, &[]);
            }
            // The receiver itself, by its bits, generation included: a cell reused for another
            // object never matches.
            Some(receiver) => {
                let first = self.builder.ins().load(types::I64, flags, record, 0);
                let same = self.builder.ins().icmp(IntCC::Equal, first, receiver);
                self.builder.ins().brif(same, current, &[], miss, &[]);
            }
        }

        self.builder.switch_to_block(current);
        let epoch_address = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.watch_epoch);
        let epoch = self.builder.ins().load(types::I64, flags, epoch_address, 0);
        let recorded = self.builder.ins().load(types::I64, flags, record, 8);
        let same = self.builder.ins().icmp(IntCC::Equal, epoch, recorded);
        self.builder.ins().brif(same, hit, &[], miss, &[]);

        self.builder.switch_to_block(hit);
        let address = self.builder.ins().load(types::I64, flags, record, 16);
        let value = self.builder.ins().load(types::I64, flags, address, 0);
        self.builder.ins().jump(join, &[BlockArg::Value(value)]);

        self.builder.switch_to_block(miss);
        let (pointer, length) = self.key_operands(name)?;
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let call = match receiver {
            None => self
                .builder
                .ins()
                .call(self.caches.helpers.global_load, &[pointer, length, record]),
            Some(receiver) => self.builder.ins().call(
                self.caches.helpers.namespace_load,
                &[receiver, pointer, length, record],
            ),
        };
        let result = self.builder.inst_results(call)[0];
        self.builder.ins().jump(join, &[BlockArg::Value(result)]);

        self.builder.switch_to_block(join);
        Ok(self.builder.block_params(join)[0])
    }
}

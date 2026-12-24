//! String fast paths in generated code (D-477): `s.length` of a primitive string read from its cell.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    Block, BlockArg, InstBuilder, MemFlagsData, Value as ClifValue, types,
};
use crisol_gc::cell::{
    BODY_OFFSET, CELL_BYTES, CHUNK_BITS, CHUNK_CELLS, SHORT_TEXT, TEXT, TEXT_UNITS_SHIFT,
    UNITS_UNKNOWN,
};

use super::Lowering;

/// The handle bits of a string value: its slot.
const SLOT_MASK: i64 = 0x7FFF_FFFF;
/// The tag of a string value, in the bits above 47.
const STRING_TAG: u64 = 0x7FFD_0000_0000_0000;

impl Lowering<'_> {
    /// A named load's receiver that is not an object: a primitive string goes on to `tagged`, the
    /// object path, while the process has one realm (D-477). Its cell has a header and a prototype
    /// word as an object's does, so the site's own and chain records answer it exactly as they
    /// would an object with no own properties inheriting from `%String.prototype%` — which is what
    /// the runtime's load does for a string's method (`crisol_property_load_ic` fills the chain
    /// record for string receivers). With several realms a primitive's prototype is the current
    /// realm's rather than its cell's, so it takes `miss`, the runtime's path.
    pub(super) fn string_receiver(
        &mut self,
        object: ClifValue,
        realms: cranelift_codegen::ir::GlobalValue,
        tagged: Block,
        miss: Block,
    ) {
        let flags = MemFlagsData::trusted();
        let string = self.builder.create_block();
        let tag = self.builder.ins().ushr_imm_u(object, 47);
        let is_string = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, tag, (STRING_TAG >> 47) as i64);
        self.builder.ins().brif(is_string, string, &[], miss, &[]);
        self.builder.switch_to_block(string);
        let realm_flag = self.builder.ins().symbol_value(self.pointer, realms);
        let realm_flag = self.builder.ins().uload8(types::I64, flags, realm_flag, 0);
        self.builder.ins().brif(realm_flag, miss, &[], tagged, &[]);
    }

    /// A `length` load's receiver that is not an object: a primitive string whose text is in its
    /// cell's body answers its UTF-16 length from the text's lengths word (D-477) — the word after
    /// the text's address, or the first word itself for a short string (`crisol_gc::cell`
    /// documents both). A string's cell is live while a frame holds it, so no generation check is
    /// needed. Anything else — another primitive, a rope, a string whose count is not known yet or
    /// whose text is out of line — branches to `miss`, the runtime's path.
    pub(super) fn string_length(&mut self, object: ClifValue, join: Block, miss: Block) {
        let flags = MemFlagsData::trusted();
        let tagged = self.builder.create_block();
        let found = self.builder.create_block();
        let text = self.builder.create_block();
        let known = self.builder.create_block();

        let tag = self.builder.ins().ushr_imm_u(object, 47);
        let is_string = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, tag, (STRING_TAG >> 47) as i64);
        self.builder.ins().brif(is_string, tagged, &[], miss, &[]);

        self.builder.switch_to_block(tagged);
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
        let header = self.builder.ins().load(types::I64, flags, cell, 0);
        let has_text = self.builder.ins().band_imm_u(header, TEXT as i64);
        self.builder.ins().brif(has_text, text, &[], miss, &[]);

        self.builder.switch_to_block(text);
        let body = i32::try_from(BODY_OFFSET).unwrap_or(i32::MAX);
        let first = self.builder.ins().load(types::I64, flags, cell, body);
        let second = self.builder.ins().load(types::I64, flags, cell, body + 8);
        let short = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::SignedLessThan, first, 0);
        debug_assert_eq!(SHORT_TEXT, 1 << 63);
        let word = self.builder.ins().select(short, first, second);
        let units = self
            .builder
            .ins()
            .ushr_imm_u(word, i64::from(TEXT_UNITS_SHIFT));
        let units = self.builder.ins().band_imm_u(units, UNITS_UNKNOWN as i64);
        let unknown = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, units, UNITS_UNKNOWN as i64);
        self.builder.ins().brif(unknown, miss, &[], known, &[]);

        self.builder.switch_to_block(known);
        let number = self.builder.ins().fcvt_from_uint(types::F64, units);
        let bits = self
            .builder
            .ins()
            .bitcast(types::I64, MemFlagsData::new(), number);
        self.builder.ins().jump(join, &[BlockArg::Value(bits)]);
    }
}

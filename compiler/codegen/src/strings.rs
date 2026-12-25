//! String fast paths in generated code (D-477): `s.length` of a primitive string read from its cell;
//! and direct calls of `String.prototype` methods (D-485), with `charCodeAt` of an ASCII string
//! answered inline.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, InstBuilder, MemFlagsData, Value as ClifValue, types,
};
use cranelift_module::Linkage;
use crisol_gc::cell::{
    BODY_OFFSET, CELL_BYTES, CHUNK_BITS, CHUNK_CELLS, SHORT_TEXT, TEXT, TEXT_UNITS_SHIFT,
    UNITS_UNKNOWN,
};
use crisol_ir::{Function, Op, ValueId};

use super::{CodegenError, Lowering, STRING_IDS_SYMBOL, STRING_METHODS};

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

/// The `String.prototype` imports of one function (D-485), declared only when it reads a property
/// named like one of [`STRING_METHODS`] — so a program that does not links none of them.
pub(crate) struct StringCalls {
    /// Values read as a property named like a method, by IR value: the method's position.
    callees: std::collections::HashMap<u32, usize>,
    /// `crisol_string_ids`.
    ids: cranelift_codegen::ir::GlobalValue,
    /// Each method's entry, in [`STRING_METHODS`] order, for the methods this function names.
    entries: Vec<Option<cranelift_codegen::ir::FuncRef>>,
}

/// [`StringCalls`] for `function`, or `None` when it names none of the methods.
pub(crate) fn string_calls<M: cranelift_module::Module>(
    module: &mut M,
    function: &Function,
    func: &mut cranelift_codegen::ir::Function,
) -> Result<Option<StringCalls>, CodegenError> {
    let callees: std::collections::HashMap<u32, usize> = function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter_map(|instruction| match &instruction.op {
            Op::PropertyLoad { key, .. } => {
                let position = STRING_METHODS
                    .iter()
                    .position(|(name, _, _)| *name == key.as_str())?;
                Some((instruction.result?.index(), position))
            }
            _ => None,
        })
        .collect();
    if callees.is_empty() {
        return Ok(None);
    }
    let backend = |error: cranelift_module::ModuleError| CodegenError::Backend {
        message: error.to_string(),
    };
    let ids = module
        .declare_data(STRING_IDS_SYMBOL, Linkage::Import, false, false)
        .map_err(backend)?;
    let mut entries = vec![None; STRING_METHODS.len()];
    for position in callees.values() {
        if entries[*position].is_some() {
            continue;
        }
        let (_, arity, symbol) = STRING_METHODS[*position];
        let mut signature = module.make_signature();
        signature
            .params
            .extend(std::iter::repeat_n(AbiParam::new(types::I64), arity + 1));
        signature.returns.push(AbiParam::new(types::I64));
        let id = module
            .declare_function(symbol, Linkage::Import, &signature)
            .map_err(backend)?;
        entries[*position] = Some(module.declare_func_in_func(id, func));
    }
    Ok(Some(StringCalls {
        callees,
        ids: module.declare_data_in_func(ids, func),
        entries,
    }))
}

impl Lowering<'_> {
    /// A call of a `String.prototype` method made directly (D-485), when the callee is read as a
    /// property named like one. `None` when it is not.
    ///
    /// **Guarded on the code, not the object**, as D-484's collection calls are: the callee must
    /// be a built-in function cell (internals in the body, no `CLOSURE` bit) whose internal 0 is
    /// the method's own id, in a one-realm process. Only `Heap::set_code` writes a number there
    /// (D-483), so nothing but that built-in — wherever it is stored — passes. The entry runs the
    /// built-in with the same receiver and arguments (missing ones `undefined`, which each of these
    /// methods reads as absent), so it answers exactly what the uniform call would; only the
    /// arguments array and `crisol_closure_code` are skipped. Anything else makes the uniform call.
    pub(crate) fn string_call(
        &mut self,
        callee_id: ValueId,
        this_id: ValueId,
        args: &[ValueId],
    ) -> Option<ClifValue> {
        const OBJECT_TAG: u64 = 0x7FFC_8000_0000_0000;
        let calls = self.strings.as_ref()?;
        let position = *calls.callees.get(&callee_id.index())?;
        let entry = calls.entries[position]?;
        let ids = calls.ids;
        let (name, arity, _) = STRING_METHODS[position];
        let realms = self.caches.helpers.realms;
        let flags = MemFlagsData::trusted();
        let callee = self.value(callee_id);
        let this_value = self.value(this_id);
        let tagged = self.builder.create_block();
        let found = self.builder.create_block();
        let inline = self.builder.create_block();
        let matched = self.builder.create_block();
        let call = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(slow);

        let tag = self.builder.ins().ushr_imm_u(callee, 47);
        let is_object = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, tag, (OBJECT_TAG >> 47) as i64);
        self.builder.ins().brif(is_object, tagged, &[], slow, &[]);

        self.builder.switch_to_block(tagged);
        let (chunk, cell) = self.chunk_and_cell(callee);
        self.builder.ins().brif(chunk, found, &[], slow, &[]);

        // As `collection_call`: internals in the body, no `CLOSURE` bit, one realm.
        self.builder.switch_to_block(found);
        let header = self.builder.ins().load(types::I64, flags, cell, 0);
        let layout = self.builder.ins().ushr_imm_u(header, 40);
        let layout = self.builder.ins().band_imm_u(layout, 0x8F);
        let less = self.builder.ins().iadd_imm_s(layout, -1);
        let in_body = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, less, 5);
        let realm_flag = self.builder.ins().symbol_value(self.pointer, realms);
        let realm_flag = self.builder.ins().uload8(types::I64, flags, realm_flag, 0);
        let one_realm = self.builder.ins().icmp_imm_u(IntCC::Equal, realm_flag, 0);
        let usable = self.builder.ins().band(in_body, one_realm);
        self.builder.ins().brif(usable, inline, &[], slow, &[]);

        self.builder.switch_to_block(inline);
        let word = self.builder.ins().load(
            types::I64,
            flags,
            cell,
            i32::try_from(crisol_gc::cell::INTERNAL_ZERO_OFFSET).unwrap_or(i32::MAX),
        );
        let table = self.builder.ins().symbol_value(self.pointer, ids);
        let expected = self.builder.ins().load(
            types::I64,
            flags,
            table,
            i32::try_from(8 * position).unwrap_or(i32::MAX),
        );
        let same = self.builder.ins().icmp(IntCC::Equal, word, expected);
        self.builder.ins().brif(same, matched, &[], slow, &[]);

        self.builder.switch_to_block(matched);
        if name == "charCodeAt" {
            self.char_code_at_inline(this_value, args.first().copied(), join, call);
        } else {
            self.builder.ins().jump(call, &[]);
        }

        self.builder.switch_to_block(call);
        let mut operands = vec![this_value];
        for index in 0..arity {
            let operand = match args.get(index) {
                Some(arg) => self.value(*arg),
                None => self.undefined(),
            };
            operands.push(operand);
        }
        let called = self.builder.ins().call(entry, &operands);
        let result = self.builder.inst_results(called)[0];
        self.builder.ins().jump(join, &[BlockArg::Value(result)]);

        self.builder.switch_to_block(slow);
        let (argv, argc) = self.build_arguments(args);
        let undefined = self.undefined();
        let called = self.call_through(callee, this_value, undefined, argc, argv);
        self.builder.ins().jump(join, &[BlockArg::Value(called)]);

        self.builder.switch_to_block(join);
        Some(self.builder.block_params(join)[0])
    }

    /// `s.charCodeAt(i)` read where the text lies (D-485), for a receiver that is a primitive
    /// string whose text is in its cell's body and is ASCII — its UTF-16 length equals its byte
    /// length, which only ASCII text has — and a position that is an integer below that length:
    /// the byte at the position, as a number. Anything else — a rope, a lone-surrogate or
    /// non-ASCII string, a fractional, negative, out-of-range or non-number position — branches
    /// to `miss`, the entry, which answers it as the built-in does.
    fn char_code_at_inline(
        &mut self,
        object: ClifValue,
        position: Option<ValueId>,
        join: Block,
        miss: Block,
    ) {
        let flags = MemFlagsData::trusted();
        let tagged = self.builder.create_block();
        let found = self.builder.create_block();
        let text = self.builder.create_block();
        let ascii = self.builder.create_block();
        let read = self.builder.create_block();

        let tag = self.builder.ins().ushr_imm_u(object, 47);
        let is_string = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, tag, (STRING_TAG >> 47) as i64);
        self.builder.ins().brif(is_string, tagged, &[], miss, &[]);

        self.builder.switch_to_block(tagged);
        let (chunk, cell) = self.chunk_and_cell(object);
        self.builder.ins().brif(chunk, found, &[], miss, &[]);

        self.builder.switch_to_block(found);
        let header = self.builder.ins().load(types::I64, flags, cell, 0);
        let has_text = self.builder.ins().band_imm_u(header, TEXT as i64);
        self.builder.ins().brif(has_text, text, &[], miss, &[]);

        // Short: word 0 is the lengths word and the bytes follow it; boxed: word 0 is the text's
        // address and word 1 its lengths word (`crisol_gc::cell::SHORT_TEXT`).
        self.builder.switch_to_block(text);
        let body = i32::try_from(BODY_OFFSET).unwrap_or(i32::MAX);
        let first = self.builder.ins().load(types::I64, flags, cell, body);
        let second = self.builder.ins().load(types::I64, flags, cell, body + 8);
        let short = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::SignedLessThan, first, 0);
        debug_assert_eq!(SHORT_TEXT, 1 << 63);
        let lengths = self.builder.ins().select(short, first, second);
        let inline_bytes = self.builder.ins().iadd_imm_s(cell, i64::from(body + 8));
        let bytes_at = self.builder.ins().select(short, inline_bytes, first);
        let bytes = self.builder.ins().band_imm_u(lengths, 0xFFFF_FFFF);
        let units = self
            .builder
            .ins()
            .ushr_imm_u(lengths, i64::from(TEXT_UNITS_SHIFT));
        let units = self.builder.ins().band_imm_u(units, UNITS_UNKNOWN as i64);
        let same = self.builder.ins().icmp(IntCC::Equal, units, bytes);
        let known = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::NotEqual, units, UNITS_UNKNOWN as i64);
        let is_ascii = self.builder.ins().band(same, known);
        self.builder.ins().brif(is_ascii, ascii, &[], miss, &[]);

        self.builder.switch_to_block(ascii);
        let index = self.integral_index(position, miss);
        let in_range = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, index, bytes);
        self.builder.ins().brif(in_range, read, &[], miss, &[]);

        self.builder.switch_to_block(read);
        let at = self.builder.ins().iadd(bytes_at, index);
        let unit = self.builder.ins().uload8(types::I64, flags, at, 0);
        let number = self.builder.ins().fcvt_from_uint(types::F64, unit);
        let boxed = self.box_f64_exact(number);
        self.builder.ins().jump(join, &[BlockArg::Value(boxed)]);
    }

    /// A position argument as an `i64` when it is a number with an integral value (`0` when it
    /// is absent, as `ToIntegerOrInfinity(undefined)` is), branching to `miss` otherwise. A
    /// negative position comes out negative, which an unsigned bounds check then refuses.
    fn integral_index(&mut self, position: Option<ValueId>, miss: Block) -> ClifValue {
        const TAG_BASE: i64 = 0x7FFC_0000_0000_0000;
        let Some(position) = position else {
            return self.builder.ins().iconst(types::I64, 0);
        };
        if self.is_int32(position) {
            let small = self.int32_of(position);
            return self.builder.ins().sextend(types::I64, small);
        }
        let float = if self.is_number(position) {
            self.f64_of(position)
        } else {
            let boxed = self.value(position);
            let masked = self.builder.ins().band_imm_s(boxed, TAG_BASE);
            let number = self
                .builder
                .ins()
                .icmp_imm_s(IntCC::NotEqual, masked, TAG_BASE);
            let numeric = self.builder.create_block();
            self.builder.ins().brif(number, numeric, &[], miss, &[]);
            self.builder.switch_to_block(numeric);
            self.as_f64(boxed)
        };
        let whole = self.builder.ins().fcvt_to_sint_sat(types::I64, float);
        let back = self.builder.ins().fcvt_from_sint(types::F64, whole);
        let exact = self.builder.ins().fcmp(FloatCC::Equal, back, float);
        let integral = self.builder.create_block();
        self.builder.ins().brif(exact, integral, &[], miss, &[]);
        self.builder.switch_to_block(integral);
        whole
    }
}

impl Lowering<'_> {
    /// A short string literal through its word (D-485): while the process has one runtime, the
    /// word holds the string last made for this text, and it is answered when its cell is still
    /// live at the generation the value names — the same allocation, so the same immutable text.
    /// Otherwise `crisol_create_string_at` makes (or finds) it and refills the word.
    pub(crate) fn literal_site(&mut self, text: &str) -> Result<ClifValue, CodegenError> {
        let (word, entry) = match &self.literals {
            Some((words, entry)) => (words[text], *entry),
            None => {
                return Err(CodegenError::Backend {
                    message: format!("the literal {text:?} has no word"),
                });
            }
        };
        let flags = MemFlagsData::trusted();
        let (pointer, length) = self.text_operands(text)?;
        let word = self.builder.ins().symbol_value(self.pointer, word);
        let held = self.builder.create_block();
        let found = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(slow);

        let sole = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.sole);
        let sole = self.builder.ins().uload8(types::I64, flags, sole, 0);
        let cached = self.builder.ins().load(types::I64, flags, word, 0);
        let filled = self.builder.ins().icmp_imm_u(IntCC::NotEqual, cached, 0);
        let sole = self.builder.ins().icmp_imm_u(IntCC::NotEqual, sole, 0);
        let usable = self.builder.ins().band(filled, sole);
        self.builder.ins().brif(usable, held, &[], slow, &[]);

        // Live at the value's generation: the header's live bit and generation, against the
        // handle's 16 generation bits (above its 31 slot bits).
        self.builder.switch_to_block(held);
        let (chunk, cell) = self.chunk_and_cell(cached);
        self.builder.ins().brif(chunk, found, &[], slow, &[]);
        self.builder.switch_to_block(found);
        let header = self.builder.ins().load(types::I64, flags, cell, 0);
        #[expect(clippy::cast_possible_wrap, reason = "a bit mask")]
        let liveness = self
            .builder
            .ins()
            .band_imm_u(header, (crisol_gc::cell::LIVE | 0xFFFF << 48) as i64);
        let generation = self.builder.ins().ushr_imm_u(cached, 31);
        let generation = self.builder.ins().band_imm_u(generation, 0xFFFF);
        let generation = self.builder.ins().ishl_imm_u(generation, 48);
        #[expect(clippy::cast_possible_wrap, reason = "a bit mask")]
        let expected = self
            .builder
            .ins()
            .bor_imm_u(generation, crisol_gc::cell::LIVE as i64);
        let live = self.builder.ins().icmp(IntCC::Equal, liveness, expected);
        self.builder
            .ins()
            .brif(live, join, &[BlockArg::Value(cached)], slow, &[]);

        self.builder.switch_to_block(slow);
        let call = self.builder.ins().call(entry, &[pointer, length, word]);
        let made = self.builder.inst_results(call)[0];
        self.builder.ins().jump(join, &[BlockArg::Value(made)]);

        self.builder.switch_to_block(join);
        Ok(self.builder.block_params(join)[0])
    }
}

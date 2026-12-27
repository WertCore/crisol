//! The two operations a body inlined by `crisol-opt` needs (D-481): the guard in front of it and
//! the reads of the inlined function's captured values.
//!
//! `InlineGuard` is the check [`Lowering::direct_call`] makes before calling a specialised entry,
//! answered as a condition instead of a call: the one-realm flag, and — for a callee that was only
//! guessed — that the value is a compiled closure (internals in its body) whose internal 0 is the
//! inlined function's index. `ClosureCapture` is one capture of what [`Lowering::read_captures`]
//! reads in a prologue: one load when the closure's internals are in its body, the runtime's
//! `crisol_closure_capture` otherwise. Neither allocates, so neither is a safepoint.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{BlockArg, InstBuilder, MemFlagsData, Value as ClifValue, types};
use crisol_gc::cell::{
    CACHE_MASK, CLOSURE_CAPTURES_AT, ELEMENTS_ARRAY_OFFSET, ELEMENTS_DATA_OFFSET,
    ELEMENTS_LENGTH_OFFSET, GETTER_GIVE_UP, GETTER_RETRY, INTERNAL_ZERO_OFFSET,
};
use crisol_ir::{FunctionId, ValueId};

use super::numeric::Repr;
use super::{CodegenError, Lowering};

/// The top seventeen bits of an object-tagged value.
const OBJECT_TAG: u64 = 0x7FFC_8000_0000_0000;

impl Lowering<'_> {
    /// `InlineGuard` (D-481): a condition, true when the inlined body may run.
    pub(crate) fn inline_guard(
        &mut self,
        callee: Option<ValueId>,
        function: FunctionId,
        receiver: Option<ValueId>,
        result: Option<ValueId>,
    ) -> ClifValue {
        let condition = match self.direct {
            // Ahead-of-time code only: run-time code names its closures in another index space,
            // and has no facts to inline with anyway. The two spaces cannot meet: a closure made
            // at run time (`eval`, `Function`) holds its index plus `JIT_FUNCTION_BASE` (2^24) in
            // internal 0, so a program function's index is accepted only while below that base —
            // past it the guard never passes and the call is made. Only `crisol_create_closure`
            // and `crisol_create_named_closure` set the `CLOSURE` bit the layout check reads, so a
            // bound function, a proxy, a built-in or a `Date` holding a number in internal 0 is
            // never taken for one.
            Some((_, realms, 0)) if function.index() < crate::JIT_FUNCTION_BASE => {
                let flags = MemFlagsData::trusted();
                let fail = self.builder.create_block();
                let join = self.builder.create_block();
                self.builder.append_block_param(join, types::I8);
                if let Some(callee) = callee {
                    let callee = self.value(callee);
                    let tagged = self.builder.create_block();
                    let found = self.builder.create_block();
                    let compiled = self.builder.create_block();
                    let named = self.builder.create_block();
                    let tag = self.builder.ins().ushr_imm_u(callee, 47);
                    let is_object =
                        self.builder
                            .ins()
                            .icmp_imm_u(IntCC::Equal, tag, (OBJECT_TAG >> 47) as i64);
                    self.builder.ins().brif(is_object, tagged, &[], fail, &[]);

                    self.builder.switch_to_block(tagged);
                    let (chunk, cell) = self.chunk_and_cell(callee);
                    self.builder.ins().brif(chunk, found, &[], fail, &[]);

                    // A compiled closure with its internals in the body: the layout byte is 0x81 to
                    // 0x85, as `closure_code` reads it.
                    self.builder.switch_to_block(found);
                    let header = self.builder.ins().load(types::I64, flags, cell, 0);
                    let layout = self.builder.ins().ushr_imm_u(header, 40);
                    let layout = self.builder.ins().band_imm_u(layout, 0x8F);
                    let less = self.builder.ins().iadd_imm_s(layout, -0x81);
                    let inline = self
                        .builder
                        .ins()
                        .icmp_imm_u(IntCC::UnsignedLessThan, less, 5);
                    self.builder.ins().brif(inline, compiled, &[], fail, &[]);

                    self.builder.switch_to_block(compiled);
                    let word = self.builder.ins().load(
                        types::I64,
                        flags,
                        cell,
                        INTERNAL_ZERO_OFFSET as i32,
                    );
                    #[expect(clippy::cast_possible_wrap, reason = "a bit pattern")]
                    let expected = crisol_value::Value::number(f64::from(
                        function.index() + self.function_base,
                    ))
                    .to_bits() as i64;
                    let same = self.builder.ins().icmp_imm_s(IntCC::Equal, word, expected);
                    self.builder.ins().brif(same, named, &[], fail, &[]);
                    self.builder.switch_to_block(named);
                }
                // A sloppy `this` is bound unchanged only when it is an object.
                if let Some(receiver) = receiver {
                    let receiver = self.value(receiver);
                    let object = self.builder.create_block();
                    let tag = self.builder.ins().ushr_imm_u(receiver, 47);
                    let is_object =
                        self.builder
                            .ins()
                            .icmp_imm_u(IntCC::Equal, tag, (OBJECT_TAG >> 47) as i64);
                    self.builder.ins().brif(is_object, object, &[], fail, &[]);
                    self.builder.switch_to_block(object);
                }
                // One realm: a second one's closures switch realms through the runtime.
                let flag = self.builder.ins().symbol_value(self.pointer, realms);
                let flag = self.builder.ins().uload8(types::I64, flags, flag, 0);
                let one = self.builder.ins().icmp_imm_u(IntCC::Equal, flag, 0);
                self.builder.ins().jump(join, &[BlockArg::Value(one)]);

                self.builder.switch_to_block(fail);
                let no = self.builder.ins().iconst(types::I8, 0);
                self.builder.ins().jump(join, &[BlockArg::Value(no)]);

                self.builder.switch_to_block(join);
                self.builder.block_params(join)[0]
            }
            _ => self.builder.ins().iconst(types::I8, 0),
        };
        if let Some(id) = result {
            self.unboxed
                .insert(id.index(), (Repr::Condition, condition));
        }
        self.box_condition(condition)
    }

    /// `ClosureCapture` (D-481): capture `index` of `closure`, which the guard in front of the
    /// inlined body proved a compiled closure of the function the capture belongs to.
    pub(crate) fn closure_capture(&mut self, closure: ValueId, index: u32) -> ClifValue {
        let closure = self.value(closure);
        let flags = MemFlagsData::trusted();
        let internal = CLOSURE_CAPTURES_AT + index as usize;
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(slow);
        if internal < crisol_gc::cell::BODY_WORDS {
            let tagged = self.builder.create_block();
            let found = self.builder.create_block();
            let fast = self.builder.create_block();
            let tag = self.builder.ins().ushr_imm_u(closure, 47);
            let is_object =
                self.builder
                    .ins()
                    .icmp_imm_u(IntCC::Equal, tag, (OBJECT_TAG >> 47) as i64);
            self.builder.ins().brif(is_object, tagged, &[], slow, &[]);

            self.builder.switch_to_block(tagged);
            let (chunk, cell) = self.chunk_and_cell(closure);
            self.builder.ins().brif(chunk, found, &[], slow, &[]);

            // The `CLOSURE` bit, internals in the body (bit 3 clear), and more of them than this
            // capture's position: the internal is in the body, counted down from internal 0.
            self.builder.switch_to_block(found);
            let header = self.builder.ins().load(types::I64, flags, cell, 0);
            let layout = self.builder.ins().ushr_imm_u(header, 40);
            let layout = self.builder.ins().band_imm_u(layout, 0x8F);
            let lowest = 0x81 + i64::try_from(internal).unwrap_or(0);
            let less = self.builder.ins().iadd_imm_s(layout, -lowest);
            let span = 0x85 - lowest + 1;
            let present = self
                .builder
                .ins()
                .icmp_imm_u(IntCC::UnsignedLessThan, less, span);
            self.builder.ins().brif(present, fast, &[], slow, &[]);

            self.builder.switch_to_block(fast);
            let offset = INTERNAL_ZERO_OFFSET - 8 * internal;
            let loaded = self.builder.ins().load(
                types::I64,
                flags,
                cell,
                i32::try_from(offset).unwrap_or(i32::MAX),
            );
            self.builder.ins().jump(join, &[BlockArg::Value(loaded)]);
        } else {
            self.builder.ins().jump(slow, &[]);
        }

        self.builder.switch_to_block(slow);
        let position = self.builder.ins().iconst(types::I64, i64::from(index));
        let call = self
            .builder
            .ins()
            .call(self.objects.capture, &[closure, position]);
        let read = self.builder.inst_results(call)[0];
        self.builder.ins().jump(join, &[BlockArg::Value(read)]);

        self.builder.switch_to_block(join);
        self.builder.block_params(join)[0]
    }

    /// `GetterOf` (D-486): the getter a load of `object.key` would call, read through the site's
    /// chain record — the receiver's masked header, its prototype word and the prototype epoch as
    /// when the runtime filled it, the holder's masked header unchanged — then the accessor pair
    /// in the holder's slot and the pair's element 0, both read now. Anything else asks
    /// `crisol_getter_of_ic`, which answers the getter or `undefined` and fills the record. No
    /// user code runs either way, and nothing allocates.
    pub(crate) fn getter_of(
        &mut self,
        object: ClifValue,
        key: &crisol_value::PropertyKey,
        site: cranelift_codegen::ir::GlobalValue,
    ) -> Result<ClifValue, CodegenError> {
        let flags = MemFlagsData::trusted();
        let miss = self.builder.create_block();
        let pair_block = self.builder.create_block();
        let stored = self.builder.create_block();
        let array = self.builder.create_block();
        let present = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(pair_block, types::I64);
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(miss);

        let cell = self.object_cell(object, miss);
        let header = self.builder.ins().load(types::I64, flags, cell, 0);
        let masked = self
            .builder
            .ins()
            .band_imm_u(header, CACHE_MASK.cast_signed());
        self.chain_load(cell, masked, site, pair_block, miss);

        // The accessor pair: an object whose element 0 is the getter (`undefined` when there is
        // none, which no guard accepts).
        self.builder.switch_to_block(pair_block);
        let pair = self.builder.block_params(pair_block)[0];
        let pair_cell = self.object_cell(pair, miss);
        let ext = self.builder.ins().load(types::I64, flags, pair_cell, 16);
        self.builder.ins().brif(ext, stored, &[], miss, &[]);

        self.builder.switch_to_block(stored);
        let is_array = self.builder.ins().load(
            types::I8,
            flags,
            ext,
            i32::try_from(ELEMENTS_ARRAY_OFFSET).unwrap_or(i32::MAX),
        );
        self.builder.ins().brif(is_array, array, &[], miss, &[]);

        self.builder.switch_to_block(array);
        let length = self.builder.ins().load(
            types::I64,
            flags,
            ext,
            i32::try_from(ELEMENTS_LENGTH_OFFSET).unwrap_or(i32::MAX),
        );
        self.builder.ins().brif(length, present, &[], miss, &[]);

        self.builder.switch_to_block(present);
        let data = self.builder.ins().load(
            types::I64,
            flags,
            ext,
            i32::try_from(ELEMENTS_DATA_OFFSET).unwrap_or(i32::MAX),
        );
        let getter = self.builder.ins().load(types::I64, flags, data, 0);
        self.builder.ins().jump(join, &[BlockArg::Value(getter)]);

        // A site whose runtime call keeps finding no getter stops making it: once the count in
        // the record's first word (`crisol_getter_of_ic`) reaches the limit, a miss answers
        // `undefined` and counts on, and asks the runtime again once in every `GETTER_RETRY` —
        // which, finding a getter, starts the count again. Never a permanent give-up.
        self.builder.switch_to_block(miss);
        let ask = self.builder.create_block();
        let skipping = self.builder.create_block();
        self.builder.set_cold_block(ask);
        self.builder.set_cold_block(skipping);
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let misses = self.builder.ins().load(types::I64, flags, record, 0);
        let given_up = self.builder.ins().icmp_imm_u(
            IntCC::UnsignedGreaterThanOrEqual,
            misses,
            GETTER_GIVE_UP.cast_signed(),
        );
        self.builder.ins().brif(given_up, skipping, &[], ask, &[]);

        self.builder.switch_to_block(skipping);
        let counted = self.builder.ins().iadd_imm_s(misses, 1);
        self.builder.ins().store(flags, counted, record, 0);
        let turn = self
            .builder
            .ins()
            .band_imm_u(counted, (GETTER_RETRY - 1).cast_signed());
        let undefined = self.undefined();
        self.builder
            .ins()
            .brif(turn, join, &[BlockArg::Value(undefined)], ask, &[]);

        self.builder.switch_to_block(ask);
        let (pointer, length) = self.key_operands(key)?;
        let record = self.builder.ins().symbol_value(self.pointer, site);
        let call = self.builder.ins().call(
            self.caches.helpers.getter_of,
            &[object, pointer, length, record],
        );
        let found = self.builder.inst_results(call)[0];
        self.builder.ins().jump(join, &[BlockArg::Value(found)]);

        self.builder.switch_to_block(join);
        Ok(self.builder.block_params(join)[0])
    }

    /// `ConstructResult` (D-486): `returned` when it is an object, else `this_value` — what
    /// `crisol_construct_result` answers for a value that is not the exception signal.
    pub(crate) fn construct_result(
        &mut self,
        this_value: ClifValue,
        returned: ClifValue,
    ) -> ClifValue {
        let tag = self.builder.ins().ushr_imm_u(returned, 47);
        let is_object = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, tag, (OBJECT_TAG >> 47) as i64);
        self.builder.ins().select(is_object, returned, this_value)
    }
}

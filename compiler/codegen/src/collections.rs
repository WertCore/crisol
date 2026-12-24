//! Direct calls of `Map` and `Set` methods (D-484): `m.get(k)`, `m.set(k, v)`, `m.has(k)`,
//! `m.delete(k)`, `s.add(v)`, `s.has(v)` and `s.delete(v)` call the method's runtime entry with the
//! receiver and arguments in registers, guarded on the callee's code as D-479's intrinsics are.
//!
//! **Guarded on the code, not the object.** The callee must be a cell whose internal 0 is the
//! built-in's own (`crisol_collection_ids`): any function carrying it runs that built-in, whichever
//! object holds it. The entry does exactly what the built-in does — the brand check, the general
//! path for a subclass instance, the `TypeError` — so the only thing skipped is the uniform call:
//! the arguments array, `crisol_closure_code` and the indirect call. A replaced method, a proxy, a
//! bound function, a second realm or anything else takes that uniform call.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, BlockArg, InstBuilder, MemFlagsData, Value as ClifValue, types,
};
use cranelift_module::Linkage;
use crisol_ir::{Function, Op, ValueId};

use crate::{CodegenError, Lowering};

/// `crisol_collection_ids`, in `crisol-abi`'s `SYMBOLS` (D-484).
const COLLECTION_IDS_SYMBOL: &str = "crisol_collection_ids";

/// The methods called directly, in the order of `crisol_abi::collections::DIRECT_METHODS` (which
/// `crisol_collection_ids` follows): the property name, how many arguments the entry takes, and
/// the entry's symbol.
const METHODS: [(&str, usize, &str); 7] = [
    ("get", 1, "crisol_map_get"),
    ("set", 2, "crisol_map_set"),
    ("has", 1, "crisol_map_has"),
    ("delete", 1, "crisol_map_delete"),
    ("add", 1, "crisol_set_add"),
    ("has", 1, "crisol_set_has"),
    ("delete", 1, "crisol_set_delete"),
];

/// `crisol_iterate_step_entry`, in `crisol-abi`'s `SYMBOLS` (D-484).
const ITERATE_STEP_ENTRY_SYMBOL: &str = "crisol_iterate_step_entry";

/// The collection imports of one function, declared only when it reads a property named like one
/// of [`METHODS`] or steps a `for (const [k, v] of …)` loop — so a program that does neither links
/// none of them.
pub(crate) struct CollectionCalls {
    /// Values read as a property named like a method, by IR value: the property name.
    callees: std::collections::HashMap<u32, &'static str>,
    /// `crisol_collection_ids`.
    ids: Option<cranelift_codegen::ir::GlobalValue>,
    /// Each method's entry, in [`METHODS`] order.
    entries: Vec<cranelift_codegen::ir::FuncRef>,
    /// `crisol_iterate_step_entry(record, index, out) -> value`.
    step_entry: Option<cranelift_codegen::ir::FuncRef>,
    /// The two words [`Op::IterateStepEntry`] leaves for [`Op::EntryPart`], made at first use.
    entry_slot: Option<cranelift_codegen::ir::StackSlot>,
}

/// [`CollectionCalls`] for `function`, or `None` when it needs none of them.
pub(crate) fn collection_calls<M: cranelift_module::Module>(
    module: &mut M,
    function: &Function,
    func: &mut cranelift_codegen::ir::Function,
) -> Result<Option<CollectionCalls>, CodegenError> {
    let callees: std::collections::HashMap<u32, &'static str> = function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter_map(|instruction| match &instruction.op {
            Op::PropertyLoad { key, .. } => {
                let (name, _, _) = METHODS.iter().find(|(name, _, _)| *name == key.as_str())?;
                Some((instruction.result?.index(), *name))
            }
            _ => None,
        })
        .collect();
    let steps = function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .any(|instruction| matches!(instruction.op, Op::IterateStepEntry { .. }));
    if callees.is_empty() && !steps {
        return Ok(None);
    }
    let backend = |error: cranelift_module::ModuleError| CodegenError::Backend {
        message: error.to_string(),
    };
    let step_entry = if steps {
        let mut signature = module.make_signature();
        signature.params.push(AbiParam::new(types::I64));
        signature.params.push(AbiParam::new(types::I64));
        signature
            .params
            .push(AbiParam::new(module.target_config().pointer_type()));
        signature.returns.push(AbiParam::new(types::I64));
        let id = module
            .declare_function(ITERATE_STEP_ENTRY_SYMBOL, Linkage::Import, &signature)
            .map_err(backend)?;
        Some(module.declare_func_in_func(id, func))
    } else {
        None
    };
    if callees.is_empty() {
        return Ok(Some(CollectionCalls {
            callees,
            ids: None,
            entries: Vec::new(),
            step_entry,
            entry_slot: None,
        }));
    }
    let ids = module
        .declare_data(COLLECTION_IDS_SYMBOL, Linkage::Import, false, false)
        .map_err(backend)?;
    let mut entries = Vec::with_capacity(METHODS.len());
    for (_, arity, symbol) in METHODS {
        let mut signature = module.make_signature();
        signature
            .params
            .extend(std::iter::repeat_n(AbiParam::new(types::I64), arity + 1));
        signature.returns.push(AbiParam::new(types::I64));
        let id = module
            .declare_function(symbol, Linkage::Import, &signature)
            .map_err(backend)?;
        entries.push(module.declare_func_in_func(id, func));
    }
    Ok(Some(CollectionCalls {
        callees,
        ids: Some(module.declare_data_in_func(ids, func)),
        entries,
        step_entry,
        entry_slot: None,
    }))
}

impl Lowering<'_> {
    /// A call of a `Map` or `Set` method made directly (see the module docs), when the callee is
    /// read as a property named like one. `None` when it is not.
    pub(crate) fn collection_call(
        &mut self,
        callee_id: ValueId,
        this_id: ValueId,
        args: &[ValueId],
    ) -> Option<ClifValue> {
        const OBJECT_TAG: u64 = 0x7FFC_8000_0000_0000;
        let calls = self.collections.as_ref()?;
        let name = *calls.callees.get(&callee_id.index())?;
        let ids = calls.ids?;
        let candidates: Vec<(usize, usize, cranelift_codegen::ir::FuncRef)> = METHODS
            .iter()
            .enumerate()
            .filter(|(_, (method, _, _))| *method == name)
            .map(|(position, (_, arity, _))| (position, *arity, calls.entries[position]))
            .collect();
        let realms = self.caches.helpers.realms;
        let flags = MemFlagsData::trusted();
        let callee = self.value(callee_id);
        let this_value = self.value(this_id);
        let tagged = self.builder.create_block();
        let found = self.builder.create_block();
        let inline = self.builder.create_block();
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

        // Internals in the body (a count of one to five, not out of line), so internal 0 is the
        // body's last word; no `CLOSURE` bit, so a built-in rather than a compiled closure (the
        // mask keeps that bit, as the intrinsic guard's does, D-483); and one realm, so an error
        // the method raises is this realm's. Only `Heap::set_code` writes a number to internal 0
        // (D-483), so a wrapper (`new Number(id)`, a `Date`) never carries a method's id.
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
        let count = candidates.len();
        for (at, (position, arity, entry)) in candidates.into_iter().enumerate() {
            let expected = self.builder.ins().load(
                types::I64,
                flags,
                table,
                i32::try_from(8 * position).unwrap_or(i32::MAX),
            );
            let same = self.builder.ins().icmp(IntCC::Equal, word, expected);
            let call = self.builder.create_block();
            let otherwise = if at + 1 == count {
                slow
            } else {
                self.builder.create_block()
            };
            self.builder.ins().brif(same, call, &[], otherwise, &[]);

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
            if otherwise != slow {
                self.builder.switch_to_block(otherwise);
            }
        }

        self.builder.switch_to_block(slow);
        let (argv, argc) = self.build_arguments(args);
        let undefined = self.undefined();
        let called = self.call_through(callee, this_value, undefined, argc, argv);
        self.builder.ins().jump(join, &[BlockArg::Value(called)]);

        self.builder.switch_to_block(join);
        Some(self.builder.block_params(join)[0])
    }
}

impl Lowering<'_> {
    /// The two words a `for (const [k, v] of …)` step leaves (D-484), made at first use.
    fn entry_slot(&mut self) -> Option<cranelift_codegen::ir::StackSlot> {
        let calls = self.collections.as_mut()?;
        if let Some(slot) = calls.entry_slot {
            return Some(slot);
        }
        let slot = self
            .builder
            .create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
                cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                16,
                3,
            ));
        calls.entry_slot = Some(slot);
        Some(slot)
    }

    /// [`Op::IterateStepEntry`]: `crisol_iterate_step_entry` with this function's two words; or,
    /// where the import is not declared (run-time code), the plain step, whose parts then say the
    /// pair was made.
    pub(crate) fn iterate_step_entry(&mut self, record: ClifValue, index: ClifValue) -> ClifValue {
        let step_entry = self.collections.as_ref().and_then(|calls| calls.step_entry);
        match (step_entry, self.entry_slot()) {
            (Some(step_entry), Some(slot)) => {
                let out = self.builder.ins().stack_addr(self.pointer, slot, 0);
                let call = self.builder.ins().call(step_entry, &[record, index, out]);
                self.builder.inst_results(call)[0]
            }
            _ => {
                let call = self
                    .builder
                    .ins()
                    .call(self.objects.iterate_step, &[record, index]);
                self.builder.inst_results(call)[0]
            }
        }
    }

    /// [`Op::EntryPart`]: a load of one of the two words; `false` and `undefined` where no step
    /// left them (run-time code).
    pub(crate) fn entry_part(&mut self, part: u8) -> ClifValue {
        let declared = self
            .collections
            .as_ref()
            .is_some_and(|calls| calls.step_entry.is_some());
        match self.entry_slot().filter(|_| declared) {
            Some(slot) => {
                self.builder
                    .ins()
                    .stack_load(self.pointer, types::I64, slot, i32::from(part) * 8)
            }
            None => {
                let bits = if part == 0 {
                    crisol_value::Value::FALSE.to_bits()
                } else {
                    crisol_value::Value::UNDEFINED.to_bits()
                };
                #[expect(clippy::cast_possible_wrap, reason = "a bit pattern")]
                self.builder.ins().iconst(types::I64, bits as i64)
            }
        }
    }
}

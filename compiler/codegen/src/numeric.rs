//! Representation selection for numbers (D-475): what the typer (`crisol_opt`) proved lets a
//! number stay in a machine register — an `i32` for a value every run of which is an int32, an
//! `f64` for any other number — instead of a NaN-boxed word that every operator hands to a
//! runtime helper.
//!
//! The rules are V8's (TurboFan's `SimplifiedLowering`), with ranges in place of feedback:
//! - `|`, `&`, `^`, the shifts and `~` take `ToInt32` of a number inline — one conversion and a
//!   range check, the runtime only for a magnitude of 2^63 or more, `NaN` or an infinity;
//! - `+`, `-`, `*` and `%` on int32s whose result the range analysis proved is an int32 are
//!   machine integer instructions, with no overflow check because none can overflow;
//! - every other number operation is the `f64` instruction.
//!
//! A value defined unboxed also gets its boxed form right away, for the operations that want a
//! value; Cranelift deletes that conversion when nothing reads it. A boxed number is its own bits
//! (D-53), so for an `f64` it is a bitcast and for an `i32` a conversion and a bitcast.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{BlockArg, InstBuilder, Value as ClifValue, types};
use crisol_ir::{BinaryOp, CompareOp, Constant, Function, Op, UnaryOp, ValueId};
use crisol_opt::{Fact, SlotRepr};

use crate::{Lowering, may_hold_a_reference};

/// How a value or slot is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Repr {
    /// A NaN-boxed 64-bit word.
    Boxed,
    /// An `f64`.
    Float,
    /// An `i32`.
    Int32,
    /// A comparison's machine condition (an `i8`), for the branch on it. Never a slot's.
    Condition,
}

impl Repr {
    /// The Cranelift type it lives in.
    pub(crate) const fn clif_type(self) -> types::Type {
        match self {
            Self::Boxed => types::I64,
            Self::Float => types::F64,
            Self::Int32 => types::I32,
            Self::Condition => types::I8,
        }
    }
}

/// How a specialised entry (D-479) receives a parameter with this fact: an int32 as an `i32`,
/// any other number as an `f64`, anything else boxed.
pub(crate) fn abi_repr(fact: Fact) -> Repr {
    if fact.is_int32() {
        Repr::Int32
    } else if fact.is_number() {
        Repr::Float
    } else {
        Repr::Boxed
    }
}

/// The bits every non-number value has set (D-53).
const TAG_BASE: i64 = 0x7FFC_0000_0000_0000;

/// 2^63: the first magnitude whose `ToInt32` the saturating conversion cannot answer.
const TWO_TO_63: f64 = 9_223_372_036_854_775_808.0;

impl Lowering<'_> {
    /// Before any block: which slots can hold a reference, so only those are in stack maps.
    pub(crate) fn prepare(&mut self, function: &Function) {
        let mut reference = std::collections::HashSet::new();
        reference.extend(function.parameters.iter().copied());
        reference.extend(function.captures.iter().copied());
        reference.extend(function.this_slot);
        reference.extend(function.new_target_slot);
        reference.extend(function.arguments_slot);
        reference.extend(function.rest.map(|rest| rest.slot));
        let mut types = std::collections::HashMap::new();
        for block in &function.blocks {
            for (param, ty) in &block.params {
                types.insert(*param, *ty);
            }
            for instruction in &block.instructions {
                if let Some(result) = instruction.result {
                    types.insert(result, instruction.ty);
                }
            }
        }
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let Op::Store { slot, value } = instruction.op
                    && types.get(&value).is_none_or(|ty| may_hold_a_reference(*ty))
                {
                    reference.insert(slot);
                }
            }
        }
        self.reference_slots = reference;
    }

    /// How a slot is kept.
    pub(crate) fn slot_repr(&self, slot: u32) -> Repr {
        match self.facts.map(|facts| facts.slot(slot)) {
            Some(SlotRepr::Int32) => Repr::Int32,
            Some(SlotRepr::Float) => Repr::Float,
            Some(SlotRepr::Boxed) | None => Repr::Boxed,
        }
    }

    fn fact(&self, id: ValueId) -> Option<Fact> {
        self.facts.and_then(|facts| facts.fact(id))
    }

    /// Whether every value `id` can be is an int32 (and it is typed a number).
    pub(crate) fn is_int32(&self, id: ValueId) -> bool {
        self.is_number(id) && self.fact(id).is_some_and(Fact::is_int32)
    }

    /// `id` as an `i32`. Only for a value [`Self::is_int32`] admits.
    pub(crate) fn int32_of(&mut self, id: ValueId) -> ClifValue {
        match self.unboxed.get(&id.index()).copied() {
            Some((Repr::Int32, value)) => value,
            Some((Repr::Float, value)) => self.builder.ins().fcvt_to_sint_sat(types::I32, value),
            _ => {
                let boxed = self.value(id);
                let float = self.as_f64(boxed);
                self.builder.ins().fcvt_to_sint_sat(types::I32, float)
            }
        }
    }

    /// `id` as an `f64`. Only for a value typed a number.
    pub(crate) fn f64_of(&mut self, id: ValueId) -> ClifValue {
        match self.unboxed.get(&id.index()).copied() {
            Some((Repr::Float, value)) => value,
            Some((Repr::Int32, value)) => self.builder.ins().fcvt_from_sint(types::F64, value),
            _ => {
                let boxed = self.value(id);
                self.as_f64(boxed)
            }
        }
    }

    /// `id` in representation `repr`, which its fact must admit: an `i32` for an int32, an `f64`
    /// for a number.
    pub(crate) fn value_as(&mut self, id: ValueId, repr: Repr) -> ClifValue {
        match repr {
            Repr::Int32 => self.int32_of(id),
            Repr::Float => self.f64_of(id),
            Repr::Boxed | Repr::Condition => self.value(id),
        }
    }

    /// `value`, held in `from`, as `to` — for a value whose fact admits `to`.
    pub(crate) fn convert(&mut self, value: ClifValue, from: Repr, to: Repr) -> ClifValue {
        match (from, to) {
            (Repr::Int32, Repr::Float) => self.builder.ins().fcvt_from_sint(types::F64, value),
            (Repr::Int32, Repr::Boxed) => {
                let float = self.builder.ins().fcvt_from_sint(types::F64, value);
                self.box_f64_exact(float)
            }
            (Repr::Float, Repr::Boxed) => self.box_f64(value),
            (Repr::Float, Repr::Int32) => self.builder.ins().fcvt_to_sint_sat(types::I32, value),
            (Repr::Boxed, Repr::Float) => self.as_f64(value),
            (Repr::Boxed, Repr::Int32) => {
                let float = self.as_f64(value);
                self.builder.ins().fcvt_to_sint_sat(types::I32, float)
            }
            _ => value,
        }
    }

    /// `ToInt32(id)` for a number: the saturating conversion when the magnitude is below 2^63
    /// (where it is exact and its low 32 bits are the modular answer), else the runtime's `|`.
    fn int32_conversion(&mut self, id: ValueId) -> ClifValue {
        if self.is_int32(id) {
            return self.int32_of(id);
        }
        let float = self.f64_of(id);
        let wide = self.builder.ins().fcvt_to_sint_sat(types::I64, float);
        let magnitude = self.builder.ins().fabs(float);
        let limit = self.builder.ins().f64const(TWO_TO_63);
        // False for `NaN` and the infinities, which the runtime answers (both are 0).
        let small = self.builder.ins().fcmp(FloatCC::LessThan, magnitude, limit);
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I32);
        self.builder.set_cold_block(slow);
        self.builder.ins().brif(small, fast, &[], slow, &[]);

        self.builder.switch_to_block(fast);
        let low = self.builder.ins().ireduce(types::I32, wide);
        self.builder.ins().jump(join, &[BlockArg::Value(low)]);

        self.builder.switch_to_block(slow);
        let boxed = self.value(id);
        let zero = self.builder.ins().iconst(types::I64, 0);
        let helper = self.helpers[&BinaryOp::BitOr];
        let call = self.builder.ins().call(helper, &[boxed, zero]);
        let result = self.builder.inst_results(call)[0];
        let result = self.as_f64(result);
        let result = self.builder.ins().fcvt_to_sint_sat(types::I32, result);
        self.builder.ins().jump(join, &[BlockArg::Value(result)]);

        self.builder.switch_to_block(join);
        self.builder.block_params(join)[0]
    }

    /// Records an `i32` definition of `id` and answers its boxed form.
    fn define_i32(&mut self, id: Option<ValueId>, value: ClifValue) -> ClifValue {
        if let Some(id) = id {
            self.unboxed.insert(id.index(), (Repr::Int32, value));
        }
        let float = self.builder.ins().fcvt_from_sint(types::F64, value);
        self.box_f64_exact(float)
    }

    /// Records an `f64` definition of `id` and answers its boxed form.
    fn define_f64(&mut self, id: Option<ValueId>, value: ClifValue) -> ClifValue {
        if let Some(id) = id {
            self.unboxed.insert(id.index(), (Repr::Float, value));
        }
        self.box_f64(value)
    }

    /// The lowering of `instruction` when its operands' representations make it native, or
    /// `None` to leave it to the general lowering. The inner `Option` is the produced value.
    pub(crate) fn numeric(
        &mut self,
        instruction: &crisol_ir::Instruction,
    ) -> Option<Option<ClifValue>> {
        let result = instruction.result;
        let int_result = result.is_some_and(|id| self.fact(id).is_some_and(Fact::is_int32))
            && instruction.ty == crisol_ir::Type::Number;
        match &instruction.op {
            Op::Const(Constant::Number(number)) if self.facts.is_some() => {
                #[expect(
                    clippy::cast_possible_wrap,
                    reason = "iconst takes an i64 and the bit pattern is what matters"
                )]
                let bits = crisol_value::Value::number(*number).to_bits() as i64;
                let boxed = self.builder.ins().iconst(types::I64, bits);
                if let Some(id) = result {
                    let unboxed = if int_result {
                        #[expect(
                            clippy::cast_possible_truncation,
                            reason = "the typer proved it an int32"
                        )]
                        let integer = *number as i32;
                        (
                            Repr::Int32,
                            self.builder.ins().iconst(types::I32, i64::from(integer)),
                        )
                    } else {
                        (Repr::Float, self.builder.ins().f64const(*number))
                    };
                    self.unboxed.insert(id.index(), unboxed);
                }
                Some(Some(boxed))
            }
            Op::Load { slot } => {
                let repr = self.slot_repr(*slot);
                if repr == Repr::Boxed {
                    return None;
                }
                // A slot the typer pinned to one integer (`const N = 500000`) is that constant.
                if repr == Repr::Int32
                    && let Some((lo, hi)) =
                        result.and_then(|id| self.fact(id)).and_then(|f| f.range)
                    && lo == hi
                {
                    let value = self.builder.ins().iconst(types::I32, lo);
                    return Some(Some(self.define_i32(result, value)));
                }
                let variable = self.variable(*slot);
                let value = self.builder.use_var(variable);
                Some(Some(if repr == Repr::Int32 {
                    self.define_i32(result, value)
                } else {
                    self.define_f64(result, value)
                }))
            }
            Op::Store { slot, value } => {
                let repr = self.slot_repr(*slot);
                if repr == Repr::Boxed {
                    return None;
                }
                let converted = if repr == Repr::Int32 {
                    self.int32_of(*value)
                } else {
                    self.f64_of(*value)
                };
                let variable = self.variable(*slot);
                self.builder.def_var(variable, converted);
                Some(None)
            }
            Op::Binary { op, left, right }
                if self.facts.is_some() && self.is_number(*left) && self.is_number(*right) =>
            {
                self.binary(*op, *left, *right, result, int_result)
                    .map(Some)
            }
            Op::Compare { op, left, right }
                if self.facts.is_some() && self.is_number(*left) && self.is_number(*right) =>
            {
                let condition = if self.is_int32(*left) && self.is_int32(*right) {
                    let a = self.int32_of(*left);
                    let b = self.int32_of(*right);
                    let cc = match op {
                        CompareOp::Less => IntCC::SignedLessThan,
                        CompareOp::LessEqual => IntCC::SignedLessThanOrEqual,
                        CompareOp::Greater => IntCC::SignedGreaterThan,
                        CompareOp::GreaterEqual => IntCC::SignedGreaterThanOrEqual,
                        CompareOp::StrictEqual => IntCC::Equal,
                        CompareOp::StrictNotEqual => IntCC::NotEqual,
                    };
                    self.builder.ins().icmp(cc, a, b)
                } else {
                    let a = self.f64_of(*left);
                    let b = self.f64_of(*right);
                    // IEEE comparison is the language's for numbers: `NaN` is unordered, so
                    // false for all but `!==`, and the two zeroes are equal.
                    let cc = match op {
                        CompareOp::Less => FloatCC::LessThan,
                        CompareOp::LessEqual => FloatCC::LessThanOrEqual,
                        CompareOp::Greater => FloatCC::GreaterThan,
                        CompareOp::GreaterEqual => FloatCC::GreaterThanOrEqual,
                        CompareOp::StrictEqual => FloatCC::Equal,
                        CompareOp::StrictNotEqual => FloatCC::NotEqual,
                    };
                    self.builder.ins().fcmp(cc, a, b)
                };
                if let Some(id) = result {
                    self.unboxed
                        .insert(id.index(), (Repr::Condition, condition));
                }
                Some(Some(self.box_condition(condition)))
            }
            Op::Unary { op, operand }
                if self.facts.is_some() && *op != UnaryOp::Not && self.is_number(*operand) =>
            {
                self.unary(*op, *operand, result, int_result).map(Some)
            }
            Op::Binary { op, left, right }
                if self.facts.is_some()
                    && self.may_be_number(*left)
                    && self.may_be_number(*right) =>
            {
                self.speculate_binary(*op, *left, *right, result, int_result)
                    .map(Some)
            }
            Op::Compare { op, left, right }
                if self.facts.is_some()
                    && !matches!(op, CompareOp::StrictEqual | CompareOp::StrictNotEqual)
                    && self.may_be_number(*left)
                    && self.may_be_number(*right) =>
            {
                Some(Some(self.speculate_compare(*op, *left, *right)))
            }
            Op::Unary {
                op: UnaryOp::Not,
                operand,
            } if self.facts.is_some() && !self.is_boolean(*operand) => {
                let truth = if self.is_number(*operand) {
                    self.number_truthy(*operand)
                } else {
                    self.speculative_truth(*operand)
                };
                let inverted = self.builder.ins().bxor_imm_s(truth, 1);
                if let Some(id) = result {
                    self.unboxed.insert(id.index(), (Repr::Condition, inverted));
                }
                Some(Some(self.box_condition(inverted)))
            }
            Op::Unary { op, operand }
                if self.facts.is_some()
                    && matches!(op, UnaryOp::Increment | UnaryOp::Decrement)
                    && self.may_be_number(*operand) =>
            {
                Some(Some(self.speculate_step(*op, *operand)))
            }
            _ => None,
        }
    }

    /// Whether `id` is unproven but could be a number — worth a tag test before the helper.
    fn may_be_number(&self, id: ValueId) -> bool {
        matches!(
            self.types.get(&id.index()),
            Some(crisol_ir::Type::Unknown | crisol_ir::Type::Number)
        )
    }

    /// Whether a boxed value is a number: some bit of [`TAG_BASE`] is clear (D-53). Tested as
    /// `!value & TAG_BASE != 0` (D-487): the mask is a logical immediate on AArch64, so this is
    /// `mvn` and `tst`, where `value & TAG_BASE != TAG_BASE` compared with the mask in a register —
    /// one constant shared by every check of a function, kept live across all of them, and in a
    /// loop with any pressure spilled and reloaded at each.
    pub(crate) fn holds_number(&mut self, boxed: ClifValue) -> ClifValue {
        let inverted = self.builder.ins().bnot(boxed);
        let clear = self.builder.ins().band_imm_s(inverted, TAG_BASE);
        self.builder.ins().icmp_imm_s(IntCC::NotEqual, clear, 0)
    }

    /// Whether every one of `ids` not proven a number holds a number now: one mask and compare
    /// each (D-53's `is_number`).
    fn all_numbers(&mut self, ids: &[ValueId]) -> ClifValue {
        let mut all: Option<ClifValue> = None;
        for id in ids {
            if self.is_number(*id) {
                continue;
            }
            let boxed = self.value(*id);
            let number = self.holds_number(boxed);
            all = Some(match all {
                Some(previous) => self.builder.ins().band(previous, number),
                None => number,
            });
        }
        all.unwrap_or_else(|| self.builder.ins().iconst(types::I8, 1))
    }

    /// The speculative shape every untyped operator shares (V8's number fast path, made
    /// statically): when every operand holds a number, `fast` computes the answer inline;
    /// otherwise the runtime's helper does what it always did, in a cold block. The two meet in
    /// a block taking the boxed answer (which may be the exception signal) and, for an int32
    /// answer, its `i32` as well.
    fn speculate(
        &mut self,
        operands: &[ValueId],
        int: bool,
        fast: &mut dyn FnMut(&mut Self) -> (ClifValue, Option<ClifValue>),
        slow: &mut dyn FnMut(&mut Self) -> ClifValue,
    ) -> (ClifValue, Option<ClifValue>) {
        let condition = self.all_numbers(operands);
        let fast_block = self.builder.create_block();
        let slow_block = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        if int {
            self.builder.append_block_param(join, types::I32);
        }
        self.builder.set_cold_block(slow_block);
        self.builder
            .ins()
            .brif(condition, fast_block, &[], slow_block, &[]);

        self.builder.switch_to_block(fast_block);
        let (boxed, unboxed) = fast(self);
        let mut args = vec![BlockArg::Value(boxed)];
        if int {
            let unboxed = unboxed.expect("an int32 fast path answers its i32");
            args.push(BlockArg::Value(unboxed));
        }
        self.builder.ins().jump(join, &args);

        self.builder.switch_to_block(slow_block);
        let boxed = slow(self);
        let mut args = vec![BlockArg::Value(boxed)];
        if int {
            // The helper answered a number in the int32 range, or the exception signal, whose
            // conversion is never read: the frontend checks for it first.
            let float = self.as_f64(boxed);
            let unboxed = self.builder.ins().fcvt_to_sint_sat(types::I32, float);
            args.push(BlockArg::Value(unboxed));
        }
        self.builder.ins().jump(join, &args);

        self.builder.switch_to_block(join);
        let params = self.builder.block_params(join);
        (params[0], params.get(1).copied())
    }

    fn speculate_binary(
        &mut self,
        op: BinaryOp,
        left: ValueId,
        right: ValueId,
        result: Option<ValueId>,
        int_result: bool,
    ) -> Option<ClifValue> {
        let bitwise = matches!(
            op,
            BinaryOp::BitAnd
                | BinaryOp::BitOr
                | BinaryOp::BitXor
                | BinaryOp::ShiftLeft
                | BinaryOp::ShiftRight
                | BinaryOp::UnsignedShiftRight
        );
        if !bitwise
            && !matches!(
                op,
                BinaryOp::Add
                    | BinaryOp::Subtract
                    | BinaryOp::Multiply
                    | BinaryOp::Divide
                    | BinaryOp::Remainder
            )
        {
            return None;
        }
        let helper = *self.helpers.get(&op)?;
        // An int32 answer travels unboxed too: every bitwise operator but `>>>`, whose answer is
        // a uint32.
        let int = bitwise && int_result;
        let (boxed, unboxed) = self.speculate(
            &[left, right],
            int,
            &mut |this| {
                if bitwise {
                    let a = this.int32_conversion(left);
                    let b = this.int32_conversion(right);
                    let value = match op {
                        BinaryOp::BitAnd => this.builder.ins().band(a, b),
                        BinaryOp::BitOr => this.builder.ins().bor(a, b),
                        BinaryOp::BitXor => this.builder.ins().bxor(a, b),
                        BinaryOp::ShiftLeft => this.builder.ins().ishl(a, b),
                        BinaryOp::ShiftRight => this.builder.ins().sshr(a, b),
                        _ => this.builder.ins().ushr(a, b),
                    };
                    let float = if op == BinaryOp::UnsignedShiftRight {
                        let wide = this.builder.ins().uextend(types::I64, value);
                        this.builder.ins().fcvt_from_uint(types::F64, wide)
                    } else {
                        this.builder.ins().fcvt_from_sint(types::F64, value)
                    };
                    (this.box_f64_exact(float), Some(value))
                } else if op == BinaryOp::Remainder {
                    let value = this
                        .float_remainder(left, right)
                        .expect("the helper was found above");
                    (this.box_f64(value), None)
                } else {
                    let a = this.f64_of(left);
                    let b = this.f64_of(right);
                    let value = match op {
                        BinaryOp::Add => this.builder.ins().fadd(a, b),
                        BinaryOp::Subtract => this.builder.ins().fsub(a, b),
                        BinaryOp::Multiply => this.builder.ins().fmul(a, b),
                        _ => this.builder.ins().fdiv(a, b),
                    };
                    (this.box_f64(value), None)
                }
            },
            &mut |this| {
                let a = this.value(left);
                let b = this.value(right);
                let call = this.builder.ins().call(helper, &[a, b]);
                this.builder.inst_results(call)[0]
            },
        );
        if let (Some(id), Some(unboxed)) = (result, unboxed) {
            self.unboxed.insert(id.index(), (Repr::Int32, unboxed));
        }
        Some(boxed)
    }

    fn speculate_compare(&mut self, op: CompareOp, left: ValueId, right: ValueId) -> ClifValue {
        let relational = self.objects.relational;
        self.speculate(
            &[left, right],
            false,
            &mut |this| {
                let a = this.f64_of(left);
                let b = this.f64_of(right);
                let cc = match op {
                    CompareOp::Less => FloatCC::LessThan,
                    CompareOp::LessEqual => FloatCC::LessThanOrEqual,
                    CompareOp::Greater => FloatCC::GreaterThan,
                    _ => FloatCC::GreaterThanOrEqual,
                };
                let condition = this.builder.ins().fcmp(cc, a, b);
                (this.box_condition(condition), None)
            },
            &mut |this| {
                let a = this.value(left);
                let b = this.value(right);
                let which = match op {
                    CompareOp::Less => 0,
                    CompareOp::LessEqual => 1,
                    CompareOp::Greater => 2,
                    _ => 3,
                };
                let which = this.builder.ins().iconst(types::I64, which);
                let call = this.builder.ins().call(relational, &[a, b, which]);
                this.builder.inst_results(call)[0]
            },
        )
        .0
    }

    fn speculate_step(&mut self, op: UnaryOp, operand: ValueId) -> ClifValue {
        let helper = self
            .objects
            .unary
            .iter()
            .find(|(unary, _)| *unary == op)
            .map(|(_, helper)| *helper)
            .expect("`++` and `--` have helpers");
        self.speculate(
            &[operand],
            false,
            &mut |this| {
                let value = this.f64_of(operand);
                let one =
                    this.builder
                        .ins()
                        .f64const(if op == UnaryOp::Increment { 1.0 } else { -1.0 });
                let value = this.builder.ins().fadd(value, one);
                (this.box_f64(value), None)
            },
            &mut |this| {
                let value = this.value(operand);
                let call = this.builder.ins().call(helper, &[value]);
                this.builder.inst_results(call)[0]
            },
        )
        .0
    }

    fn binary(
        &mut self,
        op: BinaryOp,
        left: ValueId,
        right: ValueId,
        result: Option<ValueId>,
        int_result: bool,
    ) -> Option<ClifValue> {
        let ints = self.is_int32(left) && self.is_int32(right);
        Some(match op {
            BinaryOp::BitAnd
            | BinaryOp::BitOr
            | BinaryOp::BitXor
            | BinaryOp::ShiftLeft
            | BinaryOp::ShiftRight
            | BinaryOp::UnsignedShiftRight => {
                let a = self.int32_conversion(left);
                let b = self.int32_conversion(right);
                // Cranelift's shifts take the count modulo the width, which is the language's
                // `& 31`.
                let value = match op {
                    BinaryOp::BitAnd => self.builder.ins().band(a, b),
                    BinaryOp::BitOr => self.builder.ins().bor(a, b),
                    BinaryOp::BitXor => self.builder.ins().bxor(a, b),
                    BinaryOp::ShiftLeft => self.builder.ins().ishl(a, b),
                    BinaryOp::ShiftRight => self.builder.ins().sshr(a, b),
                    _ => self.builder.ins().ushr(a, b),
                };
                if op == BinaryOp::UnsignedShiftRight && !int_result {
                    // A uint32: past `i32::MAX` it is not an int32, so it is kept as a double.
                    let wide = self.builder.ins().uextend(types::I64, value);
                    let float = self.builder.ins().fcvt_from_uint(types::F64, wide);
                    self.define_f64(result, float)
                } else {
                    self.define_i32(result, value)
                }
            }
            BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply if ints && int_result => {
                // The range analysis proved the result fits, so there is nothing to overflow.
                let a = self.int32_of(left);
                let b = self.int32_of(right);
                let value = match op {
                    BinaryOp::Add => self.builder.ins().iadd(a, b),
                    BinaryOp::Subtract => self.builder.ins().isub(a, b),
                    _ => self.builder.ins().imul(a, b),
                };
                self.define_i32(result, value)
            }
            BinaryOp::Remainder
                if ints
                    && int_result
                    && self
                        .fact(left)
                        .and_then(|f| f.range)
                        .is_some_and(|r| r.0 >= 0)
                    && self
                        .fact(right)
                        .and_then(|f| f.range)
                        .is_some_and(|r| r.0 >= 1) =>
            {
                // Both non-negative and the divisor at least one: the unsigned remainder is the
                // language's, and it cannot trap.
                let a = self.int32_of(left);
                let b = self.int32_of(right);
                let value = self.builder.ins().urem(a, b);
                self.define_i32(result, value)
            }
            BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply | BinaryOp::Divide => {
                let a = self.f64_of(left);
                let b = self.f64_of(right);
                let value = match op {
                    BinaryOp::Add => self.builder.ins().fadd(a, b),
                    BinaryOp::Subtract => self.builder.ins().fsub(a, b),
                    BinaryOp::Multiply => self.builder.ins().fmul(a, b),
                    _ => self.builder.ins().fdiv(a, b),
                };
                self.define_f64(result, value)
            }
            BinaryOp::Remainder => {
                let value = self.float_remainder(left, right)?;
                self.define_f64(result, value)
            }
            _ => return None,
        })
    }

    /// `left % right` for two numbers, as an `f64` (D-487). When the dividend is a positive
    /// integer and the divisor a non-zero integer, both at most 2^53 in magnitude, the integer
    /// remainder is exact and is the language's (its sign is the dividend's, and a positive
    /// dividend makes a zero result `+0`); one `sdiv` and a multiply-subtract instead of `fmod`.
    /// Anything else — a fraction, `±0`, a negative dividend (whose zero result is `-0`), `NaN`,
    /// an infinity — calls the runtime's `%`, which is `fmod`.
    fn float_remainder(&mut self, left: ValueId, right: ValueId) -> Option<ClifValue> {
        const TWO_TO_53: i64 = 1 << 53;
        let helper = *self.helpers.get(&BinaryOp::Remainder)?;
        let a = self.f64_of(left);
        let b = self.f64_of(right);
        let ai = self.builder.ins().fcvt_to_sint_sat(types::I64, a);
        let bi = self.builder.ins().fcvt_to_sint_sat(types::I64, b);
        // `ai - 1 < 2^53` unsigned: `1 <= ai <= 2^53`. A saturated or `NaN` conversion fails it.
        let a_less = self.builder.ins().iadd_imm_s(ai, -1);
        let a_small = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, a_less, TWO_TO_53);
        // `bi + 2^53 <= 2^54` unsigned: `-2^53 <= bi <= 2^53`; zero is refused below.
        let b_shift = self.builder.ins().iadd_imm_s(bi, TWO_TO_53);
        let b_small =
            self.builder
                .ins()
                .icmp_imm_u(IntCC::UnsignedLessThanOrEqual, b_shift, 2 * TWO_TO_53);
        let b_nonzero = self.builder.ins().icmp_imm_s(IntCC::NotEqual, bi, 0);
        let a_back = self.builder.ins().fcvt_from_sint(types::F64, ai);
        let b_back = self.builder.ins().fcvt_from_sint(types::F64, bi);
        let a_exact = self.builder.ins().fcmp(FloatCC::Equal, a_back, a);
        let b_exact = self.builder.ins().fcmp(FloatCC::Equal, b_back, b);
        let ok = self.builder.ins().band(a_small, b_small);
        let ok = self.builder.ins().band(ok, b_nonzero);
        let ok = self.builder.ins().band(ok, a_exact);
        let ok = self.builder.ins().band(ok, b_exact);
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::F64);
        self.builder.set_cold_block(slow);
        self.builder.ins().brif(ok, fast, &[], slow, &[]);

        self.builder.switch_to_block(fast);
        let remainder = self.builder.ins().srem(ai, bi);
        let value = self.builder.ins().fcvt_from_sint(types::F64, remainder);
        self.builder.ins().jump(join, &[BlockArg::Value(value)]);

        self.builder.switch_to_block(slow);
        // Both are numbers, so the runtime's `%` answers a number and never throws.
        let boxed_a = self.box_f64(a);
        let boxed_b = self.box_f64(b);
        let call = self.builder.ins().call(helper, &[boxed_a, boxed_b]);
        let boxed = self.builder.inst_results(call)[0];
        let value = self.as_f64(boxed);
        self.builder.ins().jump(join, &[BlockArg::Value(value)]);

        self.builder.switch_to_block(join);
        Some(self.builder.block_params(join)[0])
    }

    fn unary(
        &mut self,
        op: UnaryOp,
        operand: ValueId,
        result: Option<ValueId>,
        int_result: bool,
    ) -> Option<ClifValue> {
        Some(match op {
            UnaryOp::Increment | UnaryOp::Decrement => {
                let delta = if op == UnaryOp::Increment { 1 } else { -1 };
                if int_result && self.is_int32(operand) {
                    let value = self.int32_of(operand);
                    let value = self.builder.ins().iadd_imm_s(value, delta);
                    self.define_i32(result, value)
                } else {
                    let value = self.f64_of(operand);
                    #[expect(clippy::cast_precision_loss, reason = "one")]
                    let one = self.builder.ins().f64const(delta as f64);
                    let value = self.builder.ins().fadd(value, one);
                    self.define_f64(result, value)
                }
            }
            UnaryOp::Negate => {
                if int_result && self.is_int32(operand) {
                    let value = self.int32_of(operand);
                    let value = self.builder.ins().ineg(value);
                    self.define_i32(result, value)
                } else {
                    let value = self.f64_of(operand);
                    let value = self.builder.ins().fneg(value);
                    self.define_f64(result, value)
                }
            }
            UnaryOp::BitNot => {
                let value = self.int32_conversion(operand);
                let value = self.builder.ins().bnot(value);
                self.define_i32(result, value)
            }
            // `ToNumber` and `ToNumeric` of a number are the number.
            UnaryOp::ToNumber | UnaryOp::ToNumeric => {
                if self.is_int32(operand) {
                    let value = self.int32_of(operand);
                    self.define_i32(result, value)
                } else {
                    let value = self.f64_of(operand);
                    self.define_f64(result, value)
                }
            }
            _ => return None,
        })
    }

    /// The machine condition a branch on `id` can test directly: a native comparison's, or a
    /// number's truth.
    pub(crate) fn raw_condition(&mut self, id: ValueId) -> Option<ClifValue> {
        if let Some((Repr::Condition, condition)) = self.unboxed.get(&id.index()).copied() {
            return Some(condition);
        }
        self.facts?;
        if self.is_number(id) {
            return Some(self.number_truthy(id));
        }
        if self.is_boolean(id) {
            return None;
        }
        Some(self.speculative_truth(id))
    }

    /// `ToBoolean` of an unproven value: a boolean or a number answered inline, anything else by
    /// the runtime's `crisol_truthy` in a cold block.
    pub(crate) fn speculative_truth(&mut self, id: ValueId) -> ClifValue {
        #[expect(clippy::cast_possible_wrap, reason = "bit patterns")]
        let boxed_true = crisol_value::Value::TRUE.to_bits() as i64;
        let value = self.value(id);
        let boolean = self.builder.create_block();
        let not_boolean = self.builder.create_block();
        let number = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I8);
        self.builder.set_cold_block(slow);
        // `false` and `true` differ in the low bit only.
        let either = self.builder.ins().bor_imm_s(value, 1);
        let is_boolean = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, either, boxed_true);
        self.builder
            .ins()
            .brif(is_boolean, boolean, &[], not_boolean, &[]);

        self.builder.switch_to_block(boolean);
        let truth = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, value, boxed_true);
        self.builder.ins().jump(join, &[BlockArg::Value(truth)]);

        self.builder.switch_to_block(not_boolean);
        let is_number = self.holds_number(value);
        self.builder.ins().brif(is_number, number, &[], slow, &[]);

        self.builder.switch_to_block(number);
        let float = self.as_f64(value);
        let zero = self.builder.ins().f64const(0.0);
        let truth = self
            .builder
            .ins()
            .fcmp(FloatCC::OrderedNotEqual, float, zero);
        self.builder.ins().jump(join, &[BlockArg::Value(truth)]);

        self.builder.switch_to_block(slow);
        let call = self.builder.ins().call(self.objects.truthy, &[value]);
        let answer = self.builder.inst_results(call)[0];
        let truth = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, answer, boxed_true);
        self.builder.ins().jump(join, &[BlockArg::Value(truth)]);

        self.builder.switch_to_block(join);
        self.builder.block_params(join)[0]
    }

    /// `ToBoolean` of a number, inline: true unless `+0`, `-0` or `NaN`.
    fn number_truthy(&mut self, id: ValueId) -> ClifValue {
        if self.is_int32(id) {
            let value = self.int32_of(id);
            return self.builder.ins().icmp_imm_s(IntCC::NotEqual, value, 0);
        }
        let value = self.f64_of(id);
        let zero = self.builder.ins().f64const(0.0);
        self.builder
            .ins()
            .fcmp(FloatCC::OrderedNotEqual, value, zero)
    }

    /// `Math.imul(a, b)`, `Math.sqrt(x)` and the rest of [`crate::INTRINSICS`] computed inline
    /// (D-479), when the callee is read as a property of that name and the arguments the
    /// intrinsic reads are numbers (int32s for `imul`).
    ///
    /// **Guarded on the code, not the object.** The callee must be a cell whose internal 0 is the
    /// built-in's own (`crisol_intrinsic_ids`): any function carrying it runs that built-in's code,
    /// whichever object holds it and in whichever realm, and none of these reads `this` or can
    /// throw on numbers. A replaced `Math.sqrt`, a proxy, a bound function or anything else takes
    /// the ordinary call. Only a function holds a number in internal 0 — `Heap::set_code` is its
    /// one writer (D-483) — so no wrapper or other object whose value the program chose can
    /// match. Arguments past the ones read are evaluated already and ignored, as the built-in
    /// ignores them.
    pub(crate) fn intrinsic_call(
        &mut self,
        callee_id: ValueId,
        this_id: ValueId,
        args: &[ValueId],
        site: Option<cranelift_codegen::ir::GlobalValue>,
    ) -> Option<ClifValue> {
        let position = *self.caches.intrinsics.get(&callee_id.index())?;
        let name = crate::INTRINSICS[position];
        let reads = match name {
            "imul" | "min" | "max" => 2,
            _ => 1,
        };
        // `min`/`max` of other than two arguments fold more (or fewer) values: not inlined.
        if args.len() < reads || (reads == 2 && name != "imul" && args.len() != 2) {
            return None;
        }
        let wanted = |this: &Self, id: ValueId| {
            if name == "imul" {
                this.is_int32(id)
            } else {
                this.is_number(id)
            }
        };
        if !args[..reads].iter().all(|arg| wanted(self, *arg)) {
            return None;
        }
        let callee = self.value(callee_id);
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I64);
        self.builder.set_cold_block(slow);
        self.intrinsic_check(callee, position, site, fast, slow);

        self.builder.switch_to_block(fast);
        let (boxed, _) = self.intrinsic_compute(crisol_ir::Intrinsic::ALL[position], args, None);
        self.builder.ins().jump(join, &[BlockArg::Value(boxed)]);

        self.builder.switch_to_block(slow);
        let this_value = self.value(this_id);
        let (argv, argc) = self.build_arguments(args);
        let undefined = self.undefined();
        let called = self.call_through(callee, this_value, undefined, argc, argv);
        self.builder.ins().jump(join, &[BlockArg::Value(called)]);

        self.builder.switch_to_block(join);
        Some(self.builder.block_params(join)[0])
    }

    /// Branches to `pass` when `callee` is the built-in at `position` of [`crate::INTRINSICS`], to
    /// `fail` otherwise (D-479). See [`Self::intrinsic_call`] for why the code is what is checked.
    fn intrinsic_check(
        &mut self,
        callee: ClifValue,
        position: usize,
        site: Option<cranelift_codegen::ir::GlobalValue>,
        pass: cranelift_codegen::ir::Block,
        fail: cranelift_codegen::ir::Block,
    ) {
        let flags = cranelift_codegen::ir::MemFlagsData::trusted();
        let tagged = self.builder.create_block();
        let found = self.builder.create_block();
        let inline = self.builder.create_block();

        // The site's word (D-487): a callee with the very bits of one found to be the built-in is
        // that function — a handle carries its cell's generation, so a cell freed and reused
        // never has the same bits — and a function's code never changes. Bits name a cell of one
        // heap, so only while the process has one runtime. Anything else is examined below.
        let examine = self.builder.create_block();
        if let Some(site) = site {
            let sole_runtime = self.builder.create_block();
            let sole_address = self
                .builder
                .ins()
                .symbol_value(self.pointer, self.caches.helpers.sole);
            let sole = self.builder.ins().load(types::I8, flags, sole_address, 0);
            self.builder
                .ins()
                .brif(sole, sole_runtime, &[], examine, &[]);
            self.builder.switch_to_block(sole_runtime);
            let record = self.builder.ins().symbol_value(self.pointer, site);
            let known = self.builder.ins().load(types::I64, flags, record, 0);
            let same = self.builder.ins().icmp(IntCC::Equal, known, callee);
            self.builder.ins().brif(same, pass, &[], examine, &[]);
            // A site's first call, or a callee that is not the built-in.
            self.builder.set_cold_block(examine);
        } else {
            self.builder.ins().jump(examine, &[]);
        }

        self.builder.switch_to_block(examine);
        let tag = self.builder.ins().ushr_imm_u(callee, 47);
        let is_object = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            tag,
            (0x7FFC_8000_0000_0000_u64 >> 47) as i64,
        );
        self.builder.ins().brif(is_object, tagged, &[], fail, &[]);

        self.builder.switch_to_block(tagged);
        let (chunk, cell) = self.chunk_and_cell(callee);
        self.builder.ins().brif(chunk, found, &[], fail, &[]);

        // Internals in the body (a count of one to five, not out of line), so internal 0 is the
        // body's last word, and no `CLOSURE` bit: a built-in, not a compiled closure (whose word
        // is a table index, never a built-in's). The layout byte is 0x01 to 0x05.
        self.builder.switch_to_block(found);
        let header = self.builder.ins().load(types::I64, flags, cell, 0);
        let layout = self.builder.ins().ushr_imm_u(header, 40);
        let layout = self.builder.ins().band_imm_u(layout, 0x8F);
        let less = self.builder.ins().iadd_imm_s(layout, -1);
        let in_body = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, less, 5);
        self.builder.ins().brif(in_body, inline, &[], fail, &[]);

        self.builder.switch_to_block(inline);
        let word = self.builder.ins().load(
            types::I64,
            flags,
            cell,
            i32::try_from(crisol_gc::cell::INTERNAL_ZERO_OFFSET).unwrap_or(i32::MAX),
        );
        let table = self
            .builder
            .ins()
            .symbol_value(self.pointer, self.caches.helpers.intrinsics);
        let expected = self.builder.ins().load(
            types::I64,
            flags,
            table,
            i32::try_from(8 * position).unwrap_or(i32::MAX),
        );
        let same = self.builder.ins().icmp(IntCC::Equal, word, expected);
        let found_builtin = self.builder.create_block();
        self.builder.ins().brif(same, found_builtin, &[], fail, &[]);

        // Remembered for the next call from this site, only while the process has one runtime
        // (as chain records are filled): the word then only ever holds bits of the first
        // runtime's heap, and a second runtime clears the flag before its thread runs any code,
        // so no other heap's bits are ever written and the reader's flag check is enough.
        self.builder.switch_to_block(found_builtin);
        if let Some(site) = site {
            let remember = self.builder.create_block();
            let sole_address = self
                .builder
                .ins()
                .symbol_value(self.pointer, self.caches.helpers.sole);
            let sole = self.builder.ins().load(types::I8, flags, sole_address, 0);
            self.builder.ins().brif(sole, remember, &[], pass, &[]);
            self.builder.switch_to_block(remember);
            let record = self.builder.ins().symbol_value(self.pointer, site);
            self.builder.ins().store(flags, callee, record, 0);
        }
        self.builder.ins().jump(pass, &[]);
    }

    /// The built-in `intrinsic` of `args`, which are numbers: its boxed answer, and the answer
    /// kept unboxed for `result` — an `i32` for `imul`, an `f64` for the rest.
    fn intrinsic_compute(
        &mut self,
        intrinsic: crisol_ir::Intrinsic,
        args: &[ValueId],
        result: Option<ValueId>,
    ) -> (ClifValue, Repr) {
        use crisol_ir::Intrinsic;
        if intrinsic == Intrinsic::Imul {
            let a = self.int32_conversion(args[0]);
            let b = self.int32_conversion(args[1]);
            let product = self.builder.ins().imul(a, b);
            return (self.define_i32(result, product), Repr::Int32);
        }
        let x = self.f64_of(args[0]);
        let value = match intrinsic {
            Intrinsic::Sqrt => self.builder.ins().sqrt(x),
            Intrinsic::Floor => self.builder.ins().floor(x),
            Intrinsic::Ceil => self.builder.ins().ceil(x),
            Intrinsic::Trunc => self.builder.ins().trunc(x),
            Intrinsic::Abs => self.builder.ins().fabs(x),
            // IEEE 754-2019 minimum and maximum: a NaN operand gives NaN, and -0 is below +0,
            // as `Math.min` and `Math.max` require.
            Intrinsic::Min => {
                let y = self.f64_of(args[1]);
                self.builder.ins().fmin(x, y)
            }
            _ => {
                let y = self.f64_of(args[1]);
                self.builder.ins().fmax(x, y)
            }
        };
        (self.define_f64(result, value), Repr::Float)
    }

    /// `IntrinsicGuard` (D-487): a condition, true when `callee` is the built-in `intrinsic` and
    /// every argument it reads holds a number.
    pub(crate) fn intrinsic_guard(
        &mut self,
        callee: ValueId,
        intrinsic: crisol_ir::Intrinsic,
        args: &[ValueId],
        site: Option<cranelift_codegen::ir::GlobalValue>,
        result: Option<ValueId>,
    ) -> ClifValue {
        let position = crisol_ir::Intrinsic::ALL
            .iter()
            .position(|known| *known == intrinsic)
            .unwrap_or(0);
        let callee = self.value(callee);
        let numbers = self.builder.create_block();
        let fail = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.append_block_param(join, types::I8);
        self.intrinsic_check(callee, position, site, numbers, fail);

        self.builder.switch_to_block(numbers);
        let all = self.all_numbers(args);
        self.builder.ins().jump(join, &[BlockArg::Value(all)]);

        self.builder.switch_to_block(fail);
        let no = self.builder.ins().iconst(types::I8, 0);
        self.builder.ins().jump(join, &[BlockArg::Value(no)]);

        self.builder.switch_to_block(join);
        let condition = self.builder.block_params(join)[0];
        if let Some(id) = result {
            self.unboxed
                .insert(id.index(), (Repr::Condition, condition));
        }
        self.box_condition(condition)
    }

    /// `Intrinsic` (D-487): the built-in computed on arguments its guard found to be numbers.
    pub(crate) fn intrinsic_value(
        &mut self,
        intrinsic: crisol_ir::Intrinsic,
        args: &[ValueId],
        result: Option<ValueId>,
    ) -> ClifValue {
        self.intrinsic_compute(intrinsic, args, result).0
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_limit_is_two_to_the_63() {
        assert_eq!(super::TWO_TO_63, 2f64.powi(63));
    }
}

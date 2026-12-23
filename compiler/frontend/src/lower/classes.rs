//! A derived constructor's `this` binding and `super` property references through a method's
//! `[[HomeObject]]` (D-430).
//!
//! **`this` in a derived constructor starts uninitialised.** Crisol still allocates the receiver up
//! front (D-243) and keeps it in the ordinary `this` slot, which is what `super(...)` hands the
//! parent. What the *program* sees as `this` is a second, hidden binding — [`DERIVED_THIS`] — that
//! holds the hole marker until `super(...)` returns and binds it. Reading it before then, returning
//! without having called `super`, and calling `super` a second time are each the `ReferenceError` the
//! specification's `[[ThisBindingStatus]]` gives. The binding is a cell only when an arrow inside the
//! constructor may read it or call `super`, so the common constructor pays one slot and no
//! allocation.
//!
//! **`super.x` reads through the home object.** Every method that names `super` captures the hidden
//! [`HOME`] binding — the prototype for an instance member, the constructor for a static one, the
//! literal for an object literal's method — and each access asks that object for its prototype when
//! the reference is made (`GetSuperBase`), so a prototype changed after definition is seen. The read
//! and write go to that base with the current `this` as receiver. `super(...)` finds its target the
//! same way: [`ACTIVE_CLASS`] is the constructor, whose prototype is the parent class now.

use std::collections::HashMap;

use crisol_ir::{
    BinaryOp, CompareOp, Constant, Function, FunctionId, Op, Terminator, Type, UnaryOp, ValueId,
};
use crisol_value::PropertyKey;
use oxc_ast::ast::Expression;

use super::{GEN_THIS_KEY, Lowering, PrivateKey, Scope};

/// The derived constructor's `this` as the program sees it: the hole until `super(...)` binds it.
pub(super) const DERIVED_THIS: &str = " dthis";
/// The `[[HomeObject]]` of the method being lowered — always a cell (see the module comment).
pub(super) const HOME: &str = " home";
/// The class constructor `super(...)` is called from — a cell, written once the constructor exists.
pub(super) const ACTIVE_CLASS: &str = " class";

/// The message of the `ReferenceError` for a derived constructor's `this` read before `super()`.
const THIS_UNBOUND: &str = "Must call super constructor in derived class before accessing 'this' or returning from derived constructor";
/// The message of the `ReferenceError` for a second `super()`.
const SUPER_TWICE: &str = "Super constructor may only be called once";

/// A `super` property reference, made: the `this` it is for, the home object's prototype when the
/// reference was made, and the key as evaluated (not yet `ToPropertyKey`ed).
#[derive(Clone, Copy)]
pub(super) struct SuperRef {
    pub(super) this: ValueId,
    pub(super) base: ValueId,
    pub(super) key: ValueId,
}

/// Which property a `super` member expression names.
pub(super) enum SuperKey<'e, 'a> {
    /// `super.name`.
    Named(&'e str),
    /// `super[expression]`.
    Computed(&'e Expression<'a>),
}

impl Lowering {
    /// Whether `this` here is a derived constructor's binding — in the constructor itself, or an
    /// arrow or inline `eval` inside it.
    pub(super) fn this_is_derived(&self) -> bool {
        let Some((function, _)) = self.binding_owner("this") else {
            return false;
        };
        self.scopes
            .iter()
            .any(|scope| scope.function == function && scope.returns_this)
    }

    /// The current `this`: in a derived constructor the binding `super()` initialises, a
    /// `ReferenceError` while it has not (D-430); in a generator body the caller's `this`, which the
    /// generator's frame keeps; elsewhere the incoming receiver.
    pub(super) fn this_value(&mut self) -> ValueId {
        if self.this_is_derived() {
            let slot = self.slot(DERIVED_THIS);
            let value = self.read(slot);
            self.derived_this_check(value, false);
            return value;
        }
        // A generator body's own `this` slot holds its frame (D-435), and so does that of every
        // arrow that captures it from there: the program's `this` is the one the frame keeps.
        let in_generator = self.binding_owner("this").is_some_and(|(function, _)| {
            self.scopes
                .iter()
                .any(|scope| scope.function == function && scope.generator.is_some())
        });
        let slot = self.slot("this");
        let this = self.read(slot);
        if in_generator || self.scope().generator.is_some() {
            return self.emit(
                Type::Unknown,
                Op::PropertyLoad {
                    object: this,
                    key: PropertyKey::new(GEN_THIS_KEY),
                },
            );
        }
        this
    }

    /// A `ReferenceError` when the derived `this` binding `value` is unbound (`twice` false: a read
    /// of `this`) or already bound (`twice` true: a second `super()`).
    fn derived_this_check(&mut self, value: ValueId, twice: bool) {
        let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
        let failed = self.emit(
            Type::Bool,
            Op::Compare {
                op: if twice {
                    CompareOp::StrictNotEqual
                } else {
                    CompareOp::StrictEqual
                },
                left: value,
                right: hole,
            },
        );
        let throw = self.new_block();
        let fine = self.new_block();
        self.terminate(Terminator::Branch {
            condition: failed,
            then_block: throw,
            then_args: Vec::new(),
            else_block: fine,
            else_args: Vec::new(),
        });
        self.switch_to(throw);
        let message = if twice { SUPER_TWICE } else { THIS_UNBOUND };
        let text = self.emit(
            Type::String,
            Op::Const(Constant::String(self.epilogue_message(message))),
        );
        let thrown = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::ThrowUninitialized,
                operand: text,
            },
        );
        self.propagate(thrown);
        if !self.scope().terminated {
            self.terminate(Terminator::Jump {
                target: fine,
                args: Vec::new(),
            });
        }
        self.switch_to(fine);
    }

    /// A class constructor's `[[Call]]`: a `TypeError` unless `new.target` is set (D-430).
    pub(super) fn require_new(&mut self) {
        let Some(slot) = self.new_target_slot() else {
            return;
        };
        let new_target = self.read(slot);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let called = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: new_target,
                right: undefined,
            },
        );
        let throw = self.new_block();
        let fine = self.new_block();
        self.terminate(Terminator::Branch {
            condition: called,
            then_block: throw,
            then_args: Vec::new(),
            else_block: fine,
            else_args: Vec::new(),
        });
        self.switch_to(throw);
        self.throw_type_error("Class constructor cannot be invoked without 'new'");
        if !self.scope().terminated {
            self.terminate(Terminator::Jump {
                target: fine,
                args: Vec::new(),
            });
        }
        self.switch_to(fine);
    }

    /// Declares a derived constructor's [`DERIVED_THIS`], unbound. A cell only when `shared` — an
    /// arrow inside may read or bind it.
    pub(super) fn declare_derived_this(&mut self, shared: bool) {
        let slot = self.declare(DERIVED_THIS);
        if shared {
            self.make_cell(slot);
        }
        let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
        self.write(slot, hole);
    }

    /// After `super(...)` answered `value` (D-430): a second call is a `ReferenceError` — the
    /// parent has run, as the specification orders it — otherwise `this` is now bound.
    pub(super) fn bind_derived_this(&mut self, value: ValueId) {
        if !self.this_is_derived() {
            return;
        }
        let slot = self.slot(DERIVED_THIS);
        let current = self.read(slot);
        self.derived_this_check(current, true);
        self.write(slot, value);
    }

    /// `GetSuperConstructor()`: the active class constructor's current `[[Prototype]]` — checked to
    /// be a constructor only after the arguments ([`Self::require_super_constructor`]).
    pub(super) fn super_constructor(&mut self) -> ValueId {
        let slot = self.slot(ACTIVE_CLASS);
        let active = self.read(slot);
        self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::SuperBase,
                operand: active,
            },
        )
    }

    /// `super(...)`'s `IsConstructor` test, once its arguments are evaluated: a `TypeError` for a
    /// parent that is not a constructor (`null`, after `Object.setPrototypeOf(C, null)`).
    pub(super) fn require_super_constructor(&mut self, callee: ValueId) -> ValueId {
        let checked = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::SuperConstructor,
                operand: callee,
            },
        );
        self.propagate(checked)
    }

    /// `GetSuperBase()`: the home object's prototype, now.
    fn super_base(&mut self) -> ValueId {
        let slot = self.slot(HOME);
        let home = self.read(slot);
        let base = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::SuperBase,
                operand: home,
            },
        );
        self.propagate(base)
    }

    /// Makes a `super` property reference, in the specification's order: the `this` binding (a
    /// `ReferenceError` before `super()`), the key expression, then the base.
    pub(super) fn super_reference(&mut self, key: &SuperKey<'_, '_>) -> SuperRef {
        let this = self.this_value();
        let (this, key) = match key {
            SuperKey::Named(name) => {
                let key = self.emit(
                    Type::String,
                    Op::Const(Constant::String((*name).to_owned())),
                );
                (this, key)
            }
            SuperKey::Computed(expression) => self.computed_key_after(this, expression),
        };
        let base = self.super_base();
        SuperRef { this, base, key }
    }

    /// `GetValue` of a `super` reference.
    pub(super) fn super_get(&mut self, reference: SuperRef) -> ValueId {
        let value = self.emit(
            Type::Unknown,
            Op::SuperLoad {
                base: reference.base,
                key: reference.key,
                receiver: reference.this,
            },
        );
        self.propagate(value)
    }

    /// `PutValue` of a `super` reference.
    pub(super) fn super_put(&mut self, reference: SuperRef, value: ValueId) {
        let outcome = self.emit(
            Type::Unknown,
            Op::SuperStore {
                base: reference.base,
                key: reference.key,
                value,
                receiver: reference.this,
                strict: self.strict,
            },
        );
        self.propagate(outcome);
    }

    /// A reference read and then written (`super.x += v`, `super[k]++`): its key is converted once,
    /// as the specification's `GetValue` replaces the reference's name with the property key.
    pub(super) fn super_reference_for_update(&mut self, key: &SuperKey<'_, '_>) -> SuperRef {
        let mut reference = self.super_reference(key);
        if matches!(key, SuperKey::Computed(_)) {
            let converted = self.emit(
                Type::Unknown,
                Op::Unary {
                    op: UnaryOp::ToPropertyKey,
                    operand: reference.key,
                },
            );
            reference.key = self.propagate(converted);
        }
        reference
    }

    /// Parks a reference's parts across a suspension, when the code between may suspend.
    pub(super) fn spill_super(&mut self, reference: SuperRef) -> [u32; 3] {
        [
            self.spill(reference.this),
            self.spill(reference.base),
            self.spill(reference.key),
        ]
    }

    /// Reads back what [`Self::spill_super`] parked.
    pub(super) fn reload_super(&mut self, slots: [u32; 3]) -> SuperRef {
        SuperRef {
            this: self.reload(slots[0]),
            base: self.reload(slots[1]),
            key: self.reload(slots[2]),
        }
    }

    /// Points `name` at `slot` in the current scope until [`Self::leave_names`], answering what it
    /// pointed at before — how a member is lowered against its class's home object.
    pub(super) fn enter_names(&mut self, names: &[(&str, u32)]) -> Vec<(String, Option<u32>)> {
        names
            .iter()
            .map(|(name, slot)| {
                let previous = self.scope_mut().slots.insert((*name).to_owned(), *slot);
                ((*name).to_owned(), previous)
            })
            .collect()
    }

    /// Undoes [`Self::enter_names`].
    pub(super) fn leave_names(&mut self, saved: Vec<(String, Option<u32>)>) {
        for (name, previous) in saved.into_iter().rev() {
            match previous {
                Some(slot) => {
                    self.scope_mut().slots.insert(name, slot);
                }
                None => {
                    self.scope_mut().slots.remove(&name);
                }
            }
        }
    }

    /// A fresh cell holding `value`, under a hidden name of its own — a class's or literal's home
    /// object, or its constructor — for [`Self::enter_names`] to point [`HOME`] or
    /// [`ACTIVE_CLASS`] at.
    pub(super) fn home_cell(&mut self, value: ValueId) -> u32 {
        let name = format!(" homecell{}", self.scope().next_slot);
        let slot = self.declare(&name);
        self.make_cell(slot);
        self.write(slot, value);
        slot
    }
}

impl Lowering {
    /// The getter or setter of an auto-accessor — `accessor x = v` (D-430): a method over the private
    /// storage field `storage` the class adds to each instance (or, `static`, to itself). The getter
    /// is `PrivateGet(this, storage)`, the setter `PrivateSet(this, storage, value)`; neither has a
    /// `[[Construct]]`.
    pub(super) fn auto_accessor(
        &mut self,
        js_name: &str,
        storage: &PrivateKey,
        setter: bool,
    ) -> ValueId {
        let index = self.functions.len();
        let mut function = Function::new(js_name);
        function.id = FunctionId(u32::try_from(index).unwrap_or(u32::MAX));
        function.js_name = js_name.to_owned();
        function.arity = u32::from(setter);
        let entry = function.entry;
        self.functions.push(function);
        self.scopes.push(Scope {
            function: index,
            current: entry,
            terminated: false,
            slots: HashMap::new(),
            next_slot: 0,
            captures: Vec::new(),
            cells: std::collections::HashSet::new(),
            breaks: Vec::new(),
            handlers: Vec::new(),
            continues: Vec::new(),
            generator: None,
            value_types: Vec::new(),
            finalizers: Vec::new(),
            labels: Vec::new(),
            predeclared: std::collections::HashSet::new(),
            mapped_aliases: HashMap::new(),
            returns_this: false,
        });
        let this_slot = self.declare("this");
        self.functions[index].this_slot = Some(this_slot);
        let value_slot = setter.then(|| self.declare(" value"));
        let this = self.read(this_slot);
        let name = self.private_name(storage);
        match value_slot {
            Some(slot) => {
                let value = self.read(slot);
                let stored = self.emit(
                    Type::Unknown,
                    Op::PrivateStore {
                        object: this,
                        name,
                        value,
                        add: false,
                    },
                );
                self.propagate(stored);
                self.terminate(Terminator::Return(None));
            }
            None => {
                let found = self.emit(
                    Type::Unknown,
                    Op::Binary {
                        op: BinaryOp::PrivateGet,
                        left: this,
                        right: name,
                    },
                );
                let found = self.propagate(found);
                self.terminate(Terminator::Return(Some(found)));
            }
        }
        let scope = self.scopes.pop().expect("just pushed");
        let names: Vec<String> = scope
            .captures
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        self.functions[index].captures = scope.captures.iter().map(|(_, slot)| *slot).collect();
        self.functions[index].parameters = value_slot.into_iter().collect();
        let id = FunctionId(u32::try_from(index).expect("functions fit in u32"));
        self.non_constructors.insert(id.0);
        self.close_over(id, &names)
    }
}

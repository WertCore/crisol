//! ECMAScript decorators (D-436): `@dec` on a class and on its methods, accessors, fields and
//! auto-accessors — static, private, or both.
//!
//! **The class is lowered as it always was; the decorators are applied to what it made.** A
//! decorated class evaluates its decorator expressions where the specification evaluates them —
//! the class's before its heritage, each element's before its key, in source order — and keeps
//! every method, accessor and key it defines. Once the members are in place, one call hands all of
//! it to the *decorator runtime* ([`HELPER`]), which builds the context objects, calls the
//! decorators in the specification's order (static methods and accessors, instance ones, static
//! fields, instance fields; each element's decorators innermost first; the class's last), checks
//! what they return, redefines the public members they replaced and answers an array:
//!
//! | index | holds |
//! |-------|-------|
//! | 0 | the class the program sees — a class decorator's replacement, or the class |
//! | 1 | the class's extra initialisers (`addInitializer` on a class decorator), run with the final class once the static elements have run |
//! | 2 | the static methods' and accessors' extra initialisers, run with the class before its static fields |
//! | 3 | the instance methods' and accessors' extra initialisers, run on each instance before its fields |
//! | 4 + 4i … | element *i*'s initialiser runner, its extra-initialiser runner, and its final function(s) |
//!
//! The array lives in a hidden cell of the class scope that the constructor and the static
//! initialiser capture; a decorated field's definition passes its initial value through its runner
//! and calls its extra initialisers once defined, and a private method or accessor's cell gets the
//! function the decorators left.
//!
//! **The runtime is JavaScript, lowered with the program** — as the module runtime is (D-411) — and
//! only into a program that decorates something: no runtime function, IR operation or symbol was
//! added, so a program without decorators compiles to exactly the code it did before. It is lowered
//! once per unit, in a scope of its own (its free names are the globals, whatever the program
//! declares around the class), and each decorated class evaluation calls its factory with the
//! intrinsics it needs (`TypeError`, `Object.defineProperty`, `Object.create`, `Reflect.apply`,
//! `Symbol`), which a unit with a decorator reads into a hidden binding **when it starts**, before
//! any of its code runs (D-438) — so a program that replaces one of those does not change how its
//! decorators are applied. `Symbol.metadata` is defined by the factory's first run when the realm
//! has none.

use std::collections::HashMap;

use crisol_ir::{CompareOp, Constant, FunctionId, Op, Terminator, Type, ValueId};
use oxc_allocator::Allocator;
use oxc_ast::ast::{Expression, Statement};
use oxc_parser::Parser;
use oxc_span::SourceType;

use super::{Held, Lowering, Scope, unparenthesized_reference};

/// The decorator runtime: a factory answering `apply(C, proto, hasParent, parent, members,
/// classDecorators, className, cell)`. A member is `[decorators, kind, isStatic, isPrivate, name, value,
/// setter, get, set, has]` (`get`/`set`/`has` only for a private element, whose access the lowering
/// builds as closures over the private name); decorators are `[receiver, decorator, …]` pairs in
/// source order. Prototype methods are never called on values the program can reach — a program's
/// `Array.prototype.push` or `Function.prototype.call` is not consulted.
const HELPER: &str = r#"(function (intrinsics) {
  "use strict";
  var TypeErrorConstructor = intrinsics[0];
  var defineProperty = intrinsics[1];
  var create = intrinsics[2];
  var call = intrinsics[3];
  var SymbolConstructor = intrinsics[4];
  var symbolMetadata = SymbolConstructor.metadata;
  if (symbolMetadata === undefined) {
    symbolMetadata = SymbolConstructor("Symbol.metadata");
    defineProperty(SymbolConstructor, "metadata", { value: symbolMetadata });
  }
  var kinds = ["field", "accessor", "method", "getter", "setter"];
  function fail(message) {
    throw new TypeErrorConstructor(message);
  }
  function checked(value, what) {
    if (value !== undefined && typeof value !== "function") {
      fail(what + " must be a function or undefined");
    }
    return value;
  }
  function append(list, value) {
    list[list.length] = value;
  }
  function runner(list, reversed) {
    return function (thisArg, value) {
      var count = list.length;
      for (var i = 0; i < count; i++) {
        var initializer = list[reversed ? count - 1 - i : i];
        value = call(initializer, thisArg, [value]);
      }
      return value;
    };
  }
  function extraRunner(list) {
    return function (thisArg) {
      for (var i = 0; i < list.length; i++) {
        call(list[i], thisArg, []);
      }
    };
  }
  function adder(state, list) {
    return function addInitializer(initializer) {
      if (state.done) {
        fail("addInitializer cannot be called once decoration has finished");
      }
      if (typeof initializer !== "function") {
        fail("An initializer must be a function");
      }
      append(list, initializer);
    };
  }
  function accessObject(member, kind, name) {
    var isPrivate = member[3];
    var access = {};
    if (kind !== 4) {
      access.get = isPrivate ? member[7] : function (object) {
        return object[name];
      };
    }
    if (kind < 2 || kind === 4) {
      access.set = isPrivate ? member[8] : function (object, value) {
        object[name] = value;
      };
    }
    access.has = isPrivate ? member[9] : function (object) {
      return name in object;
    };
    return access;
  }
  function decorate(member, target, isStatic, metadata, methodExtras, result, base) {
    var decorators = member[0];
    var kind = member[1];
    var isPrivate = member[3];
    var name = member[4];
    var value = member[5];
    var setter = member[6];
    var initializers = [];
    var extras = kind < 2 ? [] : methodExtras;
    for (var i = decorators.length - 2; i >= 0; i -= 2) {
      var state = { done: false };
      var context = {
        kind: kinds[kind],
        access: accessObject(member, kind, name),
        "static": isStatic,
        "private": isPrivate,
        name: name,
        addInitializer: adder(state, extras),
        metadata: metadata
      };
      var argument = kind === 1 ? { get: value, set: setter } : value;
      var returned = call(decorators[i + 1], decorators[i], [argument, context]);
      state.done = true;
      if (kind === 0) {
        if (checked(returned, "A field decorator's result") !== undefined) {
          append(initializers, returned);
        }
      } else if (kind === 1) {
        if (returned !== undefined) {
          if (returned === null || typeof returned !== "object") {
            fail("An accessor decorator must return an object or undefined");
          }
          var get = checked(returned.get, "An accessor decorator's get");
          var set = checked(returned.set, "An accessor decorator's set");
          var init = checked(returned.init, "An accessor decorator's init");
          if (get !== undefined) {
            value = get;
          }
          if (set !== undefined) {
            setter = set;
          }
          if (init !== undefined) {
            append(initializers, init);
          }
        }
      } else if (checked(returned, "A method decorator's result") !== undefined) {
        value = returned;
      }
    }
    if (!isPrivate && kind > 0) {
      var descriptor;
      if (kind === 1) {
        descriptor = { get: value, set: setter };
      } else if (kind === 2) {
        descriptor = { value: value };
      } else if (kind === 3) {
        descriptor = { get: value };
      } else {
        descriptor = { set: value };
      }
      defineProperty(target, name, descriptor);
    }
    if (kind < 2) {
      result[base] = runner(initializers, true);
      result[base + 1] = extraRunner(extras);
    }
    result[base + 2] = value;
    result[base + 3] = setter;
  }
  return function (C, proto, hasParent, parent, members, classDecorators, className, cell) {
    var parentMetadata = hasParent && parent !== null ? parent[symbolMetadata] : undefined;
    var metadata = create(parentMetadata === undefined || parentMetadata === null ? null : parentMetadata);
    var result = [C, undefined, undefined, undefined];
    var staticExtras = [];
    var protoExtras = [];
    for (var phase = 0; phase < 4; phase++) {
      var wantStatic = phase === 0 || phase === 2;
      var wantField = phase >= 2;
      for (var i = 0; i < members.length; i++) {
        var member = members[i];
        if (member === undefined || member[2] !== wantStatic || (member[1] === 0) !== wantField) {
          continue;
        }
        decorate(member, wantStatic ? C : proto, wantStatic, metadata,
          wantStatic ? staticExtras : protoExtras, result, 4 + 4 * i);
      }
    }
    result[2] = extraRunner(staticExtras);
    result[3] = extraRunner(protoExtras);
    // Published before the class decorators run: one may construct the class, whose fields then
    // need their initialisers.
    cell.value = result;
    var classExtras = [];
    var decorated = C;
    for (var j = classDecorators.length - 2; j >= 0; j -= 2) {
      var state = { done: false };
      var context = {
        kind: "class",
        name: className,
        addInitializer: adder(state, classExtras),
        metadata: metadata
      };
      var replaced = call(classDecorators[j + 1], classDecorators[j], [decorated, context]);
      state.done = true;
      if (checked(replaced, "A class decorator's result") !== undefined) {
        decorated = replaced;
      }
    }
    defineProperty(decorated, symbolMetadata, { configurable: true, enumerable: true, value: metadata });
    result[0] = decorated;
    result[1] = extraRunner(classExtras);
    return result;
  };
})"#;

/// Where the decorator runtime's answer puts the class the program sees (see the module comment).
pub(super) const RESULT_CLASS: u32 = 0;
/// … the class's extra initialisers.
pub(super) const RESULT_CLASS_EXTRAS: u32 = 1;
/// … the static methods' and accessors' extra initialisers.
pub(super) const RESULT_STATIC_EXTRAS: u32 = 2;
/// … the instance methods' and accessors' extra initialisers.
pub(super) const RESULT_PROTO_EXTRAS: u32 = 3;

/// The first of member `index`'s four entries in the runtime's answer: its initialiser runner; then
/// its extra-initialiser runner, its final function (a method, a getter, a setter, an
/// auto-accessor's getter) and an auto-accessor's final setter.
pub(super) fn member_base(index: usize) -> u32 {
    4 + 4 * u32::try_from(index).unwrap_or(u32::MAX / 8)
}

/// What a decorated element is, as the runtime numbers it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ElementKind {
    Field = 0,
    Accessor = 1,
    Method = 2,
    Getter = 3,
    Setter = 4,
}

/// A decorated element's name as the runtime is told it.
pub(super) enum DecoratedKey {
    /// A property name known from the source.
    Named(String),
    /// A computed key, already `ToPropertyKey`ed.
    Computed(Held),
    /// A private name: the runtime is told `#name` and handed access closures.
    Private,
}

/// One decorated class element, collected as the class body is evaluated (D-436).
pub(super) struct Decorated<'s, 'a> {
    /// The `[receiver, decorator, …]` array, evaluated before the element's key.
    pub(super) decorators: Held,
    pub(super) kind: ElementKind,
    pub(super) is_static: bool,
    /// The private name, for a private element.
    pub(super) private: Option<&'s oxc_ast::ast::PrivateIdentifier<'a>>,
    pub(super) key: DecoratedKey,
    /// The method, getter or setter — an auto-accessor's getter.
    pub(super) first: Option<Held>,
    /// An auto-accessor's setter.
    pub(super) second: Option<Held>,
}

/// Records what a decorated element made, at its index among the decorated elements; nothing for an
/// element without decorators (`evaluated` is `None`).
#[expect(clippy::too_many_arguments, reason = "the parts of one element")]
pub(super) fn record<'s, 'a>(
    members: &mut [Option<Decorated<'s, 'a>>],
    evaluated: Option<(usize, Held)>,
    kind: ElementKind,
    is_static: bool,
    private: Option<&'s oxc_ast::ast::PrivateIdentifier<'a>>,
    key: DecoratedKey,
    first: Option<Held>,
    second: Option<Held>,
) {
    if let Some((member, decorators)) = evaluated
        && let Some(entry) = members.get_mut(member)
    {
        *entry = Some(Decorated {
            decorators,
            kind,
            is_static,
            private,
            key,
            first,
            second,
        });
    }
}

/// The element kind a method definition is decorated as.
pub(super) fn method_kind(kind: oxc_ast::ast::MethodDefinitionKind) -> ElementKind {
    match kind {
        oxc_ast::ast::MethodDefinitionKind::Get => ElementKind::Getter,
        oxc_ast::ast::MethodDefinitionKind::Set => ElementKind::Setter,
        _ => ElementKind::Method,
    }
}

/// The hidden binding a unit with decorators keeps the decorator runtime's intrinsics in (D-438).
const DECORATOR_INTRINSICS: &str = " decorator intrinsics";

/// Whether any decorator is written anywhere in `program`.
pub(super) fn has_decorators(program: &oxc_ast::ast::Program<'_>) -> bool {
    use oxc_ast_visit::Visit;
    struct Find(bool);
    impl<'a> Visit<'a> for Find {
        fn visit_decorator(&mut self, _decorator: &oxc_ast::ast::Decorator<'a>) {
            self.0 = true;
        }
    }
    let mut find = Find(false);
    find.visit_program(program);
    find.0
}

/// Whether any decorator is written on `class` or one of its elements.
pub(super) fn class_is_decorated(class: &oxc_ast::ast::Class<'_>) -> bool {
    !class.decorators.is_empty()
        || class
            .body
            .body
            .iter()
            .any(|element| !element_decorators(element).is_empty())
}

/// The decorators written on one class element.
pub(super) fn element_decorators<'s, 'a>(
    element: &'s oxc_ast::ast::ClassElement<'a>,
) -> &'s [oxc_ast::ast::Decorator<'a>] {
    match element {
        oxc_ast::ast::ClassElement::MethodDefinition(method) => &method.decorators,
        oxc_ast::ast::ClassElement::PropertyDefinition(field) => &field.decorators,
        oxc_ast::ast::ClassElement::AccessorProperty(field) => &field.decorators,
        _ => &[],
    }
}

/// Each decorated element's index among the decorated elements, by its position in the body.
pub(super) fn member_indices(class: &oxc_ast::ast::Class<'_>) -> HashMap<usize, usize> {
    class
        .body
        .body
        .iter()
        .enumerate()
        .filter(|(_, element)| !element_decorators(element).is_empty())
        .enumerate()
        .map(|(member, (position, _))| (position, member))
        .collect()
}

impl Lowering {
    /// The decorator runtime's `apply` function, made for this class evaluation: the factory
    /// lowered once per unit, closed over nothing and called.
    pub(super) fn decorator_runtime(&mut self) -> ValueId {
        let id = match self.decorator_helper {
            Some(id) => id,
            None => {
                let id = self.lower_decorator_helper();
                self.decorator_helper = Some(id);
                id
            }
        };
        let factory = self.close_over(id, &[]);
        // The intrinsics the unit captured when it started (D-438); a unit that did not — the
        // pre-scan saw no decorator, which it always does — reads them now.
        let intrinsics = if self.resolves(DECORATOR_INTRINSICS) {
            let slot = self.slot(DECORATOR_INTRINSICS);
            self.read(slot)
        } else {
            self.read_decorator_intrinsics()
        };
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let apply = self.emit(
            Type::Unknown,
            Op::Call {
                callee: factory,
                this_value: undefined,
                args: vec![intrinsics],
            },
        );
        self.propagate(apply)
    }

    /// `[TypeError, Object.defineProperty, Object.create, Reflect.apply, Symbol]`, read from the
    /// globals now.
    fn read_decorator_intrinsics(&mut self) -> ValueId {
        let mut elements = Vec::with_capacity(5);
        for (global, property) in [
            ("TypeError", None),
            ("Object", Some("defineProperty")),
            ("Object", Some("create")),
            ("Reflect", Some("apply")),
            ("Symbol", None),
        ] {
            let value = self.emit(
                Type::Unknown,
                Op::GlobalLoad {
                    name: crisol_value::PropertyKey::new(global),
                },
            );
            let mut value = self.propagate(value);
            if let Some(property) = property {
                let loaded = self.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object: value,
                        key: crisol_value::PropertyKey::new(property),
                    },
                );
                value = self.propagate(loaded);
            }
            elements.push(value);
        }
        self.emit(Type::Object(None), Op::CreateArray { elements })
    }

    /// **The decorator runtime's intrinsics are captured when the unit starts** (D-438), before any
    /// of its code has run, into a hidden binding every decorated class reads — so a program that
    /// replaces `Object.defineProperty`, `Reflect.apply`, `TypeError` or `Symbol` does not change
    /// how decorators are applied. Emitted only into a unit that has a decorator.
    pub(super) fn capture_decorator_intrinsics(&mut self, program: &oxc_ast::ast::Program<'_>) {
        if !has_decorators(program) || self.resolves(DECORATOR_INTRINSICS) {
            return;
        }
        let intrinsics = self.read_decorator_intrinsics();
        let slot = self.declare(DECORATOR_INTRINSICS);
        self.write(slot, intrinsics);
    }

    /// Lowers [`HELPER`]'s factory as a function of its own, **in a scope of its own**: nothing the
    /// program has declared around the class — a local `Object`, a module import, a `with` object,
    /// the class's private names — is visible to it, so its free names are the globals.
    fn lower_decorator_helper(&mut self) -> FunctionId {
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, HELPER, SourceType::script()).parse();
        debug_assert!(
            parsed.diagnostics.is_empty(),
            "the decorator runtime parses"
        );
        let function = match parsed.program.body.as_slice() {
            [Statement::ExpressionStatement(statement)] => match &statement.expression {
                Expression::ParenthesizedExpression(inner) => match &inner.expression {
                    Expression::FunctionExpression(function) => Some(function),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        let Some(function) = function else {
            self.note("decorator runtime", 0);
            return FunctionId(0);
        };
        let current = self.scope().function;
        let block = self.scope().current;
        let scopes = std::mem::replace(
            &mut self.scopes,
            vec![Scope {
                function: current,
                current: block,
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
            }],
        );
        let shared = std::mem::replace(
            &mut self.shared,
            crate::escape::shared_variables(&parsed.program),
        );
        let strict = std::mem::replace(&mut self.strict, true);
        let module_imports = std::mem::take(&mut self.module_imports);
        let module_index = self.module_index.take();
        let with_scopes = std::mem::take(&mut self.with_scopes);
        let private_scopes = std::mem::take(&mut self.private_scopes);
        let eval_permits = std::mem::take(&mut self.eval_permits);
        let completion = self.completion.take();
        let pending_labels = std::mem::take(&mut self.pending_labels);
        let using_stacks = std::mem::take(&mut self.using_stacks);
        let class_name_key = self.class_name_key.take();
        let next_js_name = self.next_js_name.take();
        let dynamic_function = std::mem::replace(&mut self.dynamic_function, false);
        let derived = std::mem::replace(&mut self.derived_constructor_pending, false);
        let class_constructor = std::mem::replace(&mut self.class_constructor_pending, false);
        let method = std::mem::replace(&mut self.method_pending, false);
        // The runtime's functions are ranges of `HELPER`, not of the program: their source text
        // must be cut from it, or `toString` would read the program's text at the helper's offsets
        // (D-431, D-436).
        let was_text = self.source_text.replace(std::sync::Arc::from(HELPER));
        let was_pending = self.pending_source.take();

        let (id, captures) = self.lower_function(
            " decorators",
            &function.params,
            function.body.as_deref(),
            None,
            true,
            &[],
        );

        self.source_text = was_text;
        self.pending_source = was_pending;

        self.scopes = scopes;
        self.shared = shared;
        self.strict = strict;
        self.module_imports = module_imports;
        self.module_index = module_index;
        self.with_scopes = with_scopes;
        self.private_scopes = private_scopes;
        self.eval_permits = eval_permits;
        self.completion = completion;
        self.pending_labels = pending_labels;
        self.using_stacks = using_stacks;
        self.class_name_key = class_name_key;
        self.next_js_name = next_js_name;
        self.dynamic_function = dynamic_function;
        self.derived_constructor_pending = derived;
        self.class_constructor_pending = class_constructor;
        self.method_pending = method;
        if !captures.is_empty() {
            self.note("decorator runtime", 0);
        }
        id
    }

    /// Evaluates a decorator list, in source order, into a `[receiver, decorator, …]` array: `@a.b`
    /// and `@a.#b` keep `a` as the receiver the decorator is called with, as a method call would;
    /// any other form — `@f`, `@f(x)`, `@(e)` — is called with `undefined`.
    pub(super) fn decorator_list(
        &mut self,
        decorators: &[oxc_ast::ast::Decorator<'_>],
        suspends: bool,
    ) -> Held {
        let mut pairs = Vec::with_capacity(decorators.len() * 2);
        for decorator in decorators {
            let (receiver, function) = match unparenthesized_reference(&decorator.expression) {
                Expression::StaticMemberExpression(member)
                    if !matches!(member.object, Expression::Super(_)) =>
                {
                    let object = self.value_expression(&member.object);
                    let function = self.emit(
                        Type::Unknown,
                        Op::PropertyLoad {
                            object,
                            key: crisol_value::PropertyKey::new(member.property.name.as_str()),
                        },
                    );
                    (object, self.propagate(function))
                }
                Expression::ComputedMemberExpression(member)
                    if !matches!(member.object, Expression::Super(_)) =>
                {
                    let object = self.value_expression(&member.object);
                    let object_held = self.hold(object, suspends);
                    let key = self.value_expression(&member.expression);
                    let object = self.fetch(object_held);
                    let function = self.emit(Type::Unknown, Op::ComputedLoad { object, key });
                    (object, self.propagate(function))
                }
                Expression::PrivateFieldExpression(member) => {
                    let object = self.value_expression(&member.object);
                    (object, self.private_get(object, &member.field))
                }
                other => {
                    let function = self.value_expression(other);
                    let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                    (undefined, function)
                }
            };
            let receiver = self.hold(receiver, suspends);
            let function = self.hold(function, suspends);
            pairs.push(receiver);
            pairs.push(function);
        }
        let elements = pairs.into_iter().map(|held| self.fetch(held)).collect();
        let array = self.emit(Type::Object(None), Op::CreateArray { elements });
        self.hold(array, suspends)
    }

    /// The closures through which a private element's decorators reach it — `context.access`'s
    /// `get`, `set` and `has` — as the runtime expects them for `kind`: `get` for all but a setter,
    /// `set` for a field, an auto-accessor or a setter, `has` always. Each is lowered here, inside
    /// the class, so it closes over the class's private name; `get` and `set` are `PrivateGet` and
    /// `PrivateSet` (brand-checked; a method's `get` answers the method), `has` is `#x in o`.
    pub(super) fn private_access(
        &mut self,
        field: &oxc_ast::ast::PrivateIdentifier<'_>,
        kind: ElementKind,
    ) -> [ValueId; 3] {
        let name = field.name.as_str();
        let get = if kind == ElementKind::Setter {
            self.emit(Type::Undefined, Op::Const(Constant::Undefined))
        } else {
            self.synthesized_function(&format!("get #{name}"), 1, |this, parameters| {
                let object = this.read(parameters[0]);
                let value = this.private_get(object, field);
                if !this.scope().terminated {
                    this.terminate(Terminator::Return(Some(value)));
                }
            })
        };
        let set = if matches!(
            kind,
            ElementKind::Field | ElementKind::Accessor | ElementKind::Setter
        ) {
            self.synthesized_function(&format!("set #{name}"), 2, |this, parameters| {
                let object = this.read(parameters[0]);
                let value = this.read(parameters[1]);
                this.private_set(object, field, value);
                if !this.scope().terminated {
                    this.terminate(Terminator::Return(None));
                }
            })
        } else {
            self.emit(Type::Undefined, Op::Const(Constant::Undefined))
        };
        let has = self.synthesized_function(&format!("has #{name}"), 1, |this, parameters| {
            let object = this.read(parameters[0]);
            let found = this.private_in(field, object);
            if !this.scope().terminated {
                this.terminate(Terminator::Return(Some(found)));
            }
        });
        [get, set, has]
    }

    /// A strict, non-constructor function the lowering writes itself: `arity` plain parameters, the
    /// body emitted by `body` (which terminates it), closed over whatever the body names.
    fn synthesized_function(
        &mut self,
        js_name: &str,
        arity: u32,
        body: impl FnOnce(&mut Self, &[u32]),
    ) -> ValueId {
        let index = self.functions.len();
        let mut function = crisol_ir::Function::new(js_name);
        function.id = FunctionId(u32::try_from(index).unwrap_or(u32::MAX));
        function.js_name = js_name.to_owned();
        function.arity = arity;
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
        let parameters: Vec<u32> = (0..arity)
            .map(|position| self.declare(&format!(" p{position}")))
            .collect();
        body(self, &parameters);
        if !self.scope().terminated {
            self.terminate(Terminator::Return(None));
        }
        let scope = self.scopes.pop().expect("just pushed");
        let names: Vec<String> = scope
            .captures
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        self.functions[index].captures = scope.captures.iter().map(|(_, slot)| *slot).collect();
        self.functions[index].parameters = parameters;
        let id = FunctionId(u32::try_from(index).expect("functions fit in u32"));
        self.non_constructors.insert(id.0);
        self.close_over(id, &names)
    }

    /// Builds the runtime's member records and calls it (D-436), once the class's members are all
    /// in place. Answers the runtime's array, already stored in the class's decoration cell.
    #[expect(
        clippy::too_many_arguments,
        reason = "the parts of one class evaluation"
    )]
    pub(super) fn apply_decorators(
        &mut self,
        runtime: Held,
        class_decorators: Held,
        constructor: ValueId,
        prototype: ValueId,
        parent: Option<Held>,
        members: &[Option<Decorated<'_, '_>>],
        class_name: &str,
        cell: u32,
    ) -> ValueId {
        let mut records = Vec::with_capacity(members.len());
        for member in members {
            let Some(member) = member else {
                records.push(self.emit(Type::Undefined, Op::Const(Constant::Undefined)));
                continue;
            };
            let decorators = self.fetch(member.decorators);
            let kind = self.emit(
                Type::Number,
                Op::Const(Constant::Number(f64::from(member.kind as u8))),
            );
            let is_static = self.emit(Type::Bool, Op::Const(Constant::Bool(member.is_static)));
            let is_private = self.emit(
                Type::Bool,
                Op::Const(Constant::Bool(member.private.is_some())),
            );
            let name = match (&member.key, member.private) {
                (_, Some(field)) => self.emit(
                    Type::String,
                    Op::Const(Constant::String(format!("#{}", field.name))),
                ),
                (DecoratedKey::Named(name), None) => {
                    self.emit(Type::String, Op::Const(Constant::String(name.clone())))
                }
                (DecoratedKey::Computed(key), None) => self.fetch(*key),
                (DecoratedKey::Private, None) => {
                    self.emit(Type::Undefined, Op::Const(Constant::Undefined))
                }
            };
            let mut values = Vec::with_capacity(2);
            for held in [member.first, member.second] {
                values.push(match held {
                    Some(held) => self.fetch(held),
                    None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
                });
            }
            let access = match member.private {
                Some(field) => self.private_access(field, member.kind),
                None => {
                    let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                    [undefined; 3]
                }
            };
            let mut elements = vec![decorators, kind, is_static, is_private, name];
            elements.extend(values);
            elements.extend(access);
            records.push(self.emit(Type::Object(None), Op::CreateArray { elements }));
        }
        let members = self.emit(Type::Object(None), Op::CreateArray { elements: records });
        let (has_parent, parent) = match parent {
            Some(parent) => (true, self.fetch(parent)),
            None => (
                false,
                self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
            ),
        };
        let has_parent = self.emit(Type::Bool, Op::Const(Constant::Bool(has_parent)));
        let class_decorators = self.fetch(class_decorators);
        let class_name = self.emit(
            Type::String,
            Op::Const(Constant::String(class_name.to_owned())),
        );
        let cell_object = self.cell_object(cell);
        let apply = self.fetch(runtime);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let result = self.emit(
            Type::Object(None),
            Op::Call {
                callee: apply,
                this_value: undefined,
                args: vec![
                    constructor,
                    prototype,
                    has_parent,
                    parent,
                    members,
                    class_decorators,
                    class_name,
                    cell_object,
                ],
            },
        );
        let result = self.propagate(result);
        self.write(cell, result);
        result
    }

    /// The cell object itself behind the cell slot `slot` (not its value), so the runtime can
    /// publish into it — from the generator's frame for a generator local, as a capture reads it.
    fn cell_object(&mut self, slot: u32) -> ValueId {
        if let Some(key) = self.gen_local_key(slot) {
            let this_slot = self.this_slot();
            let this = self.emit(Type::Unknown, Op::Load { slot: this_slot });
            return self.emit(
                Type::Unknown,
                Op::PropertyLoad {
                    object: this,
                    key: crisol_value::PropertyKey::new(&key),
                },
            );
        }
        self.emit(Type::Unknown, Op::Load { slot })
    }

    /// Entry `index` of the runtime's answer `result`.
    pub(super) fn decoration_entry(&mut self, result: ValueId, index: u32) -> ValueId {
        let key = self.emit(Type::Number, Op::Const(Constant::Number(f64::from(index))));
        self.emit(
            Type::Unknown,
            Op::ComputedLoad {
                object: result,
                key,
            },
        )
    }

    /// Calls entry `index` of the decoration array held in the cell `cell_name` with `args`, from a
    /// constructor or static initialiser — skipped when the array is not there yet, which only a
    /// decorator constructing its own class mid-decoration can see. Answers the call's result, or
    /// `fallback` when skipped.
    pub(super) fn call_decoration(
        &mut self,
        cell_name: &str,
        index: u32,
        args: Vec<ValueId>,
        fallback: ValueId,
    ) -> ValueId {
        let result_slot = self.temporary();
        self.emit_effect(Op::Store {
            slot: result_slot,
            value: fallback,
        });
        let slot = self.slot(cell_name);
        let decorations = self.read(slot);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let missing = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: decorations,
                right: undefined,
            },
        );
        let run = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: missing,
            then_block: join,
            then_args: Vec::new(),
            else_block: run,
            else_args: Vec::new(),
        });
        self.switch_to(run);
        let callee = self.decoration_entry(decorations, index);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let called = self.emit(
            Type::Unknown,
            Op::Call {
                callee,
                this_value: undefined,
                args,
            },
        );
        let called = self.propagate(called);
        self.emit_effect(Op::Store {
            slot: result_slot,
            value: called,
        });
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
        self.emit(Type::Unknown, Op::Load { slot: result_slot })
    }
}

//! The text dump.
//!
//! §M11's acceptance asks that this be "stable and reviewable", which is two requirements and
//! the second is the harder one. Reviewable means a person reading a diff of two dumps can see
//! what an optimisation did, so every line carries its own context: a value's type is printed
//! at its definition rather than looked up, and a safepoint's live set is printed inline rather
//! than in a table somewhere else. The dump is wider for it, and a diff of it is readable
//! without the rest of the file.
//!
//! Stable means the output depends only on the function, never on iteration order of a hash
//! map or on an address. Everything printed here comes from a `Vec`.

use std::fmt;

use crate::{Block, BlockId, Constant, Function, Instruction, Op, Terminator, Type};

impl fmt::Display for Function {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "function {}", self.name)?;
        if !self.parameters.is_empty() {
            let slots: Vec<String> = self.parameters.iter().map(|s| format!("${s}")).collect();
            write!(f, "({})", slots.join(", "))?;
        }
        if !self.captures.is_empty() {
            // Printed separately from the parameters because they arrive by a different route
            // — a parameter comes from the call site, a capture from the closure.
            let slots: Vec<String> = self.captures.iter().map(|s| format!("${s}")).collect();
            write!(f, " captures [{}]", slots.join(", "))?;
        }
        if self.mapped_parameters != 0 {
            // A mapped `arguments` object (D-399): the parameters live on it, not in their slots.
            write!(f, " mapped-arguments {}", self.mapped_parameters)?;
        }
        writeln!(f, " {{")?;
        for (raw, block) in self.blocks.iter().enumerate() {
            let id = BlockId(u32::try_from(raw).unwrap_or(u32::MAX));
            write_block(f, id, block, id == self.entry)?;
        }
        writeln!(f, "}}")
    }
}

fn write_block(
    f: &mut fmt::Formatter<'_>,
    id: BlockId,
    block: &Block,
    is_entry: bool,
) -> fmt::Result {
    write!(f, "{id}")?;
    if !block.params.is_empty() {
        let params: Vec<String> = block
            .params
            .iter()
            .map(|(value, ty)| format!("{value}: {ty}"))
            .collect();
        write!(f, "({})", params.join(", "))?;
    }
    write!(f, ":")?;
    if is_entry {
        // Marked rather than assumed to be block zero: a pass that reorders blocks should not
        // silently change which one runs first.
        write!(f, "  ; entry")?;
    }
    writeln!(f)?;

    for instruction in &block.instructions {
        write_instruction(f, instruction)?;
    }
    write_terminator(f, &block.terminator)
}

fn write_instruction(f: &mut fmt::Formatter<'_>, instruction: &Instruction) -> fmt::Result {
    write!(f, "    ")?;
    if let Some(result) = instruction.result {
        write!(f, "{result}: {} = ", instruction.ty)?;
    }
    write_op(f, &instruction.op)?;
    if let Some(safepoint) = &instruction.safepoint {
        let live: Vec<String> = safepoint.live.iter().map(ToString::to_string).collect();
        write!(f, "  ; safepoint [{}]", live.join(", "))?;
    }
    writeln!(f)
}

fn write_op(f: &mut fmt::Formatter<'_>, op: &Op) -> fmt::Result {
    match op {
        Op::Const(constant) => write!(f, "const {}", Literal(constant)),
        Op::Load { slot } => write!(f, "load ${slot}"),
        Op::Store { slot, value } => write!(f, "store ${slot}, {value}"),
        Op::Call {
            callee,
            this_value,
            args,
        } => {
            let args: Vec<String> = args.iter().map(ToString::to_string).collect();
            // The receiver is printed first and marked, so a call that lost one is visible in
            // a diff rather than needing to be counted out of the argument list.
            write!(
                f,
                "call {callee}(this={this_value}{}{})",
                if args.is_empty() { "" } else { ", " },
                args.join(", ")
            )
        }
        Op::SuperCall {
            callee,
            this_value,
            new_target,
            args,
        } => {
            let args: Vec<String> = args.iter().map(ToString::to_string).collect();
            write!(
                f,
                "super-call {callee}(this={this_value}, new.target={new_target}{}{})",
                if args.is_empty() { "" } else { ", " },
                args.join(", ")
            )
        }
        Op::CallSpread {
            callee,
            this_value,
            arguments,
        } => write!(f, "call {callee}(this={this_value}, ...{arguments})"),
        Op::SuperCallSpread {
            callee,
            this_value,
            new_target,
            arguments,
        } => write!(
            f,
            "super-call {callee}(this={this_value}, new.target={new_target}, ...{arguments})"
        ),
        // Quoted, because a property name is an arbitrary string: `obj[""]` and
        // `obj["a b"]` are both legal, and an unquoted dump of either is ambiguous exactly
        // where someone is squinting at it to work out what went wrong.
        Op::HideMembers {
            object,
            lock_prototype,
        } => write!(
            f,
            "hide-members {object} (lock prototype: {lock_prototype})"
        ),
        Op::PropertyLoad { object, key } => write!(f, "get {object}.{key:?}"),
        // A strict store is marked and a sloppy one is printed as it always was, so the flag is
        // visible exactly where it changes what the store does (D-385).
        Op::PropertyStore {
            object,
            key,
            value,
            strict,
        } => write!(f, "set{} {object}.{key:?} = {value}", strict_mark(*strict)),
        Op::PrecompiledDynamic {
            kind,
            entry,
            arguments,
        } => write!(f, "precompiled-dynamic#{kind} {entry}(...{arguments})"),
        Op::PropertyDefine { object, key, value } => {
            write!(f, "define {object}.{key:?} = {value}")
        }
        Op::ComputedDefine { object, key, value } => write!(f, "define {object}[{key}] = {value}"),
        Op::PrivateStore {
            object,
            name,
            value,
            add,
        } => {
            let verb = if *add { "private-add" } else { "private-set" };
            write!(f, "{verb} {object}[{name}] = {value}")
        }
        Op::DefineAccessor {
            object,
            key,
            getter,
            setter,
        } => write!(f, "accessor {object}.{key:?} get {getter} set {setter}"),
        Op::ComputedDefineAccessor {
            object,
            key,
            getter,
            setter,
        } => write!(f, "accessor {object}[{key}] get {getter} set {setter}"),
        Op::ComputedLoad { object, key } => write!(f, "get {object}[{key}]"),
        Op::Delete {
            object,
            key,
            strict,
        } => write!(f, "delete{} {object}[{key}]", strict_mark(*strict)),
        Op::Enumerate { object } => write!(f, "enumerate {object}"),
        Op::Iterate { object } => write!(f, "iterate {object}"),
        Op::IterateOpen { object } => write!(f, "iterate_open {object}"),
        Op::FunctionKind { closure, kind } => write!(f, "function_kind {closure}, {kind}"),
        Op::IterateStep { record, index } => write!(f, "iterate_step {record}, {index}"),
        Op::IterateStepEntry { record, index } => {
            write!(f, "iterate_step_entry {record}, {index}")
        }
        Op::EntryPart { part } => write!(f, "entry_part {part}"),
        Op::IterateClose { record, suppress } => {
            write!(f, "iterate_close {record}, suppress={suppress}")
        }
        Op::ArrayInitialize {
            array,
            index,
            value,
        } => write!(f, "initialize {array}[{index}], {value}"),
        Op::ArrayExtend {
            array,
            value,
            spread,
        } => {
            if *spread {
                write!(f, "extend {array}, ...{value}")
            } else {
                write!(f, "extend {array}, {value}")
            }
        }
        Op::ObjectExtend { object, source } => write!(f, "extend {object}, ...{source}"),
        Op::ObjectRest {
            object,
            source,
            excluded,
        } => write!(f, "rest {object}, ...{source} except {excluded}"),
        Op::CreateRegExp {
            source,
            flags,
            escaped,
        } => {
            write!(f, "regexp /{source}/{flags}")?;
            if *escaped {
                write!(f, " escaped")?;
            }
            Ok(())
        }
        Op::ComputedStore {
            object,
            key,
            value,
            strict,
        } => write!(f, "set{} {object}[{key}] = {value}", strict_mark(*strict)),
        Op::SuperLoad {
            base,
            key,
            receiver,
        } => write!(f, "super-get {base}[{key}] this={receiver}"),
        Op::SuperStore {
            base,
            key,
            value,
            receiver,
            strict,
        } => write!(
            f,
            "super-set{} {base}[{key}] = {value} this={receiver}",
            strict_mark(*strict)
        ),
        Op::SetPrototype { object, prototype } => {
            write!(f, "set-prototype {object} <- {prototype}")
        }
        Op::ParamGet { arguments, index } => write!(f, "param-get {arguments}#{index}"),
        Op::ParamSet {
            arguments,
            index,
            value,
        } => write!(f, "param-set {arguments}#{index} = {value}"),
        Op::NameClosure {
            closure,
            name,
            length,
        } => {
            write!(f, "name-closure {closure} name={name} length={length}")
        }
        Op::NameComputed { closure, key } => {
            write!(f, "name-computed {closure} key={key}")
        }
        Op::MakeGenerator { body, this_value } => {
            write!(f, "make-generator {body} this={this_value}")
        }
        Op::CreateObject { shape } => write!(f, "object #{}", shape.local()),
        Op::CellCreate => write!(f, "cell"),
        Op::CellLoad { cell } => write!(f, "cell.load {cell}"),
        Op::CellStore { cell, value } => write!(f, "cell.store {cell}, {value}"),
        Op::InlineGuard {
            callee,
            function,
            receiver,
        } => {
            write!(f, "inline-guard")?;
            if let Some(callee) = callee {
                write!(f, " {callee}")?;
            }
            write!(f, " @{}", function.index())?;
            if let Some(receiver) = receiver {
                write!(f, " this={receiver}")?;
            }
            Ok(())
        }
        Op::IntrinsicGuard {
            callee,
            intrinsic,
            args,
        } => {
            write!(f, "intrinsic-guard {callee} Math.{}(", intrinsic.name())?;
            for (position, arg) in args.iter().enumerate() {
                if position > 0 {
                    write!(f, ", ")?;
                }
                write!(f, "{arg}")?;
            }
            write!(f, ")")
        }
        Op::Intrinsic { intrinsic, args } => {
            write!(f, "Math.{}(", intrinsic.name())?;
            for (position, arg) in args.iter().enumerate() {
                if position > 0 {
                    write!(f, ", ")?;
                }
                write!(f, "{arg}")?;
            }
            write!(f, ")")
        }
        Op::ClosureCapture {
            closure,
            function,
            index,
        } => write!(
            f,
            "closure.capture {closure} @{} #{index}",
            function.index()
        ),
        Op::GetterOf { object, key } => write!(f, "getter-of {object}.{key:?}"),
        Op::ConstructThis { callee } => write!(f, "construct-this {callee}"),
        Op::ConstructResult {
            this_value,
            returned,
        } => write!(f, "construct-result {this_value}, {returned}"),
        Op::CaughtValue => write!(f, "caught"),
        Op::GlobalLoad { name } => write!(f, "global {name:?}"),
        Op::GlobalLoadOptional { name } => write!(f, "global? {name:?}"),
        Op::WithHas { object, name } => write!(f, "with-has {object} {name:?}"),
        Op::GlobalStore {
            name,
            value,
            strict,
            resolved,
        } => {
            let mode = if *strict { ".strict" } else { "" };
            write!(f, "set-global{mode} {name:?} = {value}")?;
            match resolved {
                Some(shape) => write!(f, " resolved-at {shape}"),
                None => Ok(()),
            }
        }
        Op::BindGlobal {
            name,
            cell,
            function,
            eval,
        } => {
            let kind = if *function { "function" } else { "var" };
            let mode = if *eval { ".eval" } else { "" };
            write!(f, "bind-global.{kind}{mode} {name:?} = {cell}")
        }
        Op::Construct { callee, args } => {
            let args: Vec<String> = args.iter().map(ToString::to_string).collect();
            write!(f, "new {callee}({})", args.join(", "))
        }
        Op::CreateArray { elements } => {
            let elements: Vec<String> = elements.iter().map(ToString::to_string).collect();
            write!(f, "array [{}]", elements.join(", "))
        }
        Op::CreateLiteral { keys, values } => {
            let fields: Vec<String> = keys
                .iter()
                .zip(values)
                .map(|(key, value)| format!("{:?}: {value}", key.as_str()))
                .collect();
            write!(f, "literal {{{}}}", fields.join(", "))
        }
        Op::CreateConstantArray { elements } => {
            write!(f, "array.table ")?;
            table(f, elements)
        }
        Op::Closure {
            function,
            captures,
            constructor,
            ..
        } => {
            let captures: Vec<String> = captures.iter().map(ToString::to_string).collect();
            let kind = if *constructor { "" } else { " non-constructor" };
            write!(f, "closure @{} [{}]{kind}", function.0, captures.join(", "))
        }
        Op::Await { value } => write!(f, "await {value}"),
        Op::Compare { op, left, right } => write!(f, "{} {left}, {right}", CompareName(*op)),
        Op::Binary { op, left, right } => write!(f, "{} {left}, {right}", op.symbol()),
        Op::Unary { op, operand } => write!(f, "{} {operand}", op.symbol()),
    }
}

fn write_terminator(f: &mut fmt::Formatter<'_>, terminator: &Terminator) -> fmt::Result {
    match terminator {
        Terminator::Jump { target, args } => {
            write!(f, "    jump {target}")?;
            write_args(f, args)?;
            writeln!(f)
        }
        Terminator::Branch {
            condition,
            then_block,
            then_args,
            else_block,
            else_args,
        } => {
            write!(f, "    branch {condition} -> {then_block}")?;
            write_args(f, then_args)?;
            write!(f, ", {else_block}")?;
            write_args(f, else_args)?;
            writeln!(f)
        }
        Terminator::Return(None) => writeln!(f, "    return"),
        Terminator::Return(Some(value)) => writeln!(f, "    return {value}"),
        Terminator::Throw(value) => writeln!(f, "    throw {value}"),
    }
}

fn write_args(f: &mut fmt::Formatter<'_>, args: &[crate::ValueId]) -> fmt::Result {
    if args.is_empty() {
        return Ok(());
    }
    let args: Vec<String> = args.iter().map(ToString::to_string).collect();
    write!(f, "({})", args.join(", "))
}

/// A constant array literal's elements (D-449), nested arrays in brackets.
fn table(f: &mut fmt::Formatter<'_>, elements: &[crate::TableElement]) -> fmt::Result {
    f.write_str("[")?;
    for (index, element) in elements.iter().enumerate() {
        if index > 0 {
            f.write_str(", ")?;
        }
        match element {
            crate::TableElement::Constant(constant) => write!(f, "{}", Literal(constant))?,
            crate::TableElement::Array(inner) => table(f, inner)?,
        }
    }
    f.write_str("]")
}

/// A constant, printed so it can be read back unambiguously.
struct Literal<'a>(&'a Constant);

impl fmt::Display for Literal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Constant::Undefined => f.write_str("undefined"),
            Constant::Empty => f.write_str("empty"),
            Constant::Null => f.write_str("null"),
            Constant::Bool(value) => write!(f, "{value}"),
            // `{:?}` rather than `{}` so that a whole number prints as `1.0` and not `1`. The
            // dump is read by people deciding whether a value is a double, and JavaScript
            // having only one number type is exactly what makes that worth being explicit
            // about.
            Constant::Number(value) => write!(f, "{value:?}"),
            Constant::String(value) => write!(f, "{value:?}"),
            Constant::EscapedString(value) => write!(f, "wtf16{value:?}"),
            Constant::BigInt(digits) => write!(f, "{digits}n"),
        }
    }
}

struct CompareName(crate::CompareOp);

impl fmt::Display for CompareName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use crate::CompareOp as C;
        f.write_str(match self.0 {
            C::StrictEqual => "eq",
            C::StrictNotEqual => "ne",
            C::Less => "lt",
            C::LessEqual => "le",
            C::Greater => "gt",
            C::GreaterEqual => "ge",
        })
    }
}

/// So `Type` prints the same way in a dump as in an error.
const _: fn() = || {
    fn assert_display<T: fmt::Display>() {}
    assert_display::<Type>();
};

/// The suffix a strict store or `delete` is printed with — nothing for sloppy code.
const fn strict_mark(strict: bool) -> &'static str {
    if strict { ".strict" } else { "" }
}

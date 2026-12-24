//! Lowering JavaScript to [`crisol_ir`].
//!
//! # Locals live in slots, not in SSA values
//!
//! A `let` becomes a numbered slot, and reading it is a `Load`. So a control-flow merge needs
//! no block parameters at all: both arms wrote the same slot, and the code after reads it.
//! Promoting slots to SSA values — the `mem2reg` every compiler has — is a separate pass and
//! belongs with the other optimisations (M12).
//!
//! Doing it the other way round, constructing SSA during lowering, means implementing
//! Braun-style incremental φ insertion *while also* getting the AST walk right, and debugging
//! the two together. Split, each half is checkable on its own: this one emits IR the verifier
//! accepts, and the promotion pass is a graph-to-graph transformation with an obvious
//! before-and-after.
//!
//! # Unsupported constructs are recorded, never guessed
//!
//! §3.3 says rejecting a construct in code the developer did not write is the failure mode to
//! avoid — but a *compiler* that silently emits `undefined` for syntax it did not understand is
//! worse than one that refuses, because the result is a program that runs and is wrong.
//!
//! So both: lowering always produces a function, and everything it did not understand is in
//! [`Lowered::unsupported`]. [`Lowered::is_faithful`] exists so a caller cannot accidentally
//! treat a partial translation as a complete one — checking a `Vec` is empty is easy to forget,
//! and a method named after the question is not.

use std::collections::HashMap;

use crisol_ir::{
    BinaryOp, Block, BlockId, CompareOp, Constant, Function, FunctionId, Instruction, Op,
    RestParameter, Safepoint, Terminator, Type, UnaryOp, ValueId,
};
use crisol_value::PropertyKey;
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrayExpressionElement, BinaryExpression, BinaryOperator, Expression, LogicalExpression,
    LogicalOperator, ObjectPropertyKind, Program, PropertyKey as Key, Statement, UnaryExpression,
    UnaryOperator,
};
use oxc_parser::{ParseOptions, Parser};
use oxc_span::SourceType;

mod classes;
mod decorators;
mod dynamic;
mod suspend;

use classes::{ACTIVE_CLASS, DERIVED_THIS, HOME, SuperKey};

pub use dynamic::{lower_script_graph, uses_dynamic_import};

/// Something the lowering did not understand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsupported {
    /// What it was, in the AST's own vocabulary.
    pub what: String,
    /// Byte offset in the source.
    pub at: u32,
}

/// The result of lowering one program.
#[derive(Debug)]
pub struct Lowered {
    /// Every function, indexed by [`crisol_ir::FunctionId`]. **Index 0 is the program itself**
    /// — a module body is a function, which is why `return` at top level is meaningful (the
    /// parser is told so explicitly).
    pub functions: Vec<Function>,
    /// Everything the lowering did not understand, in source order.
    pub unsupported: Vec<Unsupported>,
    /// Whether the program's result can be the promise of an entry module that awaits at top level
    /// (D-411): the entry point then reports that promise's rejection as an uncaught error.
    pub async_entry: bool,
}

impl Lowered {
    /// The top-level program.
    #[must_use]
    pub fn program(&self) -> &Function {
        &self.functions[0]
    }
}

impl Lowered {
    /// Whether the IR is a complete translation of the source.
    ///
    /// False when anything was not understood. Named after the question so that a caller
    /// treating a partial translation as a complete one has to do it on purpose.
    #[must_use]
    pub fn is_faithful(&self) -> bool {
        self.unsupported.is_empty()
    }
}

/// Why a program could not be lowered at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseFailed {
    /// What the parser said.
    pub errors: Vec<String>,
}

/// Lowers a program.
///
/// # Errors
///
/// [`ParseFailed`] when the source does not parse. Anything that parses lowers, with whatever
/// was not understood recorded rather than rejected.
pub fn lower(name: &str, source: &str) -> Result<Lowered, ParseFailed> {
    lower_unit(name, source, true)
}

/// [`lower`] for an ECMAScript Script, where a `return` outside every function is the `SyntaxError`
/// it is in the language (D-446). [`lower`] keeps reading its text as a function body, as the build
/// does for a program file, the IR corpus and the acceptance tests.
///
/// # Errors
///
/// [`ParseFailed`] when the source does not parse or has an early error.
pub fn lower_program(name: &str, source: &str) -> Result<Lowered, ParseFailed> {
    lower_unit(name, source, false)
}

fn lower_unit(name: &str, source: &str, allow_return: bool) -> Result<Lowered, ParseFailed> {
    let allocator = Allocator::default();
    // The thing being produced is a *function body* — a program lowers to one `Function` — so
    // a `return` at what looks like top level is meaningful rather than misplaced. Node makes
    // the same reading: it wraps every CommonJS module in a function, which is why `return`
    // there is legal and in an ES module is a syntax error. Said with the parser's own option
    // rather than by picking a `SourceType` that happens to imply it.
    let parsed = Parser::new(&allocator, source, SourceType::cjs())
        .with_options(ParseOptions {
            allow_return_outside_function: true,
            ..ParseOptions::default()
        })
        .parse();
    if !parsed.diagnostics.is_empty() {
        return Err(ParseFailed {
            errors: parsed.diagnostics.iter().map(ToString::to_string).collect(),
        });
    }
    let regex_errors = regex_diagnostics(&parsed.program);
    if !regex_errors.is_empty() {
        return Err(ParseFailed {
            errors: regex_errors,
        });
    }
    if !allow_return {
        refuse_top_level_return_in(&parsed.program)?;
        // Nor is an `import` or `export` declaration a Script's (D-447): the CommonJS reading
        // lets them through to the lowering, which refused them as unsupported.
        refuse_module_declarations(&parsed.program)?;
    }
    // The static-semantics early errors the parser leaves to a later pass (D-410).
    let early = crate::early::early_errors(&parsed.program, crate::early::Unit::Script);
    if !early.is_empty() {
        return Err(ParseFailed { errors: early });
    }
    let mut lowering = Lowering::new(name);
    lowering.source_text = Some(std::sync::Arc::from(source));
    // A script is sloppy unless its directive prologue says otherwise.
    lowering.strict = has_use_strict(&parsed.program.directives);
    // Answered before lowering, because whether a variable is a cell changes every read and
    // write of it — and the lowering only discovers a capture once it has already emitted the
    // enclosing function's code.
    lowering.shared = crate::escape::shared_variables(&parsed.program);
    lowering.script_globals = crate::escape::observes_global_object(&parsed.program);
    lowering.local_eval_direct = crate::escape::eval_value_flows(&parsed.program);
    // `GlobalDeclarationInstantiation` (D-438): a top-level lexical declaration of a name the
    // global object holds non-configurably — only `undefined`, `NaN` and `Infinity` in a fresh
    // realm — is a `SyntaxError` before the script runs.
    if let Some(lexical) = top_level_lexical_names(&parsed.program.body)
        .into_iter()
        .find(|lexical| matches!(lexical.as_str(), "undefined" | "NaN" | "Infinity"))
    {
        return lower_unit(
            name,
            &syntax_error_source(&redeclared(&lexical)),
            allow_return,
        );
    }
    let (compiles, scripts) = crate::escape::run_time_code(&parsed.program);
    lowering.register_lexicals = compiles;
    lowering.lexical_scope = scripts;
    lowering.program(&parsed.program);
    lowering.finish_checked()
}

/// Parses `source` as a **Script** — no top-level `return` — reporting every early error.
fn parse_script<'a>(
    allocator: &'a Allocator,
    source: &'a str,
) -> Result<oxc_parser::ParserReturn<'a>, ParseFailed> {
    let parsed = Parser::new(allocator, source, SourceType::script()).parse();
    if !parsed.diagnostics.is_empty() {
        return Err(ParseFailed {
            errors: parsed.diagnostics.iter().map(ToString::to_string).collect(),
        });
    }
    refuse_module_declarations(&parsed.program)?;
    let regex_errors = regex_diagnostics(&parsed.program);
    if !regex_errors.is_empty() {
        return Err(ParseFailed {
            errors: regex_errors,
        });
    }
    Ok(parsed)
}

/// An `import` or `export` declaration is a `SyntaxError` in a Script — eval code and a dynamic
/// function's text are Scripts (D-431) — whatever the parser let through.
fn refuse_module_declarations(program: &Program<'_>) -> Result<(), ParseFailed> {
    if program
        .body
        .iter()
        .any(|statement| statement.is_module_declaration())
    {
        return Err(ParseFailed {
            errors: vec!["import and export declarations may only appear in a module".to_owned()],
        });
    }
    Ok(())
}

/// Whether `source`, read as a Script, has a `return` outside every function (D-446) — for a
/// Script lowered by a path that reads it as a function body (the `import()` graph).
///
/// # Errors
///
/// [`ParseFailed`] naming the `return`; a text that does not parse is left to the lowering.
pub fn refuse_top_level_return(source: &str) -> Result<(), ParseFailed> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::cjs()).parse();
    if !parsed.diagnostics.is_empty() {
        return Ok(());
    }
    refuse_top_level_return_in(&parsed.program)
}

/// The byte offset just past a program's hashbang and directive prologue (`"use strict";`), where
/// code can be put ahead of the program's own without changing its strictness (D-468: the DOM
/// prelude goes there). Zero when it has neither, or does not parse.
#[must_use]
pub fn directive_prologue_end(source: &str) -> usize {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::cjs()).parse();
    let program = &parsed.program;
    let end = program
        .directives
        .last()
        .map(|directive| directive.span.end)
        .or_else(|| program.hashbang.as_ref().map(|hashbang| hashbang.span.end))
        .unwrap_or(0);
    end as usize
}

/// A `return` outside every function is a `SyntaxError` in a Script (D-446) — the parser, given
/// CommonJS or `allow_return_outside_function`, lets it through.
fn refuse_top_level_return_in(program: &Program<'_>) -> Result<(), ParseFailed> {
    use oxc_ast_visit::Visit;

    struct TopLevelReturn(bool);

    impl<'a> Visit<'a> for TopLevelReturn {
        fn visit_return_statement(&mut self, _statement: &oxc_ast::ast::ReturnStatement<'a>) {
            self.0 = true;
        }
        fn visit_function(
            &mut self,
            _function: &oxc_ast::ast::Function<'a>,
            _flags: oxc_syntax::scope::ScopeFlags,
        ) {
        }
        fn visit_arrow_function_expression(
            &mut self,
            _arrow: &oxc_ast::ast::ArrowFunctionExpression<'a>,
        ) {
        }
        fn visit_class(&mut self, _class: &oxc_ast::ast::Class<'a>) {}
    }

    let mut check = TopLevelReturn(false);
    check.visit_program(program);
    if check.0 {
        return Err(ParseFailed {
            errors: vec!["A 'return' statement can only be used within a function body".to_owned()],
        });
    }
    Ok(())
}

/// [`parse_script`] for a direct `eval` whose caller has a `new.target` (D-423): the parser refuses
/// `new.target` outside a function in a script, so the text is parsed as CommonJS — a script that
/// may name `new.target` at its top level — and the one other thing CommonJS allows, a `return`
/// outside any function, is refused here as the `SyntaxError` it is in `eval` code.
fn parse_eval_with_new_target<'a>(
    allocator: &'a Allocator,
    source: &'a str,
) -> Result<oxc_parser::ParserReturn<'a>, ParseFailed> {
    let parsed = Parser::new(allocator, source, SourceType::cjs()).parse();
    if !parsed.diagnostics.is_empty() {
        return Err(ParseFailed {
            errors: parsed.diagnostics.iter().map(ToString::to_string).collect(),
        });
    }
    refuse_module_declarations(&parsed.program)?;
    refuse_top_level_return_in(&parsed.program)?;
    let regex_errors = regex_diagnostics(&parsed.program);
    if !regex_errors.is_empty() {
        return Err(ParseFailed {
            errors: regex_errors,
        });
    }
    Ok(parsed)
}

/// Marks this process as compiling code at **run time** — the program's own tagged template
/// sites were numbered by the compiler from zero, so run-time units number theirs from `2^30` on,
/// and the realm's template registry never confuses the two (D-432). Idempotent.
pub fn begin_run_time_compilation() {
    TEMPLATE_SITES.fetch_max(1 << 30, std::sync::atomic::Ordering::Relaxed);
}

/// Lowers source text handed to an **indirect `eval`** at run time (D-381).
///
/// Function 0 runs the code with `this` the global object and returns its **completion value** —
/// the value of the last expression statement the program function ran, `undefined` if none. A
/// sloppy program's top-level `var` and function declarations become properties of the global
/// object; a strict one keeps them to itself. It is parsed as a Script, so a top-level `return` is
/// the `SyntaxError` it is in `eval`.
///
/// # Errors
///
/// [`ParseFailed`] when the source does not parse — which the caller throws as a `SyntaxError`.
pub fn lower_eval(name: &str, source: &str) -> Result<Lowered, ParseFailed> {
    // Global code: no `super`, `new.target` or private name is in scope (D-423).
    lower_eval_unit(
        name,
        source,
        crate::early::Unit::Global,
        Vec::new(),
        false,
        None,
        None,
    )
}

/// [`lower_eval`] at run time (D-438): `escaped` as for [`lower_eval_escaped`], and the unit takes
/// the global lexical environment's object as its one parameter, asking it for every name it does
/// not bind before the global object; a sloppy `var` or function of one of its `lexical` names is
/// a `SyntaxError`.
///
/// # Errors
///
/// As [`lower_eval`].
pub fn lower_indirect_eval(
    name: &str,
    source: &str,
    escaped: bool,
    lexical: Vec<String>,
) -> Result<Lowered, ParseFailed> {
    lower_eval_unit(
        name,
        source,
        crate::early::Unit::Global,
        Vec::new(),
        escaped,
        Some(lexical),
        None,
    )
}

/// Lowers a **Script** run by `$262.evalScript` (D-438): `GlobalDeclarationInstantiation` — its
/// `var`s and functions are global bindings, its top-level `let`/`const`/`class` join the global
/// lexical environment (a name already there, or one of its `var`s or functions named there, is a
/// `SyntaxError`) — and its completion value is the answer. Takes the global lexical environment's
/// object as its one parameter, as [`lower_indirect_eval`] does.
///
/// # Errors
///
/// [`ParseFailed`] when the source does not parse or a declaration conflicts with the global
/// lexical environment.
pub fn lower_script(
    name: &str,
    source: &str,
    lexical: Vec<String>,
) -> Result<Lowered, ParseFailed> {
    let allocator = Allocator::default();
    let parsed = parse_script(&allocator, source)?;
    let early = crate::early::early_errors(&parsed.program, crate::early::Unit::Script);
    if !early.is_empty() {
        return Err(ParseFailed { errors: early });
    }
    let lexical_names = top_level_lexical_names(&parsed.program.body);
    if let Some(name) = lexical_names.iter().find(|name| lexical.contains(name)) {
        return Err(redeclared(name));
    }
    if let Some((name, _)) = eval_declared_names(&parsed.program.body)
        .iter()
        .find(|(name, annex)| !annex && lexical.contains(name))
    {
        return Err(redeclared(name));
    }
    let mut lowering = Lowering::new(name);
    lowering.source_text = Some(std::sync::Arc::from(source));
    lowering.strict = has_use_strict(&parsed.program.directives);
    lowering.shared = crate::escape::shared_variables(&parsed.program);
    lowering.completion = Some(0);
    lowering.script_globals = true;
    lowering.register_lexicals = true;
    lowering.script_unit = true;
    lowering.lexical_parameter(&lexical);
    lowering.program(&parsed.program);
    lowering.finish_checked()
}

/// [`lower_eval`] for run-time text that held a lone surrogate (D-437), handed over in the parser's
/// escape (`wtf8::to_escaped`: each surrogate, and each real U+FFFD, as U+FFFD and four hex digits),
/// which is UTF-8 the parser accepts. String, template and regular-expression literals decode it, so
/// `eval("/" + "\uD800" + "/").source` keeps its lone surrogate.
///
/// # Errors
///
/// As [`lower_eval`].
pub fn lower_eval_escaped(name: &str, source: &str) -> Result<Lowered, ParseFailed> {
    lower_eval_unit(
        name,
        source,
        crate::early::Unit::Global,
        Vec::new(),
        true,
        None,
        None,
    )
}

/// What a **run-time direct eval** knows of its caller (D-437, D-438).
#[derive(Clone, Debug, Default)]
pub struct DirectEval {
    /// The caller is strict.
    pub strict: bool,
    /// The source is in the parser's escape (D-437).
    pub escaped: bool,
    /// The caller is sloppy global code: the eval's `var`s and functions are global bindings.
    pub global: bool,
    /// The caller is a sloppy function with an eval-variables object (D-438), the unit's second
    /// parameter: the eval's new `var`s and functions become its properties.
    pub variables: bool,
    /// The caller's variable-environment names (its parameters, `var`s, functions, `arguments`):
    /// an eval `var` of one of these is that binding, written through the environment object.
    pub own: Vec<String>,
    /// The lexical names between the call and the caller's variable environment: an eval `var` of
    /// one of these is a `SyntaxError` (EvalDeclarationInstantiation step 3).
    pub blocked: Vec<String>,
    /// How many `with` objects enclose the call: parameters after the eval-variables object,
    /// innermost first (D-438).
    pub withs: usize,
    /// The global lexical environment's names when the unit takes that environment as its last
    /// parameter (D-438).
    pub lexical: Option<Vec<String>>,
    /// The names the environment object holds (D-438): only these ask it.
    pub environment: Vec<String>,
}

/// Lowers the text of a **run-time direct eval** (D-437): function 0's first parameter is the
/// caller's environment object (getters and setters over its visible bindings), through which the
/// code resolves its free names first — the machinery of a `with` object (D-405), declarative, with
/// no strict-mode restriction — then the `with` objects around the call, the caller's
/// eval-variables object, the global lexical environment and the global object (D-438). Run with
/// the caller's `this`. Strict when the caller is or the text says so. A sloppy eval's `var`s and
/// functions join the caller's variable environment: global bindings from global code, otherwise
/// the caller's own binding of the name or a new, deletable property of its eval-variables object.
///
/// # Errors
///
/// [`ParseFailed`] when the source does not parse, or a `var` conflicts with a lexical declaration
/// — which the caller throws as a `SyntaxError`.
pub fn lower_eval_direct(
    name: &str,
    source: &str,
    scope: &DirectEval,
) -> Result<Lowered, ParseFailed> {
    let text = if scope.strict {
        format!("\"use strict\";{source}")
    } else {
        source.to_owned()
    };
    // A caller with a `new.target` put it in the environment (D-447): the code may name it.
    let new_target = scope.environment.iter().any(|name| name == " newtarget");
    let allocator = Allocator::default();
    let (parsed, unit) = if new_target {
        (
            parse_eval_with_new_target(&allocator, &text)?,
            crate::early::Unit::DirectEval {
                strict: scope.strict,
                super_call: false,
                super_property: false,
                in_field: false,
                new_target: true,
            },
        )
    } else {
        (parse_script(&allocator, &text)?, crate::early::Unit::Global)
    };
    let early = crate::early::early_errors_in_classes(&parsed.program, unit, Vec::new());
    if !early.is_empty() {
        return Err(ParseFailed { errors: early });
    }
    let strict = scope.strict || has_use_strict(&parsed.program.directives);
    let mut lowering = Lowering::new(name);
    lowering.strict = strict;
    lowering.shared = crate::escape::shared_variables(&parsed.program);
    lowering.completion = Some(0);
    lowering.escaped_source = scope.escaped;
    // A sloppy eval called from global code declares its `var`s and functions on the global object,
    // as `EvalDeclarationInstantiation` does there (D-431).
    lowering.publish_vars = scope.global && !strict;
    // The eval's functions are ranges of its own text (D-431).
    lowering.source_text = Some(std::sync::Arc::from(text.as_str()));
    let declared = if strict {
        Vec::new()
    } else {
        eval_declared_names(&parsed.program.body)
    };
    if scope.global
        && let Some(lexical) = &scope.lexical
        && let Some((name, _)) = declared
            .iter()
            .find(|(name, annex)| !annex && lexical.contains(name))
    {
        return Err(redeclared(name));
    }
    let joins = scope.variables && !scope.global && !strict;
    // The unit's top level is a function's eval code, not global code (D-450): a direct eval nested
    // in it declares in the same variable environment — the caller's — never on the global object.
    if !scope.global {
        lowering.function_eval = Some(FunctionEval {
            own: scope.own.clone(),
            joins,
        });
    }
    if joins
        && let Some((name, _)) = declared
            .iter()
            .find(|(name, annex)| !annex && scope.blocked.contains(name))
    {
        return Err(redeclared(name));
    }
    let outer = lowering.scope().slots.clone();
    let mut parameters = Vec::new();
    let environment = " env".to_owned();
    parameters.push(environment.clone());
    let variables = " evalvars".to_owned();
    if scope.variables {
        parameters.push(variables.clone());
    }
    let withs: Vec<String> = (0..scope.withs)
        .map(|index| format!(" evalwith{index}"))
        .collect();
    parameters.extend(withs.iter().cloned());
    if scope.lexical.is_some() {
        parameters.push(GLOBAL_LEXICAL.to_owned());
    }
    let slots: Vec<u32> = parameters
        .iter()
        .map(|parameter| lowering.declare(parameter))
        .collect();
    // The caller's `new.target`, read once into the slot `new_target_slot` finds (D-447).
    if new_target {
        let object = lowering.read(slots[0]);
        let value = lowering.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object,
                key: PropertyKey::new(" newtarget"),
            },
        );
        let slot = lowering.declare(" newtarget");
        lowering.emit_effect(Op::Store { slot, value });
    }
    lowering.functions[0].parameters = slots;
    // Asked last to first: the environment, the `with` objects innermost first, the caller's
    // eval-variables object, the global lexical environment.
    // The environment's and the global lexical environment's names are known now (D-438), so a
    // name neither holds asks neither.
    type Names = Option<std::collections::HashSet<String>>;
    let mut pushed: Vec<(String, bool, Names)> = Vec::new();
    if let Some(lexical) = &scope.lexical {
        pushed.push((
            GLOBAL_LEXICAL.to_owned(),
            true,
            Some(lexical.iter().cloned().collect()),
        ));
    }
    // The caller's own bindings are asked before its eval-variables object, the ones it captures
    // from outside after it (D-450): the call site lists them in that order, split by a marker.
    let (inner_names, outer_names) = match scope
        .environment
        .iter()
        .position(|name| name == OUTER_NAMES)
    {
        Some(at) => (&scope.environment[..at], &scope.environment[at + 1..]),
        None => (scope.environment.as_slice(), &[][..]),
    };
    if !outer_names.is_empty() {
        pushed.push((
            environment.clone(),
            true,
            Some(outer_names.iter().cloned().collect()),
        ));
    }
    if scope.variables {
        pushed.push((variables.clone(), true, None));
    }
    pushed.extend(withs.iter().rev().map(|with| (with.clone(), false, None)));
    pushed.push((
        environment.clone(),
        true,
        Some(inner_names.iter().cloned().collect()),
    ));
    for (slot_name, declarative, names) in pushed {
        lowering.with_scopes.push(WithScope {
            slot_name,
            depth: 0,
            outer: outer.clone(),
            declarative,
            names,
        });
    }
    if joins {
        // Every name first (`CreateMutableBinding` when the object lacks it), then the code.
        for (name, annex) in &declared {
            if *annex && scope.blocked.contains(name) {
                continue;
            }
            if scope.own.contains(name) {
                lowering
                    .dynamic_vars
                    .insert(name.clone(), DynamicVar::Object(environment.clone()));
                continue;
            }
            lowering
                .dynamic_vars
                .insert(name.clone(), DynamicVar::Object(variables.clone()));
            lowering.define_if_absent(&variables, name);
        }
    }
    lowering.program(&parsed.program);
    lowering.with_scopes.clear();
    lowering.finish_checked()
}

/// Whether `statements` — a function body, not the functions nested in it — call `eval` with an
/// argument that is not a literal: a run-time direct eval, whose `var`s join this function's
/// variable environment (D-438).
fn makes_run_time_direct_eval(statements: &[Statement<'_>]) -> bool {
    use oxc_ast_visit::{Visit, walk};

    struct Find(bool);
    impl<'a> Visit<'a> for Find {
        fn visit_function(
            &mut self,
            _function: &oxc_ast::ast::Function<'a>,
            _flags: oxc_syntax::scope::ScopeFlags,
        ) {
        }
        fn visit_arrow_function_expression(
            &mut self,
            _arrow: &oxc_ast::ast::ArrowFunctionExpression<'a>,
        ) {
        }
        fn visit_class(&mut self, _class: &oxc_ast::ast::Class<'a>) {}
        fn visit_call_expression(&mut self, call: &oxc_ast::ast::CallExpression<'a>) {
            if let Expression::Identifier(callee) = call.callee.without_parentheses()
                && callee.name == "eval"
                && !call.arguments.is_empty()
                && call.arguments.iter().any(|argument| {
                    argument
                        .as_expression()
                        .is_none_or(|expression| literal_text(expression).is_none())
                })
            {
                self.0 = true;
            }
            walk::walk_call_expression(self, call);
        }
    }

    let mut find = Find(false);
    for statement in statements {
        find.visit_statement(statement);
    }
    find.0
}

/// The text of every direct `eval` of a literal in `statements` — a function body, not the
/// functions nested in it — as [`Lowering::precompiled_dynamic`] would inline it (D-446).
fn literal_direct_eval_texts(statements: &[Statement<'_>]) -> Vec<String> {
    use oxc_ast_visit::{Visit, walk};

    struct Find(Vec<String>);
    impl<'a> Visit<'a> for Find {
        fn visit_function(
            &mut self,
            _function: &oxc_ast::ast::Function<'a>,
            _flags: oxc_syntax::scope::ScopeFlags,
        ) {
        }
        fn visit_arrow_function_expression(
            &mut self,
            _arrow: &oxc_ast::ast::ArrowFunctionExpression<'a>,
        ) {
        }
        fn visit_class(&mut self, _class: &oxc_ast::ast::Class<'a>) {}
        fn visit_call_expression(&mut self, call: &oxc_ast::ast::CallExpression<'a>) {
            if let Expression::Identifier(callee) = call.callee.without_parentheses()
                && callee.name == "eval"
                && let Some(texts) = call
                    .arguments
                    .iter()
                    .map(|argument| literal_text(argument.as_expression()?))
                    .collect::<Option<Vec<String>>>()
                && let Some(first) = texts.into_iter().next()
            {
                self.0.push(first);
            }
            walk::walk_call_expression(self, call);
        }
    }

    let mut find = Find(Vec::new());
    for statement in statements {
        find.visit_statement(statement);
    }
    find.0
}

/// Every name referred to inside a function, arrow or class anywhere in `body` (D-443) — the names
/// a closure might capture. Over-approximate: shadowed names and names a nested scope declares count
/// too.
fn names_mentioned_in_functions(body: &[Statement<'_>]) -> std::collections::HashSet<String> {
    use oxc_ast_visit::{Visit, walk};
    struct Mentions {
        depth: usize,
        names: std::collections::HashSet<String>,
    }
    impl<'a> Visit<'a> for Mentions {
        fn visit_function(
            &mut self,
            function: &oxc_ast::ast::Function<'a>,
            flags: oxc_syntax::scope::ScopeFlags,
        ) {
            self.depth += 1;
            walk::walk_function(self, function, flags);
            self.depth -= 1;
        }
        fn visit_arrow_function_expression(
            &mut self,
            arrow: &oxc_ast::ast::ArrowFunctionExpression<'a>,
        ) {
            self.depth += 1;
            walk::walk_arrow_function_expression(self, arrow);
            self.depth -= 1;
        }
        fn visit_class(&mut self, class: &oxc_ast::ast::Class<'a>) {
            self.depth += 1;
            walk::walk_class(self, class);
            self.depth -= 1;
        }
        fn visit_identifier_reference(&mut self, it: &oxc_ast::ast::IdentifierReference<'a>) {
            if self.depth > 0 {
                self.names.insert(it.name.to_string());
            }
        }
    }
    let mut pass = Mentions {
        depth: 0,
        names: std::collections::HashSet::new(),
    };
    for statement in body {
        pass.visit_statement(statement);
    }
    pass.names
}

/// The `let`/`const`/`class` names a script declares at its top level.
fn top_level_lexical_names(body: &[Statement<'_>]) -> Vec<String> {
    let mut names = Vec::new();
    for statement in body {
        match statement {
            Statement::VariableDeclaration(declaration) if !declaration.kind.is_var() => {
                for declarator in &declaration.declarations {
                    collect_binding_names(&declarator.id, &mut names);
                }
            }
            Statement::ClassDeclaration(class) => {
                if let Some(id) = &class.id {
                    names.push(id.name.to_string());
                }
            }
            _ => {}
        }
    }
    names.dedup();
    names
}

/// The hidden binding a run-time unit (or a program that runs scripts) keeps the global lexical
/// environment's object in (D-438).
const GLOBAL_LEXICAL: &str = " lexical";

/// The marker in a run-time direct eval's environment names between the caller's own bindings and
/// the ones it captures from outside (D-450).
const OUTER_NAMES: &str = " outer";

/// [`Lowering::binds_new_target`]'s entry for a generator or async function (D-445): it has a
/// `new.target` — a direct `eval` there may name it — that is always `undefined`.
const NO_NEW_TARGET: usize = usize::MAX;

/// How many elements of an array literal one `CreateArray` takes before the rest are appended one
/// at a time (D-449): the most SSA values a literal keeps live across allocations.
const LITERAL_RUN: usize = 32;

/// The `SyntaxError` of a declaration that conflicts with a lexical one.
fn redeclared(name: &str) -> ParseFailed {
    ParseFailed {
        errors: vec![format!("Identifier '{name}' has already been declared")],
    }
}

/// Every name eval code's `var`s and top-level functions declare, with whether it is only an Annex B
/// function's `var` (B.3.3.3), in first-seen order.
fn eval_declared_names(body: &[Statement<'_>]) -> Vec<(String, bool)> {
    let mut names: Vec<String> = Vec::new();
    collect_var_names(body, &mut names);
    for statement in body {
        if let Some(declaration) = declared_function(statement)
            && let Some(id) = &declaration.id
        {
            names.push(id.name.to_string());
        }
    }
    let mut declared: Vec<(String, bool)> = Vec::new();
    for name in names {
        if !declared.iter().any(|(known, _)| *known == name) {
            declared.push((name, false));
        }
    }
    for (name, _) in annexb_functions(body, &std::collections::HashSet::new()) {
        if !declared.iter().any(|(known, _)| *known == name) {
            declared.push((name, true));
        }
    }
    declared
}

/// [`lower_eval`] for a direct eval inside classes declaring `private_names` (outermost first), whose
/// source may name them (D-417). A private reference in the unit lowered here throws — only the
/// inline lowering, inside the class, resolves it.
fn lower_eval_unit(
    name: &str,
    source: &str,
    unit: crate::early::Unit,
    private_names: Vec<std::collections::HashSet<String>>,
    escaped_source: bool,
    // The global lexical environment's names, when the unit takes its object (D-438).
    lexical: Option<Vec<String>>,
    // The unit whose `import()`s an inline direct eval's are (D-451): checked here as that unit's.
    importer: Option<u32>,
) -> Result<Lowered, ParseFailed> {
    let allocator = Allocator::default();
    let parsed = match unit {
        crate::early::Unit::DirectEval {
            new_target: true, ..
        } => parse_eval_with_new_target(&allocator, source)?,
        _ => parse_script(&allocator, source)?,
    };
    // A direct eval is checked with its caller's permissions for `new.target`/`super` (D-410,
    // D-423); an indirect one as global code.
    let early = crate::early::early_errors_in_classes(&parsed.program, unit, private_names);
    if !early.is_empty() {
        return Err(ParseFailed { errors: early });
    }
    let mut lowering = Lowering::new(name);
    lowering.source_text = Some(std::sync::Arc::from(source));
    lowering.strict = has_use_strict(&parsed.program.directives);
    lowering.shared = crate::escape::shared_variables(&parsed.program);
    lowering.completion = Some(0);
    lowering.publish_vars = !lowering.strict;
    lowering.escaped_source = escaped_source;
    lowering.script_importer = importer;
    if let Some(lexical) = lexical {
        // A sloppy eval's `var` may not name a global lexical declaration (§19.2.1.3 step 3.a).
        if !lowering.strict
            && let Some((name, _)) = eval_declared_names(&parsed.program.body)
                .iter()
                .find(|(name, annex)| !annex && lexical.contains(name))
        {
            return Err(redeclared(name));
        }
        lowering.lexical_parameter(&lexical);
    }
    lowering.program(&parsed.program);
    lowering.finish_checked()
}

/// Which `CreateDynamicFunction` constructor is building the function (§20.2.1.1.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DynamicFunctionKind {
    /// `Function(...)`.
    Normal,
    /// `GeneratorFunction(...)`.
    Generator,
    /// `AsyncFunction(...)`.
    Async,
    /// `AsyncGeneratorFunction(...)`.
    AsyncGenerator,
}

/// Lowers the function `new Function(p1, …, pn, body)` builds at run time (D-381).
///
/// The source is assembled exactly as `CreateDynamicFunction` assembles it —
/// `(function anonymous(<parameters>\n) {\n<body>\n})` — and parsed as a Script. **It must be one
/// function expression and nothing else**: a body such as `}); evil(); (function () {` parses as
/// several statements, which is how a parameter or body that closes the function early is refused
/// rather than run. Function 0 evaluates the expression in the global scope (it captures nothing) and
/// returns the closure.
///
/// # Errors
///
/// [`ParseFailed`] when the parameters or the body do not parse as a function's, which the caller
/// throws as a `SyntaxError`.
pub fn lower_dynamic_function(
    kind: DynamicFunctionKind,
    parameters: &str,
    body: &str,
) -> Result<Lowered, ParseFailed> {
    lower_dynamic_function_with(kind, parameters, body, None)
}

/// [`lower_dynamic_function`] at run time (D-438): with `lexical` (its names), function 0 takes the
/// global lexical environment's object as its one parameter, and the function's free names ask it before
/// the global object.
///
/// # Errors
///
/// As [`lower_dynamic_function`].
pub fn lower_dynamic_function_with(
    kind: DynamicFunctionKind,
    parameters: &str,
    body: &str,
    lexical: Option<Vec<String>>,
) -> Result<Lowered, ParseFailed> {
    let prefix = match kind {
        DynamicFunctionKind::Normal => "function",
        DynamicFunctionKind::Generator => "function*",
        DynamicFunctionKind::Async => "async function",
        DynamicFunctionKind::AsyncGenerator => "async function*",
    };
    let source = format!("({prefix} anonymous({parameters}\n) {{\n{body}\n}})");
    // The parameters must parse as `FormalParameters` and the body as a `FunctionBody` **each on
    // its own** (CreateDynamicFunction steps 18–19, D-447): parameters `/*` and body `*/) {` make a
    // well-formed whole, but neither part is one. Each is checked in a function of the same kind
    // with the other part empty.
    for alone in [
        format!("({prefix} anonymous({parameters}\n) {{\n\n}})"),
        format!("({prefix} anonymous(\n) {{\n{body}\n}})"),
    ] {
        let allocator = Allocator::default();
        let parsed = parse_script(&allocator, &alone)?;
        let single = matches!(parsed.program.body.as_slice(), [Statement::ExpressionStatement(statement)]
            if statement.span.start == 0 && statement.span.end as usize == alone.len());
        if !single {
            return Err(ParseFailed {
                errors: vec![
                    "the parameters or body do not form a single function definition".to_owned(),
                ],
            });
        }
    }
    let allocator = Allocator::default();
    let parsed = parse_script(&allocator, &source)?;
    let program = &parsed.program;
    let single_function = program.directives.is_empty()
        && program.hashbang.is_none()
        && matches!(program.body.as_slice(), [Statement::ExpressionStatement(statement)]
            if matches!(statement.expression.without_parentheses(), Expression::FunctionExpression(_))
                && statement.span.start == 0
                && statement.span.end as usize == source.len());
    if !single_function {
        return Err(ParseFailed {
            errors: vec![
                "the parameters or body do not form a single function definition".to_owned(),
            ],
        });
    }
    let early = crate::early::early_errors(program, crate::early::Unit::Global);
    if !early.is_empty() {
        return Err(ParseFailed { errors: early });
    }
    let mut lowering = Lowering::new("anonymous");
    lowering.source_text = Some(std::sync::Arc::from(source.as_str()));
    lowering.shared = crate::escape::shared_variables(program);
    lowering.completion = Some(0);
    // The one function in the source is the first lowered, so it is the one this names.
    lowering.next_js_name = Some("anonymous".to_owned());
    lowering.dynamic_function = true;
    if let Some(lexical) = lexical {
        lowering.lexical_parameter(&lexical);
    }
    lowering.program(program);
    lowering.finish_checked()
}

/// A unit that throws the `SyntaxError` a build-time parse found (D-383): the error belongs to the
/// moment the `Function`/`eval` call runs, not to the build, so the precompiled call throws it then —
/// with no run-time compiler needed to rediscover it.
fn throws_syntax_error(failed: &ParseFailed) -> Result<Lowered, ParseFailed> {
    lower_eval("eval", &syntax_error_source(failed))
}

/// Source text that throws `failed`'s first parse error as a `SyntaxError` when it runs.
fn syntax_error_source(failed: &ParseFailed) -> String {
    let message = failed
        .errors
        .first()
        .map_or_else(|| "invalid source text".to_owned(), Clone::clone);
    let quoted: String = message
        .chars()
        .flat_map(|ch| match ch {
            '"' | '\\' => vec!['\\', ch],
            '\n' => vec!['\\', 'n'],
            '\r' => vec!['\\', 'r'],
            ch => vec![ch],
        })
        .collect();
    format!("throw new SyntaxError(\"{quoted}\");")
}

/// Every regular-expression literal whose pattern the engine cannot compile.
///
/// **Reported at parse, where the specification puts it** (D-367): a literal with an invalid pattern
/// — an unsupported `\p{…}` property, a malformed class, a bad quantifier — is a `SyntaxError` at the
/// point the source is compiled, not a surprise the first time the literal is evaluated. The check
/// uses the same `regress` engine the runtime does, so what it rejects and what `new RegExp(...)`
/// rejects agree.
fn regex_diagnostics(program: &Program<'_>) -> Vec<String> {
    use oxc_ast_visit::Visit;

    struct Check {
        errors: Vec<String>,
    }

    impl<'a> Visit<'a> for Check {
        fn visit_reg_exp_literal(&mut self, literal: &oxc_ast::ast::RegExpLiteral<'a>) {
            let flags = literal.regex.flags.to_string();
            let regress_flags = regress::Flags {
                icase: flags.contains('i'),
                multiline: flags.contains('m'),
                dot_all: flags.contains('s'),
                unicode: flags.contains('u'),
                unicode_sets: flags.contains('v'),
                ..regress::Flags::default()
            };
            let pattern = literal.regex.pattern.text.as_str();
            let separated = if regress_flags.unicode || regress_flags.unicode_sets {
                separate_lead_escape(pattern)
            } else {
                None
            };
            let compiled = separated.as_deref().unwrap_or(pattern);
            if let Err(error) = regress::Regex::with_flags(compiled, regress_flags) {
                self.errors.push(format!(
                    "invalid regular expression /{pattern}/{flags}: {error}"
                ));
            }
        }
    }

    let mut check = Check { errors: Vec::new() };
    check.visit_program(program);
    check.errors
}

/// `crisol_builtins::regexp::separate_lead_escape`, which the runtime compiles with (D-437): an
/// empty group between a `\uHHHH` lead surrogate and a following `\u{…}`, outside a class, which
/// the engine otherwise mis-parses as a pair. `None` when nothing changes. Kept in step with the
/// runtime's copy so the literal check and the runtime agree.
fn separate_lead_escape(pattern: &str) -> Option<String> {
    if !pattern.contains("\\u{") {
        return None;
    }
    let bytes = pattern.as_bytes();
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut changed = false;
    let mut in_class = false;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            let lead = pattern
                .get(index + 2..index + 6)
                .filter(|_| bytes.get(index + 1) == Some(&b'u'))
                .and_then(|digits| u32::from_str_radix(digits, 16).ok())
                .is_some_and(|unit| (0xD800..=0xDBFF).contains(&unit));
            if lead && !in_class && pattern.get(index + 6..index + 9) == Some("\\u{") {
                out.push_str(&pattern[index..index + 6]);
                out.push_str("(?:)");
                changed = true;
                index += 6;
                continue;
            }
            let next = pattern[index + 1..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
            out.push_str(&pattern[index..=index + next]);
            index += 1 + next;
            continue;
        }
        match bytes[index] {
            b'[' => in_class = true,
            b']' => in_class = false,
            _ => {}
        }
        let width = pattern[index..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&pattern[index..index + width]);
        index += width;
    }
    changed.then_some(out)
}

/// What went wrong resolving or parsing a module graph (D-294).
#[derive(Debug)]
pub enum ModuleError {
    /// A file could not be read or canonicalised.
    Io(String, String),
    /// A module did not parse.
    Parse {
        /// The file.
        path: String,
        /// What the parser said.
        errors: Vec<String>,
    },
    /// An `import`/`export … from` specifier did not resolve to a file.
    Unresolved {
        /// The file that asked.
        importer: String,
        /// What it asked for.
        specifier: String,
        /// Why it did not resolve.
        reason: String,
    },
}

impl std::fmt::Display for ModuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(path, message) => write!(f, "{path}: {message}"),
            Self::Parse { path, errors } => {
                write!(f, "{path} did not parse:\n  {}", errors.join("\n  "))
            }
            Self::Unresolved {
                importer,
                specifier,
                reason,
            } => write!(
                f,
                "{importer} imports {specifier:?}, which did not resolve: {reason}"
            ),
        }
    }
}

impl std::error::Error for ModuleError {}

/// Lowers an ES module and everything it statically imports into one program (D-294).
///
/// Every module in the graph becomes an *init* function; the synthetic entry (`crisol_program`,
/// function 0) builds a registry — one namespace per module — and the run-time half that evaluates
/// the entry, each init evaluating its own dependencies (D-411, D-420). Imports read live bindings
/// through the namespaces. Every module lowers into one pass, so their `FunctionId`s are already
/// sequential and nothing renumbers closures.
///
/// # Errors
///
/// When the entry or a reachable module cannot be read, parsed, or when a specifier does not resolve.
pub fn lower_modules(entry: &std::path::Path) -> Result<Lowered, ModuleError> {
    // Discover the graph breadth-first, giving each module a stable index (D-294); `import()` targets
    // join it as lazily evaluated modules (D-411).
    let mut graph = dynamic::module_graph(entry)?;

    // Lower every module into one lowering (function 0 reserved for the driver), then build the driver.
    let mut lowering = Lowering::new("crisol_program");
    // Module code is always strict.
    lowering.strict = true;
    let init_ids = lowering.lower_graph_modules(&mut graph)?;
    lowering.build_dynamic_driver(&graph, &init_ids, None);
    lowering
        .finish_checked()
        .map_err(|failed| ModuleError::Parse {
            path: graph
                .paths
                .first()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            errors: failed.errors,
        })
}

/// Lowers the module graph rooted at `entry` for loading at run time (D-438) — what
/// `ShadowRealm.prototype.importValue` compiles into the shadow realm: [`lower_modules`]' program,
/// whose function 0 answers `[evaluation, namespace]`, the entry module's evaluation result
/// (`undefined`, or a promise when it awaited) and its namespace object.
///
/// # Errors
///
/// [`ModuleError`] when a module of the graph cannot be read, parsed or linked.
pub fn lower_module_namespace(entry: &std::path::Path) -> Result<Lowered, ModuleError> {
    let mut graph = dynamic::module_graph(entry)?;
    let mut lowering = Lowering::new("crisol_program");
    lowering.strict = true;
    lowering.namespace_entry = true;
    let init_ids = lowering.lower_graph_modules(&mut graph)?;
    lowering.build_dynamic_driver(&graph, &init_ids, None);
    lowering
        .finish_checked()
        .map_err(|failed| ModuleError::Parse {
            path: entry.display().to_string(),
            errors: failed.errors,
        })
}

/// A local binding a module exports, under its export name (D-294) — `export const x`, `export { x }`,
/// `export { x as y }`. Re-exports need no entry: the namespace tables name the module that owns
/// each binding (D-420).
struct LocalExport {
    exported: String,
    local: String,
}

/// Collects every local binding a module body exports, ahead of lowering, so each gets its getter.
fn collect_exports(statements: &[Statement<'_>]) -> Vec<LocalExport> {
    let mut exports = Vec::new();
    for statement in statements {
        match statement {
            // `export const x = …` / `export function f …` / `export class C …`.
            Statement::ExportDeclaration(declaration) => {
                for name in declaration_names(&declaration.declaration) {
                    exports.push(LocalExport {
                        exported: name.clone(),
                        local: name,
                    });
                }
            }
            // `export { a, b as c }` — local bindings under their export names.
            Statement::ExportNamedDeclaration(declaration) => {
                for specifier in &declaration.specifiers {
                    exports.push(LocalExport {
                        exported: module_export_name(&specifier.exported),
                        local: module_export_name(&specifier.local),
                    });
                }
            }
            // `export default function f` / `export default class C` — the binding `f` / `C`, live,
            // under `default` (D-420): `f = 2` in the module changes what importers of `default` see.
            Statement::ExportDefaultDeclaration(declaration) => {
                use oxc_ast::ast::ExportDefaultDeclarationKind as K;
                let id = match &declaration.declaration {
                    K::FunctionDeclaration(function) => function.id.as_ref(),
                    K::ClassDeclaration(class) => class.id.as_ref(),
                    _ => None,
                };
                if let Some(id) = id {
                    exports.push(LocalExport {
                        exported: "default".to_owned(),
                        local: id.name.to_string(),
                    });
                }
            }
            _ => {}
        }
    }
    exports
}

/// The names a declaration binds — every declarator of a `var`/`let`/`const`, or a function/class name.
pub(crate) fn declaration_names(declaration: &oxc_ast::ast::Declaration<'_>) -> Vec<String> {
    use oxc_ast::ast::Declaration as D;
    let mut names = Vec::new();
    match declaration {
        D::VariableDeclaration(variable) => {
            for declarator in &variable.declarations {
                pattern_names(&declarator.id, &mut names);
            }
        }
        D::FunctionDeclaration(function) => {
            if let Some(id) = &function.id {
                names.push(id.name.to_string());
            }
        }
        D::ClassDeclaration(class) => {
            if let Some(id) = &class.id {
                names.push(id.name.to_string());
            }
        }
        _ => {}
    }
    names
}

/// Every name a binding pattern introduces — an identifier, or each binding of a destructuring one.
fn pattern_names(pattern: &oxc_ast::ast::BindingPattern<'_>, into: &mut Vec<String>) {
    use oxc_ast::ast::BindingPattern as P;
    match pattern {
        P::BindingIdentifier(identifier) => into.push(identifier.name.to_string()),
        P::AssignmentPattern(assignment) => pattern_names(&assignment.left, into),
        P::ObjectPattern(object) => {
            for property in &object.properties {
                pattern_names(&property.value, into);
            }
            if let Some(rest) = &object.rest {
                pattern_names(&rest.argument, into);
            }
        }
        P::ArrayPattern(array) => {
            for element in array.elements.iter().flatten() {
                pattern_names(element, into);
            }
            if let Some(rest) = &array.rest {
                pattern_names(&rest.argument, into);
            }
        }
    }
}

/// A function's ECMAScript `.length` from its parameter list: the count of parameters before the first
/// one with a default value, with a rest parameter not counted (ExpectedArgumentCount) (D-298).
fn arity_of(params: &oxc_ast::ast::FormalParameters<'_>) -> u32 {
    let count = params
        .items
        .iter()
        .take_while(|param| param.initializer.is_none())
        .count();
    u32::try_from(count).unwrap_or(0)
}

/// Whether a sloppy plain function with these parameters and this body gets a **mapped** `arguments`
/// object (D-399) — the caller has already checked it is sloppy and not an arrow, generator, async
/// function or class member.
///
/// Conservative on purpose. The parameter list must be simple (identifiers only, no defaults, no
/// rest), non-empty and free of duplicates, and must not name `arguments`; the body must name
/// `arguments`, must not declare it, and must hold no `with` and no direct `eval` call. A nested
/// function, arrow or class that names a parameter no longer refuses (D-479; D-446 did): it
/// captures the hidden mapped `arguments` object instead and reads and writes the parameter through
/// it, so `arguments[0] = 9` is seen by a closure over the first parameter. A function failing any
/// of these keeps the unmapped object and its parameters in slots, exactly as before.
fn maps_arguments(
    params: &oxc_ast::ast::FormalParameters<'_>,
    body: &oxc_ast::ast::FunctionBody<'_>,
) -> bool {
    use oxc_ast_visit::{Visit, walk};

    /// `nested` counts the functions, arrows and classes around the visitor; `ordinary` the
    /// non-arrow ones, whose `arguments` is not this function's.
    struct Scan {
        nested: usize,
        ordinary: usize,
        mentions: bool,
        refuses: bool,
    }
    impl<'a> Visit<'a> for Scan {
        fn visit_identifier_reference(
            &mut self,
            identifier: &oxc_ast::ast::IdentifierReference<'a>,
        ) {
            if identifier.name == "arguments" && self.ordinary == 0 {
                self.mentions = true;
            }
            // A closure naming a parameter reads and writes it through the mapped object too
            // (D-479), so a mention inside a nested function no longer refuses (D-446 did).
        }
        fn visit_binding_identifier(&mut self, identifier: &oxc_ast::ast::BindingIdentifier<'a>) {
            if identifier.name == "arguments" {
                self.refuses = true;
            }
        }
        fn visit_function(
            &mut self,
            function: &oxc_ast::ast::Function<'a>,
            flags: oxc_syntax::scope::ScopeFlags,
        ) {
            self.nested += 1;
            self.ordinary += 1;
            walk::walk_function(self, function, flags);
            self.nested -= 1;
            self.ordinary -= 1;
        }
        fn visit_arrow_function_expression(
            &mut self,
            arrow: &oxc_ast::ast::ArrowFunctionExpression<'a>,
        ) {
            self.nested += 1;
            walk::walk_arrow_function_expression(self, arrow);
            self.nested -= 1;
        }
        fn visit_class(&mut self, class: &oxc_ast::ast::Class<'a>) {
            self.nested += 1;
            self.ordinary += 1;
            walk::walk_class(self, class);
            self.nested -= 1;
            self.ordinary -= 1;
        }
        fn visit_call_expression(&mut self, call: &oxc_ast::ast::CallExpression<'a>) {
            // A direct `eval` anywhere — in a closure too — can reach a parameter by name.
            if matches!(call.callee.without_parentheses(), Expression::Identifier(callee) if callee.name == "eval")
            {
                self.refuses = true;
            }
            walk::walk_call_expression(self, call);
        }
        fn visit_with_statement(&mut self, statement: &oxc_ast::ast::WithStatement<'a>) {
            // A `with` in a closure resolves names at run time — conservatively, as `eval` does.
            if self.nested > 0 {
                self.refuses = true;
            }
            walk::walk_with_statement(self, statement);
        }
    }

    if params.rest.is_some() || params.items.is_empty() {
        return false;
    }
    let mut names: Vec<&str> = Vec::with_capacity(params.items.len());
    for param in &params.items {
        let (oxc_ast::ast::BindingPattern::BindingIdentifier(identifier), None) =
            (&param.pattern, &param.initializer)
        else {
            return false;
        };
        let name = identifier.name.as_str();
        if name == "arguments" || names.contains(&name) {
            return false;
        }
        names.push(name);
    }
    let mut scan = Scan {
        nested: 0,
        ordinary: 0,
        mentions: false,
        refuses: false,
    };
    scan.visit_function_body(body);
    scan.mentions && !scan.refuses
}

/// Annex B.3.3 (D-418): the sloppy block-level function declarations nested in `statements` (a
/// function body, script or eval body) whose name could also be a `var` there — plain functions
/// (not generators or async), not a name in `excluded`, and not lexically declared (`let`, `const`,
/// `class`, a catch parameter) by any enclosing block, whose `var` would be an early error. Each
/// with its declaration's source offset.
/// The function a statement declares: a `FunctionDeclaration`, or one under labels — a
/// labelled function is hoisted as the function it labels (§14.13 `LabelledItem`, B.3.1; D-447).
fn declared_function<'s, 'a>(
    statement: &'s Statement<'a>,
) -> Option<&'s oxc_ast::ast::Function<'a>> {
    match statement {
        Statement::FunctionDeclaration(function) => Some(function),
        Statement::LabeledStatement(labeled) => declared_function(&labeled.body),
        _ => None,
    }
}

/// Whether any parameter runs code before the body — a default, or a pattern, whose own defaults
/// and computed keys can close over an earlier parameter. A pattern without either has no
/// expression in the specification's sense (`ContainsExpression`), but counting it costs nothing a
/// program can see: what is decided on this is a parameter's cell and a body `var`'s separate
/// binding (D-457, D-458), which only a closure among the parameters could tell apart.
fn has_parameter_expressions(params: &oxc_ast::ast::FormalParameters<'_>) -> bool {
    params.rest.as_ref().is_some_and(|rest| {
        !matches!(
            rest.rest.argument,
            oxc_ast::ast::BindingPattern::BindingIdentifier(_)
        )
    }) || params.items.iter().any(|param| {
        param.initializer.is_some()
            || !matches!(
                param.pattern,
                oxc_ast::ast::BindingPattern::BindingIdentifier(_)
            )
    })
}

fn annexb_functions(
    statements: &[Statement<'_>],
    excluded: &std::collections::HashSet<String>,
) -> Vec<(String, u32)> {
    fn lexical_of(statements: &[Statement<'_>], into: &mut std::collections::HashSet<String>) {
        for statement in statements {
            match statement {
                Statement::VariableDeclaration(declaration) if !declaration.kind.is_var() => {
                    let mut names = Vec::new();
                    for declarator in &declaration.declarations {
                        collect_binding_names(&declarator.id, &mut names);
                    }
                    into.extend(names);
                }
                Statement::ClassDeclaration(class) => {
                    if let Some(id) = &class.id {
                        into.insert(id.name.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    fn list(
        statements: &[Statement<'_>],
        above: &std::collections::HashSet<String>,
        excluded: &std::collections::HashSet<String>,
        out: &mut Vec<(String, u32)>,
    ) {
        let mut here = above.clone();
        lexical_of(statements, &mut here);
        // A block's function declarations are lexical in it, so a nested block's function of the
        // same name would meet them as a `var` — not Annex B applicable (D-447).
        let mut nested = here.clone();
        nested.extend(
            statements
                .iter()
                .filter_map(declared_function)
                .filter_map(|function| function.id.as_ref().map(|id| id.name.to_string())),
        );
        for statement in statements {
            if let Some(function) = declared_function(statement)
                && let Some(id) = &function.id
                && !function.generator
                && !function.r#async
                && !here.contains(id.name.as_str())
                && !excluded.contains(id.name.as_str())
            {
                out.push((id.name.to_string(), function.span.start));
            }
            one(statement, &nested, excluded, out);
        }
    }
    fn one(
        statement: &Statement<'_>,
        above: &std::collections::HashSet<String>,
        excluded: &std::collections::HashSet<String>,
        out: &mut Vec<(String, u32)>,
    ) {
        match statement {
            Statement::BlockStatement(block) => list(&block.body, above, excluded, out),
            Statement::IfStatement(statement) => {
                list(
                    std::slice::from_ref(&statement.consequent),
                    above,
                    excluded,
                    out,
                );
                if let Some(alternate) = &statement.alternate {
                    list(std::slice::from_ref(alternate), above, excluded, out);
                }
            }
            Statement::LabeledStatement(labeled) => one(&labeled.body, above, excluded, out),
            Statement::WhileStatement(statement) => one(&statement.body, above, excluded, out),
            Statement::DoWhileStatement(statement) => one(&statement.body, above, excluded, out),
            Statement::WithStatement(statement) => one(&statement.body, above, excluded, out),
            Statement::ForStatement(statement) => {
                let mut here = above.clone();
                if let Some(oxc_ast::ast::ForStatementInit::VariableDeclaration(declaration)) =
                    &statement.init
                    && !declaration.kind.is_var()
                {
                    for declarator in &declaration.declarations {
                        let mut names = Vec::new();
                        collect_binding_names(&declarator.id, &mut names);
                        here.extend(names);
                    }
                }
                one(&statement.body, &here, excluded, out);
            }
            Statement::ForInStatement(statement) => {
                let mut here = above.clone();
                here.extend(loop_head_names(&statement.left));
                one(&statement.body, &here, excluded, out);
            }
            Statement::ForOfStatement(statement) => {
                let mut here = above.clone();
                here.extend(loop_head_names(&statement.left));
                one(&statement.body, &here, excluded, out);
            }
            Statement::SwitchStatement(switch) => {
                let all: Vec<&Statement<'_>> = switch
                    .cases
                    .iter()
                    .flat_map(|case| case.consequent.iter())
                    .collect();
                let mut here = above.clone();
                for case in &switch.cases {
                    lexical_of(&case.consequent, &mut here);
                }
                let mut nested = here.clone();
                nested.extend(
                    all.iter()
                        .filter_map(|statement| declared_function(statement))
                        .filter_map(|function| function.id.as_ref().map(|id| id.name.to_string())),
                );
                for statement in all {
                    if let Some(function) = declared_function(statement)
                        && let Some(id) = &function.id
                        && !function.generator
                        && !function.r#async
                        && !here.contains(id.name.as_str())
                        && !excluded.contains(id.name.as_str())
                    {
                        out.push((id.name.to_string(), function.span.start));
                    }
                    one(statement, &nested, excluded, out);
                }
            }
            Statement::TryStatement(statement) => {
                list(&statement.block.body, above, excluded, out);
                if let Some(handler) = &statement.handler {
                    let mut here = above.clone();
                    // A simple catch parameter does not block the hoisting (B.3.5): a `var` of
                    // its name in the catch block is no early error. A destructuring one does.
                    if let Some(param) = &handler.param
                        && !matches!(
                            param.pattern,
                            oxc_ast::ast::BindingPattern::BindingIdentifier(_)
                        )
                    {
                        let mut names = Vec::new();
                        collect_binding_names(&param.pattern, &mut names);
                        here.extend(names);
                    }
                    list(&handler.body.body, &here, excluded, out);
                }
                if let Some(finalizer) = &statement.finalizer {
                    list(&finalizer.body, above, excluded, out);
                }
            }
            _ => {}
        }
    }
    let mut top = std::collections::HashSet::new();
    lexical_of(statements, &mut top);
    let mut out = Vec::new();
    for statement in statements {
        one(statement, &top, excluded, &mut out);
    }
    out
}

/// Whether a function's parameters or body name `arguments` (D-414). Over-approximate — a nested
/// function's own `arguments` counts too — which only costs building an object nobody reads.
fn mentions_arguments(
    params: &oxc_ast::ast::FormalParameters<'_>,
    body: Option<&oxc_ast::ast::FunctionBody<'_>>,
) -> bool {
    use oxc_ast_visit::Visit;
    struct Mentions {
        found: bool,
    }
    impl<'a> Visit<'a> for Mentions {
        fn visit_identifier_reference(&mut self, it: &oxc_ast::ast::IdentifierReference<'a>) {
            if it.name == "arguments" {
                self.found = true;
            }
        }
    }
    let mut pass = Mentions { found: false };
    pass.visit_formal_parameters(params);
    if let Some(body) = body {
        pass.visit_function_body(body);
    }
    pass.found
}

/// Whether `expression` refers to `name` anywhere, nested functions included (over-approximate).
fn expression_mentions(expression: &Expression<'_>, name: &str) -> bool {
    use oxc_ast_visit::Visit;
    struct Mentions<'n> {
        name: &'n str,
        found: bool,
    }
    impl<'a> Visit<'a> for Mentions<'_> {
        fn visit_identifier_reference(&mut self, it: &oxc_ast::ast::IdentifierReference<'a>) {
            if it.name == self.name {
                self.found = true;
            }
        }
    }
    let mut pass = Mentions { name, found: false };
    pass.visit_expression(expression);
    pass.found
}

/// Whether `function`'s parameters or body refer to `name` — so a named function expression needs its
/// own-name binding (D-408). Over-approximate (a nested function's own `name` counts too), which only
/// costs a cell.
fn function_mentions(function: &oxc_ast::ast::Function<'_>, name: &str) -> bool {
    use oxc_ast_visit::Visit;
    struct Mentions<'n> {
        name: &'n str,
        found: bool,
    }
    impl<'a> Visit<'a> for Mentions<'_> {
        fn visit_identifier_reference(&mut self, it: &oxc_ast::ast::IdentifierReference<'a>) {
            if it.name == self.name {
                self.found = true;
            }
        }
    }
    let mut pass = Mentions { name, found: false };
    pass.visit_formal_parameters(&function.params);
    if let Some(body) = &function.body {
        pass.visit_function_body(body);
    }
    pass.found
}

/// `IsAnonymousFunctionDefinition` (D-407): a function, generator, async function or arrow with no
/// name of its own, or an anonymous class — parenthesized or not.
fn is_anonymous_definition(expression: &Expression<'_>) -> bool {
    match expression.without_parentheses() {
        Expression::FunctionExpression(function) => function.id.is_none(),
        Expression::ClassExpression(class) => class.id.is_none(),
        Expression::ArrowFunctionExpression(_) => true,
        _ => false,
    }
}

/// If `expression` is an anonymous function or an arrow — the values ECMAScript NamedEvaluation names
/// from the binding or property they are assigned to — its `.length`, so the inferred name can be
/// stamped onto it (D-298). A *named* function expression keeps its own name, so it is not one.
fn anonymous_function_arity(expression: &Expression<'_>) -> Option<u32> {
    // Through parentheses: `{ id: (function () {}) }` is still an anonymous definition (D-430).
    match expression.without_parentheses() {
        Expression::FunctionExpression(function) if function.id.is_none() => {
            Some(arity_of(&function.params))
        }
        Expression::ArrowFunctionExpression(arrow) => Some(arity_of(&arrow.params)),
        _ => None,
    }
}

/// A function's JavaScript-visible `.name` from the debug label the lowering gave it (D-298): empty for
/// an arrow or anonymous function, the class name for a constructor (`"C.constructor"` → `"C"`), empty
/// for a computed member (its name is set at runtime), and the bare method name otherwise (`"C.m"` →
/// `"m"`). A plain declared function's label already is its name.
fn js_name_of(debug: &str) -> String {
    match debug {
        "arrow" | "anonymous" => String::new(),
        other => match other.rsplit_once('.') {
            Some((prefix, "constructor")) => prefix.to_owned(),
            Some((_, "<computed>")) => String::new(),
            Some((_, method)) => method.to_owned(),
            None => other.to_owned(),
        },
    }
}

/// The constant for a string literal's value, which the parser escapes when it holds a lone
/// surrogate (D-395): such a literal is carried escaped and decoded by the runtime, every other
/// literal as the plain text it is.
/// Whether a string-literal key must take the computed path, where the runtime spells it as a
/// property name (D-395): one with a lone surrogate has no `String` spelling, and one beginning with
/// U+FDD0 — the runtime's ill-formed-key marker — is escaped there so the marked spelling stays
/// injective. Every other literal key is a static name, as before.
fn needs_computed_key(literal: &oxc_ast::ast::StringLiteral<'_>) -> bool {
    literal.lone_surrogates || literal.value.starts_with('\u{FDD0}')
}

fn string_constant(value: &str, lone_surrogates: bool) -> Constant {
    if lone_surrogates {
        Constant::EscapedString(value.to_owned())
    } else {
        Constant::String(value.to_owned())
    }
}

/// A `ModuleExportName` as a string — an identifier or a string-literal export name.
pub(crate) fn module_export_name(name: &oxc_ast::ast::ModuleExportName<'_>) -> String {
    use oxc_ast::ast::ModuleExportName as N;
    match name {
        N::IdentifierName(identifier) => identifier.name.to_string(),
        N::IdentifierReference(identifier) => identifier.name.to_string(),
        N::StringLiteral(literal) => literal.value.to_string(),
    }
}

/// One function being lowered.
struct Scope {
    /// Index into [`Lowering::functions`].
    function: usize,
    current: BlockId,
    /// Whether `current` already has a real terminator, so trailing statements are dead.
    terminated: bool,
    slots: HashMap<String, u32>,
    next_slot: u32,
    /// Names this function reads from an enclosing one, with the slot they land in here.
    ///
    /// Discovered during lowering rather than by a pre-pass: a name is a capture exactly when
    /// resolving it walks out of this scope, so the resolution *is* the analysis.
    captures: Vec<(String, u32)>,
    /// Slots holding a cell rather than the value itself.
    ///
    /// Per scope, because slot numbers restart in every function — slot zero is a different
    /// variable in each one, so a single set would confuse them.
    cells: std::collections::HashSet<u32>,
    /// Where an unlabelled `break` goes, innermost last.
    breaks: Vec<BlockId>,
    /// Where a raised exception goes, innermost last. Empty means out of the function.
    handlers: Vec<BlockId>,
    /// Where `continue` goes, innermost last. Separate from `breaks` because a `switch` is a
    /// `break` target and not a `continue` one.
    continues: Vec<BlockId>,
    /// Set while lowering a generator body: the resume points `yield` has produced. `None` for an
    /// ordinary function, so a `yield` outside a generator is refused rather than miscompiled.
    generator: Option<GenState>,
    /// The type of each SSA value this function has produced, indexed by [`ValueId::index`].
    ///
    /// Kept so a lowering step can ask an operand's type — arithmetic needs it to decide whether
    /// a result is a Number (both operands provably numbers, so it cannot be a BigInt and needs
    /// no rooting) or `Unknown` (a BigInt is possible, so the collector must be able to see it).
    /// Per scope because a `ValueId` is numbered within one function (D-248).
    value_types: Vec<Type>,
    /// The active `try … finally`s, innermost last (D-253). A `return`/`break`/`continue`/`throw`
    /// that leaves a protected region routes through these so each finally runs.
    finalizers: Vec<Finalizer>,
    /// Named labels in scope (D-262), innermost last: the label, its `break` target, and its
    /// `continue` target — `None` for a label on a non-loop (`break` leaves it; `continue` to it
    /// is a syntax error a program does not reach here).
    labels: Vec<(String, BlockId, Option<BlockId>)>,
    /// `let`/`const` slots [`Lowering::hoist`] declared (and, when shared, gave a cell) ahead of the
    /// function declarations that capture them. Their own statement must write into that cell
    /// rather than make a new one — a fresh cell there left every hoisted function holding the
    /// empty first one. Consumed on that first binding, so a later re-binding (a loop body's
    /// per-iteration `let`) still gets its fresh cell.
    predeclared: std::collections::HashSet<u32>,
    /// A parameter of an enclosing function whose `arguments` object is mapped, named here (D-479):
    /// its slot here, against the slot holding that `arguments` object here (a capture) and the
    /// parameter's position. Reads and writes go through the object, as the owner's own do, so
    /// `arguments[0] = 9` is seen by a closure and the closure's `a = 9` by `arguments[0]`.
    mapped_aliases: HashMap<u32, (u32, u32)>,
    /// A derived class's constructor: running off the end or a bare `return;` answers `this` (the
    /// binding `super(...)` set), so a parent that returned an object of its own is what `new`
    /// produces (D-375).
    returns_this: bool,
}

/// The resolved target of a logical assignment (`&&=`/`||=`/`??=`), evaluated once (D-264).
enum LogicalTarget {
    Slot(u32),
    /// A strict assignment to a name that resolves to no binding (D-385).
    Global(String),
    /// A name inside a `with` body, with the temporary [`Lowering::with_reference`] resolved it
    /// into (D-405).
    With {
        name: String,
        target: u32,
    },
    Static {
        object: ValueId,
        name: String,
    },
    Computed {
        object: ValueId,
        key: ValueId,
    },
    /// `o.#x &&= v` — the private name is resolved from the assignment's own target at each use
    /// (D-423).
    Private(ValueId),
    /// `super.x ||= v` (D-430).
    Super(classes::SuperRef),
}

/// The name of a class field as the constructor needs to see it.
///
/// A plain `x = 1` carries its name. A computed `[k] = 1` has its key evaluated once at class
/// definition — in source order with the other members, which is the one observable thing about
/// *when* — and parked in a synthetic class-scope slot; the constructor captures that slot and
/// reads the already-computed key from it, so the key is not re-evaluated per instance (D-270).
enum FieldKey {
    Named(String),
    Computed(String),
    /// `#x = 1`: where the private name is, and the `#x` text a field's anonymous function is
    /// named by (D-417).
    Private(PrivateKey, String),
    /// The class's brand — added before any field when the class has private methods or
    /// accessors, which are then reached through it rather than copied onto the object (D-417).
    Brand(PrivateKey),
    /// A decorated field or auto-accessor storage (D-436): the field, the hidden cell holding the
    /// class's decoration array, and where in it the field's initialiser runner is (its
    /// extra-initialiser runner follows).
    Decorated(Box<FieldKey>, String, u32),
    /// The decorated methods' extra initialisers (D-436), entry `.1` of the decoration array in the
    /// cell `.0` — run on the object before its fields.
    DecoratorExtras(String, u32),
}

/// Where one of a class evaluation's private names is (D-423): entry `index` of the table in the
/// hidden slot `table`. A class evaluation makes all its private names — one per field, and its
/// brands — in one run-time call, so the cost per name is a table entry, not a binding, a capture
/// and a call of its own (a class with thousands of private fields used to take minutes to compile).
#[derive(Clone)]
struct PrivateKey {
    table: String,
    index: u32,
}

/// A static field or a `static {}` block — what a class's static initialiser runs, in source order,
/// with the constructor as `this` (D-417).
enum StaticElement<'s, 'a> {
    Field(FieldKey, Option<&'s Expression<'a>>),
    Block(&'s oxc_ast::ast::StaticBlock<'a>),
}

/// What a private identifier names inside its class (D-417). Every slot here is a hidden binding of
/// the scope enclosing the class, named so no identifier can spell it and numbered per class so a
/// nested class never shadows an outer one's.
#[derive(Clone)]
struct PrivateBinding {
    /// The private name an object is checked against: the field's own name, or — for a method or
    /// accessor — the class's (static or instance) brand.
    key: PrivateKey,
    /// A field, rather than a method or accessor.
    field: bool,
    /// A private method's closure slot — a cell, since sibling methods capture it before it is made.
    method: Option<String>,
    /// A private accessor's getter slot (a cell).
    getter: Option<String>,
    /// A private accessor's setter slot (a cell).
    setter: Option<String>,
}

/// How an immutable binding refuses an assignment (D-408).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Immutable {
    /// A `const`, or a class expression's own name: a `TypeError` always.
    Const,
    /// A named function expression's own name: a `TypeError` in strict code, ignored otherwise.
    FunctionName,
}

/// What a generator body accumulates as it lowers: one resume point per `yield`, and which slots
/// are the body's own locals (kept on the generator's frame so they survive a suspension).
struct GenState {
    /// The next resume-state number to hand out; `0` is the body's start.
    next_state: u32,
    /// `(state, block)` for each `yield`'s resume point, for the entry dispatch.
    resumes: Vec<(u32, BlockId)>,
    /// Slots that are the body's own locals or parameters, with the hidden key they live under on
    /// the generator's frame. A `Variable` would be lost on suspension; a property on the object is
    /// not — which is what lets a loop counter survive a `yield`. Captures are **not** in here:
    /// they are re-loaded from the closure at every resume, so they persist on their own.
    locals: HashMap<u32, String>,
    /// Whether this is an async function's body rather than a generator's (D-249). An async body
    /// suspends on `await` — lowered through the same `yield` machinery — and the outer drives it
    /// with a promise instead of returning it. `yield` is refused here and `await` in a plain
    /// generator.
    is_async: bool,
    /// Whether this is an async *generator*'s body (D-267) — one with both `yield` and `await`. Its
    /// suspensions record `GEN_AWAITING` so the driver can tell a yield (surface to the consumer)
    /// from an await (chain and resume). A plain async function or sync generator leaves it unset.
    is_async_generator: bool,
}

/// What the code around a direct `eval` lets it contain (D-423).
#[derive(Clone, Copy, Default)]
struct EvalPermits {
    /// Inside a derived class constructor's own body, where `super()` is allowed.
    super_call: bool,
    /// Inside a class field initialiser, where `arguments` is an error.
    in_field: bool,
    /// Inside a method, accessor, class constructor, field initialiser or static block — code with
    /// a `[[HomeObject]]` — where `super.x` is allowed (PerformEval's `inMethod`, D-445). An arrow
    /// keeps its enclosing function's; any other function starts without.
    super_property: bool,
}

/// An assignment target's reference, evaluated before the value it receives
/// ([`Lowering::target_reference`]): a member's object and computed key (not yet converted), or a
/// `super` property reference (D-445).
#[derive(Clone, Copy)]
enum TargetRef {
    Member(ValueId, Option<ValueId>),
    Super(classes::SuperRef),
}

/// A static member's key: a name, or a computed key evaluated at definition (D-270).
enum StaticKey {
    Named(String),
    Computed(Held),
}

/// A value a class definition keeps live across its members (D-423): the value itself, or the
/// generator local it was spilled to when a member may suspend in between.
#[derive(Clone, Copy)]
enum Held {
    Value(ValueId),
    Slot(u32),
}

/// One active `try … finally` (D-253). Every way out of the protected region — falling off the end,
/// `return`, `throw`, `break`, `continue` — routes to `entry`, which runs the finally block once and
/// then replays the completion recorded in `completion`/`value`. Nested finallys chain: an outer
/// `Finalizer` is still on the stack while an inner one's dispatch is built, so a `return` inside two
/// of them runs both.
struct Finalizer {
    /// The block that runs the finally body and then dispatches on `completion`.
    entry: BlockId,
    /// Slot holding the completion code: `0` normal, `1` return, `2` throw, `3+` a break/continue
    /// registered in `pending`.
    completion: u32,
    /// Slot holding the value a `return` carries or a `throw` is unwinding.
    value: u32,
    /// `breaks.len()` when this finalizer was pushed — a plain `break` crosses exactly the finallys
    /// pushed at this same loop depth, so this tells which ones its jump has to run first.
    breaks_len: usize,
    /// `continues.len()` when pushed, for `continue` by the same reasoning.
    continues_len: usize,
    /// The break/continue jumps that route through this finally, each with the code that names it and
    /// what to do after the finally runs.
    pending: Vec<Pending>,
    /// The next break/continue code to hand out.
    next_code: f64,
}

/// A break/continue routed through a [`Finalizer`]: after the finally runs and `completion` equals
/// `code`, do `action`.
struct Pending {
    code: f64,
    action: PendingAction,
}

/// What a [`Pending`] does once its finally has run: jump straight to the loop target (this finally
/// was the last one crossed), or route on to the next-outer finally (more remain before the target).
enum PendingAction {
    Jump(BlockId),
    Route {
        entry: BlockId,
        completion: u32,
        code: f64,
    },
}

// **The three jump-target stacks live here and not on `Lowering`, because a `BlockId` names a
// block *within one function* and nothing about the type says which.** Held module-wide, a
// function defined inside a `try` inherited the enclosing function's catch block — and since
// block numbering restarts per function, that id also existed in the nested one, so the
// verifier's `NoSuchBlock` check saw nothing wrong and the jump silently went to a block of
// the nested function's own. For `[1, 2].slice({valueOf: function () { throw … }})` the id
// landed on the very block doing the jumping, which Cranelift emitted as `b .`: the program
// did not throw, it spun for ever (D-206). Per-scope, the stacks start empty for every nested
// function and an arrow, which is also what the language says — a `throw` inside a function
// leaves that function, and an enclosing `try` catches it at the *call*, not at the throw.

struct Lowering {
    functions: Vec<Function>,
    /// Innermost last. A nested function pushes; finishing it pops.
    scopes: Vec<Scope>,
    unsupported: Vec<Unsupported>,
    /// Names a closure must share rather than copy, from [`crate::escape`].
    shared: std::collections::HashSet<String>,
    /// A script's top-level `var`s whose cells are made where they are bound rather than where they
    /// are hoisted (D-443): handed to the program's [`Lowering::hoist`], which takes it so no nested
    /// hoist sees it.
    defer_cells: std::collections::HashSet<String>,
    /// The slots of the `var`s [`Lowering::hoist`] left without a cell, made by the binding loop.
    deferred_cells: HashMap<String, u32>,
    /// The computed key an anonymous class about to be lowered is named from (`{ [k]: class {} }`,
    /// NamedEvaluation at run time, D-430) — taken by the class, so a nested one never sees it.
    class_name_key: Option<ValueId>,
    /// The functions that are generators (1), async (2) or async generators (3), by id — stamped
    /// with their `[[Prototype]]` when their closure is made (D-401).
    function_kinds: HashMap<u32, u8>,
    /// Functions without `[[Construct]]`: arrows, methods, accessors, generators and async
    /// functions (D-428). Their closures are made without a `prototype` object (a generator's is
    /// made by its kind stamp) and `new`/`extends` refuse them.
    non_constructors: std::collections::HashSet<u32>,
    /// Source offsets of the function expressions that are an object literal's methods or
    /// accessors — not constructors (D-428).
    method_functions: std::collections::HashSet<u32>,
    /// Whether the code being lowered is strict — a module, a class body, or under a `"use strict"`
    /// directive. Lexical: a nested function inherits it. A non-strict function that binds its own
    /// `this` is marked `sloppy_this`, so its incoming `this` is coerced on entry.
    strict: bool,
    /// Set just before a derived class's explicit constructor is lowered, and taken by it.
    derived_constructor_pending: bool,
    /// The next function `lower_function` lowers is a class constructor, which `[[Call]]` refuses
    /// (D-430).
    class_constructor_pending: bool,
    /// The next function lowered is a method, accessor or class constructor — it has a
    /// `[[HomeObject]]`, so a direct `eval` in it may name `super.x` (D-445). Taken by it.
    method_pending: bool,
    /// What a direct `eval` here may contain (D-423): `super()` only in a derived constructor's own
    /// body, and neither `super()` nor `arguments` in a class field initialiser. Arrows inherit both;
    /// every other function resets them.
    eval_permits: EvalPermits,
    /// While a function's parameter list is lowered: that function's index, whether it is an
    /// ordinary function (one with an `arguments` object) and whether a parameter is named
    /// `arguments` (D-431). A sloppy direct eval there that declares `var arguments` is a
    /// `SyntaxError`.
    in_parameters: Option<(usize, bool, bool)>,
    /// The names the parameter list in [`Lowering::in_parameters`] binds (D-446): a sloppy direct
    /// eval there that declares a `var` of one of them is a `SyntaxError`.
    parameter_names: Vec<String>,
    /// The source text of the code being lowered, which each function's `[[SourceText]]` is a
    /// range of (D-431). Swapped for an inline direct eval's own text while that is lowered.
    source_text: Option<std::sync::Arc<str>>,
    /// The source range of the function about to be lowered, set by the caller that has the
    /// syntax node in hand and taken by `lower_function`/`lower_generator` (D-431).
    pending_source: Option<(u32, u32)>,
    /// An object literal's method or accessor: its function's span start → the whole property's
    /// range, which is that function's source text (`get f() {}`, not just `() {}`).
    method_sources: HashMap<u32, (u32, u32)>,
    /// The lexical environments open around the code being lowered (D-431): the function each
    /// belongs to, the names it declares, and whether a sloppy eval's `var` of one of them is a
    /// `SyntaxError` there — every environment but a catch clause's parameters (B.3.4).
    lexical_stack: Vec<(usize, Vec<String>, bool)>,
    /// The `let`/`const`/`class` names declared at the top of each function body or script, by
    /// function index (D-431).
    top_lexical: HashMap<usize, Vec<String>>,
    /// The slot holding the script's **completion value**, when the program's result is that value
    /// rather than what a top-level `return` hands back — run-time code (`eval`, `new Function`,
    /// D-381). Every expression statement lowered directly in the program function writes here.
    completion: Option<u32>,
    /// How many scopes deep the code whose completion value [`Lowering::completion`] records is:
    /// 1 for a program, deeper for a direct `eval` lowered inline in a function (D-387). Expression
    /// statements write the completion only at exactly this depth, never in a nested function.
    completion_depth: usize,
    /// Whether the program's top-level `var`s are published to the global object when it completes —
    /// an indirect `eval` of sloppy code, whose var declarations are global bindings (D-381).
    publish_vars: bool,
    /// Whether this is the main script and it can reach its global object (D-406): its top-level
    /// `var` and function bindings are then cells, published on the global object as accessors
    /// over those cells.
    script_globals: bool,
    /// Whether the source is run-time text that held a lone surrogate, handed over in the parser's
    /// escape (`wtf8::to_escaped`, D-437): every U+FFFD in a string, template or pattern is then an
    /// escape to decode, never a literal replacement character.
    escaped_source: bool,
    /// For each inline direct eval being lowered (D-387), innermost last: the source offsets of
    /// its tagged templates, in order (D-451). Each evaluation of eval code is a new parse, so its
    /// sites are new each time: a template there is cached in a table the eval makes on entry —
    /// the hidden binding [`EVAL_TEMPLATES`] — at the index of its offset here, not in the realm's
    /// registry under a number fixed at build time.
    eval_template_sites: Vec<Vec<u32>>,
    /// Whether the error being lowered is a derived constructor's construction failure — its
    /// `return` of a non-object, or `this` never bound — rather than its body's (D-451).
    construct_epilogue: bool,
    /// Whether a call through a *local* binding named `eval` may be a direct eval (D-447): only
    /// when the program can hand `%eval%` to one — it names `eval` other than as a callee, or has a
    /// `with` — so a program with its own `function eval` never links the run-time compiler.
    local_eval_direct: bool,
    /// The JS-visible `.name` the next function lowered takes, whatever its source name says — the
    /// `anonymous` a `new Function` is called, which is otherwise this lowering's own word for "no
    /// name" and would come out as `""` (D-381).
    next_js_name: Option<String>,
    /// Functions that would bind `arguments` if something asked for it, innermost last.
    ///
    /// An arrow is absent from this, which is what makes it inherit the enclosing function's —
    /// the same rule `this` follows, and it falls out of the lookup rather than being a case.
    binds_arguments: Vec<usize>,
    /// Functions that would bind `new.target` if the body read it, innermost last — every non-arrow
    /// function (an arrow inherits the enclosing one, the same rule `this` and `arguments` follow).
    /// A generator or async body is [`NO_NEW_TARGET`]: it can never be constructed, so its
    /// `new.target` — and an arrow's or a direct `eval`'s inside it — is always `undefined`, answered
    /// as a constant rather than a slot (D-279, D-445).
    binds_new_target: Vec<usize>,
    /// Labels waiting to be attached to the loop or switch about to be lowered (D-262) — a stack, so
    /// `a: b: for (…)` attaches both. A `LabeledStatement` whose body is one of those pushes here;
    /// the loop's `enter_loop` (or the switch) drains them, registering each with the construct's
    /// `break`/`continue` targets.
    pending_labels: Vec<String>,
    /// The resource-stack slot of each enclosing scope that holds a `using` declaration, innermost
    /// last (D-419). A `using` always sits directly in such a scope, so the innermost is its own —
    /// in its own function, since every function body that holds one opens its own.
    using_stacks: Vec<u32>,
    /// Hands out distinct names for the generator-local slots a `yield` in expression position
    /// spills its live operands into (D-276). Module-wide, so two generators never collide.
    spill_counter: u32,
    /// The private names of the classes being lowered, innermost last (D-417): a private identifier
    /// resolves lexically, to the nearest enclosing class that declares it.
    private_scopes: Vec<HashMap<String, PrivateBinding>>,
    /// Numbers each class's hidden private slots apart.
    private_counter: u32,
    /// Set while lowering an ES module's body (D-294): this module's index into the registry, used to
    /// store its exports. `None` for a script, where `export` is a syntax error the parser already
    /// rejected.
    module_index: Option<u32>,
    /// The bindings this module imports, by local name. Each read of the name becomes a load from the
    /// exporting module's slot in the registry rather than a variable or global (D-294). Lowering-wide
    /// (not per-scope) so a nested function in the module sees the same imports; cleared between
    /// modules.
    module_imports: HashMap<String, ModuleImport>,
    /// The functions whose `arguments` object is **mapped** (D-399), by index into `functions`:
    /// their parameters are read and written through it ([`Op::ParamGet`]/[`Op::ParamSet`]) rather
    /// than through their slots. Absent for every other function, which is almost all of them.
    mapped: HashMap<usize, MappedParameters>,
    /// Set when this unit is a run-time direct eval called from a function (D-450).
    function_eval: Option<FunctionEval>,
    /// The `var`s a direct eval in a function's parameter list declared, by (function, name): bindings
    /// of the parameters' environment, which the body's own `var` of the name does not share (D-450).
    parameter_eval_vars: std::collections::HashSet<(usize, String)>,
    /// The `with` statements whose bodies are being lowered, innermost last (D-405). Lowering-wide
    /// rather than per-scope, so a function nested in the body sees them too. Empty — and every
    /// identifier lowered exactly as without `with` — everywhere else.
    with_scopes: Vec<WithScope>,
    /// Early errors found while lowering — `SyntaxError`s the parser does not report.
    early_errors: Vec<String>,
    /// Immutable bindings (D-408), by (function, slot): `Const` for a `const` or a class
    /// expression's own name, which every assignment refuses with a `TypeError`; `FunctionName`
    /// for a named function expression's own name, which strict code refuses and sloppy code
    /// silently does not change.
    immutable: HashMap<(usize, u32), Immutable>,
    /// Lexical bindings with a temporal dead zone (D-409), by (function, slot): `false` until the
    /// lowering has passed the declaration that initialises the binding. A use lowered while it is
    /// `false` checks for the hole marker at run time; one lowered after needs no check.
    tdz: HashMap<(usize, u32), bool>,
    /// Annex B.3.3 (D-418): the source offsets of the sloppy block-level function declarations
    /// that also assign a function-level `var` of the same name when evaluated, and that `var`'s
    /// slot, by (function, name).
    annexb_spans: std::collections::HashSet<u32>,
    annexb_slots: HashMap<(usize, String), u32>,
    /// Lowering a `Function`-constructor unit: its `anonymous` function has no binding of its own
    /// name (§20.2.1.1.1 CreateDynamicFunction), unlike a written named function expression.
    dynamic_function: bool,
    /// Where each binding's hole-marker store is (function, block, instruction), so the store can
    /// be dropped at the end when no dead-zone check ever reads it (D-409) — the common case, which
    /// then costs nothing.
    hole_stores: HashMap<(usize, u32), (usize, BlockId, usize, usize)>,
    /// Every generator (and async) body function, with its `this` slot — rewritten at the end so
    /// the values live across a suspension survive it (D-432).
    generator_bodies: Vec<(usize, u32)>,
    /// Bindings some dead-zone check reads, whose hole store must stay.
    needs_hole: std::collections::HashSet<(usize, u32)>,
    /// Hands out the distinct hidden slot names the `with` objects live under.
    with_counter: u32,
    /// The entry script's index in the `import()` tables, when a script calls `import()` (D-411).
    script_importer: Option<u32>,
    /// Whether the driver answers the entry module's evaluation promise (D-411).
    async_entry: bool,
    /// The decorator runtime's factory, once a decorated class has needed it (D-436).
    decorator_helper: Option<FunctionId>,
    /// The unit's variable-environment names that live **outside** it (D-438): a sloppy eval's
    /// `var`s and functions at global scope (properties of the global object), or a run-time
    /// direct eval's in a function (properties of the caller's eval-variables object, or the
    /// caller's own bindings through its environment object). Function 0 declares no slot for
    /// them; its reads resolve them as free names and its declarations store through
    /// [`Lowering::dynamic_store`]. An inline direct eval in a function with an eval-variables
    /// object (D-446) makes its new names dynamic for its own code, at its own depth.
    dynamic_vars: HashMap<String, DynamicVar>,
    /// The depth of [`Lowering::scopes`] the [`Lowering::dynamic_vars`] belong to: 1, function 0,
    /// for a run-time unit; the caller's for an inline direct eval (D-446).
    dynamic_depth: usize,
    /// The unit registers its top-level lexical declarations in the global lexical environment
    /// (D-438): a script that may compile code at run time, or a script run by `evalScript`.
    register_lexicals: bool,
    /// The unit is a script `$262.evalScript` runs (D-438).
    script_unit: bool,
    /// The driver answers the entry module's namespace (D-438, [`lower_module_namespace`]).
    namespace_entry: bool,
    /// The script's top-level lexical names, once registered (D-438).
    global_lexicals: Vec<String>,
    /// The unit asks the global lexical environment for the names it does not bind (D-438): a
    /// script that runs scripts, which gets the environment from the runtime.
    lexical_scope: bool,
    /// Annex B function `var`s that are [`Lowering::dynamic_vars`], by (function, name).
    annexb_dynamic: std::collections::HashSet<(usize, String)>,
    /// The functions with an eval-variables object (D-438), innermost last: function index and the
    /// object's hidden slot name.
    eval_variables: Vec<EvalVariables>,
    /// For a `with` reference that may resolve through a declarative object (D-438), the temporary
    /// holding the `this` a call through it passes: `undefined` for a declarative hit.
    with_this: HashMap<u32, u32>,
}

/// A function's eval-variables object (D-438). A type of its own rather than a `(usize, String)`
/// pair: the runtime's always-linked code grows vectors of that pair, and thin LTO resolved its
/// growth to this crate's copy, linking a second allocator path into every program.
#[derive(Clone, Debug)]
struct EvalVariables {
    /// The function's index.
    function: usize,
    /// The object's hidden slot name.
    slot_name: String,
    /// The names of the function's variable environment when its body starts — its parameters,
    /// `var`s, functions and `arguments` (D-450). A slot of the same name inside a block (a catch
    /// parameter, a `let`) is not one of these: an eval's `var` of it is a new binding of the
    /// variable environment.
    own: std::collections::HashSet<String>,
}

/// A run-time direct eval called from a function (D-450): its top level is that function's eval code.
#[derive(Clone, Debug)]
struct FunctionEval {
    /// The caller's variable-environment names ([`DirectEval::own`]).
    own: Vec<String>,
    /// Its sloppy `var`s join the caller's variable environment (it has an eval-variables object).
    joins: bool,
}

/// Where a [`Lowering::dynamic_vars`] name lives (D-438).
#[derive(Clone, Debug)]
enum DynamicVar {
    /// A property of the global object.
    Global,
    /// A property of the object in this hidden slot of function 0.
    Object(String),
}

/// An enclosing `with` statement (D-405).
struct WithScope {
    /// The hidden name of the slot holding the statement's object — `" with0"`, `" with1"`, … — in
    /// the function that owns the statement. A function nested in the body reaches it by the
    /// ordinary capture machinery, like any other name it reads from outside.
    slot_name: String,
    /// The owning function's index in [`Lowering::scopes`].
    depth: usize,
    /// The owning function's bindings when the statement began. A name bound there *now* to a
    /// different slot, or newly, was declared inside the body — a block `let`/`const`/`class` or
    /// a block function — and is an inner binding the object does not shadow. A `var` is hoisted
    /// to the function, so it is in here and still goes through the object.
    outer: HashMap<String, u32>,
    /// A declarative environment presented as an object (D-438) — a run-time direct eval's
    /// environment or eval-variables object, the global lexical environment: a call through a
    /// name it holds passes `undefined` as `this`, not the object.
    declarative: bool,
    /// The names the object can hold, when they are known when the code is compiled (D-438): a
    /// run-time direct eval's environment, the global lexical environment as it stands. A name
    /// outside them does not ask the object — no branch per free name, which made a function of
    /// ten thousand global reads in eval code too big to compile.
    names: Option<std::collections::HashSet<String>>,
}

/// Where a mapped-`arguments` function's parameters live (D-399).
struct MappedParameters {
    /// A private slot holding the function's own `arguments` object — a copy, so a sloppy
    /// `arguments = …` cannot redirect the parameters, which stay bound to the original object.
    arguments: u32,
    /// The parameter slots, by position. A read or write of one of these becomes a
    /// [`Op::ParamGet`]/[`Op::ParamSet`] at that position.
    slots: Vec<u32>,
}

/// The hidden name of the slot a mapped-`arguments` function keeps its `arguments` object in, which
/// a nested function naming a parameter captures (D-479). No identifier can spell it.
const MAPPED_ARGUMENTS_PREFIX: &str = " mapped";

fn mapped_arguments_name(function: usize) -> String {
    format!("{MAPPED_ARGUMENTS_PREFIX}{function}")
}

/// What a local name bound by an `import` refers to in another module (D-294).
#[derive(Clone)]
enum ModuleImport {
    /// `import { x } from 'm'` / `import { y as x } from 'm'` — the module's index and the exported name.
    Named(u32, String),
    /// `import x from 'm'` — the module's `default` export.
    Default(u32),
    /// `import * as x from 'm'` — the module's whole exports object.
    Namespace(u32),
    /// `import defer * as x from 'm'` — the module's deferred namespace, which evaluates it on first
    /// use (D-420).
    DeferredNamespace(u32),
}

/// The grammar-illegal name the module registry is bound under, so a module body and any nested
/// function in it reach it by ordinary capture. A module init takes it as its one parameter; the
/// driver passes the same object to every module (D-294).
const MODULE_REGISTRY: &str = " registry";

/// The keys the generator lowering and the runtime's driver share on a generator's *frame* — the
/// engine-owned object the body runs on as its `this`, which the program never holds (D-435): the
/// resume state, the value passed to `next`, the value `yield` produced, and the return value.
const GEN_STATE_KEY: &str = "__genState";
const GEN_SENT_KEY: &str = "__genSent";
/// Set on a resume that is a *throw* rather than a value: a rejected `await` (D-249/D-292) or
/// `generator.throw()`. The resume point raises the sent value instead of returning it, so an inner
/// `try`/`catch` catches it (D-293). Must match `GEN_THROW` in the runtime.
const GEN_THROW_KEY: &str = "__genThrow";
/// Set by a generator's `return(v)` around the resume it makes: the suspended `yield` becomes a
/// `return v`, so the body's `finally` blocks run (D-392). Must match `GEN_RETURNING` in the runtime.
const GEN_RETURNING_KEY: &str = "__genReturning";
const GEN_YIELDED_KEY: &str = "__genYielded";
const GEN_RETURN_KEY: &str = "__genReturn";
/// The caller's `this`, kept on the frame because the body's own `this` is the frame.
const GEN_THIS_KEY: &str = "__genThis";
/// Set on each suspension of an async generator: `true` for an `await`, `false` for a `yield`, so the
/// async-generator driver can tell them apart (D-267).
const GEN_AWAITING_KEY: &str = "__genAwaiting";
/// The body's return value tells the runtime what it did: `0` yielded, `1` finished.
const GEN_YIELD_SIGNAL: f64 = 0.0;
const GEN_DONE_SIGNAL: f64 = 1.0;
/// Numbers tagged template sites, across every unit this process lowers (D-432).
static TEMPLATE_SITES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The hidden binding of an inline direct eval's template table (D-451) — a name no identifier can
/// spell, captured by the eval's functions as any binding is.
const EVAL_TEMPLATES: &str = " templates";
/// The mark at the head of a derived constructor's construction-failure message (D-451): the
/// runtime raises the error without it and, when the constructor was called from another realm,
/// raises it again in that realm. The runtime's `CONSTRUCT_EPILOGUE` is the same character.
const CONSTRUCT_EPILOGUE: char = '\u{1}';

/// The source offsets of every tagged template in `program`, in order (D-451).
fn tagged_template_sites(program: &Program<'_>) -> Vec<u32> {
    use oxc_ast_visit::Visit;
    struct Sites(Vec<u32>);
    impl<'a> Visit<'a> for Sites {
        fn visit_tagged_template_expression(
            &mut self,
            expression: &oxc_ast::ast::TaggedTemplateExpression<'a>,
        ) {
            self.0.push(expression.span.start);
            oxc_ast_visit::walk::walk_tagged_template_expression(self, expression);
        }
    }
    let mut sites = Sites(Vec::new());
    sites.visit_program(program);
    sites.0.sort_unstable();
    sites.0
}
/// A sync `yield*` suspending on the inner iterator's result object itself, which `next` hands
/// to the caller as it is — `GeneratorYield(innerResult)`, never re-wrapped (D-432).
const GEN_YIELD_RAW_SIGNAL: f64 = 2.0;

impl Lowering {
    fn new(name: &str) -> Self {
        // Function zero is the program itself. Stamped rather than left to the default, so
        // every producer of a `Function` reads the same way.
        let mut function = Function::new(name);
        function.id = FunctionId(0);
        let entry = function.entry;
        let mut lowering = Self {
            functions: vec![function],
            shared: std::collections::HashSet::new(),
            defer_cells: std::collections::HashSet::new(),
            deferred_cells: HashMap::new(),
            class_name_key: None,
            function_kinds: HashMap::new(),
            non_constructors: std::collections::HashSet::new(),
            method_functions: std::collections::HashSet::new(),
            strict: false,
            derived_constructor_pending: false,
            class_constructor_pending: false,
            method_pending: false,
            eval_permits: EvalPermits::default(),
            in_parameters: None,
            parameter_names: Vec::new(),
            source_text: None,
            pending_source: None,
            method_sources: HashMap::new(),
            lexical_stack: Vec::new(),
            top_lexical: HashMap::new(),
            completion: None,
            completion_depth: 1,
            publish_vars: false,
            script_globals: false,
            escaped_source: false,
            eval_template_sites: Vec::new(),
            construct_epilogue: false,
            local_eval_direct: true,
            next_js_name: None,
            binds_arguments: Vec::new(),
            binds_new_target: Vec::new(),
            pending_labels: Vec::new(),
            using_stacks: Vec::new(),
            spill_counter: 0,
            private_scopes: Vec::new(),
            private_counter: 0,
            scopes: vec![Scope {
                function: 0,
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
            }],
            unsupported: Vec::new(),
            module_index: None,
            module_imports: HashMap::new(),
            mapped: HashMap::new(),
            function_eval: None,
            parameter_eval_vars: std::collections::HashSet::new(),
            with_scopes: Vec::new(),
            early_errors: Vec::new(),
            immutable: HashMap::new(),
            tdz: HashMap::new(),
            annexb_spans: std::collections::HashSet::new(),
            annexb_slots: HashMap::new(),
            dynamic_function: false,
            hole_stores: HashMap::new(),
            generator_bodies: Vec::new(),
            needs_hole: std::collections::HashSet::new(),
            with_counter: 0,
            script_importer: None,
            async_entry: false,
            decorator_helper: None,
            dynamic_vars: HashMap::new(),
            dynamic_depth: 1,
            annexb_dynamic: std::collections::HashSet::new(),
            register_lexicals: false,
            script_unit: false,
            namespace_entry: false,
            global_lexicals: Vec::new(),
            lexical_scope: false,
            eval_variables: Vec::new(),
            with_this: HashMap::new(),
        };
        // The program is a function body, so it has a `this` — `undefined` in a module, the
        // global object in a script. Binding it here means a top-level arrow captures it
        // rather than inventing one.
        let this_slot = lowering.declare("this");
        lowering.functions[0].this_slot = Some(this_slot);
        lowering
    }

    /// [`Lowering::finish`], unless lowering found an **early error** the parser leaves to semantic
    /// analysis (`with` in strict code) — which is a `SyntaxError` for the whole unit, exactly as a
    /// parse error is.
    fn finish_checked(self) -> Result<Lowered, ParseFailed> {
        if self.early_errors.is_empty() {
            Ok(self.finish())
        } else {
            Err(ParseFailed {
                errors: self.early_errors,
            })
        }
    }

    fn finish(mut self) -> Lowered {
        if !self.scope().terminated {
            self.terminate(Terminator::Return(None));
        }
        // Drop the hole stores no dead-zone check reads (D-409), with the constant each stored:
        // highest index first, so the indices still to remove stay valid. A binding nothing checks
        // then lowers exactly as it did before the dead zone existed.
        let mut unread: Vec<(usize, BlockId, usize)> = Vec::new();
        for (binding, (function, block, constant, store)) in &self.hole_stores {
            if !self.needs_hole.contains(binding) {
                unread.push((*function, *block, *store));
                unread.push((*function, *block, *constant));
            }
        }
        unread.sort_by_key(|location| std::cmp::Reverse(location.2));
        for (function, block, index) in unread {
            if let Some(block) = self.functions[function].get_mut(block)
                && index < block.instructions.len()
            {
                block.instructions.remove(index);
            }
        }
        for (index, this_slot) in std::mem::take(&mut self.generator_bodies) {
            suspend::spill_across_suspensions(&mut self.functions[index], this_slot);
        }
        Lowered {
            functions: self.functions,
            unsupported: self.unsupported,
            async_entry: self.async_entry,
        }
    }

    // ============================== ES modules (D-294) ==============================
    //
    // A module graph compiles to one program: each module's body becomes an *init* function, and the
    // synthetic entry (`crisol_program`, function 0) builds a shared registry object — one slot per
    // module, holding that module's exports — then calls each init in dependency order, passing the
    // registry. An init reads its imports from the registry and writes its exports into its own slot.
    // Lowering every module into one `Lowering` means their `FunctionId`s are already sequential, so
    // nothing has to renumber closures across modules.

    /// `registry[index]` — module `index`'s exports object. The registry is the init's one parameter,
    /// read by name so a nested function in the module captures it rather than needing it threaded.
    fn module_slot(&mut self, index: u32) -> ValueId {
        let registry_slot = self.slot(MODULE_REGISTRY);
        let registry = self.read(registry_slot);
        let key = self.emit(Type::Number, Op::Const(Constant::Number(f64::from(index))));
        self.emit(
            Type::Object(None),
            Op::ComputedLoad {
                object: registry,
                key,
            },
        )
    }

    /// If `name` is a binding this module imported, the value it reads now — a live load from the
    /// exporting module's exports object (D-294).
    fn module_import_read(&mut self, name: &str) -> Option<ValueId> {
        // A parameter or local of the same name shadows the import.
        if self.resolves(name) {
            return None;
        }
        let import = self.module_imports.get(name).cloned()?;
        let loads = !matches!(import, ModuleImport::Namespace(_));
        let value = match import {
            ModuleImport::Namespace(index) => self.module_slot(index),
            ModuleImport::DeferredNamespace(index) => self.deferred_namespace(index),
            ModuleImport::Default(index) => {
                let exports = self.module_slot(index);
                self.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object: exports,
                        key: PropertyKey::new("default"),
                    },
                )
            }
            ModuleImport::Named(index, export) => {
                let exports = self.module_slot(index);
                self.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object: exports,
                        key: PropertyKey::new(&export),
                    },
                )
            }
        };
        // A live namespace reads through a getter, which throws for a binding still in its dead
        // zone (D-420).
        if loads {
            return Some(self.propagate(value));
        }
        Some(value)
    }

    /// Records one export by value in the module's hidden raw exports object (D-294, D-420) — what
    /// `export default` with no binding of its own writes.
    fn store_export(&mut self, name: &str, value: ValueId) {
        let index = self.module_index.expect("only while lowering a module");
        let exports = self.export_target(index);
        self.emit_effect(Op::PropertyStore {
            object: exports,
            key: PropertyKey::new(name),
            value,
            strict: false,
        });
    }

    /// Lowers one module's body into its init function and returns that function's id (D-294).
    /// `index` is its registry slot; `specifiers` maps each module specifier it names to that module's
    /// index. The init takes the registry as its one parameter and binds `this` to `undefined`.
    fn lower_module(
        &mut self,
        name: &str,
        program: &Program<'_>,
        index: u32,
        specifiers: &HashMap<String, u32>,
        // The body awaits at top level: it lowers as an async body the init starts and whose promise
        // the init answers (D-411).
        tla: bool,
        // The body reads `import.meta`: the init makes its object first.
        meta: bool,
    ) -> FunctionId {
        let fidx = self.functions.len();
        let mut function = Function::new(name);
        function.id = FunctionId(u32::try_from(fidx).unwrap_or(u32::MAX));
        let entry = function.entry;
        self.functions.push(function);
        self.scopes.push(Scope {
            function: fidx,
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
        // `this` is slot 0 and `undefined` in a module — the driver calls the init with no `this`.
        let this_slot = self.declare("this");
        self.functions[fidx].this_slot = Some(this_slot);
        self.binds_new_target.push(fidx);
        // The registry is the single parameter; the driver passes the same object to every init.
        let registry_slot = self.declare(MODULE_REGISTRY);
        self.functions[fidx].parameters = vec![registry_slot];
        self.capture_decorator_intrinsics(program);

        let previous_index = self.module_index.replace(index);
        let previous_imports = std::mem::take(&mut self.module_imports);
        // Register every import first: a statement above an `import`'s own line may still read the name.
        for statement in &program.body {
            if let Statement::ImportDeclaration(declaration) = statement {
                self.register_imports(declaration, specifiers);
            }
        }
        let exports = collect_exports(&program.body);
        // An export is read through a getter closed over the binding (D-420), so the binding is a
        // cell the getter and the module share.
        for entry in &exports {
            if !self.module_imports.contains_key(&entry.local) {
                self.shared.insert(entry.local.clone());
            }
        }
        if meta {
            self.make_import_meta();
        }
        if tla {
            // The body is an async function's (D-411), closed over this init's registry, called with
            // no `this`; its promise is the init's answer.
            let (body, captures) = self.lower_async_module_body(name, program, index, &exports);
            let closure = self.close_over(body, &captures);
            let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            let promise = self.emit(
                Type::Unknown,
                Op::Call {
                    callee: closure,
                    this_value: undefined,
                    args: Vec::new(),
                },
            );
            let promise = self.propagate(promise);
            self.terminate(Terminator::Return(Some(promise)));
        } else {
            self.instantiate_module(program, index, &exports, false);
            self.module_statements(&program.body);
        }
        if !self.scope().terminated {
            self.terminate(Terminator::Return(None));
        }
        self.binds_new_target.pop();
        self.module_index = previous_index;
        self.module_imports = previous_imports;
        let scope = self.scopes.pop().expect("just pushed");
        let slots: Vec<u32> = scope.captures.iter().map(|(_, slot)| *slot).collect();
        self.functions[fidx].captures = slots;
        FunctionId(u32::try_from(fidx).unwrap_or(u32::MAX))
    }

    /// A module body's statements — a disposal scope when the body declares a `using` (D-419), so
    /// its resources are disposed once the body has run.
    fn module_statements(&mut self, statements: &[Statement<'_>]) {
        let mut lower = |this: &mut Self| {
            for statement in statements {
                this.module_statement(statement);
            }
        };
        match using_declarations(statements) {
            Some(is_async) => self.disposal_scope(is_async, &mut lower),
            None => lower(self),
        }
    }

    /// What a module does before its statements (D-420): hoist its declarations and make its
    /// functions, register the getters its namespace reads its exports through, then evaluate its
    /// dependencies — from here, so one that imports this module back already sees its functions and
    /// finds its other bindings in their dead zone, as the specification's instantiation of the
    /// whole graph before evaluation has it. An async body awaits a dependency still pending.
    fn instantiate_module(
        &mut self,
        program: &Program<'_>,
        index: u32,
        exports: &[LocalExport],
        awaits: bool,
    ) {
        self.hoist_module(&program.body);
        self.register_live_getters(exports, index);
        self.evaluate_dependencies(index, awaits);
    }

    /// A module body that evaluates asynchronously (D-411, D-420) — it awaits at top level, or a
    /// dependency does — as an async function with no parameters: the generator-shaped body
    /// instantiates the module and runs its statements, and the outer stub starts it and answers its
    /// promise.
    fn lower_async_module_body(
        &mut self,
        name: &str,
        program: &Program<'_>,
        index: u32,
        exports: &[LocalExport],
    ) -> (FunctionId, Vec<String>) {
        let (body_id, body_captures) = self.lower_generator_body_with(
            &format!("{name}~async"),
            None,
            true,
            false,
            false,
            |lowering| {
                lowering.instantiate_module(program, index, exports, true);
                lowering.module_statements(&program.body);
                if !lowering.scope().terminated {
                    lowering.mark_module_done(index);
                }
            },
        );
        let fidx = self.functions.len();
        let mut outer = Function::new(&format!("{name}~async"));
        outer.id = FunctionId(u32::try_from(fidx).unwrap_or(u32::MAX));
        let entry = outer.entry;
        self.functions.push(outer);
        self.scopes.push(Scope {
            function: fidx,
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
        self.functions[fidx].this_slot = Some(this_slot);
        let body_closure = self.close_over(body_id, &body_captures);
        let this_value = self.read(this_slot);
        let generator = self.emit(
            Type::Object(None),
            Op::MakeGenerator {
                body: body_closure,
                this_value,
            },
        );
        let promise = self.emit(
            Type::Object(None),
            Op::Unary {
                op: UnaryOp::AsyncStart,
                operand: generator,
            },
        );
        self.terminate(Terminator::Return(Some(promise)));
        let scope = self.scopes.pop().expect("just pushed");
        let names: Vec<String> = scope
            .captures
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        self.functions[fidx].captures = scope.captures.iter().map(|(_, slot)| *slot).collect();
        (FunctionId(u32::try_from(fidx).unwrap_or(u32::MAX)), names)
    }

    /// One statement of a module body: `import` is a no-op (registered already), an `export` lowers its
    /// payload (its names are snapshot at the module's end), and everything else lowers normally.
    fn module_statement(&mut self, statement: &Statement<'_>) {
        match statement {
            // Bind nothing to run now — their names are snapshot, or their namespaces copied, once the
            // body has (D-294).
            Statement::ImportDeclaration(_)
            | Statement::ExportNamedDeclaration(_)
            | Statement::ExportFromDeclaration(_)
            | Statement::ExportAllDeclaration(_) => {}
            Statement::ExportDeclaration(declaration) => {
                self.module_declaration(&declaration.declaration);
            }
            Statement::ExportDefaultDeclaration(declaration) => {
                self.lower_export_default(declaration);
            }
            other => self.statement(other),
        }
    }

    /// Lowers the declaration an `export` wraps — `export const x = …`, `export class C …` — exactly
    /// as the bare declaration would. `export function f` has nothing left to do here: `hoist_module`
    /// made it with the module's other functions, before any statement (D-420).
    fn module_declaration(&mut self, declaration: &oxc_ast::ast::Declaration<'_>) {
        use oxc_ast::ast::Declaration as D;
        match declaration {
            D::VariableDeclaration(variable) => self.variable_declaration(variable),
            D::FunctionDeclaration(_) => {}
            D::ClassDeclaration(class) => {
                let name = class
                    .id
                    .as_ref()
                    .map_or_else(|| "anonymous".to_owned(), |id| id.name.to_string());
                let reuse = class
                    .id
                    .as_ref()
                    .and_then(|_| self.scope().slots.get(&name).copied());
                let _ = self.class(class, &name, reuse, false);
                self.leave_tdz(&name);
            }
            _ => self.note("exported declaration", 0),
        }
    }

    /// A function declaration's closure: lowered, then closed over what it captures.
    fn function_declaration_value(
        &mut self,
        name: &str,
        function: &oxc_ast::ast::Function<'_>,
    ) -> ValueId {
        self.pending_source = Some((function.span.start, function.span.end));
        let (id, captures) = if function.generator || function.r#async {
            self.lower_generator(
                name,
                &function.params,
                function.body.as_deref(),
                None,
                function.r#async,
                function.r#async && function.generator,
                true,
            )
        } else {
            self.lower_function(
                name,
                &function.params,
                function.body.as_deref(),
                None,
                true,
                &[],
            )
        };
        self.close_over(id, &captures)
    }

    /// `hoist` for a module body (D-420): the bindings an `export`ed declaration makes are hoisted like
    /// the bare declaration's — `var` to `undefined`, `let`/`const`/`class` into their dead zone — and
    /// every exported function, `export default function` included, is made before any statement
    /// runs, as the specification's module environment instantiates them. A forward reference in the
    /// module, or a module importing this one in a cycle, sees them.
    fn hoist_module(&mut self, body: &[Statement<'_>]) {
        use oxc_ast::ast::Declaration as D;
        use oxc_ast::ast::ExportDefaultDeclarationKind as K;
        let mut functions: Vec<(String, &oxc_ast::ast::Function<'_>, bool)> = Vec::new();
        for statement in body {
            match statement {
                Statement::ExportDeclaration(export) => match &export.declaration {
                    D::VariableDeclaration(variable) => {
                        let mut names = Vec::new();
                        for declarator in &variable.declarations {
                            pattern_names(&declarator.id, &mut names);
                        }
                        for name in names {
                            self.hoist_exported_binding(&name, variable.kind);
                        }
                    }
                    D::ClassDeclaration(class) => {
                        if let Some(id) = &class.id {
                            let name = id.name.to_string();
                            let slot = self.declare(&name);
                            if self.shared.contains(&name) {
                                self.make_cell(slot);
                            }
                            self.enter_tdz(&name);
                        }
                    }
                    D::FunctionDeclaration(function) => {
                        if let Some(id) = &function.id {
                            functions.push((id.name.to_string(), function, false));
                        }
                    }
                    _ => {}
                },
                Statement::ExportDefaultDeclaration(export) => match &export.declaration {
                    K::FunctionDeclaration(function) => {
                        let name = function
                            .id
                            .as_ref()
                            .map_or_else(|| "default".to_owned(), |id| id.name.to_string());
                        functions.push((name, function, true));
                    }
                    K::ClassDeclaration(class) => {
                        if let Some(id) = &class.id {
                            let name = id.name.to_string();
                            let slot = self.declare(&name);
                            if self.shared.contains(&name) {
                                self.make_cell(slot);
                            }
                            self.enter_tdz(&name);
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        // Every name first, then every body, as `hoist` does.
        for (name, function, _) in &functions {
            if function.id.is_some() {
                let slot = self.declare(name);
                if self.shared.contains(name) {
                    self.make_cell(slot);
                }
            }
        }
        self.hoist(body);
        for (name, function, default) in functions {
            let closure = self.function_declaration_value(&name, function);
            if function.id.is_some() {
                let slot = self.declare(&name);
                self.write(slot, closure);
            }
            // A named one is read through its binding's getter (`collect_exports`).
            if default && function.id.is_none() {
                self.store_export("default", closure);
            }
        }
    }

    /// One binding of an `export var/let/const`, hoisted as `hoist` hoists the bare declaration's.
    fn hoist_exported_binding(&mut self, name: &str, kind: oxc_ast::ast::VariableDeclarationKind) {
        let slot = self.declare(name);
        let shared = self.shared.contains(name);
        if kind.is_var() {
            let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            self.write(slot, undefined);
            if shared {
                self.make_cell(slot);
            }
            return;
        }
        if shared {
            self.make_cell(slot);
            self.scope_mut().predeclared.insert(slot);
        }
        if kind == oxc_ast::ast::VariableDeclarationKind::Const {
            self.mark_immutable(name, Immutable::Const);
        }
        self.enter_tdz(name);
    }

    /// `export default <expr | function | class>` — evaluate it and store it as the `default` export.
    fn lower_export_default(&mut self, declaration: &oxc_ast::ast::ExportDefaultDeclaration<'_>) {
        use oxc_ast::ast::ExportDefaultDeclarationKind as K;
        let value = match &declaration.declaration {
            // Made, bound and exported by `hoist_module` before any statement (D-420).
            K::FunctionDeclaration(_) => return,
            // `export default class C` binds `C` in the module, hoisted into its dead zone by
            // `hoist_module` (D-420); an anonymous one is named `default`.
            K::ClassDeclaration(class) => match &class.id {
                Some(id) => {
                    let name = id.name.to_string();
                    let reuse = self.scope().slots.get(&name).copied();
                    let value = self.class(class, &name, reuse, false);
                    self.leave_tdz(&name);
                    value
                }
                None => self.class(class, "default", None, true),
            },
            // `export default <anonymous function or class>` is named `default` (D-411).
            other => match other.as_expression() {
                Some(expression) => self.named_value(expression, "default"),
                None => self.placeholder(),
            },
        };
        self.store_export("default", value);
    }

    /// Records every binding an `import` introduces, so a later read of the name loads from the
    /// exporting module's registry slot (D-294). A bare `import 'm'` for its side effects binds nothing.
    fn register_imports(
        &mut self,
        declaration: &oxc_ast::ast::ImportDeclaration<'_>,
        specifiers: &HashMap<String, u32>,
    ) {
        use oxc_ast::ast::ImportDeclarationSpecifier as S;
        let key = dynamic::request_key(
            &declaration.source.value,
            dynamic::with_type(declaration.with_clause.as_deref()),
        );
        let Some(&from) = specifiers.get(&key) else {
            return;
        };
        let Some(specs) = &declaration.specifiers else {
            return;
        };
        for spec in specs {
            match spec {
                S::ImportSpecifier(specifier) => {
                    self.module_imports.insert(
                        specifier.local.name.to_string(),
                        ModuleImport::Named(from, module_export_name(&specifier.imported)),
                    );
                }
                // `import source x` reads the module's `[[ModuleSource]]` (D-437).
                S::ImportDefaultSpecifier(specifier)
                    if declaration.phase == Some(oxc_ast::ast::ImportPhase::Source) =>
                {
                    self.module_imports.insert(
                        specifier.local.name.to_string(),
                        ModuleImport::Named(from, dynamic::MODULE_SOURCE_EXPORT.to_owned()),
                    );
                }
                S::ImportDefaultSpecifier(specifier) => {
                    self.module_imports.insert(
                        specifier.local.name.to_string(),
                        ModuleImport::Default(from),
                    );
                }
                S::ImportNamespaceSpecifier(specifier) => {
                    self.module_imports.insert(
                        specifier.local.name.to_string(),
                        if declaration.phase == Some(oxc_ast::ast::ImportPhase::Defer) {
                            ModuleImport::DeferredNamespace(from)
                        } else {
                            ModuleImport::Namespace(from)
                        },
                    );
                }
            }
        }
    }

    fn scope(&self) -> &Scope {
        self.scopes.last().expect("a scope is always open")
    }

    /// Lowers a function expression under the debug name `name` and closes over it.
    fn anonymous_function_expression(
        &mut self,
        function: &oxc_ast::ast::Function<'_>,
        name: &str,
    ) -> ValueId {
        self.pending_source = Some(
            self.method_sources
                .get(&function.span.start)
                .copied()
                .unwrap_or((function.span.start, function.span.end)),
        );
        self.method_pending = self.method_functions.contains(&function.span.start);
        let (id, names) = if function.generator || function.r#async {
            self.lower_generator(
                name,
                &function.params,
                function.body.as_deref(),
                None,
                function.r#async,
                function.r#async && function.generator,
                true,
            )
        } else {
            self.lower_function(
                name,
                &function.params,
                function.body.as_deref(),
                None,
                true,
                &[],
            )
        };
        // An object literal's method or accessor has no `[[Construct]]` (D-428).
        if self.method_functions.contains(&function.span.start) {
            self.non_constructors.insert(id.0);
        }
        self.close_over(id, &names)
    }

    /// `NamedEvaluation` (D-407): `expression`'s value, and when it is an anonymous function
    /// definition — a function, generator, async function or arrow with no name of its own, or an
    /// anonymous class, parenthesized or not — the definition takes `name` as its `.name`. Anything
    /// else is lowered as it always is.
    fn named_value(&mut self, expression: &Expression<'_>, name: &str) -> ValueId {
        match expression.without_parentheses() {
            Expression::FunctionExpression(function) if function.id.is_none() => {
                self.next_js_name = Some(name.to_owned());
                let value = self.value_expression(expression);
                self.next_js_name = None;
                value
            }
            Expression::ArrowFunctionExpression(_) => {
                self.next_js_name = Some(name.to_owned());
                let value = self.value_expression(expression);
                self.next_js_name = None;
                value
            }
            Expression::ClassExpression(class) if class.id.is_none() => {
                self.class(class, name, None, true)
            }
            _ => self.value_expression(expression),
        }
    }

    /// The JS-visible name for a function lowered under `name` — [`js_name_of`], unless a name was
    /// set aside for it (`next_js_name`).
    fn js_name(&mut self, name: &str) -> String {
        self.next_js_name.take().unwrap_or_else(|| js_name_of(name))
    }

    /// The type the IR gave a value, or `Unknown` if it was produced somewhere that did not record
    /// one (a block parameter, say). `Unknown` is the safe answer — it only ever causes *more*
    /// rooting, never less.
    fn type_of(&self, id: ValueId) -> Type {
        self.scope()
            .value_types
            .get(id.index() as usize)
            .copied()
            .unwrap_or(Type::Unknown)
    }

    fn scope_mut(&mut self) -> &mut Scope {
        self.scopes.last_mut().expect("a scope is always open")
    }

    fn function_mut(&mut self) -> &mut Function {
        let at = self.scope().function;
        &mut self.functions[at]
    }

    fn program(&mut self, program: &Program<'_>) {
        if self.completion.is_some() {
            // Declared before anything is hoisted, so it is the program's own slot whatever the
            // source names; the leading space keeps it out of every name the source can spell.
            let slot = self.declare(" completion");
            // A directive is an expression statement, so the last one is the completion until a
            // statement replaces it — `eval('"use strict"; ')` is `"use strict"`.
            let initial = match program.directives.last() {
                Some(directive) => self.emit(
                    Type::String,
                    Op::Const(string_constant(
                        &directive.expression.value,
                        directive.expression.lone_surrogates
                            || self.escaped(&directive.expression.value),
                    )),
                ),
                None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
            };
            self.write(slot, initial);
            self.completion = Some(slot);
        }
        self.capture_decorator_intrinsics(program);
        // **The global lexical environment** (D-438). A script that runs other scripts asks it
        // for every name it does not bind itself — a later script's `let` is a binding it sees —
        // and one whose top-level `let`/`const`/`class` run-time code may name registers them there.
        let lexical_names = if self.register_lexicals {
            top_level_lexical_names(&program.body)
        } else {
            Vec::new()
        };
        for name in &lexical_names {
            self.shared.insert(name.clone());
        }
        self.global_lexicals.clone_from(&lexical_names);
        if self.lexical_scope {
            let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            let object = self.emit(
                Type::Unknown,
                Op::PrecompiledDynamic {
                    kind: 7,
                    entry: undefined,
                    arguments: undefined,
                },
            );
            let object = self.propagate(object);
            let slot = self.declare(GLOBAL_LEXICAL);
            self.write(slot, object);
            self.with_scopes.push(WithScope {
                slot_name: GLOBAL_LEXICAL.to_owned(),
                depth: 0,
                outer: HashMap::new(),
                declarative: true,
                // A later script may declare any name.
                names: None,
            });
        }
        // **A script's top-level `var` and function declarations are global bindings** (D-406).
        // Each stays a cell, so the script's own reads and writes are cell accesses, and the global
        // object gets an accessor over that same cell — `this.x++` and `x` then see one variable.
        //
        // **A sloppy `eval`'s are too, and deletable** (D-431): the same cells and accessors, made
        // by `EvalDeclarationInstantiation` — every name checked before any is bound, a `TypeError`
        // when the global object cannot take one.
        let eval_globals = self.publish_vars;
        let mut global_vars = Vec::new();
        let mut global_functions = Vec::new();
        let mut annex_names = Vec::new();
        if self.script_globals || eval_globals {
            collect_var_names(&program.body, &mut global_vars);
            for statement in &program.body {
                if let Some(declaration) = declared_function(statement)
                    && let Some(id) = &declaration.id
                {
                    global_functions.push(id.name.to_string());
                }
            }
            if !self.strict {
                for (name, _) in annexb_functions(&program.body, &std::collections::HashSet::new())
                {
                    if !global_vars.contains(&name) {
                        annex_names.push(name.clone());
                        global_vars.push(name);
                    }
                }
            }
            global_vars.retain(|name| !global_functions.contains(name));
            annex_names.retain(|name| !global_functions.contains(name));
            for name in global_vars.iter().chain(&global_functions) {
                self.shared.insert(name.clone());
            }
        }
        if eval_globals {
            self.declare_eval_globals(&global_functions, &global_vars, &annex_names);
        } else if self.script_unit {
            // A script run by `evalScript` checks every name before binding any (D-438):
            // `CanDeclareGlobalFunction`/`CanDeclareGlobalVar`, a `TypeError`.
            self.check_global_declarations(&global_functions, &global_vars, &annex_names);
        }
        self.hoist_annexb(&program.body, &std::collections::HashSet::new());
        // **A `var` no function names gets its cell where it is bound** (D-443). Hoisting made every
        // cell first and bound them all afterwards, so each cell sat in its slot — a stack-map root —
        // across every allocation and binding between: N `var`s, N² stack-map entries. 7,800 of them
        // (`language/identifiers/start-unicode-*`) made a 2.2 GB object file. Only a function lowered
        // by the hoist can capture a cell before the binding loop runs, so a name no function
        // mentions (over-approximate: any function, arrow or class anywhere; `eval` mentioned in one
        // keeps every cell eager) is safe to make there; making a cell is not observable.
        if self.script_globals && !eval_globals {
            let mentioned = names_mentioned_in_functions(&program.body);
            if !mentioned.contains("eval") {
                self.defer_cells = global_vars
                    .iter()
                    .filter(|name| !mentioned.contains(name.as_str()))
                    .filter(|name| !annex_names.contains(name))
                    .cloned()
                    .collect();
            }
        }
        self.hoist(&program.body);
        // `GlobalDeclarationInstantiation`: the lexical names are checked and bound before any
        // `var` is (D-438).
        if !lexical_names.is_empty() {
            self.declare_global_lexicals(&lexical_names);
        }
        for (names, function) in [(&global_functions, true), (&global_vars, false)] {
            if eval_globals {
                break;
            }
            let mut bound = std::collections::HashSet::new();
            for name in names {
                if !bound.insert(name.clone()) {
                    continue;
                }
                if !function && let Some(slot) = self.deferred_cells.remove(name) {
                    self.make_cell(slot);
                }
                let slot = self.slot(name);
                let cell = self.emit(Type::Object(None), Op::Load { slot });
                self.emit_effect(Op::BindGlobal {
                    name: PropertyKey::new(name),
                    cell,
                    function,
                    eval: false,
                });
            }
        }
        // **A script's top-level function declarations are properties of the global object**
        // (`CreateGlobalFunctionBinding`, D-380): `globalThis.f` and `hasOwnProperty.call(globalThis,
        // "f")` see them — test262's `asyncTest` checks for `$DONE` exactly that way. The binding itself
        // stays a slot (reads are not routed through the global object), so a later reassignment of
        // the name is not mirrored; a function declaration is rarely reassigned.
        let declared: Vec<String> = program
            .body
            .iter()
            .filter_map(|statement| match declared_function(statement) {
                Some(declaration) => declaration.id.as_ref().map(|id| id.name.to_string()),
                _ => None,
            })
            .collect();
        // Run-time code publishes its functions only when it is a sloppy `eval`; a strict one keeps
        // them in its own variable environment (D-381).
        if !declared.is_empty()
            && !self.script_globals
            && !eval_globals
            && self.completion.is_none()
        {
            let global = self.emit(
                Type::Unknown,
                Op::GlobalLoad {
                    name: PropertyKey::new("globalThis"),
                },
            );
            let global = self.propagate(global);
            for name in declared {
                let slot = self.slot(&name);
                let value = self.read(slot);
                self.emit_effect(Op::PropertyDefine {
                    object: global,
                    key: PropertyKey::new(&name),
                    value,
                });
            }
        }
        for statement in &program.body {
            self.statement(statement);
        }
        if self.scope().terminated {
            return;
        }
        if let Some(slot) = self.completion {
            let value = self.read(slot);
            self.terminate(Terminator::Return(Some(value)));
        }
    }

    /// Makes function 0's last parameter the global lexical environment's object (D-438), asked —
    /// declaratively, after every other scope — for each name the unit does not bind.
    fn lexical_parameter(&mut self, names: &[String]) {
        let slot = self.declare(GLOBAL_LEXICAL);
        self.functions[0].parameters.push(slot);
        self.with_scopes.insert(
            0,
            WithScope {
                slot_name: GLOBAL_LEXICAL.to_owned(),
                depth: 0,
                outer: HashMap::new(),
                declarative: true,
                names: Some(names.iter().cloned().collect()),
            },
        );
    }

    /// Registers a script's top-level lexical declarations in the global lexical environment
    /// (D-438): an object of accessors over the bindings — generated source, so they are ordinary
    /// closures: a dead zone throws, a `const` refuses the write — handed to
    /// `crisol_precompiled_dynamic` kind 6, which throws the `SyntaxError` of a name already
    /// declared there or a non-configurable property of the global object, and otherwise copies the
    /// accessors over, so run-time code and later scripts reach the bindings.
    fn declare_global_lexicals(&mut self, names: &[String]) {
        let mut parameter = "value".to_owned();
        while names.contains(&parameter) {
            parameter.push('_');
        }
        let mut text = String::from("({ __proto__: null");
        for name in names {
            use std::fmt::Write as _;
            let _ = write!(
                text,
                ", get {name}() {{ return {name}; }}, set {name}({parameter}) {{ {name} = {parameter}; }}"
            );
        }
        text.push_str(" })");
        let allocator = Allocator::default();
        let Ok(parsed) = parse_script(&allocator, &text) else {
            return;
        };
        let Some(Statement::ExpressionStatement(statement)) = parsed.program.body.first() else {
            return;
        };
        let was_text = self
            .source_text
            .replace(std::sync::Arc::from(text.as_str()));
        let accessors = self.value_expression(&statement.expression);
        self.source_text = was_text;
        let elements: Vec<ValueId> = names
            .iter()
            .map(|name| self.emit(Type::String, Op::Const(Constant::String(name.clone()))))
            .collect();
        let names = self.emit(Type::Object(None), Op::CreateArray { elements });
        let declared = self.emit(
            Type::Unknown,
            Op::PrecompiledDynamic {
                kind: 6,
                entry: accessors,
                arguments: names,
            },
        );
        self.propagate(declared);
    }

    /// `EvalDeclarationInstantiation` for sloppy eval code whose variable environment is the global
    /// one (D-431), run **before** anything is hoisted. Every function and `var` name is checked
    /// first (`CanDeclareGlobalFunction`/`CanDeclareGlobalVar`), so a refusal is a `TypeError` that
    /// leaves no binding behind; an Annex B function the global cannot take is not checked, only
    /// skipped. Then each name gets a slot holding a **cell** the global object's property is an
    /// accessor over — a fresh, deletable one, or the cell a binding of that name already has (a
    /// script's `var`, an earlier eval's), so both see one variable.
    fn declare_eval_globals(&mut self, functions: &[String], vars: &[String], annex: &[String]) {
        self.check_global_declarations(functions, vars, annex);
        self.bind_eval_globals(functions, vars);
    }

    /// The check pass of [`Lowering::declare_eval_globals`]: `CanDeclareGlobalFunction` and
    /// `CanDeclareGlobalVar` for every name, a `TypeError` that binds nothing.
    fn check_global_declarations(
        &mut self,
        functions: &[String],
        vars: &[String],
        annex: &[String],
    ) {
        let unchecked = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        for (names, function) in [(functions, true), (vars, false)] {
            for name in names {
                if annex.contains(name) {
                    continue;
                }
                let checked = self.emit(
                    Type::Unknown,
                    Op::BindGlobal {
                        name: PropertyKey::new(name),
                        cell: unchecked,
                        function,
                        eval: true,
                    },
                );
                self.propagate(checked);
            }
        }
    }

    /// The binding pass of [`Lowering::declare_eval_globals`].
    fn bind_eval_globals(&mut self, functions: &[String], vars: &[String]) {
        let mut bound = std::collections::HashSet::new();
        for (names, function) in [(functions, true), (vars, false)] {
            for name in names {
                if !bound.insert(name.clone()) {
                    continue;
                }
                let fresh = self.emit(
                    Type::Object(None),
                    Op::CreateObject {
                        shape: crisol_value::ShapeId::from_index(0),
                    },
                );
                self.emit_effect(Op::BindGlobal {
                    name: PropertyKey::new(name),
                    cell: fresh,
                    function,
                    eval: true,
                });
                // **The eval code reaches the binding through the global object** (D-438), as
                // its object environment record does — not through the cell: a program that
                // deletes the property and defines another (`verifyProperty(…, { restore: true
                // })`) leaves the eval's code reading the new one, not a detached cell.
                self.dynamic_vars.insert(name.clone(), DynamicVar::Global);
            }
        }
    }

    /// `delete o.x` and `delete o[k]`.
    ///
    /// **`delete` on anything that is not a property access is `true`** and does nothing —
    /// `delete 1` and `delete someVariable` are not errors outside strict mode, and answering
    /// `false` for them would be as wrong as refusing to compile.
    fn delete(&mut self, unary: &UnaryExpression<'_>) -> ValueId {
        // `delete (o.x)` and `delete (x)` delete what they would without the parentheses.
        let mut argument = &unary.argument;
        while let Expression::ParenthesizedExpression(inner) = argument {
            argument = &inner.expression;
        }
        // `delete super.x`: the reference is made — `this`, the key, the base — and then refused
        // with a `ReferenceError` (D-430).
        let super_key = match argument {
            Expression::StaticMemberExpression(member)
                if matches!(member.object, Expression::Super(_)) =>
            {
                Some(SuperKey::Named(member.property.name.as_str()))
            }
            Expression::ComputedMemberExpression(member)
                if matches!(member.object, Expression::Super(_)) =>
            {
                Some(SuperKey::Computed(&member.expression))
            }
            _ => None,
        };
        if let Some(key) = super_key {
            self.super_reference(&key);
            let text = self.emit(
                Type::String,
                Op::Const(Constant::String(
                    "Unsupported reference to 'super'".to_owned(),
                )),
            );
            let thrown = self.emit(
                Type::Unknown,
                Op::Unary {
                    op: UnaryOp::ThrowUninitialized,
                    operand: text,
                },
            );
            return self.propagate(thrown);
        }
        let (object, key) = match argument {
            Expression::StaticMemberExpression(member) => {
                let object = self.expression(&member.object);
                // The static name becomes a string constant, so one IR operation covers both
                // spellings of the same question.
                let key = self.emit(
                    Type::String,
                    Op::Const(Constant::String(member.property.name.to_string())),
                );
                (object, key)
            }
            Expression::ComputedMemberExpression(member) => {
                let object = self.expression(&member.object);
                let key = self.expression(&member.expression);
                (object, key)
            }
            // `delete x` inside a `with` body deletes the object's property when the object has
            // the name (D-405).
            Expression::Identifier(identifier) if !self.with_scopes.is_empty() => {
                let name = identifier.name.as_str();
                let Some(target) = self.with_reference(name) else {
                    return self.delete_name(name);
                };
                return self.with_split(
                    target,
                    |me, object| {
                        let key =
                            me.emit(Type::String, Op::Const(Constant::String(name.to_owned())));
                        let removed = me.emit(
                            Type::Bool,
                            Op::Delete {
                                object,
                                key,
                                strict: me.strict,
                            },
                        );
                        me.propagate(removed)
                    },
                    |me| me.delete_name(name),
                );
            }
            Expression::Identifier(identifier) => {
                return self.delete_name(identifier.name.as_str());
            }
            // `delete a?.b` (D-451): the chain's member reference is deleted, or the answer is
            // `true` when the chain short-circuits before it.
            Expression::ChainExpression(chain) if chain.expression.is_member_expression() => {
                return self.delete_chain(chain);
            }
            other => {
                self.expression(other);
                return self.emit(Type::Bool, Op::Const(Constant::Bool(true)));
            }
        };
        let removed = self.emit(
            Type::Bool,
            Op::Delete {
                object,
                key,
                strict: self.strict,
            },
        );
        self.propagate(removed)
    }

    /// `delete a?.b` / `delete a?.[k]` (§13.5.1.2 with OptionalChain's evaluation): the base and
    /// every link evaluate as a read would, a nullish `?.` short-circuits the whole to `true`, and
    /// otherwise the last member is deleted. A chain ending in a private name is an early error.
    fn delete_chain(&mut self, chain: &oxc_ast::ast::ChainExpression<'_>) -> ValueId {
        let result = self.temporary();
        let short = self.new_block();
        let end = self.new_block();
        let (object, key) = match chain.expression.as_member_expression() {
            Some(oxc_ast::ast::MemberExpression::StaticMemberExpression(member)) => {
                let object = self.chain_expr(&member.object, short);
                if member.optional {
                    self.short_circuit_if_nullish(object, short);
                }
                let key = self.emit(
                    Type::String,
                    Op::Const(Constant::String(member.property.name.to_string())),
                );
                (object, key)
            }
            Some(oxc_ast::ast::MemberExpression::ComputedMemberExpression(member)) => {
                let object = self.chain_expr(&member.object, short);
                if member.optional {
                    self.short_circuit_if_nullish(object, short);
                }
                (object, self.expression(&member.expression))
            }
            _ => {
                self.chain(chain);
                return self.emit(Type::Bool, Op::Const(Constant::Bool(true)));
            }
        };
        let removed = self.emit(
            Type::Bool,
            Op::Delete {
                object,
                key,
                strict: self.strict,
            },
        );
        let removed = self.propagate(removed);
        self.write(result, removed);
        self.terminate(Terminator::Jump {
            target: end,
            args: Vec::new(),
        });
        self.switch_to(short);
        let yes = self.emit(Type::Bool, Op::Const(Constant::Bool(true)));
        self.write(result, yes);
        self.terminate(Terminator::Jump {
            target: end,
            args: Vec::new(),
        });
        self.switch_to(end);
        self.read(result)
    }

    /// `delete name` in sloppy code (strict code cannot say it): a declared binding — a local, a
    /// parameter, a script's `var` or function, `arguments` — is not deletable, so `false`, and the
    /// name is not even read; an unresolvable one is the global object's property, deleted as
    /// `delete globalThis.name` would — `true` when it is gone (an implicit global, or nothing at
    /// all), `false` for a non-configurable one like `NaN` (§13.5.1.2, D-432).
    fn delete_name(&mut self, name: &str) -> ValueId {
        if !self.strict_unresolved(name) {
            return self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
        }
        let global = self.emit(
            Type::Unknown,
            Op::GlobalLoad {
                name: PropertyKey::new("globalThis"),
            },
        );
        let global = self.propagate(global);
        let key = self.emit(Type::String, Op::Const(Constant::String(name.to_owned())));
        let removed = self.emit(
            Type::Bool,
            Op::Delete {
                object: global,
                key,
                strict: false,
            },
        );
        self.propagate(removed)
    }

    /// `i++`, `++i`, `i--`, `--i`.
    ///
    /// **Postfix yields the value from *before* the update and prefix the value after**, which
    /// is the entire difference between them and is invisible in a statement like `i++;`. The
    /// distinction only shows where the result is used — `a[i++]` indexes with the old `i` —
    /// so a lowering that got it backwards would pass every loop test.
    ///
    /// The operand goes through `+`, not a numeric add: `i` may not be a number, and `ToNumber`
    /// is what the specification applies. That is the same helper `i + 1` uses, so the two
    /// spellings cannot disagree.
    fn update(&mut self, update: &oxc_ast::ast::UpdateExpression<'_>, discarded: bool) -> ValueId {
        use oxc_ast::ast::SimpleAssignmentTarget as Target;
        let increment = matches!(update.operator, oxc_ast::ast::UpdateOperator::Increment);
        // A postfix update whose value nobody reads steps exactly as a prefix one does.
        let prefix = update.prefix || discarded;
        // **`ToNumeric`, then one step of the matching kind** (D-427): a BigInt counter stays a
        // BigInt, and `x++` answers the *converted* old value (`"5"++` answers `5`). The prefix
        // form is one operation — a single add on a known number, one runtime call otherwise —
        // and the postfix one converts first so it can answer the old value. Both can throw (an
        // object's `valueOf`, a symbol), so the first operation is checked. Answers
        // `(answer, new value)`.
        let step = |me: &mut Self, before: ValueId| -> (ValueId, ValueId) {
            let op = if increment {
                UnaryOp::Increment
            } else {
                UnaryOp::Decrement
            };
            if prefix {
                let after = me.emit(
                    Type::Unknown,
                    Op::Unary {
                        op,
                        operand: before,
                    },
                );
                let after = me.propagate(after);
                return (after, after);
            }
            let old = me.emit(
                Type::Unknown,
                Op::Unary {
                    op: UnaryOp::ToNumeric,
                    operand: before,
                },
            );
            let old = me.propagate(old);
            let after = me.emit(Type::Unknown, Op::Unary { op, operand: old });
            (old, after)
        };
        // `++x` answers the new value, `x++` the old. A member target evaluates its object (and a
        // computed key) once, so `a[i()]++` calls `i` a single time, and its load and store are
        // propagated like any member access that can raise (D-275).
        match &update.argument {
            Target::AssignmentTargetIdentifier(identifier) => {
                let name = identifier.name.as_str();
                // Inside a `with` body: resolved once, read and written through it (D-405).
                if let Some(target) = self.with_reference(name) {
                    let before = self.name_get(name, Some(target));
                    let (answer, after) = step(self, before);
                    self.name_put(name, Some(target), after);
                    return answer;
                }
                // Strict code with no binding for the name reads and writes the global, so a
                // missing one is a `ReferenceError` (D-385).
                if self.strict_unresolved(name) {
                    let before = self.global_read(name);
                    let (answer, after) = step(self, before);
                    self.global_store(name, after);
                    return answer;
                }
                let slot = self.slot(name);
                let before = self.read(slot);
                self.check_tdz(name, before);
                let (answer, after) = step(self, before);
                if !self.assignment_refused(name) {
                    self.write(slot, after);
                }
                answer
            }
            // `super.x++` / `super[k]++` (D-430).
            Target::StaticMemberExpression(member)
                if matches!(member.object, Expression::Super(_)) =>
            {
                let reference = self
                    .super_reference_for_update(&SuperKey::Named(member.property.name.as_str()));
                let before = self.super_get(reference);
                let (answer, after) = step(self, before);
                self.super_put(reference, after);
                answer
            }
            Target::ComputedMemberExpression(member)
                if matches!(member.object, Expression::Super(_)) =>
            {
                let reference =
                    self.super_reference_for_update(&SuperKey::Computed(&member.expression));
                let before = self.super_get(reference);
                let (answer, after) = step(self, before);
                self.super_put(reference, after);
                answer
            }
            Target::StaticMemberExpression(member) => {
                let object = self.expression(&member.object);
                let key = PropertyKey::new(member.property.name.as_str());
                let before = self.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object,
                        key: key.clone(),
                    },
                );
                let before = self.propagate(before);
                let (answer, after) = step(self, before);
                let stored = self.emit(
                    Type::Unknown,
                    Op::PropertyStore {
                        object,
                        key,
                        value: after,
                        strict: self.strict,
                    },
                );
                self.propagate(stored);
                answer
            }
            Target::ComputedMemberExpression(member) => {
                let object = self.expression(&member.object);
                let key = self.expression(&member.expression);
                let key = self.key_once(object, key);
                let before = self.emit(Type::Unknown, Op::ComputedLoad { object, key });
                let before = self.propagate(before);
                let (answer, after) = step(self, before);
                let stored = self.emit(
                    Type::Unknown,
                    Op::ComputedStore {
                        object,
                        key,
                        value: after,
                        strict: self.strict,
                    },
                );
                self.propagate(stored);
                answer
            }
            // `this.#x++` — `PrivateGet`, step, `PrivateSet` (D-275, D-417).
            Target::PrivateFieldExpression(member) => {
                let object = self.expression(&member.object);
                let before = self.private_get(object, &member.field);
                let (answer, after) = step(self, before);
                self.private_set(object, &member.field, after);
                answer
            }
            Target::TSNonNullExpression(call) => self.call_target(call),
            _ => {
                self.note(
                    "update of something other than a variable or member",
                    update.span.start,
                );
                self.placeholder()
            }
        }
    }

    /// `let`/`const`/`var`, which a `for` initialiser also uses.
    fn variable_declaration(&mut self, declaration: &oxc_ast::ast::VariableDeclaration<'_>) {
        self.variable_declaration_body(declaration);
        if !declaration.kind.is_var() {
            let mut names = Vec::new();
            for declarator in &declaration.declarations {
                collect_binding_names(&declarator.id, &mut names);
            }
            for name in &names {
                self.leave_tdz(name);
            }
        }
        // A `const` is immutable from here on (D-408); `hoist` marked it already for code lowered
        // ahead of the statement.
        if declaration.kind == oxc_ast::ast::VariableDeclarationKind::Const
            || declaration.kind.is_using()
        {
            let mut names = Vec::new();
            for declarator in &declaration.declarations {
                collect_binding_names(&declarator.id, &mut names);
            }
            for name in names {
                self.mark_immutable(&name, Immutable::Const);
            }
        }
    }

    /// [`Lowering::variable_declaration`]'s bindings.
    fn variable_declaration_body(&mut self, declaration: &oxc_ast::ast::VariableDeclaration<'_>) {
        let hoisted = declaration.kind.is_var();
        for declarator in &declaration.declarations {
            // **A `var` with no initialiser does nothing here.** The hoist already set it to
            // `undefined`; assigning again would clobber a value an earlier statement gave it,
            // which is what `var x;` after `x = 1` must not do. Only a plain identifier can be
            // written without an initialiser — a destructuring declaration's grammar requires
            // one — so this stays on the identifier fast path.
            if let oxc_ast::ast::BindingPattern::BindingIdentifier(identifier) = &declarator.id {
                if hoisted && declarator.init.is_none() {
                    continue;
                }
                // Inside a `with` body a `var`'s name is resolved before its initialiser runs, and
                // the object has it first (D-405).
                let target = if hoisted {
                    self.with_reference(identifier.name.as_str())
                } else {
                    None
                };
                // `var f = function () {}` / `const C = class {}` — an anonymous function, arrow or
                // class takes the declared name as its `.name`, NamedEvaluation (D-298, D-407).
                let value = match &declarator.init {
                    Some(init) => self.named_value(init, identifier.name.as_str()),
                    None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
                };
                // `using`'s `AddDisposableResource` comes before the binding is initialized (D-419).
                if declaration.kind.is_using() {
                    self.add_disposable(declaration.kind.is_await(), value);
                }
                if hoisted {
                    // The binding already exists, from the hoist. `slot` finds it; `declare`
                    // would make a second one and leave every reader of the first looking at
                    // `undefined`.
                    self.write_var(identifier.name.as_str(), target, value);
                } else {
                    // `declare`, not `slot`: a `let` shadows an outer binding rather than
                    // capturing it.
                    let slot = self.declare(identifier.name.as_str());
                    self.bind(identifier.name.as_str(), slot, value);
                }
                continue;
            }
            // The initialiser is evaluated first, so it may suspend: `const { a } = await p` (D-420).
            let value = match &declarator.init {
                Some(init) => self.value_expression(init),
                None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
            };
            self.bind_pattern(&declarator.id, value, hoisted, declarator.span.start);
        }
    }

    /// Binds `value` to a destructuring `pattern`, declaring (or, for a hoisted `var`, writing)
    /// each name it names. Recursive, because a pattern nests: `{a: [b, c]}` reads `a` and then
    /// destructures the array it holds. `span` is only for the notes the unsupported parts emit.
    ///
    /// **Array elements are read through the iterator protocol, one step each**, and an iterator
    /// left unfinished is closed ([`Lowering::destructure_iterable`], D-393). Object properties are
    /// read by name (or through the computed path), left to right.
    fn bind_pattern(
        &mut self,
        pattern: &oxc_ast::ast::BindingPattern<'_>,
        value: ValueId,
        hoisted: bool,
        span: u32,
    ) {
        match pattern {
            oxc_ast::ast::BindingPattern::BindingIdentifier(identifier) => {
                if hoisted {
                    let target = self.with_reference(identifier.name.as_str());
                    self.write_var(identifier.name.as_str(), target, value);
                } else {
                    let slot = self.declare(identifier.name.as_str());
                    self.bind(identifier.name.as_str(), slot, value);
                }
            }
            // `left = default`: the default is taken only when the value is `undefined`, and its
            // expression runs only then, because it may have effects.
            oxc_ast::ast::BindingPattern::AssignmentPattern(assignment) => {
                let name = assignment
                    .left
                    .get_binding_identifier()
                    .map(|id| id.name.as_str());
                // A binding default may `await`/`yield` (`var { x = await y } = o`): nothing of the
                // pattern's is live across it but what the enclosing arms parked in slots.
                let resolved =
                    self.default_if_undefined_suspending(value, &assignment.right, name, true);
                self.bind_pattern(&assignment.left, resolved, hoisted, span);
            }
            oxc_ast::ast::BindingPattern::ObjectPattern(object) => {
                // `RequireObjectCoercible`: a named property's read throws on `null`/`undefined`
                // by itself, but `{}` and `{ ...rest }` read none (D-423).
                if object.properties.is_empty() {
                    self.require_coercible(value);
                }
                // **A default that suspends** loses every compiler temporary across the suspension,
                // the source object among them — so it is parked in a slot and read back for each
                // property (and the rest copy) after.
                let parked = (self.scope().generator.is_some()
                    && self.pattern_may_suspend(pattern))
                .then(|| self.spill(value));
                let source = |me: &mut Self| parked.map_or(value, |slot| me.reload(slot));
                // The keys taken, for a rest element to leave out — a computed one evaluated (and
                // converted) once, where its property is (D-432).
                let mut taken: Vec<ValueId> = Vec::new();
                for property in &object.properties {
                    let computed = property
                        .computed
                        .then(|| property.key.as_expression())
                        .flatten()
                        .map(|key| {
                            let key = self.expression(key);
                            self.property_key_of(key)
                        });
                    // `SingleNameBinding`: a `var`'s name is resolved before the property is read
                    // (§14.3.3.3 step 2) — inside `with`, which object answers it (D-447).
                    let single = match &property.value {
                        oxc_ast::ast::BindingPattern::BindingIdentifier(identifier) => {
                            Some((identifier.name.as_str(), None))
                        }
                        oxc_ast::ast::BindingPattern::AssignmentPattern(assignment) => {
                            match &assignment.left {
                                oxc_ast::ast::BindingPattern::BindingIdentifier(identifier) => {
                                    Some((identifier.name.as_str(), Some(&assignment.right)))
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    }
                    .filter(|_| hoisted && !self.with_scopes.is_empty());
                    let early_target = single.map(|(name, _)| self.with_reference(name));
                    let object_value = source(self);
                    let read = match computed {
                        Some(key) => {
                            if object.rest.is_some() {
                                taken.push(key);
                            }
                            let read = self.emit(
                                Type::Unknown,
                                Op::ComputedLoad {
                                    object: object_value,
                                    key,
                                },
                            );
                            self.propagate(read)
                        }
                        None => {
                            if object.rest.is_some() {
                                taken.extend(self.binding_key_value(&property.key, false, span));
                            }
                            self.read_binding_key(object_value, &property.key, false, span)
                        }
                    };
                    if let (Some((name, default)), Some(target)) = (single, early_target) {
                        let value = match default {
                            Some(right) => {
                                self.default_if_undefined_suspending(read, right, Some(name), true)
                            }
                            None => read,
                        };
                        self.write_var(name, target, value);
                        continue;
                    }
                    self.bind_pattern(&property.value, read, hoisted, span);
                }
                let value = source(self);
                if let Some(rest) = &object.rest {
                    // A rest element binds a fresh object holding every own enumerable property not
                    // already named (D-260, D-446).
                    let remainder = self.object_rest(value, taken);
                    self.bind_pattern(&rest.argument, remainder, hoisted, span);
                }
            }
            oxc_ast::ast::BindingPattern::ArrayPattern(array) => {
                let elements: Vec<ArrayElement<'_, '_>> = array
                    .elements
                    .iter()
                    .map(|element| {
                        element
                            .as_ref()
                            .map_or(ArrayElement::Hole, ArrayElement::Binding)
                    })
                    .collect();
                let rest = array
                    .rest
                    .as_ref()
                    .map(|rest| ArrayRest::Binding(&rest.argument));
                self.destructure_iterable(value, &elements, rest, hoisted, span);
            }
        }
    }

    /// Array destructuring through the iterator protocol, **one step per element** (D-393): `[a] =
    /// endless()` takes one value and stops, an elision still steps, a rest element gathers what is
    /// left, and an iterator not run to the end is closed — with its error reported after a normal
    /// finish, and suppressed when a default or a nested pattern threw. A `next` that throws, or an
    /// iterator that finished, is not closed. An array is walked by index, as `for-of` walks it
    /// (`Op::IterateOpen`, D-392).
    fn destructure_iterable(
        &mut self,
        value: ValueId,
        elements: &[ArrayElement<'_, '_>],
        rest: Option<ArrayRest<'_, '_>>,
        hoisted: bool,
        span: u32,
    ) {
        let opened = self.emit(Type::Unknown, Op::IterateOpen { object: value });
        let opened = self.propagate(opened);
        let record = self.temporary();
        self.write(record, opened);
        // `[[Done]]`: set before each step, cleared when the step produced a value — so a throwing
        // `next` and an exhausted iterator both leave it set, and neither is closed.
        let done = self.temporary();
        let no = self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
        self.write(done, no);
        let land = self.new_block();
        self.scope_mut().handlers.push(land);
        // **A `yield` inside the pattern can be resumed as a `return`** (`[x = yield] = it` and then
        // `generator.return()`): the iterator is closed on the way out, its `return()` error or
        // non-object result reported, exactly as a `finally` would — so the destructuring routes a
        // return through a finalizer of its own while any element may suspend (D-432).
        let guard = (self.scope().generator.is_some()
            && destructuring_may_suspend(elements, rest.as_ref()))
        .then(|| {
            let completion = self.temporary();
            let value = self.temporary();
            let entry = self.new_block();
            let breaks_len = self.scope().breaks.len();
            let continues_len = self.scope().continues.len();
            self.scope_mut().finalizers.push(Finalizer {
                entry,
                completion,
                value,
                breaks_len,
                continues_len,
                pending: Vec::new(),
                next_code: 3.0,
            });
            entry
        });

        for (index, element) in elements.iter().enumerate() {
            #[expect(clippy::cast_precision_loss, reason = "a destructuring arity")]
            let position = index as f64;
            // A member target's reference is evaluated before the step (§13.15.5.5).
            let reference = match element {
                ArrayElement::Assign(target) => {
                    Self::maybe_default_target(target).and_then(|t| self.target_reference(t))
                }
                _ => None,
            };
            let position = self.emit(Type::Number, Op::Const(Constant::Number(position)));
            let read = self.destructure_step(record, done, position);
            match element {
                ArrayElement::Hole => {}
                ArrayElement::Binding(pattern) => self.bind_pattern(pattern, read, hoisted, span),
                ArrayElement::Assign(target) => {
                    self.assign_maybe_default_to(target, reference, read, span);
                }
            }
        }
        if let Some(rest) = rest {
            let reference = match rest {
                ArrayRest::Assign(target) => self.target_reference(target),
                ArrayRest::Binding(_) => None,
            };
            let gathered = self.emit(
                Type::Object(None),
                Op::CreateArray {
                    elements: Vec::new(),
                },
            );
            let gathered_slot = self.temporary();
            self.write(gathered_slot, gathered);
            let count = self.temporary();
            let zero = self.emit(Type::Number, Op::Const(Constant::Number(0.0)));
            self.write(count, zero);
            let header = self.new_block();
            let step = self.new_block();
            let more = self.new_block();
            let exit = self.new_block();
            self.terminate(Terminator::Jump {
                target: header,
                args: Vec::new(),
            });
            self.switch_to(header);
            let finished = self.read(done);
            self.terminate(Terminator::Branch {
                condition: finished,
                then_block: exit,
                then_args: Vec::new(),
                else_block: step,
                else_args: Vec::new(),
            });
            self.switch_to(step);
            let yes = self.emit(Type::Bool, Op::Const(Constant::Bool(true)));
            self.write(done, yes);
            let held = self.read(record);
            #[expect(clippy::cast_precision_loss, reason = "a destructuring arity")]
            let base = self.emit(
                Type::Number,
                Op::Const(Constant::Number(elements.len() as f64)),
            );
            let at = self.read(count);
            let index = self.emit(
                Type::Unknown,
                Op::Binary {
                    op: BinaryOp::Add,
                    left: base,
                    right: at,
                },
            );
            let next = self.emit(
                Type::Unknown,
                Op::IterateStep {
                    record: held,
                    index,
                },
            );
            let next = self.propagate(next);
            let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
            let ended = self.emit(
                Type::Bool,
                Op::Compare {
                    op: CompareOp::StrictEqual,
                    left: next,
                    right: hole,
                },
            );
            self.terminate(Terminator::Branch {
                condition: ended,
                then_block: exit,
                then_args: Vec::new(),
                else_block: more,
                else_args: Vec::new(),
            });
            self.switch_to(more);
            let no = self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
            self.write(done, no);
            let into = self.read(gathered_slot);
            let at = self.read(count);
            self.emit_effect(Op::ComputedStore {
                object: into,
                key: at,
                value: next,
                strict: false,
            });
            let one = self.emit(Type::Number, Op::Const(Constant::Number(1.0)));
            let at = self.read(count);
            let advanced = self.emit(
                Type::Unknown,
                Op::Binary {
                    op: BinaryOp::Add,
                    left: at,
                    right: one,
                },
            );
            self.write(count, advanced);
            self.terminate(Terminator::Jump {
                target: header,
                args: Vec::new(),
            });
            self.switch_to(exit);
            let gathered = self.read(gathered_slot);
            match (rest, reference) {
                (ArrayRest::Binding(pattern), _) => {
                    self.bind_pattern(pattern, gathered, hoisted, span);
                }
                (ArrayRest::Assign(target), Some(reference)) => {
                    self.put_reference(target, reference, gathered);
                }
                (ArrayRest::Assign(target), None) => self.assign_to(target, gathered, span),
            }
        }
        self.scope_mut().handlers.pop();
        let guard = guard.map(|entry| {
            (
                entry,
                self.scope_mut().finalizers.pop().expect("pushed above"),
            )
        });

        // Finished normally: close an iterator that still has values, reporting its error.
        let after = self.new_block();
        if !self.scope().terminated {
            let close = self.new_block();
            let finished = self.read(done);
            self.terminate(Terminator::Branch {
                condition: finished,
                then_block: after,
                then_args: Vec::new(),
                else_block: close,
                else_args: Vec::new(),
            });
            self.switch_to(close);
            let held = self.read(record);
            let closed = self.emit(
                Type::Unknown,
                Op::IterateClose {
                    record: held,
                    suppress: false,
                },
            );
            self.propagate(closed);
            if !self.scope().terminated {
                self.terminate(Terminator::Jump {
                    target: after,
                    args: Vec::new(),
                });
            }
        }

        // A throw while binding: close (suppressed) unless the iterator is done, then rethrow.
        self.switch_to(land);
        let caught = self.emit(Type::Unknown, Op::CaughtValue);
        let caught_slot = self.temporary();
        self.write(caught_slot, caught);
        let close = self.new_block();
        let rethrow = self.new_block();
        let finished = self.read(done);
        self.terminate(Terminator::Branch {
            condition: finished,
            then_block: rethrow,
            then_args: Vec::new(),
            else_block: close,
            else_args: Vec::new(),
        });
        self.switch_to(close);
        let held = self.read(record);
        self.emit(
            Type::Unknown,
            Op::IterateClose {
                record: held,
                suppress: true,
            },
        );
        self.terminate(Terminator::Jump {
            target: rethrow,
            args: Vec::new(),
        });
        self.switch_to(rethrow);
        let thrown = self.read(caught_slot);
        let signal = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::Throw,
                operand: thrown,
            },
        );
        self.propagate(signal);
        if !self.scope().terminated {
            self.terminate(Terminator::Return(Some(signal)));
        }
        self.switch_to(after);

        // A `return` that left through the pattern: close the iterator unless it is done, then go
        // on returning.
        if let Some((entry, finalizer)) = guard {
            let resume = self.new_block();
            self.terminate(Terminator::Jump {
                target: resume,
                args: Vec::new(),
            });
            self.switch_to(entry);
            let close = self.new_block();
            let dispatch = self.new_block();
            let finished = self.read(done);
            self.terminate(Terminator::Branch {
                condition: finished,
                then_block: dispatch,
                then_args: Vec::new(),
                else_block: close,
                else_args: Vec::new(),
            });
            self.switch_to(close);
            let held = self.read(record);
            let closed = self.emit(
                Type::Unknown,
                Op::IterateClose {
                    record: held,
                    suppress: false,
                },
            );
            self.propagate(closed);
            if !self.scope().terminated {
                self.terminate(Terminator::Jump {
                    target: dispatch,
                    args: Vec::new(),
                });
            }
            self.switch_to(dispatch);
            self.emit_finally_dispatch(&finalizer, resume);
            self.switch_to(resume);
        }
    }

    /// One destructuring step: the next value, or `undefined` once the iterator is done (and every
    /// step after it), keeping `done` as [`Lowering::destructure_iterable`] describes.
    fn destructure_step(&mut self, record: u32, done: u32, position: ValueId) -> ValueId {
        let result = self.temporary();
        let finished = self.read(done);
        let step = self.new_block();
        let got = self.new_block();
        let missing = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: finished,
            then_block: missing,
            then_args: Vec::new(),
            else_block: step,
            else_args: Vec::new(),
        });
        self.switch_to(step);
        let yes = self.emit(Type::Bool, Op::Const(Constant::Bool(true)));
        self.write(done, yes);
        let held = self.read(record);
        let next = self.emit(
            Type::Unknown,
            Op::IterateStep {
                record: held,
                index: position,
            },
        );
        let next = self.propagate(next);
        let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
        let ended = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: next,
                right: hole,
            },
        );
        self.terminate(Terminator::Branch {
            condition: ended,
            then_block: missing,
            then_args: Vec::new(),
            else_block: got,
            else_args: Vec::new(),
        });
        self.switch_to(got);
        let no = self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
        self.write(done, no);
        self.write(result, next);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(missing);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        self.write(result, undefined);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
        self.read(result)
    }

    /// Every identifier a binding pattern introduces, left to right. A generator's outer stub and
    /// its body both walk the parameters this way, so they agree on which names to stash on and
    /// read back from the generator's frame (D-259).
    fn collect_binding_names(
        &self,
        pattern: &oxc_ast::ast::BindingPattern<'_>,
        out: &mut Vec<String>,
    ) {
        match pattern {
            oxc_ast::ast::BindingPattern::BindingIdentifier(identifier) => {
                out.push(identifier.name.to_string());
            }
            oxc_ast::ast::BindingPattern::AssignmentPattern(assignment) => {
                self.collect_binding_names(&assignment.left, out);
            }
            oxc_ast::ast::BindingPattern::ObjectPattern(object) => {
                for property in &object.properties {
                    self.collect_binding_names(&property.value, out);
                }
                if let Some(rest) = &object.rest {
                    self.collect_binding_names(&rest.argument, out);
                }
            }
            oxc_ast::ast::BindingPattern::ArrayPattern(array) => {
                for element in array.elements.iter().flatten() {
                    self.collect_binding_names(element, out);
                }
                if let Some(rest) = &array.rest {
                    self.collect_binding_names(&rest.argument, out);
                }
            }
        }
    }

    /// Reads the property a binding pattern's key names — `{a}` and `{a: x}` by name, `{[k]: x}`
    /// and `{0: x}` through the computed path, where the number-to-name rule lives.
    fn read_binding_key(
        &mut self,
        object: ValueId,
        key: &Key<'_>,
        computed: bool,
        span: u32,
    ) -> ValueId {
        let name = if computed {
            None
        } else {
            match key {
                Key::StaticIdentifier(identifier) => Some(identifier.name.to_string()),
                Key::StringLiteral(literal) if !needs_computed_key(literal) => {
                    Some(literal.value.to_string())
                }
                _ => None,
            }
        };
        let read = match name {
            Some(name) => self.emit(
                Type::Unknown,
                Op::PropertyLoad {
                    object,
                    key: PropertyKey::new(&name),
                },
            ),
            None => match self.property_key_value(key) {
                Some(key) => self.emit(Type::Unknown, Op::ComputedLoad { object, key }),
                None => {
                    self.note("property key", span);
                    self.emit(Type::Undefined, Op::Const(Constant::Undefined))
                }
            },
        };
        self.propagate(read)
    }

    /// A method read for a call, checked before the arguments are evaluated: the read — and a read
    /// from `undefined` throws — comes before them (§13.3.6.1, D-446), so `o.missing.m(f())` never
    /// calls `f`. With no arguments there is nothing to run in between, and the call itself passes
    /// the exception on, as it always did.
    fn method_before_arguments(
        &mut self,
        method: ValueId,
        arguments: &[oxc_ast::ast::Argument<'_>],
    ) -> ValueId {
        if arguments.is_empty() {
            method
        } else {
            self.propagate(method)
        }
    }

    /// An object rest element's value: a fresh object with `value`'s own enumerable properties
    /// except the `taken` keys (`CopyDataProperties` with an excluded list, D-446). A key the
    /// pattern named is never asked about — copying everything and deleting the named keys after
    /// called a proxy's `getOwnPropertyDescriptor` trap for each of them.
    fn object_rest(&mut self, value: ValueId, taken: Vec<ValueId>) -> ValueId {
        let shape = crisol_value::ShapeId::from_index(0);
        let remainder = self.emit(Type::Object(None), Op::CreateObject { shape });
        let extended = if taken.is_empty() {
            self.emit(
                Type::Undefined,
                Op::ObjectExtend {
                    object: remainder,
                    source: value,
                },
            )
        } else {
            let excluded = self.emit(Type::Object(None), Op::CreateArray { elements: taken });
            self.emit(
                Type::Undefined,
                Op::ObjectRest {
                    object: remainder,
                    source: value,
                    excluded,
                },
            )
        };
        self.propagate(extended);
        remainder
    }

    /// A binding pattern's key as a value, for leaving it out of an object rest's copy. A named key
    /// becomes a string constant; a computed or numeric key goes through the shared key-value path
    /// (which re-evaluates a computed key — a rare `{ [k]: x, ...r }` runs `k` twice).
    fn binding_key_value(&mut self, key: &Key<'_>, computed: bool, _span: u32) -> Option<ValueId> {
        if !computed {
            match key {
                Key::StaticIdentifier(identifier) => {
                    return Some(self.emit(
                        Type::String,
                        Op::Const(Constant::String(identifier.name.to_string())),
                    ));
                }
                Key::StringLiteral(literal) => {
                    return Some(self.emit(
                        Type::String,
                        Op::Const(string_constant(
                            &literal.value,
                            literal.lone_surrogates || self.escaped(&literal.value),
                        )),
                    ));
                }
                _ => {}
            }
        }
        self.property_key_value(key)
    }

    /// Assigns `value` to an assignment target — the left side of `=` that is not a declaration.
    /// Identifiers and member expressions write directly; array and object targets destructure, so
    /// `[a, b] = pair` and `({ x } = o)` reach the bindings or members that already exist (D-260).
    fn assign_to(
        &mut self,
        target: &oxc_ast::ast::AssignmentTarget<'_>,
        value: ValueId,
        span: u32,
    ) {
        use oxc_ast::ast::AssignmentTarget as Target;
        use oxc_ast::ast::AssignmentTargetProperty as Property;
        if let Some(key) = super_target(target) {
            let reference = self.super_reference(&key);
            self.super_put(reference, value);
            return;
        }
        match target {
            Target::AssignmentTargetIdentifier(identifier) => {
                self.assign_name(identifier.name.as_str(), value);
            }
            Target::StaticMemberExpression(_)
            | Target::ComputedMemberExpression(_)
            | Target::PrivateFieldExpression(_) => {
                if let Some(reference) = self.target_reference(target) {
                    self.put_reference(target, reference, value);
                }
            }
            // `for (f() in o)` (Annex B, D-447): each turn calls `f`, then throws.
            Target::TSNonNullExpression(call) => {
                self.call_target(call);
            }
            Target::ArrayAssignmentTarget(array) => {
                let elements: Vec<ArrayElement<'_, '_>> = array
                    .elements
                    .iter()
                    .map(|element| {
                        element
                            .as_ref()
                            .map_or(ArrayElement::Hole, ArrayElement::Assign)
                    })
                    .collect();
                let rest = array
                    .rest
                    .as_ref()
                    .map(|rest| ArrayRest::Assign(&rest.target));
                self.destructure_iterable(value, &elements, rest, false, span);
            }
            Target::ObjectAssignmentTarget(object) => {
                if object.properties.is_empty() {
                    self.require_coercible(value);
                }
                // The keys already taken, for the rest copy to leave out — each computed key
                // evaluated once, where its property is (§13.15.5.3).
                let mut taken: Vec<ValueId> = Vec::new();
                for property in &object.properties {
                    match property {
                        Property::AssignmentTargetPropertyIdentifier(shorthand) => {
                            if object.rest.is_some() {
                                taken.push(self.emit(
                                    Type::String,
                                    Op::Const(Constant::String(shorthand.binding.name.to_string())),
                                ));
                            }
                            // `{ a }` or `{ a = 1 }`: read `value.a`, apply the default, write `a`.
                            let read = self.emit(
                                Type::Unknown,
                                Op::PropertyLoad {
                                    object: value,
                                    key: PropertyKey::new(shorthand.binding.name.as_str()),
                                },
                            );
                            let read = self.propagate(read);
                            let resolved = match &shorthand.init {
                                Some(default) => self.default_if_undefined_named(
                                    read,
                                    default,
                                    Some(shorthand.binding.name.as_str()),
                                ),
                                None => read,
                            };
                            self.assign_name(shorthand.binding.name.as_str(), resolved);
                        }
                        Property::AssignmentTargetPropertyProperty(renamed) => {
                            // `{ key: target }` or `{ key: target = default }`: the key (converted
                            // with `ToPropertyKey`), then a member target's reference, then the
                            // read, the default and the store (§13.15.5.6).
                            let computed = renamed
                                .computed
                                .then(|| renamed.name.as_expression())
                                .flatten()
                                .map(|key| {
                                    let key = self.expression(key);
                                    self.property_key_of(key)
                                });
                            if object.rest.is_some() {
                                let key = match computed {
                                    Some(key) => Some(key),
                                    None => self.binding_key_value(&renamed.name, false, span),
                                };
                                taken.extend(key);
                            }
                            let reference = Self::maybe_default_target(&renamed.binding)
                                .and_then(|target| self.target_reference(target));
                            let read = match computed {
                                Some(key) => {
                                    let read = self.emit(
                                        Type::Unknown,
                                        Op::ComputedLoad { object: value, key },
                                    );
                                    self.propagate(read)
                                }
                                None => self.read_binding_key(value, &renamed.name, false, span),
                            };
                            self.assign_maybe_default_to(&renamed.binding, reference, read, span);
                        }
                    }
                }
                if let Some(rest) = &object.rest {
                    // A member rest target's reference comes before the copy (§13.15.5.4).
                    let reference = self.target_reference(&rest.target);
                    let remainder = self.object_rest(value, taken);
                    match reference {
                        Some(reference) => self.put_reference(&rest.target, reference, remainder),
                        None => self.assign_to(&rest.target, remainder, span),
                    }
                }
            }
            _ => self.note("assignment target", span),
        }
    }

    /// A member target's reference — its object, and a computed key's value (not yet converted:
    /// `ToPropertyKey` is part of the store) — evaluated **before** the value it receives, as the
    /// specification orders `a()[b()] = c()` and `[a()[b()]] = it` (§13.15.2, §13.15.5.5). `None`
    /// for an identifier or a pattern, which have no operands to evaluate first.
    ///
    /// A `super.x` or `super[k]` target makes its `super` reference — `this`, the key, the home
    /// object's prototype — just as early (D-445): `[super.x] = it` is a destructuring target like
    /// any member.
    fn target_reference(
        &mut self,
        target: &oxc_ast::ast::AssignmentTarget<'_>,
    ) -> Option<TargetRef> {
        use oxc_ast::ast::AssignmentTarget as Target;
        if let Some(key) = super_target(target) {
            return Some(TargetRef::Super(self.super_reference(&key)));
        }
        match target {
            Target::StaticMemberExpression(member) => {
                Some(TargetRef::Member(self.expression(&member.object), None))
            }
            Target::ComputedMemberExpression(member) => {
                let object = self.expression(&member.object);
                let key = self.expression(&member.expression);
                Some(TargetRef::Member(object, Some(key)))
            }
            Target::PrivateFieldExpression(member) => {
                Some(TargetRef::Member(self.expression(&member.object), None))
            }
            _ => None,
        }
    }

    /// `PutValue` on a reference [`Self::target_reference`] evaluated.
    fn put_reference(
        &mut self,
        target: &oxc_ast::ast::AssignmentTarget<'_>,
        reference: TargetRef,
        value: ValueId,
    ) {
        use oxc_ast::ast::AssignmentTarget as Target;
        let (object, key) = match reference {
            TargetRef::Super(reference) => {
                self.super_put(reference, value);
                return;
            }
            TargetRef::Member(object, key) => (object, key),
        };
        let outcome = match (target, key) {
            (Target::StaticMemberExpression(member), _) => self.emit(
                Type::Unknown,
                Op::PropertyStore {
                    object,
                    key: PropertyKey::new(member.property.name.as_str()),
                    value,
                    strict: self.strict,
                },
            ),
            (Target::ComputedMemberExpression(_), Some(key)) => self.emit(
                Type::Unknown,
                Op::ComputedStore {
                    object,
                    key,
                    value,
                    strict: self.strict,
                },
            ),
            // `this.#x = v`, or `[this.#x] = v` — `PrivateSet` (D-417).
            (Target::PrivateFieldExpression(member), _) => {
                self.private_set(object, &member.field, value);
                return;
            }
            _ => return,
        };
        self.propagate(outcome);
    }

    /// The target inside an element that may carry a default.
    fn maybe_default_target<'b, 'a>(
        maybe: &'b oxc_ast::ast::AssignmentTargetMaybeDefault<'a>,
    ) -> Option<&'b oxc_ast::ast::AssignmentTarget<'a>> {
        match maybe {
            oxc_ast::ast::AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(
                with_default,
            ) => Some(&with_default.binding),
            other => other.as_assignment_target(),
        }
    }

    /// An array element or renamed property target, which may carry its own default — with the
    /// target's reference already evaluated when it is a member: `reference` from
    /// [`Self::target_reference`], taken before the value was read.
    fn assign_maybe_default_to(
        &mut self,
        maybe: &oxc_ast::ast::AssignmentTargetMaybeDefault<'_>,
        reference: Option<TargetRef>,
        value: ValueId,
        span: u32,
    ) {
        if let Some(reference) = reference
            && let Some(target) = Self::maybe_default_target(maybe)
        {
            let resolved = match maybe {
                oxc_ast::ast::AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(
                    with_default,
                ) => self.default_if_undefined_suspending(value, &with_default.init, None, true),
                _ => value,
            };
            self.put_reference(target, reference, resolved);
            return;
        }
        match maybe {
            oxc_ast::ast::AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(
                with_default,
            ) => {
                let name = match &with_default.binding {
                    oxc_ast::ast::AssignmentTarget::AssignmentTargetIdentifier(identifier) => {
                        Some(identifier.name.as_str())
                    }
                    _ => None,
                };
                let resolved =
                    self.default_if_undefined_suspending(value, &with_default.init, name, true);
                self.assign_to(&with_default.binding, resolved, span);
            }
            other => {
                if let Some(target) = other.as_assignment_target() {
                    self.assign_to(target, value, span);
                }
            }
        }
    }

    /// `value` unless it is `undefined`, in which case the `default` expression — evaluated only
    /// then, since it may have effects. The branch-and-join a conditional uses (see
    /// [`Self::conditional`]).
    ///
    /// When the target is the identifier `name`, an anonymous function, arrow or class default
    /// takes the name (NamedEvaluation, D-407).
    fn default_if_undefined_named(
        &mut self,
        value: ValueId,
        default: &Expression<'_>,
        name: Option<&str>,
    ) -> ValueId {
        self.default_if_undefined_suspending(value, default, name, false)
    }

    /// Whether a binding pattern has a default that may `await` or `yield` here — the case
    /// [`Self::bind_pattern`] parks its source object for (D-420).
    fn pattern_may_suspend(&self, pattern: &oxc_ast::ast::BindingPattern<'_>) -> bool {
        use oxc_ast::ast::BindingPattern as P;
        match pattern {
            P::BindingIdentifier(_) => false,
            P::AssignmentPattern(assignment) => {
                self.expression_may_yield(&assignment.right)
                    || self.pattern_may_suspend(&assignment.left)
            }
            P::ObjectPattern(object) => {
                object
                    .properties
                    .iter()
                    .any(|property| self.pattern_may_suspend(&property.value))
                    || object
                        .rest
                        .as_ref()
                        .is_some_and(|rest| self.pattern_may_suspend(&rest.argument))
            }
            P::ArrayPattern(array) => {
                array
                    .elements
                    .iter()
                    .flatten()
                    .any(|element| self.pattern_may_suspend(element))
                    || array
                        .rest
                        .as_ref()
                        .is_some_and(|rest| self.pattern_may_suspend(&rest.argument))
            }
        }
    }

    /// [`Self::default_if_undefined_named`], with `suspend` letting the default be an `await` or
    /// `yield` — for a caller that keeps nothing it needs after in a compiler temporary.
    fn default_if_undefined_suspending(
        &mut self,
        value: ValueId,
        default: &Expression<'_>,
        name: Option<&str>,
        suspend: bool,
    ) -> ValueId {
        let slot = self.temporary();
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let missing = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: value,
                right: undefined,
            },
        );
        let then_block = self.new_block();
        let else_block = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: missing,
            then_block,
            then_args: Vec::new(),
            else_block,
            else_args: Vec::new(),
        });

        self.switch_to(then_block);
        let fallback = match name {
            Some(name) if is_anonymous_definition(default) => self.named_value(default, name),
            _ if suspend => self.value_expression(default),
            _ => self.expression(default),
        };
        self.emit_effect(Op::Store {
            slot,
            value: fallback,
        });
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });

        self.switch_to(else_block);
        self.emit_effect(Op::Store { slot, value });
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });

        self.switch_to(join);
        self.emit(Type::Unknown, Op::Load { slot })
    }

    /// `for (name in object) body`.
    ///
    /// Lowered as an ordinary counted loop over a list of names taken **before** the body runs.
    /// The specification allows a property deleted during the loop to be skipped and one added
    /// not to be visited, so taking the list up front is within it — and it keeps the loop from
    /// depending on an enumeration order that its own body is changing.
    ///
    /// `continue` goes to the increment and not the test, for the same reason it does in a
    /// `for` loop: skipping the increment is a hang rather than a wrong answer.
    /// Pushes a loop's `break` and `continue` targets, attaching a pending label to them if a
    /// `LabeledStatement` set one (D-262). Returns whether a label was attached, for `leave_loop`.
    fn enter_loop(&mut self, break_to: BlockId, continue_to: BlockId) -> usize {
        self.scope_mut().breaks.push(break_to);
        self.scope_mut().continues.push(continue_to);
        let pending = std::mem::take(&mut self.pending_labels);
        let count = pending.len();
        for label in pending {
            self.scope_mut()
                .labels
                .push((label, break_to, Some(continue_to)));
        }
        count
    }

    /// Pops what [`Self::enter_loop`] pushed — the `break`/`continue` targets and `count` labels.
    fn leave_loop(&mut self, count: usize) {
        self.scope_mut().breaks.pop();
        self.scope_mut().continues.pop();
        for _ in 0..count {
            self.scope_mut().labels.pop();
        }
    }

    /// A named label's `break` target and its `continue` target (`None` for a non-loop label),
    /// searched innermost first (D-262).
    fn label_targets(&self, name: &str) -> Option<(BlockId, Option<BlockId>)> {
        self.scope()
            .labels
            .iter()
            .rev()
            .find(|(label, _, _)| label == name)
            .map(|(_, break_to, continue_to)| (*break_to, *continue_to))
    }

    fn for_in_statement(&mut self, statement: &oxc_ast::ast::ForInStatement<'_>) {
        self.reset_completion();
        // Annex B's `for (var a = init in o)` (§B.3.5): the initializer is evaluated and assigned
        // once, before the object (D-447). The early errors leave only a sloppy plain `var` here.
        if let oxc_ast::ast::ForStatementLeft::VariableDeclaration(declaration) = &statement.left
            && declaration.kind.is_var()
            && declaration
                .declarations
                .iter()
                .any(|declarator| declarator.init.is_some())
        {
            self.variable_declaration_body(declaration);
        }
        // The object is evaluated with the head's lexical names in their dead zone, as `for-of`'s
        // is: `for (let x in x)` is a `ReferenceError`.
        let subject = self.loop_head_subject(&statement.left, &statement.right);
        let names = self.emit(Type::Object(None), Op::Enumerate { object: subject });
        // A proxy's trap may throw while the names are gathered (D-420).
        let names = self.propagate(names);
        let saved = self.enter_loop_head(&statement.left);
        self.indexed_loop(names, subject, &statement.left, &statement.body);
        self.leave_lexical(saved);
    }

    /// `for (name of iterable) body`.
    ///
    /// **This is not the iterator protocol.** There is no `Symbol`, so there is no
    /// `Symbol.iterator` to look up and a user-defined iterable cannot work. What this does
    /// cover is an array or a string, which `crisol_iterate` turns into something indexable and
    /// anything else rejects with a `TypeError` — the same error the protocol would raise, for
    /// a different reason.
    ///
    /// An array is indexed **live**, not copied, so its `length` is re-read each step and a
    /// `push` inside the loop is seen. That matches the array iterator, which is also why
    /// `for (const x of a) a.push(x)` does not terminate here any more than it does in a real
    /// engine.
    fn for_of_statement(&mut self, statement: &oxc_ast::ast::ForOfStatement<'_>) {
        self.reset_completion();
        if statement.r#await {
            self.lower_for_await_of(statement);
            return;
        }
        let subject = self.loop_head_subject(&statement.left, &statement.right);
        // `GetIterator` — raises on a non-iterable, so the signal is honoured before the loop.
        let record = self.emit(Type::Unknown, Op::IterateOpen { object: subject });
        let record = self.propagate(record);
        let saved = self.enter_loop_head(&statement.left);
        if self.scope().generator.is_none()
            && let Some(names) = entry_pattern(&statement.left)
        {
            self.iteration_loop(
                record,
                &mut Self::entry_step,
                &mut Self::sync_close,
                &mut |this, value, exit, step| {
                    this.for_of_entry_turn(
                        &statement.left,
                        &names,
                        &statement.body,
                        value,
                        exit,
                        step,
                    );
                },
            );
            self.leave_lexical(saved);
            return;
        }
        self.iteration_loop(
            record,
            &mut Self::sync_step,
            &mut Self::sync_close,
            &mut |this, value, exit, step| {
                this.for_of_turn(&statement.left, &statement.body, value, exit, step);
            },
        );
        self.leave_lexical(saved);
    }

    /// A `for-of` (or `for await`) loop's iterated expression. It is evaluated with the head's
    /// lexical names in their dead zone (§14.7.5.6 `TDZnames`), so `for (let x of [x])` is a
    /// `ReferenceError`; a subject that names none of them lowers as a plain expression.
    fn loop_head_subject(
        &mut self,
        left: &oxc_ast::ast::ForStatementLeft<'_>,
        right: &Expression<'_>,
    ) -> ValueId {
        let names: Vec<String> = loop_head_names(left)
            .into_iter()
            .filter(|name| expression_mentions(right, name))
            .collect();
        if names.is_empty() {
            return self.expression(right);
        }
        let saved = self.enter_lexical(names.clone());
        for name in &names {
            if !self.scope().slots.contains_key(name) {
                self.declare(name);
            }
            self.enter_tdz(name);
        }
        let subject = self.expression(right);
        self.leave_lexical(saved);
        subject
    }

    /// One turn of a `for-of` or `for await` body: binds the visited value and runs the body. A
    /// `using` head is the turn's own disposal scope (D-419) — inside the loop's targets, so a
    /// `break` or `continue` from the body runs the disposal as it leaves the turn.
    fn for_of_turn(
        &mut self,
        left: &oxc_ast::ast::ForStatementLeft<'_>,
        body: &Statement<'_>,
        value: ValueId,
        exit: BlockId,
        step: BlockId,
    ) {
        let using = match left {
            oxc_ast::ast::ForStatementLeft::VariableDeclaration(declaration)
                if declaration.kind.is_using() =>
            {
                Some(declaration.kind.is_await())
            }
            _ => None,
        };
        let Some(is_async) = using else {
            self.bind_loop_variable(left, value);
            let labeled = self.enter_loop(exit, step);
            self.statement(body);
            self.leave_loop(labeled);
            return;
        };
        let labeled = self.enter_loop(exit, step);
        self.disposal_scope(is_async, &mut |this| {
            this.bind_loop_variable(left, value);
            this.statement(body);
        });
        self.leave_loop(labeled);
    }

    /// `for-of`'s turn: `Op::IterateStep` on the record (D-392).
    fn sync_step(&mut self, record: u32, position: u32) -> ValueId {
        let held = self.read(record);
        let at = self.read(position);
        let next = self.emit(
            Type::Unknown,
            Op::IterateStep {
                record: held,
                index: at,
            },
        );
        self.propagate(next)
    }

    /// A `for (const [k, v] of …)` turn's step (D-484): `Op::IterateStepEntry`, which leaves a Map
    /// or Set entry's two halves without making the pair.
    fn entry_step(&mut self, record: u32, position: u32) -> ValueId {
        let held = self.read(record);
        let at = self.read(position);
        let next = self.emit(
            Type::Unknown,
            Op::IterateStepEntry {
                record: held,
                index: at,
            },
        );
        self.propagate(next)
    }

    /// One turn of `for (let|const [a, b] of …)` with one or two plain names (D-484): the names
    /// get the entry's key and value straight from the step when it made no pair, and otherwise
    /// what destructuring the step's value through the iterator protocol gives — `GetIterator`, a
    /// step per name (`undefined` once done), `IteratorClose` unless done — which is what
    /// [`Self::destructure_iterable`] does for such a pattern: binding a plain name runs nothing,
    /// so each name is bound after the steps rather than between them. A throw from the
    /// destructuring is the turn's, and closes the loop's iterator as the body's would.
    fn for_of_entry_turn(
        &mut self,
        left: &oxc_ast::ast::ForStatementLeft<'_>,
        names: &[&oxc_ast::ast::BindingPattern<'_>],
        body: &Statement<'_>,
        value: ValueId,
        exit: BlockId,
        step: BlockId,
    ) {
        // First, before anything can run: the two words are the step's.
        let flag = self.emit(Type::Unknown, Op::EntryPart { part: 0 });
        let yes = self.emit(Type::Bool, Op::Const(Constant::Bool(true)));
        let paired = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: flag,
                right: yes,
            },
        );
        let parts: Vec<u32> = names.iter().map(|_| self.temporary()).collect();
        let fast = self.new_block();
        let general = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: paired,
            then_block: fast,
            then_args: Vec::new(),
            else_block: general,
            else_args: Vec::new(),
        });

        self.switch_to(fast);
        let second = self.emit(Type::Unknown, Op::EntryPart { part: 1 });
        self.write(parts[0], value);
        if let Some(slot) = parts.get(1) {
            self.write(*slot, second);
        }
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });

        self.switch_to(general);
        let opened = self.emit(Type::Unknown, Op::IterateOpen { object: value });
        let opened = self.propagate(opened);
        let record = self.temporary();
        self.write(record, opened);
        let done = self.temporary();
        let no = self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
        self.write(done, no);
        for (index, slot) in parts.iter().enumerate() {
            #[expect(clippy::cast_precision_loss, reason = "one or two names")]
            let position = self.emit(Type::Number, Op::Const(Constant::Number(index as f64)));
            let read = self.destructure_step(record, done, position);
            self.write(*slot, read);
        }
        let close = self.new_block();
        let finished = self.read(done);
        self.terminate(Terminator::Branch {
            condition: finished,
            then_block: join,
            then_args: Vec::new(),
            else_block: close,
            else_args: Vec::new(),
        });
        self.switch_to(close);
        let held = self.read(record);
        let closed = self.emit(
            Type::Unknown,
            Op::IterateClose {
                record: held,
                suppress: false,
            },
        );
        self.propagate(closed);
        if !self.scope().terminated {
            self.terminate(Terminator::Jump {
                target: join,
                args: Vec::new(),
            });
        }

        self.switch_to(join);
        let span = match left {
            oxc_ast::ast::ForStatementLeft::VariableDeclaration(declaration) => {
                declaration.span.start
            }
            _ => 0,
        };
        for (pattern, slot) in names.iter().zip(&parts) {
            let read = self.read(*slot);
            self.bind_pattern(pattern, read, false, span);
        }
        if let oxc_ast::ast::ForStatementLeft::VariableDeclaration(declaration) = left
            && declaration.kind == oxc_ast::ast::VariableDeclarationKind::Const
        {
            for pattern in names {
                let mut found = Vec::new();
                collect_binding_names(pattern, &mut found);
                for name in found {
                    self.mark_immutable(&name, Immutable::Const);
                }
            }
        }
        let labeled = self.enter_loop(exit, step);
        self.statement(body);
        self.leave_loop(labeled);
    }

    /// `for-of`'s `IteratorClose` (D-392).
    fn sync_close(&mut self, record: u32, suppress: bool) {
        let held = self.read(record);
        let closed = self.emit(
            Type::Unknown,
            Op::IterateClose {
                record: held,
                suppress,
            },
        );
        if !suppress {
            self.propagate(closed);
        }
    }

    /// A `for-of` loop over what `Op::IterateOpen` answered, one `Op::IterateStep` per turn (D-392).
    ///
    /// **Lazy, and closed when left early.** The loop sits inside the same finalizer scaffolding a
    /// `try … finally` builds (D-253), whose finally block runs `IteratorClose` when the body was
    /// running — `break`, a labelled jump out, `return`, or a throw from the body or the binding —
    /// and not when the iterator finished or its own `next` threw. A throw keeps its exception
    /// whatever `return()` does; the other exits let `return()`'s error replace them.
    ///
    /// `body` lowers one turn given the value, the loop's exit and its continue target; `yield*`
    /// shares the loop with a body that only yields (D-393).
    ///
    /// `advance` takes the record and position slots and answers the next value or the hole marker;
    /// `shut` closes the record, suppressing its errors when told to. [`Self::sync_step`] and
    /// [`Self::sync_close`] are `for-of`'s; `for await` passes awaiting ones (D-394).
    fn iteration_loop(
        &mut self,
        record_value: ValueId,
        advance: &mut dyn FnMut(&mut Self, u32, u32) -> ValueId,
        shut: &mut dyn FnMut(&mut Self, u32, bool),
        body: &mut dyn FnMut(&mut Self, ValueId, BlockId, BlockId),
    ) {
        // `self.write`/`self.read` throughout, so the loop's state survives a suspension in the body
        // of a generator (D-292).
        let record = self.temporary();
        self.write(record, record_value);
        let position = self.temporary();
        let zero = self.emit(Type::Number, Op::Const(Constant::Number(0.0)));
        self.write(position, zero);
        let current = self.temporary();
        let in_body = self.temporary();
        let no = self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
        self.write(in_body, no);

        let completion = self.temporary();
        let value = self.temporary();
        let finally_entry = self.new_block();
        let after = self.new_block();
        let throw_land = self.new_block();
        let breaks_len = self.scope().breaks.len();
        let continues_len = self.scope().continues.len();
        self.scope_mut().finalizers.push(Finalizer {
            entry: finally_entry,
            completion,
            value,
            breaks_len,
            continues_len,
            pending: Vec::new(),
            next_code: 3.0,
        });
        self.scope_mut().handlers.push(throw_land);

        let header = self.new_block();
        let turn = self.new_block();
        let step = self.new_block();
        let exit = self.new_block();
        self.terminate(Terminator::Jump {
            target: header,
            args: Vec::new(),
        });

        self.switch_to(header);
        let next = advance(self, record, position);
        self.write(current, next);
        let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
        let done = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: next,
                right: hole,
            },
        );
        self.terminate(Terminator::Branch {
            condition: done,
            then_block: exit,
            then_args: Vec::new(),
            else_block: turn,
            else_args: Vec::new(),
        });

        self.switch_to(turn);
        let yes = self.emit(Type::Bool, Op::Const(Constant::Bool(true)));
        self.write(in_body, yes);
        let visiting = self.read(current);
        body(self, visiting, exit, step);
        if !self.scope().terminated {
            self.terminate(Terminator::Jump {
                target: step,
                args: Vec::new(),
            });
        }

        self.switch_to(step);
        let no = self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
        self.write(in_body, no);
        let at = self.read(position);
        let one = self.emit(Type::Number, Op::Const(Constant::Number(1.0)));
        let advanced = self.emit(
            Type::Unknown,
            Op::Binary {
                op: BinaryOp::Add,
                left: at,
                right: one,
            },
        );
        self.write(position, advanced);
        self.terminate(Terminator::Jump {
            target: header,
            args: Vec::new(),
        });

        // Done, or left by this loop's own `break`: both arrive here and run the finally, which
        // closes only in the second case (the body flag is still set).
        self.switch_to(exit);
        self.set_completion(completion, 0.0);
        self.terminate(Terminator::Jump {
            target: finally_entry,
            args: Vec::new(),
        });

        self.scope_mut().handlers.pop();
        let finalizer = self.scope_mut().finalizers.pop().expect("just pushed");

        self.switch_to(throw_land);
        let caught = self.emit(Type::Unknown, Op::CaughtValue);
        self.write(value, caught);
        self.set_completion(completion, 2.0);
        self.terminate(Terminator::Jump {
            target: finally_entry,
            args: Vec::new(),
        });

        self.switch_to(finally_entry);
        let close = self.new_block();
        let dispatch = self.new_block();
        let running = self.read(in_body);
        self.terminate(Terminator::Branch {
            condition: running,
            then_block: close,
            then_args: Vec::new(),
            else_block: dispatch,
            else_args: Vec::new(),
        });
        self.switch_to(close);
        let suppressed = self.new_block();
        let reported = self.new_block();
        self.branch_if_completion(completion, 2.0, suppressed, reported);
        self.switch_to(suppressed);
        shut(self, record, true);
        self.terminate(Terminator::Jump {
            target: dispatch,
            args: Vec::new(),
        });
        self.switch_to(reported);
        shut(self, record, false);
        if !self.scope().terminated {
            self.terminate(Terminator::Jump {
                target: dispatch,
                args: Vec::new(),
            });
        }
        self.switch_to(dispatch);
        self.emit_finally_dispatch(&finalizer, after);
        self.switch_to(after);
    }

    /// `for await (x of iterable)` (D-267): walk through the iterator protocol, `await`-ing each
    /// `next()`. One `await` sits in the loop header and is re-entered each turn, exactly as a
    /// `while (true) { await … }` would be. The same loop serves an async iterable (whose `next()`
    /// answers a promise) and a sync one (whose result `await` passes straight through), because
    /// `await` of a non-promise is the value itself.
    fn lower_for_await_of(&mut self, statement: &oxc_ast::ast::ForOfStatement<'_>) {
        self.reset_completion();
        // `await` reuses the generator suspension, so this only lowers inside an async body.
        if self.scope().generator.is_none() {
            self.note(
                "for-await-of outside an async function",
                statement.span.start,
            );
            return;
        }
        // `self.write`/`self.read` throughout, not raw slot access: the iterator and the awaited
        // result have to survive the `await` in the loop header, so inside the generator they live on
        // the generator's frame. With raw slots the iterator was lost at the first `await` and the loop
        // ran zero turns (D-292).
        let iterable = self.loop_head_subject(&statement.left, &statement.right);
        let iterable_slot = self.temporary();
        self.write(iterable_slot, iterable);
        // `iterator = (iterable[Symbol.asyncIterator] ?? iterable[Symbol.iterator]).call(iterable)`,
        // a sync one wrapped by `CreateAsyncFromSyncIterator` (D-433).
        let sync_slot = self.temporary();
        let method = self.async_iterator_method(iterable_slot, sync_slot);
        let iterable = self.read(iterable_slot);
        let iterator = self.emit(
            Type::Unknown,
            Op::Call {
                callee: method,
                this_value: iterable,
                args: Vec::new(),
            },
        );
        let iterator = self.propagate(iterator);
        let iterator = self.wrap_if_sync(iterator, sync_slot);
        // The loop, closing, and finalizer routing are `for-of`'s (D-392); the turn awaits `next()`
        // and the close awaits `return()` (D-394).
        let saved = self.enter_loop_head(&statement.left);
        self.iteration_loop(
            iterator,
            &mut Self::async_step,
            &mut Self::async_close,
            &mut |this, value, exit, step| {
                this.for_of_turn(&statement.left, &statement.body, value, exit, step);
            },
        );
        self.leave_lexical(saved);
    }

    /// `for await`'s turn: `awaited = await iterator.next()`, the hole marker when `awaited.done`,
    /// else `await awaited.value`. Awaiting the value too is what a `for await` over a *sync*
    /// iterable needs (`CreateAsyncFromSyncIterator`) — `for await (x of [p1, p2])` binds the
    /// resolved values — and passes an async iterator's settled value straight through (D-292).
    fn async_step(&mut self, iterator_slot: u32, _position: u32) -> ValueId {
        let iterator = self.read(iterator_slot);
        let next = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: iterator,
                key: PropertyKey::new("next"),
            },
        );
        let next = self.propagate(next);
        let iterator = self.read(iterator_slot);
        let result = self.emit(
            Type::Unknown,
            Op::Call {
                callee: next,
                this_value: iterator,
                args: Vec::new(),
            },
        );
        let result = self.propagate(result);
        let awaited = self.yield_value(result, true);
        let awaited_slot = self.temporary();
        self.write(awaited_slot, awaited);
        let awaited = self.read(awaited_slot);
        let done = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: awaited,
                key: PropertyKey::new("done"),
            },
        );
        let done = self.propagate(done);
        let out = self.temporary();
        let finished = self.new_block();
        let more = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: done,
            then_block: finished,
            then_args: Vec::new(),
            else_block: more,
            else_args: Vec::new(),
        });
        self.switch_to(finished);
        let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
        self.write(out, hole);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(more);
        let awaited = self.read(awaited_slot);
        let value = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: awaited,
                key: PropertyKey::new("value"),
            },
        );
        let value = self.propagate(value);
        self.write(out, value);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
        self.read(out)
    }

    /// `AsyncIteratorClose` for a `for await` left early: calls the iterator's `return()` and awaits
    /// what it answered — for a throw completion dropping any error from either, so the loop's own
    /// exception is the one that continues (D-394).
    fn async_close(&mut self, iterator_slot: u32, suppress: bool) {
        let iterator = self.read(iterator_slot);
        let closed = self.emit(
            Type::Unknown,
            Op::IterateClose {
                record: iterator,
                suppress,
            },
        );
        if suppress {
            // A throw completion still awaits what `return()` answered, but a rejection of it is
            // dropped: the loop's own exception is the one that continues.
            let ignore = self.new_block();
            let resume = self.new_block();
            self.scope_mut().handlers.push(ignore);
            self.yield_value(closed, true);
            self.scope_mut().handlers.pop();
            if !self.scope().terminated {
                self.terminate(Terminator::Jump {
                    target: resume,
                    args: Vec::new(),
                });
            }
            self.switch_to(ignore);
            self.emit(Type::Unknown, Op::CaughtValue);
            self.terminate(Terminator::Jump {
                target: resume,
                args: Vec::new(),
            });
            self.switch_to(resume);
        } else {
            let closed = self.propagate(closed);
            self.yield_value(closed, true);
        }
    }

    /// The iterator method `for await` uses: `iterable[Symbol.asyncIterator]`, or its
    /// `[Symbol.iterator]` when that is nullish (so a sync iterable works too). `iterable` is read
    /// from its slot in each block, since the two reads live on different sides of the branch.
    fn async_iterator_method(&mut self, iterable_slot: u32, sync_slot: u32) -> ValueId {
        let result = self.temporary();
        let no = self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
        self.write(sync_slot, no);
        let iterable = self.read(iterable_slot);
        let async_key = self.well_known_symbol_value("asyncIterator");
        let async_method = self.emit(
            Type::Unknown,
            Op::ComputedLoad {
                object: iterable,
                key: async_key,
            },
        );
        let async_method = self.propagate(async_method);
        self.write(result, async_method);
        let nullish = self.is_nullish(async_method);
        let fallback = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: nullish,
            then_block: fallback,
            then_args: Vec::new(),
            else_block: join,
            else_args: Vec::new(),
        });

        self.switch_to(fallback);
        let iterable = self.read(iterable_slot);
        let iterator_key = self.well_known_symbol_value("iterator");
        let sync_method = self.emit(
            Type::Unknown,
            Op::ComputedLoad {
                object: iterable,
                key: iterator_key,
            },
        );
        let sync_method = self.propagate(sync_method);
        self.write(result, sync_method);
        let yes = self.emit(Type::Bool, Op::Const(Constant::Bool(true)));
        self.write(sync_slot, yes);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });

        self.switch_to(join);
        self.read(result)
    }

    /// `CreateAsyncFromSyncIterator(iterator)` when the flag in `sync_slot` says the iterator came
    /// from `Symbol.iterator`, the iterator itself otherwise (D-433).
    fn wrap_if_sync(&mut self, iterator: ValueId, sync_slot: u32) -> ValueId {
        let out = self.temporary();
        self.write(out, iterator);
        let sync = self.read(sync_slot);
        let wrap = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: sync,
            then_block: wrap,
            then_args: Vec::new(),
            else_block: join,
            else_args: Vec::new(),
        });
        self.switch_to(wrap);
        let iterator = self.read(out);
        let wrapped = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::AsyncFromSyncIterator,
                operand: iterator,
            },
        );
        let wrapped = self.propagate(wrapped);
        self.write(out, wrapped);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
        self.read(out)
    }

    /// `Symbol.<name>` as a value — a global `Symbol` load followed by the named property.
    fn well_known_symbol_value(&mut self, name: &str) -> ValueId {
        let symbol = self.emit(
            Type::Unknown,
            Op::GlobalLoad {
                name: PropertyKey::new("Symbol"),
            },
        );
        let symbol = self.propagate(symbol);
        let key = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: symbol,
                key: PropertyKey::new(name),
            },
        );
        self.propagate(key)
    }

    /// The `for-in` loop: walk the enumerated name list `subject` by index, binding each name.
    ///
    /// `length` is read in the header rather than once before it, so a list that grows or
    /// shrinks during the body is followed rather than snapshotted.
    ///
    /// **A name deleted before it is visited is skipped** (§14.7.5.9 `EnumerateObjectProperties`):
    /// the names are gathered up front, so each is checked against `object` again just before its
    /// turn (D-437) — `crisol_enumerate_live`, which answers `true` without a trap whenever a proxy
    /// is on the chain, the implementation-defined latitude the spec leaves, so trap logs are
    /// unchanged.
    ///
    /// `continue` goes to the increment and not the test, for the same reason it does in a
    /// `for` loop: skipping the increment is a hang rather than a wrong answer.
    fn indexed_loop(
        &mut self,
        subject: ValueId,
        object: ValueId,
        left: &oxc_ast::ast::ForStatementLeft<'_>,
        body_statement: &Statement<'_>,
    ) {
        let enumerated = self.temporary();
        self.write(enumerated, object);
        // `self.write`/`self.read`, not a raw `Op::Store`/`Op::Load`: inside a generator the loop's
        // list and position then live on the generator's frame and survive a suspension in the body,
        // so `for (x of xs) { await … }` keeps its place and keeps iterating rather than losing the
        // list at the first `await` and stopping after one turn (D-292). Outside a generator both
        // lower to exactly the raw slot access they replace.
        let list = self.temporary();
        self.write(list, subject);
        let position = self.temporary();
        let zero = self.emit(Type::Number, Op::Const(Constant::Number(0.0)));
        self.write(position, zero);

        let header = self.new_block();
        let body = self.new_block();
        let step = self.new_block();
        let exit = self.new_block();
        self.terminate(Terminator::Jump {
            target: header,
            args: Vec::new(),
        });

        self.switch_to(header);
        let held = self.read(list);
        let length = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: held,
                key: PropertyKey::new("length"),
            },
        );
        let at = self.read(position);
        let more = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::Less,
                left: at,
                right: length,
            },
        );
        self.terminate(Terminator::Branch {
            condition: more,
            then_block: body,
            then_args: Vec::new(),
            else_block: exit,
            else_args: Vec::new(),
        });

        self.switch_to(body);
        let held = self.read(list);
        let at = self.read(position);
        let name = self.emit(
            Type::Unknown,
            Op::ComputedLoad {
                object: held,
                key: at,
            },
        );
        let target = self.read(enumerated);
        let live = self.emit(
            Type::Bool,
            Op::Binary {
                op: BinaryOp::EnumerateLive,
                left: name,
                right: target,
            },
        );
        let visit = self.new_block();
        self.terminate(Terminator::Branch {
            condition: live,
            then_block: visit,
            then_args: Vec::new(),
            else_block: step,
            else_args: Vec::new(),
        });
        self.switch_to(visit);
        self.bind_loop_variable(left, name);

        let labeled = self.enter_loop(exit, step);
        self.statement(body_statement);
        self.leave_loop(labeled);
        self.terminate(Terminator::Jump {
            target: step,
            args: Vec::new(),
        });

        self.switch_to(step);
        let at = self.read(position);
        let one = self.emit(Type::Number, Op::Const(Constant::Number(1.0)));
        let next = self.emit(
            Type::Unknown,
            Op::Binary {
                op: BinaryOp::Add,
                left: at,
                right: one,
            },
        );
        self.write(position, next);
        self.terminate(Terminator::Jump {
            target: header,
            args: Vec::new(),
        });

        self.switch_to(exit);
    }

    /// Binds the name or value the loop is currently visiting.
    ///
    /// `for (let k in o)` declares `k`; `for (k in o)` assigns to whatever `k` already names.
    /// Treating the second as a declaration would shadow the outer binding, so the loop would
    /// run correctly and leave nothing behind.
    fn bind_loop_variable(&mut self, left: &oxc_ast::ast::ForStatementLeft<'_>, value: ValueId) {
        match left {
            oxc_ast::ast::ForStatementLeft::VariableDeclaration(declaration) => {
                let Some(first) = declaration.declarations.first() else {
                    return;
                };
                match first.id.get_identifier_name() {
                    // `for (var x in o)` inside a `with` body writes through the object (D-405).
                    Some(name)
                        if declaration.kind.is_var()
                            && (!self.with_scopes.is_empty()
                                || self.is_dynamic_var(name.as_str())) =>
                    {
                        let target = self.with_reference(name.as_str());
                        self.write_var(name.as_str(), target, value);
                    }
                    // A `var` is the function's one hoisted binding, written each turn: `bind`
                    // makes a captured name a fresh cell, which is `let`'s per-iteration binding,
                    // and left every closure over the `var` reading the hoist's (D-448).
                    Some(name) if declaration.kind.is_var() => {
                        self.write_var(name.as_str(), None, value);
                    }
                    Some(name) => {
                        if declaration.kind.is_using() {
                            self.add_disposable(declaration.kind.is_await(), value);
                        }
                        let slot = self.declare(name.as_str());
                        self.bind(name.as_str(), slot, value);
                    }
                    // `for (const [a, b] of pairs)` / `for (const {x} in obj)`: the loop variable
                    // is a destructuring pattern, bound afresh each iteration — `declare`d — unless
                    // it is a `var`'s, which writes the hoisted bindings.
                    None => self.bind_pattern(
                        &first.id,
                        value,
                        declaration.kind.is_var(),
                        declaration.span.start,
                    ),
                }
                if declaration.kind == oxc_ast::ast::VariableDeclarationKind::Const
                    || declaration.kind.is_using()
                {
                    let mut names = Vec::new();
                    collect_binding_names(&first.id, &mut names);
                    for name in names {
                        self.mark_immutable(&name, Immutable::Const);
                    }
                }
            }
            // Not a declaration, so an assignment target — a plain name, a member (`for (o.x of …)`),
            // or a destructuring pattern (`for ([a, b] of …)`). `assign_to` binds each, assigning to
            // bindings or members that already exist rather than declaring (D-269).
            other => {
                if let Some(target) = other.as_assignment_target() {
                    self.assign_to(target, value, 0);
                } else {
                    self.note("for-in binding that is not a plain name", 0);
                }
            }
        }
    }

    /// `for (init; test; update) body`.
    ///
    /// Four blocks rather than three, because **`continue` goes to the update, not the test**.
    /// Sharing a block for them would make `for (i = 0; i < 3; i = i + 1) { continue; }` skip
    /// the increment and loop forever — a hang rather than a wrong answer, and one that only
    /// appears when a `continue` is present.
    ///
    /// An absent test means `true`: `for (;;)` is an infinite loop, not one that never runs.
    fn for_statement(&mut self, statement: &oxc_ast::ast::ForStatement<'_>) {
        self.reset_completion();
        // A `let`/`const` head is the loop's own lexical environment (D-384).
        let mut names = Vec::new();
        if let Some(oxc_ast::ast::ForStatementInit::VariableDeclaration(declaration)) =
            &statement.init
            && !declaration.kind.is_var()
        {
            for declarator in &declaration.declarations {
                collect_binding_names(&declarator.id, &mut names);
            }
        }
        let saved = self.enter_lexical(names);
        // A `using` head is disposed once, when the whole loop is left (D-419).
        match &statement.init {
            Some(oxc_ast::ast::ForStatementInit::VariableDeclaration(declaration))
                if declaration.kind.is_using() =>
            {
                self.disposal_scope(declaration.kind.is_await(), &mut |this| {
                    this.for_statement_body(statement);
                });
            }
            _ => self.for_statement_body(statement),
        }
        self.leave_lexical(saved);
    }

    fn for_statement_body(&mut self, statement: &oxc_ast::ast::ForStatement<'_>) {
        // The `let` names the header declares, whose bindings are renewed per iteration.
        let mut per_iteration_slots: Vec<u32> = Vec::new();
        if let Some(init) = &statement.init {
            match init {
                oxc_ast::ast::ForStatementInit::VariableDeclaration(declaration) => {
                    self.variable_declaration(declaration);
                    if declaration.kind == oxc_ast::ast::VariableDeclarationKind::Let {
                        let mut names = Vec::new();
                        for declarator in &declaration.declarations {
                            collect_binding_names(&declarator.id, &mut names);
                        }
                        for name in names {
                            if let Some(slot) = self.scope().slots.get(&name).copied() {
                                per_iteration_slots.push(slot);
                            }
                        }
                        // The first `CreatePerIterationEnvironment` runs before the first test,
                        // so a closure the head itself made keeps the head's binding —
                        // `for (let x = 'a', f = () => x; …; ) x = 'b'` leaves `f()` at 'a'. Only
                        // a head that makes a closure can tell, so only it pays for the copy.
                        if crate::escape::makes_closure(declaration) {
                            self.renew_cells(&per_iteration_slots);
                        }
                    }
                }
                other => {
                    if let Some(expression) = other.as_expression() {
                        self.value_expression(expression);
                    } else {
                        self.note("for initialiser", statement.span.start);
                    }
                }
            }
        }

        let header = self.new_block();
        let body = self.new_block();
        let update = self.new_block();
        let exit = self.new_block();
        self.terminate(Terminator::Jump {
            target: header,
            args: Vec::new(),
        });

        self.switch_to(header);
        match &statement.test {
            Some(test) => {
                let condition = self.value_expression(test);
                self.terminate(Terminator::Branch {
                    condition,
                    then_block: body,
                    then_args: Vec::new(),
                    else_block: exit,
                    else_args: Vec::new(),
                });
            }
            None => self.terminate(Terminator::Jump {
                target: body,
                args: Vec::new(),
            }),
        }

        self.switch_to(body);
        let labeled = self.enter_loop(exit, update);
        self.statement(&statement.body);
        self.leave_loop(labeled);
        self.terminate(Terminator::Jump {
            target: update,
            args: Vec::new(),
        });

        self.switch_to(update);
        // **`CreatePerIterationEnvironment`**: each iteration of `for (let i …)` gets its own `i`, so a
        // closure made in the body keeps the value of *its* iteration —
        // `for (let i = 0; i < 3; i++) fs.push(() => i)` answers 0, 1, 2, not 3, 3, 3. Only a
        // variable held in a cell can be captured that way, and for those the slot gets a fresh cell
        // carrying the current value before the update runs; earlier closures keep the old one.
        self.renew_cells(&per_iteration_slots);
        if let Some(step) = &statement.update {
            // The step's value is discarded, so `i++` there costs what `++i` does (D-427).
            if let Expression::UpdateExpression(update) = step {
                self.update(update, true);
            } else {
                self.value_expression(step);
            }
        }
        self.terminate(Terminator::Jump {
            target: header,
            args: Vec::new(),
        });

        self.switch_to(exit);
    }

    /// Whether literal text from this unit holds the lone-surrogate escape of run-time source
    /// (D-437) — only ever in an `eval` of text that had a lone surrogate.
    fn escaped(&self, text: &str) -> bool {
        self.escaped_source && text.contains('\u{FFFD}')
    }

    /// An array literal of constants only — numbers (a negated one too), strings, booleans, `null`,
    /// holes and nested such literals — as the table [`Op::CreateConstantArray`] builds it from
    /// (D-449), with how many elements it holds at every depth; `None` for anything else. Evaluating
    /// such a literal has no effect but making its arrays and strings, so building it in one runtime
    /// call is the same program.
    fn constant_table(
        &self,
        array: &oxc_ast::ast::ArrayExpression<'_>,
        count: &mut usize,
    ) -> Option<Vec<crisol_ir::TableElement>> {
        use crisol_ir::TableElement;
        fn leaf(
            lowering: &Lowering,
            expression: &Expression<'_>,
            count: &mut usize,
        ) -> Option<TableElement> {
            Some(match expression.without_parentheses() {
                Expression::NumericLiteral(literal) => {
                    TableElement::Constant(Constant::Number(literal.value))
                }
                Expression::UnaryExpression(unary)
                    if unary.operator == UnaryOperator::UnaryNegation =>
                {
                    let Expression::NumericLiteral(literal) = unary.argument.without_parentheses()
                    else {
                        return None;
                    };
                    TableElement::Constant(Constant::Number(-literal.value))
                }
                Expression::StringLiteral(literal) => TableElement::Constant(string_constant(
                    &literal.value,
                    literal.lone_surrogates || lowering.escaped(&literal.value),
                )),
                Expression::BooleanLiteral(literal) => {
                    TableElement::Constant(Constant::Bool(literal.value))
                }
                Expression::NullLiteral(_) => TableElement::Constant(Constant::Null),
                Expression::ArrayExpression(inner) => {
                    TableElement::Array(lowering.constant_table(inner, count)?)
                }
                _ => return None,
            })
        }
        let mut elements = Vec::with_capacity(array.elements.len());
        for element in &array.elements {
            *count += 1;
            elements.push(match element {
                ArrayExpressionElement::Elision(_) => TableElement::Constant(Constant::Empty),
                ArrayExpressionElement::SpreadElement(_) => return None,
                other => leaf(self, other.as_expression()?, count)?,
            });
        }
        Some(elements)
    }

    /// Gives each shared slot of `slots` a fresh cell carrying its current value
    /// (`CreatePerIterationEnvironment`); a slot no closure shares has no cell and costs nothing.
    fn renew_cells(&mut self, slots: &[u32]) {
        for &slot in slots {
            if self.scope().cells.contains(&slot) {
                let current = self.read(slot);
                self.make_cell(slot);
                self.write(slot, current);
            }
        }
    }

    /// Follows a value that may be the exception signal with the branch that propagates it.
    ///
    /// **This is what "explicit result propagation" means, written down.** A call returns the
    /// signal instead of a result, so every call is followed by a test and a branch: into the
    /// enclosing `catch` if there is one, and out of the function otherwise. The unwinding is
    /// ordinary control flow the verifier already checks, rather than metadata a backend has to
    /// remember to honour.
    ///
    /// Returns the value, so a caller can use it where the call's result was expected — on the
    /// path where it is not the signal, which is the only path that continues.
    fn propagate(&mut self, value: ValueId) -> ValueId {
        let raised = self.emit(
            Type::Bool,
            Op::Unary {
                op: UnaryOp::IsException,
                operand: value,
            },
        );
        let unwind = self.new_block();
        let normal = self.new_block();
        self.terminate(Terminator::Branch {
            condition: raised,
            then_block: unwind,
            then_args: Vec::new(),
            else_block: normal,
            else_args: Vec::new(),
        });

        self.switch_to(unwind);
        match self.scope().handlers.last().copied() {
            Some(handler) => self.terminate(Terminator::Jump {
                target: handler,
                args: Vec::new(),
            }),
            // Nothing here catches it, so it leaves as this function's result and the caller
            // runs the same test.
            None => self.terminate(Terminator::Return(Some(value))),
        }

        self.switch_to(normal);
        value
    }

    /// `try { … } catch (e) { … }`.
    fn try_statement(&mut self, statement: &oxc_ast::ast::TryStatement<'_>) {
        self.reset_completion();
        if statement.finalizer.is_some() {
            self.try_finally(statement);
            return;
        }
        let Some(catch) = &statement.handler else {
            self.note("try without catch", statement.span.start);
            return;
        };

        let handler = self.new_block();
        let end = self.new_block();

        self.scope_mut().handlers.push(handler);
        // Each statement list hoists its own declarations (see `Statement::BlockStatement`).
        let saved = self.enter_lexical(block_lexical_names(&statement.block.body));
        self.scoped_statements(&statement.block.body);
        self.leave_lexical(saved);
        self.scope_mut().handlers.pop();
        self.terminate(Terminator::Jump {
            target: end,
            args: Vec::new(),
        });

        self.switch_to(handler);
        let caught_names = self.enter_lexical(catch_parameter_names(catch));
        self.catch_parameters_allow_var();
        self.bind_caught(catch);
        self.reset_completion();
        let saved = self.enter_lexical(block_lexical_names(&catch.body.body));
        self.scoped_statements(&catch.body.body);
        self.leave_lexical(saved);
        self.leave_lexical(caught_names);
        self.terminate(Terminator::Jump {
            target: end,
            args: Vec::new(),
        });

        self.switch_to(end);
    }

    /// Binds the exception to a `catch (e)` parameter, reading it from the runtime. Shared by the
    /// try/catch and try/catch/finally paths.
    fn bind_caught(&mut self, catch: &oxc_ast::ast::CatchClause<'_>) {
        let caught = self.emit(Type::Unknown, Op::CaughtValue);
        if let Some(parameter) = &catch.param {
            // `catch (e)` and `catch ({ code })` alike: `bind_pattern` handles the identifier fast
            // path and the destructuring one, so a destructured catch parameter is no longer refused
            // (D-260).
            self.bind_pattern(&parameter.pattern, caught, false, catch.span.start);
        }
    }

    /// `try … finally` (with or without a `catch`), D-253. The finally block runs on **every** way
    /// out of the protected region: falling off the end, an uncaught throw, a `return`, and a
    /// `break`/`continue` that leaves it. Each exit records a completion code (and a value) in two
    /// slots and jumps to the one finally block, which runs once and then replays the completion —
    /// so the finally is lowered once, not per exit, and a finally that itself completes abruptly
    /// (`try { return 1 } finally { return 2 }` is `2`) wins because its own statements terminate
    /// the block before the replay.
    fn try_finally(&mut self, statement: &oxc_ast::ast::TryStatement<'_>) {
        let finally_body = statement
            .finalizer
            .as_ref()
            .expect("try_finally is only called with a finalizer");
        let completion = self.temporary();
        let value = self.temporary();
        let finally_entry = self.new_block();
        let after = self.new_block();
        let throw_land = self.new_block();

        // Push the finalizer so a `return`/`break`/`continue` in the body (or catch) routes through
        // the finally. It records the loop depths so a `break` knows which finallys its jump crosses.
        let breaks_len = self.scope().breaks.len();
        let continues_len = self.scope().continues.len();
        self.scope_mut().finalizers.push(Finalizer {
            entry: finally_entry,
            completion,
            value,
            breaks_len,
            continues_len,
            pending: Vec::new(),
            next_code: 3.0,
        });

        // The try body runs under a handler: the `catch` if there is one, else the finally's throw
        // path directly. A throw the catch does not exist to take therefore still runs the finally.
        let catch_entry = statement.handler.as_ref().map(|_| self.new_block());
        let body_handler = catch_entry.unwrap_or(throw_land);
        self.scope_mut().handlers.push(body_handler);
        let saved = self.enter_lexical(block_lexical_names(&statement.block.body));
        self.scoped_statements(&statement.block.body);
        self.leave_lexical(saved);
        self.scope_mut().handlers.pop();
        if !self.scope().terminated {
            self.set_completion(completion, 0.0);
            self.terminate(Terminator::Jump {
                target: finally_entry,
                args: Vec::new(),
            });
        }

        // The catch, if present. Its own throws (and `return`/`break`/`continue`) still run the
        // finally, so its handler is the finally's throw path and the finalizer is still active.
        if let (Some(catch_entry), Some(catch)) = (catch_entry, statement.handler.as_ref()) {
            self.switch_to(catch_entry);
            let caught_names = self.enter_lexical(catch_parameter_names(catch));
            self.catch_parameters_allow_var();
            self.bind_caught(catch);
            self.reset_completion();
            self.scope_mut().handlers.push(throw_land);
            let saved = self.enter_lexical(block_lexical_names(&catch.body.body));
            self.scoped_statements(&catch.body.body);
            self.leave_lexical(saved);
            self.scope_mut().handlers.pop();
            self.leave_lexical(caught_names);
            if !self.scope().terminated {
                self.set_completion(completion, 0.0);
                self.terminate(Terminator::Jump {
                    target: finally_entry,
                    args: Vec::new(),
                });
            }
        }

        // Pop the finalizer, but keep it — its `pending` list (filled by breaks/continues above) and
        // its slots drive the dispatch built below. Popping first means the finally body lowers with
        // the *outer* finalizers active, so its own abrupt completions route correctly.
        let finalizer = self.scope_mut().finalizers.pop().expect("just pushed");

        // The throw path: an uncaught throw from the body, or a throw from the catch, lands here and
        // records a throw completion carrying the thrown value.
        self.switch_to(throw_land);
        let caught = self.emit(Type::Unknown, Op::CaughtValue);
        self.write(value, caught);
        self.set_completion(completion, 2.0);
        self.terminate(Terminator::Jump {
            target: finally_entry,
            args: Vec::new(),
        });

        // The finally block: run the body, then replay whatever completion brought us here.
        self.switch_to(finally_entry);
        // A finally that completes normally leaves the completion value the `try` (or `catch`)
        // produced, so it is kept aside while the finally body runs and put back after; an abrupt
        // one keeps its own (§14.15.3).
        let kept = self.completion_tracked().map(|slot| {
            let value = self.read(slot);
            let kept = self.temporary();
            self.write(kept, value);
            (slot, kept)
        });
        // An abrupt finally with no value of its own completes with `undefined`.
        self.reset_completion();
        let saved = self.enter_lexical(block_lexical_names(&finally_body.body));
        self.scoped_statements(&finally_body.body);
        self.leave_lexical(saved);
        if !self.scope().terminated {
            if let Some((slot, kept)) = kept {
                let value = self.read(kept);
                self.write(slot, value);
            }
            self.emit_finally_dispatch(&finalizer, after);
        }

        self.switch_to(after);
    }

    /// Hoists and lowers a statement list — a block's, a `try`'s, a `catch`'s, a `finally`'s — as a
    /// disposal scope when it declares a `using` (D-419), and exactly as before when it does not.
    fn scoped_statements(&mut self, statements: &[Statement<'_>]) {
        let mut lower = |this: &mut Self| {
            this.hoist(statements);
            for statement in statements {
                this.statement(statement);
            }
        };
        match using_declarations(statements) {
            Some(is_async) => self.disposal_scope(is_async, &mut lower),
            None => lower(self),
        }
    }

    /// A scope holding `using` declarations (D-419): `body` runs inside the `try … finally`
    /// scaffolding [`Self::try_finally`] builds (D-253), whose finally is `DisposeResources` over the
    /// scope's resource stack. Every exit — falling off the end, `return`, `break`/`continue`, a
    /// throw — runs it; a disposal error replaces the completion (suppressing a throw in flight),
    /// otherwise the completion is replayed. With `is_async` (an `await using` in the scope) the
    /// disposal's promise is awaited, unless it finished without needing to.
    fn disposal_scope(&mut self, is_async: bool, body: &mut dyn FnMut(&mut Self)) {
        // The stack is `undefined` until the first resource, so a scope whose `using` never runs
        // allocates nothing.
        let stack = self.temporary();
        let none = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        self.write(stack, none);
        let completion = self.temporary();
        let value = self.temporary();
        let finally_entry = self.new_block();
        let after = self.new_block();
        let throw_land = self.new_block();
        let breaks_len = self.scope().breaks.len();
        let continues_len = self.scope().continues.len();
        self.scope_mut().finalizers.push(Finalizer {
            entry: finally_entry,
            completion,
            value,
            breaks_len,
            continues_len,
            pending: Vec::new(),
            next_code: 3.0,
        });
        self.scope_mut().handlers.push(throw_land);
        self.using_stacks.push(stack);
        body(self);
        self.using_stacks.pop();
        self.scope_mut().handlers.pop();
        if !self.scope().terminated {
            self.set_completion(completion, 0.0);
            self.terminate(Terminator::Jump {
                target: finally_entry,
                args: Vec::new(),
            });
        }
        let finalizer = self.scope_mut().finalizers.pop().expect("just pushed");

        self.switch_to(throw_land);
        let caught = self.emit(Type::Unknown, Op::CaughtValue);
        self.write(value, caught);
        self.set_completion(completion, 2.0);
        self.terminate(Terminator::Jump {
            target: finally_entry,
            args: Vec::new(),
        });

        // The disposal is told the exception in flight, or the hole marker. Two calls rather than
        // one through a slot: a slot of a suspended body lives on its generator's frame, where the
        // hole marker would not survive.
        self.switch_to(finally_entry);
        let thrown = self.new_block();
        let normal = self.new_block();
        let dispatch = self.new_block();
        self.branch_if_completion(completion, 2.0, thrown, normal);
        self.switch_to(thrown);
        let error = self.read(value);
        self.emit_dispose(stack, error, is_async, dispatch);
        self.switch_to(normal);
        let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
        self.emit_dispose(stack, hole, is_async, dispatch);
        self.switch_to(dispatch);
        self.emit_finally_dispatch(&finalizer, after);
        self.switch_to(after);
    }

    /// `DisposeResources` over the stack in `stack` with `error` (or the hole marker) in flight,
    /// then on to `dispatch`: a disposal error propagates; an async scope awaits the promise
    /// [`BinaryOp::DisposeAsync`] answers, unless it answered the hole marker (D-419).
    fn emit_dispose(&mut self, stack: u32, error: ValueId, is_async: bool, dispatch: BlockId) {
        let held = self.read(stack);
        let op = if is_async {
            BinaryOp::DisposeAsync
        } else {
            BinaryOp::Dispose
        };
        let disposed = self.emit(
            Type::Unknown,
            Op::Binary {
                op,
                left: held,
                right: error,
            },
        );
        let disposed = self.propagate(disposed);
        if is_async {
            let wait = self.new_block();
            let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
            let finished = self.emit(
                Type::Bool,
                Op::Compare {
                    op: CompareOp::StrictEqual,
                    left: disposed,
                    right: hole,
                },
            );
            self.terminate(Terminator::Branch {
                condition: finished,
                then_block: dispatch,
                then_args: Vec::new(),
                else_block: wait,
                else_args: Vec::new(),
            });
            self.switch_to(wait);
            self.yield_value(disposed, true);
        }
        if !self.scope().terminated {
            self.terminate(Terminator::Jump {
                target: dispatch,
                args: Vec::new(),
            });
        }
    }

    /// `AddDisposableResource` for a `using` (or, with `is_async`, `await using`) binding of
    /// `value` (D-419): records it on the innermost disposal scope's stack, raising when it is not
    /// disposable.
    fn add_disposable(&mut self, is_async: bool, value: ValueId) {
        let Some(stack) = self.using_stacks.last().copied() else {
            self.note("using outside a disposal scope", 0);
            return;
        };
        let held = self.read(stack);
        let op = if is_async {
            BinaryOp::AwaitUsingAdd
        } else {
            BinaryOp::UsingAdd
        };
        let added = self.emit(
            Type::Unknown,
            Op::Binary {
                op,
                left: held,
                right: value,
            },
        );
        let added = self.propagate(added);
        self.write(stack, added);
    }

    /// The slot holding the completion value of the code being lowered, when that value is tracked
    /// (run-time code, D-381) and this is its own body rather than a nested function's.
    fn completion_tracked(&self) -> Option<u32> {
        self.completion
            .filter(|_| self.scopes.len() == self.completion_depth)
    }

    /// The statements whose completion is `UpdateEmpty(C, undefined)` — `if`, the loops, `switch`,
    /// `try` and its `catch`, `with` — never leave the value of a statement *before* them as their
    /// own: one whose body produces no value completes with `undefined` (§14.6.2, §14.7.1.1). So
    /// the tracked completion is reset to `undefined` as each starts, and whatever its body's
    /// expression statements write wins; a `break`/`continue` out of it then carries that value,
    /// exactly as `UpdateEmpty` would (D-432). Code whose completion nobody reads pays nothing.
    fn reset_completion(&mut self) {
        if let Some(slot) = self.completion_tracked() {
            let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            self.write(slot, undefined);
        }
    }

    /// Stores a completion code in `slot`.
    fn set_completion(&mut self, slot: u32, code: f64) {
        let value = self.emit(Type::Number, Op::Const(Constant::Number(code)));
        self.write(slot, value);
    }

    /// After a finally body runs, replays the recorded completion: `1` returns, `2` re-throws, a
    /// registered break/continue code jumps to its target (or on to the next-outer finally), and
    /// anything else (`0`) is normal completion, continuing at `after`.
    fn emit_finally_dispatch(&mut self, finalizer: &Finalizer, after: BlockId) {
        // Return.
        let return_block = self.new_block();
        let next = self.new_block();
        self.branch_if_completion(finalizer.completion, 1.0, return_block, next);
        self.switch_to(return_block);
        let value = self.read(finalizer.value);
        self.emit_return(Some(value));
        self.switch_to(next);

        // Throw — re-raise, which reaches the outer handler this try's finalizer sat inside.
        let throw_block = self.new_block();
        let next = self.new_block();
        self.branch_if_completion(finalizer.completion, 2.0, throw_block, next);
        self.switch_to(throw_block);
        let value = self.read(finalizer.value);
        let signal = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::Throw,
                operand: value,
            },
        );
        self.propagate(signal);
        if !self.scope().terminated {
            // The value after a throw never flows on; the block still needs an end.
            self.terminate(Terminator::Return(Some(signal)));
        }
        self.switch_to(next);

        // Each break/continue that routed through this finally.
        for pending in &finalizer.pending {
            let case_block = self.new_block();
            let next = self.new_block();
            self.branch_if_completion(finalizer.completion, pending.code, case_block, next);
            self.switch_to(case_block);
            match &pending.action {
                PendingAction::Jump(target) => {
                    self.terminate(Terminator::Jump {
                        target: *target,
                        args: Vec::new(),
                    });
                }
                PendingAction::Route {
                    entry,
                    completion,
                    code,
                } => {
                    self.set_completion(*completion, *code);
                    self.terminate(Terminator::Jump {
                        target: *entry,
                        args: Vec::new(),
                    });
                }
            }
            self.switch_to(next);
        }

        // Normal completion.
        self.terminate(Terminator::Jump {
            target: after,
            args: Vec::new(),
        });
    }

    /// Branches to `then_block` when the completion slot holds `code`, else to `else_block`.
    fn branch_if_completion(
        &mut self,
        completion: u32,
        code: f64,
        then_block: BlockId,
        else_block: BlockId,
    ) {
        let current = self.read(completion);
        let code_value = self.emit(Type::Number, Op::Const(Constant::Number(code)));
        let matches = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: current,
                right: code_value,
            },
        );
        self.terminate(Terminator::Branch {
            condition: matches,
            then_block,
            then_args: Vec::new(),
            else_block,
            else_args: Vec::new(),
        });
    }

    /// `return value` — routing through any active finally first, then finishing a generator with
    /// the value or returning it plainly (D-253).
    fn emit_return(&mut self, value: Option<ValueId>) {
        // A derived constructor's bare `return;` answers its `this` binding (D-375) — decided once
        // every `finally` has run, by `derived_return`, which is where an unbound one throws (D-430).
        let value = match value {
            None if self.scope().returns_this => {
                Some(self.emit(Type::Undefined, Op::Const(Constant::Undefined)))
            }
            other => other,
        };
        if let Some(finalizer) = self.scope().finalizers.last() {
            let (entry, completion, value_slot) =
                (finalizer.entry, finalizer.completion, finalizer.value);
            let value =
                value.unwrap_or_else(|| self.emit(Type::Undefined, Op::Const(Constant::Undefined)));
            self.write(value_slot, value);
            self.set_completion(completion, 1.0);
            self.terminate(Terminator::Jump {
                target: entry,
                args: Vec::new(),
            });
            return;
        }
        if self.scope().generator.is_some() {
            let value =
                value.unwrap_or_else(|| self.emit(Type::Undefined, Op::Const(Constant::Undefined)));
            let this_slot = self.slot("this");
            let this = self.read(this_slot);
            self.emit_effect(Op::PropertyStore {
                object: this,
                key: PropertyKey::new(GEN_RETURN_KEY),
                value,
                strict: false,
            });
            let done = self.emit(Type::Number, Op::Const(Constant::Number(GEN_DONE_SIGNAL)));
            self.terminate(Terminator::Return(Some(done)));
            return;
        }
        // A derived constructor's `return v`, once every `finally` has run: an object is the
        // result, `undefined` means the `this` binding, and anything else is a `TypeError` thrown
        // by the construction rather than the body — no `catch` in it sees it (D-423).
        let value = match value {
            Some(value) if self.scope().returns_this => Some(self.derived_return(value)),
            other => other,
        };
        self.terminate(Terminator::Return(value));
    }

    /// What a derived constructor's `return value` answers (D-423): `value` when it is an object,
    /// the `this` binding when it is `undefined`, and otherwise a `TypeError`.
    fn derived_return(&mut self, value: ValueId) -> ValueId {
        // Both failures are the construction's, not the body's: no `catch` in it sees them. They
        // are made in the realm of the code that constructed (§10.2.2 steps 10–12 run after the
        // callee's context is gone), which the runtime fixes up when that is another realm: their
        // messages carry [`CONSTRUCT_EPILOGUE`] (D-451).
        let was_epilogue = std::mem::replace(&mut self.construct_epilogue, true);
        let handlers = std::mem::take(&mut self.scope_mut().handlers);
        let out = self.temporary();
        self.write(out, value);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let is_undefined = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: value,
                right: undefined,
            },
        );
        let use_this = self.new_block();
        let check = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: is_undefined,
            then_block: use_this,
            then_args: Vec::new(),
            else_block: check,
            else_args: Vec::new(),
        });
        self.switch_to(use_this);
        let this = self.this_value();
        self.write(out, this);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(check);
        // `require_object`'s test, but the failure leaves the function directly.
        self.require_object(
            value,
            "a derived constructor may only return an object or undefined",
        );
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
        let result = self.read(out);
        self.scope_mut().handlers = handlers;
        self.construct_epilogue = was_epilogue;
        result
    }

    /// `message` as an error the current [`Lowering::construct_epilogue`] raises: marked with
    /// [`CONSTRUCT_EPILOGUE`] there (D-451), unchanged elsewhere.
    pub(super) fn epilogue_message(&self, message: &str) -> String {
        if self.construct_epilogue {
            format!("{CONSTRUCT_EPILOGUE}{message}")
        } else {
            message.to_owned()
        }
    }

    /// `break`/`continue` to `target`, running any finallys the jump crosses first (D-253). A jump
    /// that crosses none is a plain jump; one that crosses finallys routes through the innermost,
    /// whose dispatch runs it and routes on to the next until the outermost jumps to `target`.
    fn exit_loop(&mut self, target: BlockId, is_continue: bool) {
        let depth = if is_continue {
            self.scope().continues.len()
        } else {
            self.scope().breaks.len()
        };
        // The finallys between the jump and its target, innermost last: every one pushed after the
        // target loop was entered. **A labelled jump can leave several loops**, so this is by the
        // target's position, not the current depth — which crossed only the finallys of the
        // innermost loop, so `continue outer` from inside a `try … finally` (or a `for-of`, whose
        // iterator a finally closes, D-392) in an inner loop skipped them. A target that is not a
        // loop (a labelled block) keeps the depth rule.
        let target_index = {
            let targets = if is_continue {
                &self.scope().continues
            } else {
                &self.scope().breaks
            };
            targets.iter().rposition(|candidate| *candidate == target)
        };
        let crossed: Vec<usize> = self
            .scope()
            .finalizers
            .iter()
            .enumerate()
            .filter(|(_, finalizer)| {
                let pushed_at = if is_continue {
                    finalizer.continues_len
                } else {
                    finalizer.breaks_len
                };
                target_index.map_or(depth == pushed_at, |index| pushed_at > index)
            })
            .map(|(index, _)| index)
            .collect();
        if crossed.is_empty() {
            self.terminate(Terminator::Jump {
                target,
                args: Vec::new(),
            });
            return;
        }
        // One code per crossed finally, linked outermost-to-innermost: the outermost jumps to the
        // target, each inner one routes to the next-outer.
        let codes: Vec<f64> = crossed
            .iter()
            .map(|&index| {
                let code = self.scope().finalizers[index].next_code;
                self.scope_mut().finalizers[index].next_code += 1.0;
                code
            })
            .collect();
        for (position, &index) in crossed.iter().enumerate() {
            let action = if position == 0 {
                PendingAction::Jump(target)
            } else {
                let outer = &self.scope().finalizers[crossed[position - 1]];
                PendingAction::Route {
                    entry: outer.entry,
                    completion: outer.completion,
                    code: codes[position - 1],
                }
            };
            self.scope_mut().finalizers[index].pending.push(Pending {
                code: codes[position],
                action,
            });
        }
        let inner = *crossed.last().expect("crossed is non-empty");
        let (entry, completion) = {
            let finalizer = &self.scope().finalizers[inner];
            (finalizer.entry, finalizer.completion)
        };
        self.set_completion(completion, *codes.last().expect("codes is non-empty"));
        self.terminate(Terminator::Jump {
            target: entry,
            args: Vec::new(),
        });
    }

    /// `switch`, as a chain of strict comparisons and a run of fall-through blocks.
    ///
    /// Two things make it more than a nest of `if`s, and both are observable:
    ///
    /// - **Cases fall through.** A body with no `break` continues into the next one, which is
    ///   why the bodies are a chain rather than branches of a conditional.
    /// - **`default` is tested last but runs in its source position.** `switch (x) { default:
    ///   a(); case 1: b(); }` with `x === 1` runs only `b()`, and with anything else runs
    ///   `a()` *and then* `b()`. Lowering `default` as the final body would be wrong for the
    ///   second, and treating it as a first-match arm wrong for the first.
    ///
    /// The discriminant is evaluated **once**, into a temporary, because the comparisons read
    /// it repeatedly and `switch (f())` must not call `f` per case.
    fn switch_statement(&mut self, statement: &oxc_ast::ast::SwitchStatement<'_>) {
        self.reset_completion();
        // The discriminant is evaluated outside the case block's scope (§14.12.4): a closure in
        // it sees the outer bindings, not the block's.
        let discriminant = self.expression(&statement.discriminant);
        // The case block is one lexical environment (D-384).
        let names: Vec<String> = statement
            .cases
            .iter()
            .flat_map(|case| block_lexical_names(&case.consequent))
            .collect();
        let saved = self.enter_lexical(names);
        // A `using` in any case belongs to the one case block (D-419).
        let using = statement
            .cases
            .iter()
            .filter_map(|case| using_declarations(&case.consequent))
            .reduce(|first, second| first || second);
        match using {
            Some(is_async) => self.disposal_scope(is_async, &mut |this| {
                this.switch_statement_body(statement, discriminant);
            }),
            None => self.switch_statement_body(statement, discriminant),
        }
        self.leave_lexical(saved);
    }

    fn switch_statement_body(
        &mut self,
        statement: &oxc_ast::ast::SwitchStatement<'_>,
        discriminant: ValueId,
    ) {
        let slot = self.temporary();
        // `write`/`read`, not a bare slot: a case test may suspend (`case (yield):`), and in a
        // generator the discriminant must outlive that on the generator's frame.
        self.write(slot, discriminant);

        // The cases share one block scope, so their declarations are hoisted before any test runs.
        for case in &statement.cases {
            self.hoist(&case.consequent);
        }
        let bodies: Vec<BlockId> = statement.cases.iter().map(|_| self.new_block()).collect();
        let end = self.new_block();
        let default = statement
            .cases
            .iter()
            .position(|case| case.test.is_none())
            .map(|index| bodies[index]);

        for (index, case) in statement.cases.iter().enumerate() {
            let Some(test) = &case.test else {
                // `default` takes no test here; it is where control goes once every test has
                // failed, which is decided after this loop.
                continue;
            };
            let next = self.new_block();
            let left = self.read(slot);
            let right = self.expression(test);
            let matched = self.emit(
                Type::Bool,
                Op::Compare {
                    op: CompareOp::StrictEqual,
                    left,
                    right,
                },
            );
            self.terminate(Terminator::Branch {
                condition: matched,
                then_block: bodies[index],
                then_args: Vec::new(),
                else_block: next,
                else_args: Vec::new(),
            });
            self.switch_to(next);
        }
        // Every test failed.
        self.terminate(Terminator::Jump {
            target: default.unwrap_or(end),
            args: Vec::new(),
        });

        self.scope_mut().breaks.push(end);
        // A `switch` is a `break` target but not a `continue` one, so a label on it carries no
        // continue block (D-262).
        let pending = std::mem::take(&mut self.pending_labels);
        let labelled = pending.len();
        for label in pending {
            self.scope_mut().labels.push((label, end, None));
        }
        // A later case can be entered without running an earlier one's `let`, so a declaration
        // lowered in one case proves nothing in the next: each body starts with the case block's
        // names back in their dead zone as far as the lowering knows (D-447).
        let lexical: Vec<String> = statement
            .cases
            .iter()
            .flat_map(|case| block_lexical_names(&case.consequent))
            .collect();
        for (index, case) in statement.cases.iter().enumerate() {
            self.switch_to(bodies[index]);
            if index > 0 {
                let function = self.scope().function;
                for name in &lexical {
                    if let Some(slot) = self.scope().slots.get(name).copied()
                        && let Some(initialised) = self.tdz.get_mut(&(function, slot))
                    {
                        *initialised = false;
                    }
                }
            }
            for inner in &case.consequent {
                self.statement(inner);
            }
            // Falls into the next body, or out. A body that already returned or broke is
            // terminated, and `terminate` leaves it alone.
            self.terminate(Terminator::Jump {
                target: bodies.get(index + 1).copied().unwrap_or(end),
                args: Vec::new(),
            });
        }
        self.scope_mut().breaks.pop();
        for _ in 0..labelled {
            self.scope_mut().labels.pop();
        }
        self.switch_to(end);
    }

    /// **A body whose parameter list has expressions gets a variable environment of its own**
    /// (FunctionDeclarationInstantiation step 28, D-458): a body `var` or function declaration
    /// that reuses a parameter's name is a second binding, not the parameter's, so a closure made
    /// among the parameters keeps seeing the parameter whatever the body does to its namesake. A
    /// `var` starts with the parameter's value (step 28.f.i.4); a function declaration's binding
    /// starts `undefined` and is given the function by `hoist`, which declares it afresh. Runs
    /// before `hoist`, on the parameter names `statements` redeclare — none, in the common case,
    /// which therefore lowers exactly as before.
    fn separate_body_variables(
        &mut self,
        statements: &[Statement<'_>],
        parameters: &std::collections::HashSet<String>,
    ) {
        let mut functions = std::collections::HashSet::new();
        for statement in statements {
            if let Some(declaration) = declared_function(statement)
                && let Some(id) = &declaration.id
                && parameters.contains(id.name.as_str())
            {
                functions.insert(id.name.to_string());
            }
        }
        let mut vars = Vec::new();
        collect_var_names(statements, &mut vars);
        let mut done = std::collections::HashSet::new();
        for name in vars {
            if !parameters.contains(&name)
                || functions.contains(&name)
                || !done.insert(name.clone())
            {
                continue;
            }
            // The parameter's value now, before the name is rebound: read through its cell, or off
            // the generator's frame, as the parameter is held.
            let parameter = self.slot(&name);
            let value = self.read(parameter);
            self.scope_mut().slots.remove(&name);
            let slot = self.declare(&name);
            if self.shared.contains(&name) {
                self.make_cell(slot);
            }
            self.write(slot, value);
        }
        for name in functions {
            self.scope_mut().slots.remove(&name);
        }
    }

    /// Binds every function declared in `statements`, before any of them runs.
    ///
    /// **A function declaration is usable above its own text.** `f(); function f() {}` is
    /// ordinary JavaScript and the whole of test262's own harness depends on it — `assert.js`
    /// defines helpers below the code that calls them. Lowering declarations where they appear
    /// left the name unbound until control reached it, so every one of the 12,719 cases was
    /// refused for the same reason.
    ///
    /// Only the declarations at this level. A function inside a block is hoisted to that
    /// block's scope, which needs block scoping the lowering does not model, so those are left
    /// where they are and still refused — visibly, rather than bound in the wrong scope.
    fn hoist(&mut self, statements: &[Statement<'_>]) {
        // **`var` is hoisted too, and that is not a detail.** A `var` is function-scoped, so
        // its name exists from the top of the function whatever line declares it. Declaring it
        // where it appears left every hoisted function above it unable to see it — and
        // test262's `propertyHelper.js` is exactly that shape: `var __getOwnPropertyDescriptor
        // = …` at the top of the file, read by `verifyProperty`, a hoisted function lowered
        // before the assignment was reached. The name resolved to nothing, became a global
        // load, and the case failed with `__getOwnPropertyDescriptor is not defined`.
        let mut names = Vec::new();
        collect_var_names(statements, &mut names);
        // Taken, so the hoist of a function lowered below sees none (D-443).
        let defer = std::mem::take(&mut self.defer_cells);
        for name in names {
            if self.scope().slots.contains_key(&name) || self.is_dynamic_var(&name) {
                continue;
            }
            // `var arguments` in a function that has an `arguments` object names that object: the
            // binding already exists, so the declaration neither replaces nor resets it (§10.2.11
            // step 27, D-446). Bound now, as a first mention would bind it.
            if name == "arguments" && self.binds_arguments.last() == Some(&self.scope().function) {
                self.slot(&name);
                continue;
            }
            let slot = self.declare(&name);
            // Hoisted means *declared*, not assigned: reading before the declaring statement
            // runs gives `undefined`, which is what distinguishes `var` from `let`.
            let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            self.write(slot, undefined);
            if defer.contains(&name) {
                self.deferred_cells.insert(name, slot);
            } else if self.shared.contains(&name) {
                self.make_cell(slot);
            }
        }

        let named: Vec<(String, &oxc_ast::ast::Function<'_>)> = statements
            .iter()
            .filter_map(|statement| {
                let declaration = declared_function(statement)?;
                let name = declaration
                    .id
                    .as_ref()
                    .map_or_else(|| "anonymous".to_owned(), |id| id.name.to_string());
                Some((name, declaration))
            })
            .collect();

        // **Every name first, then every body.** One pass would lower a function before a
        // declaration further down the list had been declared, so a reference to it would
        // resolve to nothing and become a global — which is exactly what happened when
        // test262's `assert.js` was concatenated ahead of the `sta.js` that defines
        // `Test262Error`.
        //
        // Binding before lowering is also what lets a function refer to *itself*: the closure
        // captures the cell rather than the empty slot that preceded it.
        // A function whose binding lives outside the unit (D-438) gets no slot; it is stored there
        // once made.
        let outside: std::collections::HashSet<String> = named
            .iter()
            .filter(|(name, _)| self.is_dynamic_var(name))
            .map(|(name, _)| name.clone())
            .collect();
        for (name, _) in &named {
            if outside.contains(name) {
                continue;
            }
            let slot = self.declare(name);
            if self.shared.contains(name) {
                self.make_cell(slot);
            }
        }

        // **`let`/`const` at this level are bound from the top of the scope too** — only the binding,
        // not a value (the declaration is in its temporal dead zone until its statement runs). A
        // function declaration is lowered here, before any statement, and resolved a name that did
        // not exist yet as a *global*: `const t = 1; function f() { return t; }` read `t is not
        // defined`, and so did every test262 case shaped `const x = …; function helper() { … x … }`.
        // The cell, when the name is shared, is made here so the closure and the later declaration
        // share it; `bind` skips its own `make_cell` for these slots (`predeclared`).
        let mut lexical = Vec::new();
        let mut constants = Vec::new();
        for statement in statements {
            if let Statement::VariableDeclaration(declaration) = statement
                && !declaration.kind.is_var()
            {
                for declarator in &declaration.declarations {
                    collect_binding_names(&declarator.id, &mut lexical);
                    if declaration.kind == oxc_ast::ast::VariableDeclarationKind::Const
                        || declaration.kind.is_using()
                    {
                        collect_binding_names(&declarator.id, &mut constants);
                    }
                }
            }
        }
        // At a function body's or a script's top level (no block of this function open), these are
        // the names a sloppy eval's `var` may not hoist over (D-431).
        let function = self.scope().function;
        if !self
            .lexical_stack
            .iter()
            .any(|(owner, _, _)| *owner == function)
        {
            let mut top = lexical.clone();
            for statement in statements {
                if let Statement::ClassDeclaration(class) = statement
                    && let Some(id) = &class.id
                {
                    top.push(id.name.to_string());
                }
            }
            self.top_lexical.entry(function).or_default().extend(top);
        }
        for name in lexical {
            if !self.scope().slots.contains_key(&name) {
                let slot = self.declare(&name);
                if self.shared.contains(&name) {
                    self.make_cell(slot);
                    self.scope_mut().predeclared.insert(slot);
                }
            }
            // A closure lowered before the `const` statement already sees it as immutable (D-408).
            if constants.contains(&name) {
                self.mark_immutable(&name, Immutable::Const);
            }
            // Until its declaration runs, the binding is in its dead zone (D-409).
            self.enter_tdz(&name);
        }

        // A class declaration binds its name from the top of the scope too, so a function or an
        // earlier class lowered before it can capture a sibling declared later — `class A { m() {
        // return new B(); } } class B {}`. Only the *binding* is hoisted, not a value: a class is
        // in its temporal dead zone until its own statement runs, which is where the constructor
        // is written into this slot (D-273). The cell, when the name is shared, is made here so
        // the capturing closure and the later declaration share it.
        for statement in statements {
            if let Statement::ClassDeclaration(class) = statement
                && let Some(id) = &class.id
            {
                let name = id.name.to_string();
                if self.scope().slots.contains_key(&name) {
                    continue;
                }
                let slot = self.declare(&name);
                if self.shared.contains(&name) {
                    self.make_cell(slot);
                }
                self.enter_tdz(&name);
            }
        }

        for (name, declaration) in &named {
            self.pending_source = Some((declaration.span.start, declaration.span.end));
            let (id, captures) = if declaration.generator || declaration.r#async {
                // An async generator (`async function*`) is both — the body takes `yield` and
                // `await`, and the outer returns an async generator (D-267).
                self.lower_generator(
                    name,
                    &declaration.params,
                    declaration.body.as_deref(),
                    None,
                    declaration.r#async,
                    declaration.r#async && declaration.generator,
                    true,
                )
            } else {
                self.lower_function(
                    name,
                    &declaration.params,
                    declaration.body.as_deref(),
                    None,
                    true,
                    &[],
                )
            };
            let closure = self.close_over(id, &captures);
            if outside.contains(name) {
                self.dynamic_store(name, closure);
                continue;
            }
            let slot = self.declare(name);
            self.write(slot, closure);
        }
    }

    /// `CreateMutableBinding` on the object in the hidden slot `slot_name` (D-438): its property
    /// `name` becomes `undefined` — writable, enumerable and configurable, so deletable — unless it
    /// already has one.
    fn define_if_absent(&mut self, slot_name: &str, name: &str) {
        let slot = self.slot(slot_name);
        let object = self.read(slot);
        let key = self.emit(Type::String, Op::Const(Constant::String(name.to_owned())));
        let has = self.emit(
            Type::Bool,
            Op::Binary {
                op: BinaryOp::In,
                left: key,
                right: object,
            },
        );
        let has = self.propagate(has);
        let define = self.new_block();
        let done = self.new_block();
        self.terminate(Terminator::Branch {
            condition: has,
            then_block: done,
            then_args: Vec::new(),
            else_block: define,
            else_args: Vec::new(),
        });
        self.switch_to(define);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        self.emit_effect(Op::PropertyDefine {
            object,
            key: PropertyKey::new(name),
            value: undefined,
        });
        self.terminate(Terminator::Jump {
            target: done,
            args: Vec::new(),
        });
        self.switch_to(done);
    }

    /// **A sloppy function whose body makes a run-time direct eval gets an eval-variables object**
    /// (D-438): a null-prototype object, made on entry to the body, holding the `var`s and functions
    /// such an eval declares that the function did not — `EvalDeclarationInstantiation` adding
    /// bindings to the function's variable environment at run time. It is a declarative `with`
    /// scope over the body: every name the function does not bind itself asks it first, so the
    /// body, its closures and later evals see those bindings, and `delete` removes them. Answers
    /// whether one was made, for [`Lowering::leave_eval_variables`].
    fn enter_eval_variables(&mut self, statements: &[Statement<'_>]) -> bool {
        if self.strict
            || !(makes_run_time_direct_eval(statements) || self.introduces_eval_vars(statements))
        {
            return false;
        }
        let shape = crisol_value::ShapeId::from_index(0);
        let object = self.emit(Type::Object(None), Op::CreateObject { shape });
        let null = self.emit(Type::Null, Op::Const(Constant::Null));
        self.emit_effect(Op::SetPrototype {
            object,
            prototype: null,
        });
        let slot_name = format!(" evalvars{}", self.with_counter);
        self.with_counter += 1;
        let function = self.scope().function;
        let mut own: std::collections::HashSet<String> = self
            .scope()
            .slots
            .keys()
            .filter(|name| is_plain_binding_name(name) && self.own_binding(name))
            .cloned()
            .collect();
        let mut vars = Vec::new();
        collect_var_names(statements, &mut vars);
        own.extend(vars);
        for statement in statements {
            if let Some(declaration) = declared_function(statement)
                && let Some(id) = &declaration.id
            {
                own.insert(id.name.to_string());
            }
        }
        if self.binds_arguments.last() == Some(&function) {
            own.insert("arguments".to_owned());
        }
        let slot = self.declare(&slot_name);
        self.write(slot, object);
        self.eval_variables.push(EvalVariables {
            function,
            slot_name: slot_name.clone(),
            own,
        });
        self.with_scopes.push(WithScope {
            slot_name,
            depth: self.scopes.len() - 1,
            outer: HashMap::new(),
            declarative: true,
            names: None,
        });
        true
    }

    /// Whether `statements` — a sloppy function's body, not the functions nested in it — make a
    /// direct eval of **literal** text that declares a `var` or function the function does not bind
    /// itself (D-446). That is a new binding of the function's variable environment, made when the
    /// eval runs: the code before it, and a closure made before it, still see the outer binding —
    /// `x *= (eval("var x = 2"), 4)` multiplies the outer `x` and stores there — and the code after
    /// sees the new one. Lowered inline (D-387) as a slot, it was the function's from the start, and
    /// a captured name was the outer binding throughout, the eval's `var` included. Such a function
    /// gets the eval-variables object too, and the eval defines its new names there.
    fn introduces_eval_vars(&self, statements: &[Statement<'_>]) -> bool {
        let texts = literal_direct_eval_texts(statements);
        if texts.is_empty() {
            return false;
        }
        let mut own = Vec::new();
        collect_var_names(statements, &mut own);
        for statement in statements {
            if let Some(declaration) = declared_function(statement)
                && let Some(id) = &declaration.id
            {
                own.push(id.name.to_string());
            }
        }
        let function = self.scope().function;
        texts.iter().any(|text| {
            eval_var_and_annexb_names(text).iter().any(|name| {
                !own.contains(name)
                    && !self.own_binding(name)
                    && !(name == "arguments" && self.binds_arguments.last() == Some(&function))
            })
        })
    }

    /// Whether `name` is bound by a block of the current function around here — a `let`, a class,
    /// a catch parameter (D-450).
    fn lexically_bound(&self, name: &str) -> bool {
        let function = self.scope().function;
        self.lexical_stack
            .iter()
            .any(|(owner, names, _)| *owner == function && names.iter().any(|known| known == name))
    }

    /// Whether the current function binds `name` itself — a slot of its own, not a capture.
    fn own_binding(&self, name: &str) -> bool {
        self.scope().slots.contains_key(name)
            && !self
                .scope()
                .captures
                .iter()
                .any(|(captured, _)| captured == name)
    }

    /// Ends what [`Lowering::enter_eval_variables`] began.
    fn leave_eval_variables(&mut self, entered: bool) {
        if entered {
            self.eval_variables.pop();
            self.with_scopes.pop();
        }
    }

    /// Whether `name` is one of function 0's [`Lowering::dynamic_vars`] here — not shadowed by a
    /// binding of the current block (D-438).
    fn is_dynamic_var(&self, name: &str) -> bool {
        let function = self.scope().function;
        self.scopes.len() == self.dynamic_depth
            && self.dynamic_vars.contains_key(name)
            // A capture of an outer binding is not this function's own: the eval's `var` is a new
            // binding that shadows it (D-446).
            && !(self.scope().slots.contains_key(name)
                && !self
                    .scope()
                    .captures
                    .iter()
                    .any(|(captured, _)| captured == name))
            // A block's own declaration of the name (an Annex B block function) is not the var.
            && !self.lexical_stack.iter().any(|(owner, names, _)| {
                *owner == function && names.iter().any(|known| known == name)
            })
    }

    /// Stores `value` into the outside binding of the [`Lowering::dynamic_vars`] name `name`
    /// (D-438): `Set` on the global object or on the object in its hidden slot — never a `with`
    /// object or a block binding in between, as a `var`'s initialisation by hoisting is not.
    fn dynamic_store(&mut self, name: &str, value: ValueId) {
        let Some(place) = self.dynamic_vars.get(name).cloned() else {
            return;
        };
        let stored = match place {
            DynamicVar::Global => self.emit(
                Type::Unknown,
                Op::GlobalStore {
                    name: PropertyKey::new(name),
                    value,
                    strict: false,
                    resolved: None,
                },
            ),
            DynamicVar::Object(slot_name) => {
                let slot = self.slot(&slot_name);
                let object = self.read(slot);
                self.emit(
                    Type::Unknown,
                    Op::PropertyStore {
                        object,
                        key: PropertyKey::new(name),
                        value,
                        strict: false,
                    },
                )
            }
        };
        self.propagate(stored);
    }

    // ---- plumbing ----------------------------------------------------------------------

    /// A new empty block. Its terminator is a placeholder until [`Lowering::terminate`] runs.
    fn new_block(&mut self) -> BlockId {
        self.function_mut().block(Block {
            params: Vec::new(),
            instructions: Vec::new(),
            terminator: Terminator::Return(None),
        })
    }

    fn switch_to(&mut self, block: BlockId) {
        let scope = self.scope_mut();
        scope.current = block;
        scope.terminated = false;
    }

    fn terminate(&mut self, terminator: Terminator) {
        if self.scope().terminated {
            return;
        }
        let current = self.scope().current;
        if let Some(block) = self.function_mut().get_mut(current) {
            block.terminator = terminator;
        }
        self.scope_mut().terminated = true;
    }

    fn emit(&mut self, ty: Type, op: Op) -> ValueId {
        let result = self.function_mut().value();
        // Record the result's type so a later step can ask an operand's — arithmetic uses it to
        // tell a Number result (needs no rooting) from one that might be a BigInt (does).
        let index = result.index() as usize;
        let scope = self.scope_mut();
        if scope.value_types.len() <= index {
            scope.value_types.resize(index + 1, Type::Unknown);
        }
        scope.value_types[index] = ty;
        // The live set is empty because locals are in slots rather than in SSA values, so
        // nothing an allocation could invalidate is being held in one. When `mem2reg` lands
        // (M12) and values start living across allocations, this is where the live set gets
        // computed — and the verifier already refuses an allocation without a safepoint, so
        // the structure has to be here first.
        let safepoint = op.can_collect().then(Safepoint::default);
        let current = self.scope().current;
        if let Some(block) = self.function_mut().get_mut(current) {
            block.instructions.push(Instruction {
                result: Some(result),
                ty,
                op,
                safepoint,
            });
        }
        result
    }

    fn emit_effect(&mut self, op: Op) {
        let safepoint = op.can_collect().then(Safepoint::default);
        let current = self.scope().current;
        if let Some(block) = self.function_mut().get_mut(current) {
            block.instructions.push(Instruction {
                result: None,
                ty: Type::Undefined,
                op,
                safepoint,
            });
        }
    }

    /// Adds `value` to an array literal being built: into its leading run before the array exists;
    /// after, stored at once — at index `*next` while every element before it is known (D-449), and
    /// appended after a spread has made the count a run-time matter.
    ///
    /// **At once, not a run at a time**: a value held for a later store is a stack-map entry at
    /// every safepoint until then, and holding even 32 made a long non-constant literal several
    /// times heavier to compile for no gain at run time.
    fn literal_element(
        &mut self,
        array: Option<ValueId>,
        next: &mut Option<u32>,
        elements: &mut Vec<ValueId>,
        value: ValueId,
    ) {
        match (array, *next) {
            (None, _) => elements.push(value),
            (Some(array), Some(index)) => {
                self.emit_effect(Op::ArrayInitialize {
                    array,
                    index,
                    value,
                });
                *next = index.checked_add(1);
            }
            (Some(array), None) => self.emit_effect(Op::ArrayExtend {
                array,
                value,
                spread: false,
            }),
        }
    }

    /// Reads a variable, going through its cell when it has one.
    ///
    /// Every read of a local goes through here, so a shared variable cannot be read directly by
    /// some path that forgot — which would produce a stale value rather than a failure.
    fn read(&mut self, slot: u32) -> ValueId {
        // A parameter of a mapped-`arguments` function lives on the `arguments` object (D-399).
        if let Some((arguments, index)) = self.mapped_parameter(slot) {
            let object = self.mapped_arguments(arguments);
            return self.emit(
                Type::Unknown,
                Op::ParamGet {
                    arguments: object,
                    index,
                },
            );
        }
        if let Some((arguments, index)) = self.scope().mapped_aliases.get(&slot).copied() {
            let object = self.read(arguments);
            return self.emit(
                Type::Unknown,
                Op::ParamGet {
                    arguments: object,
                    index,
                },
            );
        }
        // A generator local is a property of the generator's frame (`this`), read fresh each time so
        // a value stored before a suspension is seen after it.
        if let Some(key) = self.gen_local_key(slot) {
            let this_slot = self.this_slot();
            let this = self.emit(Type::Unknown, Op::Load { slot: this_slot });
            let stored = self.emit(
                Type::Unknown,
                Op::PropertyLoad {
                    object: this,
                    key: PropertyKey::new(&key),
                },
            );
            // A *shared* generator local keeps its cell on the generator's frame — so the reference
            // survives a suspension and a nested closure can capture it — and is read through the
            // cell. A plain one keeps its value there directly (D-291).
            if self.scope().cells.contains(&slot) {
                return self.emit(Type::Unknown, Op::CellLoad { cell: stored });
            }
            return stored;
        }
        let held = self.emit(Type::Unknown, Op::Load { slot });
        if self.scope().cells.contains(&slot) {
            return self.emit(Type::Unknown, Op::CellLoad { cell: held });
        }
        held
    }

    /// Writes a variable, through its cell when it has one, or onto the generator's frame when it is
    /// a generator local.
    fn write(&mut self, slot: u32, value: ValueId) {
        if let Some((arguments, index)) = self.mapped_parameter(slot) {
            let object = self.mapped_arguments(arguments);
            self.emit_effect(Op::ParamSet {
                arguments: object,
                index,
                value,
            });
            return;
        }
        if let Some((arguments, index)) = self.scope().mapped_aliases.get(&slot).copied() {
            let object = self.read(arguments);
            self.emit_effect(Op::ParamSet {
                arguments: object,
                index,
                value,
            });
            return;
        }
        if let Some(key) = self.gen_local_key(slot) {
            let this_slot = self.this_slot();
            let this = self.emit(Type::Unknown, Op::Load { slot: this_slot });
            // A shared generator local stores through the cell kept on the generator's frame, so the
            // write is seen by every closure holding that cell; a plain one stores its value there
            // directly (D-291).
            if self.scope().cells.contains(&slot) {
                let cell = self.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object: this,
                        key: PropertyKey::new(&key),
                    },
                );
                self.emit_effect(Op::CellStore { cell, value });
                return;
            }
            self.emit_effect(Op::PropertyStore {
                object: this,
                key: PropertyKey::new(&key),
                value,
                strict: false,
            });
            return;
        }
        if self.scope().cells.contains(&slot) {
            let cell = self.emit(Type::Unknown, Op::Load { slot });
            self.emit_effect(Op::CellStore { cell, value });
            return;
        }
        self.emit_effect(Op::Store { slot, value });
    }

    /// The mapped `arguments` object held in `slot` (D-399): a plain slot in an ordinary function, a
    /// generator local on the suspended frame in a generator or async body (D-450), so it is read
    /// fresh after every resumption.
    fn mapped_arguments(&mut self, slot: u32) -> ValueId {
        if self.gen_local_key(slot).is_some() {
            return self.read(slot);
        }
        self.emit(Type::Object(None), Op::Load { slot })
    }

    /// When `slot` is a parameter of the current function and that function's `arguments` object is
    /// mapped (D-399): the slot holding the object, and the parameter's position. `None` otherwise —
    /// one map lookup that misses for every function but the mapped few.
    fn mapped_parameter(&self, slot: u32) -> Option<(u32, u32)> {
        let mapped = self.mapped.get(&self.scope().function)?;
        let index = mapped.slots.iter().position(|known| *known == slot)?;
        Some((mapped.arguments, u32::try_from(index).ok()?))
    }

    /// The hidden key a slot's value lives under on the generator's frame, or `None` when the slot is
    /// not a generator local (an ordinary function, `this`, or a capture).
    fn gen_local_key(&self, slot: u32) -> Option<String> {
        self.scope().generator.as_ref()?.locals.get(&slot).cloned()
    }

    /// The slot holding the current function's `this` — the generator's frame, in a generator body.
    fn this_slot(&self) -> u32 {
        self.functions[self.scope().function]
            .this_slot
            .expect("a function that reads a generator local binds `this`")
    }

    /// Binds a freshly declared variable to its first value.
    ///
    /// A variable closures must share gets its cell here, at the declaration — not where it is
    /// later resolved. A captured name already holds the cell the enclosing scope made, and
    /// making a second one at the use site would hand the closure a private copy, which is
    /// precisely the bug cells exist to fix.
    fn bind(&mut self, name: &str, slot: u32, value: ValueId) {
        // A slot `hoist` pre-declared already has its cell, which hoisted functions captured.
        let predeclared = self.scope_mut().predeclared.remove(&slot);
        if self.shared.contains(name) && !predeclared {
            self.make_cell(slot);
        }
        self.write(slot, value);
    }

    /// Moves a shared plain parameter's incoming argument into a fresh cell in its own slot. The
    /// caller passes a plain value — it has no cell to pass — so the argument is read first and
    /// then written through the cell `make_cell` puts where it was.
    fn wrap_parameter_in_cell(&mut self, slot: u32) {
        let arrived = self.emit(Type::Unknown, Op::Load { slot });
        self.make_cell(slot);
        self.write(slot, arrived);
    }

    /// Gives `slot` a fresh cell, for a variable closures must share rather than copy.
    ///
    /// Called where the variable is *declared*, not where it is resolved: a captured name
    /// already holds the cell the enclosing scope made, and making a second one there would
    /// give the closure a private copy — exactly the bug this exists to fix.
    fn make_cell(&mut self, slot: u32) {
        let cell = self.emit(Type::Object(None), Op::CellCreate);
        // A generator local lives on the generator's frame, not the raw slot — a cell kept in the slot
        // would be lost at the first suspension. Put it where the local lives so it survives and a
        // captured write through it stays visible (D-291). `gen_local_key` is set here already: the
        // slot was `declare`d (which marks it) before this runs.
        if let Some(key) = self.gen_local_key(slot) {
            let this_slot = self.this_slot();
            let this = self.emit(Type::Unknown, Op::Load { slot: this_slot });
            self.emit_effect(Op::PropertyStore {
                object: this,
                key: PropertyKey::new(&key),
                value: cell,
                strict: false,
            });
        } else {
            self.emit_effect(Op::Store { slot, value: cell });
        }
        self.scope_mut().cells.insert(slot);
    }

    /// Whether `name` names a binding anywhere in scope.
    ///
    /// A name that resolves nowhere is a **global**, not a new local. Treating it as a local is
    /// what made `Object` a fresh empty variable rather than something the runtime provides,
    /// so every test that used a builtin compared against `undefined`.
    /// Binds `arguments` in the nearest enclosing function that has one, on first mention.
    ///
    /// **Lazily, and that is the point.** A function that never names `arguments` keeps the
    /// slot numbering it had before the feature existed, and its prologue builds nothing.
    /// Declaring the slot in every function shifted every parameter down by one and broke
    /// closures — visibly only under GC stress, because the damage was to the frame the
    /// collector reads rather than to any value a test printed.
    ///
    /// Returns the slot in the *current* scope, which for an arrow is the capture the ordinary
    /// machinery just created.
    fn bind_arguments(&mut self) -> Option<u32> {
        let owner = *self.binds_arguments.last()?;
        // Declared in the owning scope, which is the innermost one belonging to that function.
        let depth = self
            .scopes
            .iter()
            .rposition(|scope| scope.function == owner)?;
        let next = self.scopes[depth].next_slot;
        self.scopes[depth].next_slot += 1;
        self.scopes[depth]
            .slots
            .insert("arguments".to_owned(), next);
        self.functions[owner].arguments_slot = Some(next);
        // Now resolve it from here: inside the owner that is the slot just made, and inside an
        // arrow it walks out and becomes a capture, exactly as `this` does.
        Some(self.slot("arguments"))
    }

    /// The rest parameter of function `index`: a fresh `Array` of the arguments from `start` on,
    /// which the prologue builds into a temporary slot (`crisol_rest_from`).
    fn rest_parameter(&mut self, index: usize, start: usize) -> ValueId {
        let slot = self.temporary();
        self.functions[index].rest = Some(RestParameter {
            slot,
            start: u32::try_from(start).unwrap_or(u32::MAX),
        });
        self.emit(Type::Object(None), Op::Load { slot })
    }

    /// The slot holding `new.target`, declared lazily the first time a body reads it — the same
    /// deal `arguments` gets, so a function that never mentions it keeps its old slot numbering
    /// (D-279). `None` at the top level, where there is no function to own it. An arrow finds the
    /// enclosing non-arrow function's slot by walking out, exactly as it does for `this`.
    ///
    /// Only a slot at or inside the owner counts (D-447): a function expression lowered after its
    /// enclosing function read `new.target` must not capture that function's.
    fn new_target_slot(&mut self) -> Option<u32> {
        let Some(&owner) = self.binds_new_target.last() else {
            // No function owns one here; a unit given its caller's (a run-time direct eval,
            // D-447) declared the slot itself.
            return self.resolves(" newtarget").then(|| self.slot(" newtarget"));
        };
        if owner == NO_NEW_TARGET {
            return None;
        }
        let depth = self
            .scopes
            .iter()
            .rposition(|scope| scope.function == owner)?;
        if self.scopes[depth..]
            .iter()
            .any(|scope| scope.slots.contains_key(" newtarget"))
        {
            return Some(self.slot(" newtarget"));
        }
        let next = self.scopes[depth].next_slot;
        self.scopes[depth].next_slot += 1;
        self.scopes[depth]
            .slots
            .insert(" newtarget".to_owned(), next);
        self.functions[owner].new_target_slot = Some(next);
        Some(self.slot(" newtarget"))
    }

    /// **`Function(…)`/`new Function(…)`/`eval(…)` whose source text is known at build time is
    /// compiled now, with the rest of the program** (D-383): no run-time compiler, no parse at run
    /// time, native code from the first call. Applies when the callee is the global `Function` or
    /// `eval` (not a local of that name) and every argument is a string literal (or a template with no
    /// substitutions). The source goes through the same `lower_dynamic_function`/`lower_eval` the
    /// run-time compiler uses; the unit's functions are appended to this program with their ids
    /// renumbered, and the call becomes `Op::PrecompiledDynamic`, which runs the unit only if the
    /// global is still the built-in. Source that does not parse, or uses something the lowering does
    /// not handle, is left to the run-time path — so its error is the one it always was.
    fn precompiled_dynamic(
        &mut self,
        callee: &Expression<'_>,
        arguments: &[oxc_ast::ast::Argument<'_>],
        construct: bool,
    ) -> Option<ValueId> {
        // `(eval)(s)` is a direct eval too: parentheses keep the reference (D-447).
        let Expression::Identifier(identifier) = callee.without_parentheses() else {
            return None;
        };
        let name = identifier.name.as_str();
        if !(name == "Function" || name == "eval") || self.resolves(name) {
            return None;
        }
        let texts: Vec<String> = arguments
            .iter()
            .map(|argument| literal_text(argument.as_expression()?))
            .collect::<Option<Vec<String>>>()?;
        if name == "eval" {
            // `new eval(…)` is a TypeError and `eval()` is `undefined`; both stay on the ordinary path.
            if construct || texts.is_empty() {
                return None;
            }
            // Source with a lone surrogate arrives in the parser's escape (D-395); lowered as such,
            // its literals keep it (D-437).
            let escaped = match arguments
                .first()
                .and_then(oxc_ast::ast::Argument::as_expression)
            {
                Some(Expression::StringLiteral(literal)) => literal.lone_surrogates,
                Some(Expression::TemplateLiteral(template)) => {
                    template.quasis.iter().any(|quasi| quasi.lone_surrogates)
                }
                _ => false,
            };
            return self.inline_direct_eval(texts, escaped);
        }
        let (kind, unit) = {
            let (parameters, body) = match texts.split_last() {
                Some((body, parameters)) => (parameters.join(","), body.clone()),
                None => (String::new(), String::new()),
            };
            // A body that may name one of the script's top-level lexical declarations needs the
            // global lexical environment, which only a run-time compiled function is given (D-438).
            if self
                .global_lexicals
                .iter()
                .any(|name| parameters.contains(name.as_str()) || body.contains(name.as_str()))
            {
                return None;
            }
            let unit = lower_dynamic_function(DynamicFunctionKind::Normal, &parameters, &body)
                .or_else(|failed| throws_syntax_error(&failed))
                .ok()?;
            (u8::from(construct), unit)
        };
        if !unit.is_faithful() {
            return None;
        }
        // Append the unit, renumbering every function id it uses past this program's own.
        let base = u32::try_from(self.functions.len()).ok()?;
        for mut function in unit.functions {
            function.id = FunctionId(function.id.0 + base);
            for block in &mut function.blocks {
                for instruction in &mut block.instructions {
                    if let Op::Closure {
                        function: callee, ..
                    } = &mut instruction.op
                    {
                        *callee = FunctionId(callee.0 + base);
                    }
                }
            }
            self.functions.push(function);
        }
        let entry = self.emit(
            Type::Object(None),
            Op::Closure {
                function: FunctionId(base),
                captures: Vec::new(),
                // `Function(...)` makes an ordinary, constructible function.
                constructor: true,
                sloppy: false,
            },
        );
        let elements: Vec<ValueId> = texts
            .into_iter()
            .map(|text| self.emit(Type::String, Op::Const(Constant::String(text))))
            .collect();
        let arguments = self.emit(Type::Object(None), Op::CreateArray { elements });
        let result = self.emit(
            Type::Unknown,
            Op::PrecompiledDynamic {
                kind,
                entry,
                arguments,
            },
        );
        Some(self.propagate(result))
    }

    /// **A direct `eval` of source known at build time is lowered inline, in the caller's scope**
    /// (D-387): the code reads and writes the caller's locals, `this`, `arguments` and `new.target`
    /// directly, as slots, and its `throw`s land in the caller's handlers. Its `let`/`const`/`class`
    /// (and, in strict code, its `var`s and functions) live only for the eval; a sloppy eval's `var`s
    /// join the caller's function scope — and, at a script's top level, the global object.
    ///
    /// Guarded so it is never observable: `crisol_precompiled_dynamic` (kind 2) answers the hole
    /// marker while the global `eval` is still the built-in, and the inline code runs; if a program
    /// replaced `eval`, the replacement is called with the original strings instead. Source that does
    /// not parse throws its `SyntaxError` when the call runs; source the lowering cannot handle is
    /// left to the run-time path (`None`).
    fn inline_direct_eval(&mut self, texts: Vec<String>, escaped: bool) -> Option<ValueId> {
        let strict_caller = self.strict;
        // The caller's strictness is the eval's: parse it as such, so a strict-only early error
        // (`with`, legacy octal) is reported.
        let parse_text = if strict_caller {
            format!("\"use strict\";{}", texts[0])
        } else {
            texts[0].clone()
        };
        // The private names of the classes around the call are the eval's too (D-417).
        let private_names = self
            .private_scopes
            .iter()
            .map(|scope| scope.keys().cloned().collect())
            .collect();
        let new_target = self.eval_permits.in_field || !self.binds_new_target.is_empty();
        let unit = crate::early::Unit::DirectEval {
            strict: false,
            super_call: self.eval_permits.super_call,
            super_property: self.eval_permits.super_property,
            in_field: self.eval_permits.in_field,
            new_target,
        };
        let mut source = match lower_eval_unit(
            "eval",
            &parse_text,
            unit,
            private_names,
            escaped,
            None,
            self.module_index.or(self.script_importer),
        ) {
            Ok(unit) if unit.is_faithful() => parse_text,
            Ok(_) => return None,
            Err(failed) => syntax_error_source(&failed),
        };
        // **A sloppy eval in a parameter list may not declare `var arguments`** when the function
        // has an `arguments` binding there — any ordinary function, or an arrow with a parameter of
        // that name (§19.2.1.3 EvalDeclarationInstantiation): a `SyntaxError` when the call runs.
        // Nor may it hoist a `var` over a `let`, `const`, class or block function between it and
        // the function (step 3.d).
        if !strict_caller {
            let var_names = eval_var_names(&source);
            let in_parameters = self
                .in_parameters
                .is_some_and(|(function, ordinary, named)| {
                    function == self.scope().function && (ordinary || named)
                });
            // Nor a `var` of a parameter's own name: the parameters are bound in an environment
            // between the eval and the function's variable environment (§10.2.11 step 20, D-446).
            let parameter = self
                .in_parameters
                .is_some_and(|(function, _, _)| function == self.scope().function)
                .then(|| {
                    var_names
                        .iter()
                        .find(|name| self.parameter_names.contains(name))
                })
                .flatten();
            if in_parameters && var_names.iter().any(|name| name == "arguments") {
                source = syntax_error_source(&ParseFailed {
                    errors: vec![
                        "eval in a parameter list cannot declare a variable named 'arguments'"
                            .to_owned(),
                    ],
                });
            } else if let Some(name) = parameter {
                source = syntax_error_source(&ParseFailed {
                    errors: vec![format!("Identifier '{name}' has already been declared")],
                });
            } else if let Some(name) = var_names
                .iter()
                .find(|name| self.var_hoists_over_lexical(name))
            {
                source = syntax_error_source(&ParseFailed {
                    errors: vec![format!("Identifier '{name}' has already been declared")],
                });
            }
        }

        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let elements: Vec<ValueId> = texts
            .into_iter()
            .map(|text| self.emit(Type::String, Op::Const(string_constant(&text, escaped))))
            .collect();
        let arguments = self.emit(Type::Object(None), Op::CreateArray { elements });
        let replaced = self.emit(
            Type::Unknown,
            Op::PrecompiledDynamic {
                kind: 2,
                entry: undefined,
                arguments,
            },
        );
        let replaced = self.propagate(replaced);
        let result = self.temporary();
        self.write(result, replaced);
        let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
        let intrinsic = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: replaced,
                right: hole,
            },
        );
        let inline = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: intrinsic,
            then_block: inline,
            then_args: Vec::new(),
            else_block: join,
            else_args: Vec::new(),
        });

        self.switch_to(inline);
        let allocator = Allocator::default();
        let parsed = if new_target {
            parse_eval_with_new_target(&allocator, &source).ok()?
        } else {
            parse_script(&allocator, &source).ok()?
        };
        let body = &parsed.program.body;
        // The eval's functions are ranges of its own text (D-431).
        let was_text = self
            .source_text
            .replace(std::sync::Arc::from(source.as_str()));
        let strict = strict_caller || has_use_strict(&parsed.program.directives);
        let was_strict = std::mem::replace(&mut self.strict, strict);
        let was_escaped = self.escaped_source;
        self.escaped_source |= escaped;
        let completion = self.temporary();
        // **A directive is an expression statement too**, so `eval('"bj"')` is `"bj"`: the last
        // one is the completion until a statement replaces it. The `"use strict"` this lowering
        // prepended for a strict caller is not the source's, and is skipped.
        let synthetic = usize::from(strict_caller);
        let initial = match parsed
            .program
            .directives
            .get(synthetic..)
            .and_then(<[_]>::last)
        {
            Some(directive) => self.emit(
                Type::String,
                Op::Const(string_constant(
                    &directive.expression.value,
                    directive.expression.lone_surrogates
                        || self.escaped(&directive.expression.value),
                )),
            ),
            None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
        };
        self.write(completion, initial);
        let was_completion = self.completion.replace(completion);
        let was_depth = std::mem::replace(&mut self.completion_depth, self.scopes.len());

        let mut names = lexical_names(body);
        let mut vars = Vec::new();
        collect_var_names(body, &mut vars);
        for statement in body {
            if let Some(declaration) = declared_function(statement)
                && let Some(id) = &declaration.id
            {
                vars.push(id.name.to_string());
            }
        }
        if strict {
            // A strict eval has a variable environment of its own.
            names.extend(vars.iter().cloned());
        }
        // A sloppy eval in the parameter list declares in the parameters' environment (D-450).
        if !strict
            && let Some((owner, _, _)) = self.in_parameters
            && owner == self.scope().function
        {
            for name in &vars {
                self.parameter_eval_vars.insert((owner, name.clone()));
            }
        }
        // Its tagged templates are new sites each evaluation (D-451): a table of their objects,
        // made here, `undefined` until each is first reached.
        let sites = tagged_template_sites(&parsed.program);
        if !sites.is_empty() {
            names.push(EVAL_TEMPLATES.to_owned());
        }
        let saved = self.enter_lexical(names);
        if !sites.is_empty() {
            let elements = sites
                .iter()
                .map(|_| self.emit(Type::Undefined, Op::Const(Constant::Undefined)))
                .collect();
            let table = self.emit(Type::Object(None), Op::CreateArray { elements });
            let slot = self.slot(EVAL_TEMPLATES);
            self.write(slot, table);
        }
        self.eval_template_sites.push(sites);
        let was_dynamic = self.dynamic_vars.clone();
        let was_depth_dynamic = self.dynamic_depth;
        let at_top = self.scopes.len() == 1 && self.function_eval.is_none();
        // **A sloppy eval nested at the top level of a function's eval code** joins the caller's
        // variable environment as the outer eval's own `var`s did (D-450): the caller's own name
        // through the environment object, a new one as a property of its eval-variables object.
        if !strict
            && self.scopes.len() == 1
            && let Some(FunctionEval { own, joins: true }) = self.function_eval.clone()
        {
            let annex: Vec<String> = annexb_functions(body, &std::collections::HashSet::new())
                .into_iter()
                .map(|(name, _)| name)
                .filter(|name| !vars.contains(name) && !self.lexically_bound(name))
                .collect();
            for name in vars.iter().chain(&annex) {
                if self.dynamic_vars.contains_key(name) || self.scope().slots.contains_key(name) {
                    continue;
                }
                if own.contains(name) {
                    self.dynamic_vars
                        .insert(name.clone(), DynamicVar::Object(" env".to_owned()));
                } else {
                    self.dynamic_vars
                        .insert(name.clone(), DynamicVar::Object(" evalvars".to_owned()));
                    self.define_if_absent(" evalvars", name);
                }
            }
        }
        // **In a function with an eval-variables object, a name the function does not bind itself
        // is a new binding of its variable environment** (D-446): defined on the object before the
        // code runs (`CreateMutableBinding`), and reached through it — by this code and, through
        // the object's declarative scope, by everything after. The function's own names stay slots.
        let function = self.scope().function;
        if !strict
            && !at_top
            && let Some((slot_name, own)) = self
                .eval_variables
                .last()
                .filter(|entry| entry.function == function)
                .map(|entry| (entry.slot_name.clone(), entry.own.clone()))
        {
            self.dynamic_vars.clear();
            self.dynamic_depth = self.scopes.len();
            for name in &vars {
                // The function's own binding, or one this eval already defined. A block's binding
                // of the name (a catch parameter, B.3.5) is neither: the `var` is new, and its
                // initializer writes the block's binding, the nearest (D-450).
                if (self.own_binding(name) && (own.contains(name) || !self.lexically_bound(name)))
                    || (name == "arguments" && self.binds_arguments.last() == Some(&function))
                    || self.dynamic_vars.contains_key(name)
                {
                    continue;
                }
                self.dynamic_vars
                    .insert(name.clone(), DynamicVar::Object(slot_name.clone()));
                self.define_if_absent(&slot_name, name);
            }
            // **An Annex B block function's `var` is a binding of the variable environment too**
            // (B.3.3.3, D-450): defined before the code runs, configurable — `delete` removes it —
            // unless a binding of the name lies between (the function's own, or a block's `let`,
            // `const` or class, which would make the `var` an early error).
            for (name, _) in annexb_functions(body, &std::collections::HashSet::new()) {
                if vars.contains(&name)
                    || own.contains(&name)
                    || self.lexically_bound(&name)
                    || self.dynamic_vars.contains_key(&name)
                    || (name == "arguments" && self.binds_arguments.last() == Some(&function))
                {
                    continue;
                }
                self.dynamic_vars
                    .insert(name.clone(), DynamicVar::Object(slot_name.clone()));
                self.define_if_absent(&slot_name, &name);
            }
        }
        // **At a sloppy script's top level, a name the script does not already bind becomes a
        // deletable global binding** (D-431): a cell, with an accessor over it on the global object
        // made on entry — as an indirect eval's are — so the global sees it from the start.
        let mut new_globals: Vec<(String, bool)> = Vec::new();
        if at_top && !strict {
            let functions: Vec<String> = body
                .iter()
                .filter_map(|statement| match declared_function(statement) {
                    Some(declaration) => declaration.id.as_ref().map(|id| id.name.to_string()),
                    _ => None,
                })
                .collect();
            let annex = annexb_functions(body, &std::collections::HashSet::new());
            for name in vars
                .iter()
                .cloned()
                .chain(annex.into_iter().map(|(name, _)| name))
            {
                if !self.resolves(&name) && !new_globals.iter().any(|(seen, _)| *seen == name) {
                    self.shared.insert(name.clone());
                    let function = functions.contains(&name);
                    new_globals.push((name, function));
                }
            }
        }
        if !new_globals.is_empty() {
            let functions: Vec<String> = new_globals
                .iter()
                .filter(|(_, function)| *function)
                .map(|(name, _)| name.clone())
                .collect();
            let variables: Vec<String> = new_globals
                .iter()
                .filter(|(_, function)| !*function)
                .map(|(name, _)| name.clone())
                .collect();
            let annex: Vec<String> = variables
                .iter()
                .filter(|name| !vars.contains(name))
                .cloned()
                .collect();
            self.declare_eval_globals(&functions, &variables, &annex);
        }
        let mut annex_vars = Vec::new();
        for name in self.hoist_annexb_from(body, &std::collections::HashSet::new(), at_top) {
            if !vars.contains(&name) {
                annex_vars.push(name.clone());
                vars.push(name);
            }
        }
        self.hoist(body);
        vars.retain(|name| !new_globals.iter().any(|(bound, _)| bound == name));
        for statement in body {
            self.statement(statement);
        }
        self.eval_template_sites.pop();
        self.leave_lexical(saved);
        self.dynamic_vars = was_dynamic;
        self.dynamic_depth = was_depth_dynamic;

        self.source_text = was_text;
        self.completion = was_completion;
        self.completion_depth = was_depth;
        self.strict = was_strict;
        self.escaped_source = was_escaped;
        if !self.scope().terminated {
            // At a sloppy script's top level the eval's `var`s and functions are global bindings,
            // as an indirect eval's are (D-381).
            if !strict && at_top && !vars.is_empty() {
                let global = self.emit(
                    Type::Unknown,
                    Op::GlobalLoad {
                        name: PropertyKey::new("globalThis"),
                    },
                );
                let global = self.propagate(global);
                for name in &vars {
                    let slot = self.slot(name);
                    let value = self.read(slot);
                    // An Annex B `var` sets the global's value and leaves an existing property's
                    // attributes alone (B.3.3.3); a new one is created as a `var` is.
                    if annex_vars.contains(name) {
                        self.emit_effect(Op::PropertyStore {
                            object: global,
                            key: PropertyKey::new(name),
                            value,
                            strict: false,
                        });
                    } else {
                        self.emit_effect(Op::PropertyDefine {
                            object: global,
                            key: PropertyKey::new(name),
                            value,
                        });
                    }
                }
            }
            let value = self.read(completion);
            self.write(result, value);
            self.terminate(Terminator::Jump {
                target: join,
                args: Vec::new(),
            });
        }
        self.switch_to(join);
        Some(self.read(result))
    }

    /// **`$262.evalScript(source)` runs a Script** (D-438): `o.evalScript(…)` whose method is the
    /// realm's `%eval%` (as `$262.evalScript` is) becomes `crisol_precompiled_dynamic` kind 8, which
    /// runs the text with `GlobalDeclarationInstantiation` — its `let`/`const`/`class` join the global
    /// lexical environment — instead of as an indirect eval. Any other method is called as written.
    fn script_call(
        &mut self,
        callee: &Expression<'_>,
        arguments: &[oxc_ast::ast::Argument<'_>],
    ) -> Option<ValueId> {
        let Expression::StaticMemberExpression(member) = callee else {
            return None;
        };
        if member.property.name != "evalScript"
            || member.optional
            || matches!(member.object, Expression::Super(_))
            || arguments.is_empty()
            || arguments.iter().any(oxc_ast::ast::Argument::is_spread)
            || self.scope().generator.is_some()
        {
            return None;
        }
        let object = self.value_expression(&member.object);
        let method = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object,
                key: PropertyKey::new("evalScript"),
            },
        );
        let method = self.propagate(method);
        let values: Vec<ValueId> = arguments
            .iter()
            .filter_map(oxc_ast::ast::Argument::as_expression)
            .map(|argument| self.value_expression(argument))
            .collect();
        let answer = self.temporary();
        let is_eval = self.emit(
            Type::Bool,
            Op::Unary {
                op: UnaryOp::IsIntrinsicEval,
                operand: method,
            },
        );
        let script = self.new_block();
        let call = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: is_eval,
            then_block: script,
            then_args: Vec::new(),
            else_block: call,
            else_args: Vec::new(),
        });
        self.switch_to(call);
        let called = self.emit(
            Type::Unknown,
            Op::Call {
                callee: method,
                this_value: object,
                args: values.clone(),
            },
        );
        let called = self.propagate(called);
        self.emit_effect(Op::Store {
            slot: answer,
            value: called,
        });
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(script);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let arguments = self.emit(Type::Object(None), Op::CreateArray { elements: values });
        let ran = self.emit(
            Type::Unknown,
            Op::PrecompiledDynamic {
                kind: 8,
                entry: undefined,
                arguments,
            },
        );
        let ran = self.propagate(ran);
        self.emit_effect(Op::Store {
            slot: answer,
            value: ran,
        });
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
        Some(self.emit(Type::Unknown, Op::Load { slot: answer }))
    }

    /// **A direct `eval` of text known only at run time** (D-437) — `eval(code)` where `eval` is the
    /// global and the argument is not a literal. The caller's bindings are handed to the run-time
    /// compiler as an *environment object*: a null-prototype object with a getter and a setter per
    /// visible name, closures over the binding (so a dead zone throws and a `const` refuses the
    /// write). The eval'd code resolves its free names through that object first, as through a
    /// `with` object, then the global scope; its `this` is the caller's. `crisol_precompiled_dynamic`
    /// (kind 3, or 4 for a strict caller) runs it while the global `eval` is the built-in, and
    /// calls whatever replaced it otherwise. Escape analysis shares every binding of a program
    /// that has such a call (`escape::shared_variables`), so the accessors see and write the
    /// bindings themselves.
    ///
    /// The call hands over `[environment, this, variables, own, blocked, names, with…]` (D-438): the
    /// caller's eval-variables object (or `undefined`), its variable-environment names and the
    /// lexical names a `var` may not hoist over and the environment's names (each a comma-joined
    /// string), and the `with` objects
    /// around the call, innermost first — so the eval's `var`s join the caller's variable
    /// environment, and its free names see the `with` objects. Inside `with`, `eval` is resolved
    /// through the objects: a direct eval when that finds `%eval%`, otherwise an ordinary call with
    /// the object that had it as `this`.
    fn run_time_direct_eval(
        &mut self,
        callee: &Expression<'_>,
        arguments: &[oxc_ast::ast::Argument<'_>],
    ) -> Option<ValueId> {
        // `(eval)(s)` is a direct eval too: parentheses keep the reference (D-447).
        let Expression::Identifier(identifier) = callee.without_parentheses() else {
            return None;
        };
        // A local `eval` is a direct eval too when it holds `%eval%` (§13.3.6.1: the reference's
        // name, not where it resolves) — `function f(eval, s) { return eval(s); }` (D-447).
        if identifier.name != "eval"
            || (self.resolves("eval") && !self.local_eval_direct)
            || arguments.is_empty()
        {
            return None;
        }
        // `eval(...xs)` is a direct eval too (D-446): the arguments are gathered into an array, as
        // any spread call's are, and the text is its first element.
        let spread = arguments.iter().any(oxc_ast::ast::Argument::is_spread);
        // The gathered array is not kept across a suspension here; such a call stays ordinary.
        if spread
            && self.scope().generator.is_some()
            && arguments.iter().any(|argument| match argument {
                oxc_ast::ast::Argument::SpreadElement(element) => {
                    self.expression_may_yield(&element.argument)
                }
                other => other
                    .as_expression()
                    .is_some_and(|expression| self.expression_may_yield(expression)),
            })
        {
            return None;
        }
        let mut names: Vec<String> = self
            .scopes
            .iter()
            .flat_map(|scope| scope.slots.keys().cloned())
            .filter(|name| is_plain_binding_name(name))
            .collect();
        names.sort();
        names.dedup();
        let mut parameter = "value".to_owned();
        while names.contains(&parameter) {
            parameter.push('_');
        }
        // The environment is made by a function the runtime calls only when the text needs
        // compiling (D-438): a literal-only eval allocates one closure, not an accessor per name.
        let mut text = String::from("[() => ({ __proto__: null");
        for name in &names {
            use std::fmt::Write as _;
            let _ = write!(
                text,
                ", get {name}() {{ return {name}; }}, set {name}({parameter}) {{ {name} = {parameter}; }}"
            );
        }
        // A caller with a `new.target` hands it over too, as the environment's ` newtarget` data
        // property — no identifier can name it — read once by the eval's code (D-447). The arrow
        // making the environment sees the caller's `new.target`.
        let new_target = self.eval_permits.in_field || !self.binds_new_target.is_empty();
        if new_target {
            text.push_str(", \" newtarget\": new.target");
            names.push(" newtarget".to_owned());
        }
        // So is the caller's `arguments` (D-447) — a data property, since an accessor's own
        // `arguments` would shadow it; the arrow sees the caller's. The object is the binding's
        // value, so the eval's `arguments[0] = v` reaches it.
        if !self.eval_permits.in_field
            && (!self.binds_arguments.is_empty() || self.resolves("arguments"))
        {
            text.push_str(", arguments: arguments");
            names.push("arguments".to_owned());
        }
        text.push_str(" }), this]");
        let allocator = Allocator::default();
        let parsed = if new_target {
            parse_eval_with_new_target(&allocator, &text).ok()?
        } else {
            parse_script(&allocator, &text).ok()?
        };
        let Some(Statement::ExpressionStatement(statement)) = parsed.program.body.first() else {
            return None;
        };
        let Expression::ArrayExpression(pair) = &statement.expression else {
            return None;
        };
        let [environment, this_element] = pair.elements.as_slice() else {
            return None;
        };
        let (Some(environment), Some(this_expression)) =
            (environment.as_expression(), this_element.as_expression())
        else {
            return None;
        };
        // `EvaluateCall`: the callee, then the arguments, once — and only then whether this is a
        // direct eval. The caller's bindings are wrapped in accessors **only when the callee is
        // `%eval%`**; anything else (`eval = f`) is an ordinary call, at an ordinary call's cost —
        // no allocation, no runtime frame between the caller and the callee. Inside `with`, the
        // name resolves through the objects, and a call through one passes it as `this`.
        let (callee_value, call_this) = if self.with_scopes.is_empty() {
            let value = self.value_expression(callee);
            let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            (value, undefined)
        } else {
            let target = self.with_reference("eval");
            let value = self.name_get("eval", target);
            let this_value = self.with_call_this(target);
            (value, this_value)
        };
        let (values, gathered) = if spread {
            (Vec::new(), Some(self.spread_arguments(arguments)))
        } else {
            let values: Vec<ValueId> = arguments
                .iter()
                .filter_map(oxc_ast::ast::Argument::as_expression)
                .map(|argument| self.value_expression(argument))
                .collect();
            (values, None)
        };
        let answer = self.temporary();
        let is_eval = self.emit(
            Type::Bool,
            Op::Unary {
                op: UnaryOp::IsIntrinsicEval,
                operand: callee_value,
            },
        );
        let direct_block = self.new_block();
        let call_block = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: is_eval,
            then_block: direct_block,
            then_args: Vec::new(),
            else_block: call_block,
            else_args: Vec::new(),
        });

        self.switch_to(call_block);
        let called = match gathered {
            Some(array) => self.emit(
                Type::Unknown,
                Op::CallSpread {
                    callee: callee_value,
                    this_value: call_this,
                    arguments: array,
                },
            ),
            None => self.emit(
                Type::Unknown,
                Op::Call {
                    callee: callee_value,
                    this_value: call_this,
                    args: values.clone(),
                },
            ),
        };
        let called = self.propagate(called);
        self.emit_effect(Op::Store {
            slot: answer,
            value: called,
        });
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });

        self.switch_to(direct_block);
        // The accessors are ranges of the generated text, not of the caller's (D-431).
        let was_text = self
            .source_text
            .replace(std::sync::Arc::from(text.as_str()));
        let environment = self.value_expression(environment);
        let this_value = self.value_expression(this_expression);
        self.source_text = was_text;
        let function = self.scope().function;
        let in_function = self.scopes.len() > 1;
        // The caller's variable environment, when the eval's `var`s may join it (D-438).
        let variables = self
            .eval_variables
            .last()
            .filter(|entry| entry.function == function && in_function && !self.strict)
            .map(|entry| entry.slot_name.clone());
        let mut elements = vec![environment, this_value];
        match &variables {
            Some(slot_name) => {
                let slot = self.slot(slot_name);
                elements.push(self.read(slot));
                let mut own: Vec<String> = self
                    .scope()
                    .slots
                    .keys()
                    .filter(|name| is_plain_binding_name(name))
                    .filter(|name| {
                        !self
                            .scope()
                            .captures
                            .iter()
                            .any(|(captured, _)| captured == *name)
                    })
                    .cloned()
                    .collect();
                if self.binds_arguments.last() == Some(&function) {
                    own.push("arguments".to_owned());
                }
                own.sort();
                own.dedup();
                let mut blocked: Vec<String> = self
                    .lexical_stack
                    .iter()
                    .filter(|(owner, _, blocks)| *owner == function && *blocks)
                    .flat_map(|(_, names, _)| names.iter().cloned())
                    .chain(
                        self.top_lexical
                            .get(&function)
                            .into_iter()
                            .flatten()
                            .cloned(),
                    )
                    .collect();
                blocked.sort();
                blocked.dedup();
                // **The environment's names in two groups** (D-450): the caller function's own
                // bindings (its parameters, `var`s, blocks, `arguments`, `new.target`), then — after
                // the unspellable marker ` outer` — the bindings it captures from outside. The
                // eval's code asks its caller's eval-variables object between the two: a `var` an
                // earlier eval added to this function shadows a global or outer binding of the name.
                let (mut inner, outer): (Vec<String>, Vec<String>) =
                    names.iter().cloned().partition(|name| {
                        name.starts_with(' ') || name == "arguments" || self.own_binding(name)
                    });
                inner.push(OUTER_NAMES.to_owned());
                inner.extend(outer);
                for list in [own, blocked, inner] {
                    let joined =
                        self.emit(Type::String, Op::Const(Constant::String(list.join(","))));
                    elements.push(joined);
                }
            }
            None => {
                let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                let empty = self.emit(Type::String, Op::Const(Constant::String(String::new())));
                let joined = self.emit(Type::String, Op::Const(Constant::String(names.join(","))));
                elements.extend([undefined, empty, empty, joined]);
            }
        }
        let withs: Vec<String> = self
            .with_scopes
            .iter()
            .rev()
            .filter(|with| !with.declarative)
            .map(|with| with.slot_name.clone())
            .collect();
        for slot_name in withs {
            let slot = self.slot(&slot_name);
            elements.push(self.read(slot));
        }
        let entry = self.emit(Type::Object(None), Op::CreateArray { elements });
        let arguments = match gathered {
            Some(array) => array,
            None => self.emit(Type::Object(None), Op::CreateArray { elements: values }),
        };
        let result = self.emit(
            Type::Unknown,
            Op::PrecompiledDynamic {
                kind: if self.strict {
                    4
                } else if self.scopes.len() == 1 {
                    5
                } else {
                    3
                },
                entry,
                arguments,
            },
        );
        let result = self.propagate(result);
        self.emit_effect(Op::Store {
            slot: answer,
            value: result,
        });
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });

        self.switch_to(join);
        Some(self.emit(Type::Unknown, Op::Load { slot: answer }))
    }

    /// A spread call's arguments, gathered into a fresh array in order — `ArgumentListEvaluation`
    /// with each `...xs` iterated (D-250).
    fn spread_arguments(&mut self, arguments: &[oxc_ast::ast::Argument<'_>]) -> ValueId {
        let array = self.emit(
            Type::Object(None),
            Op::CreateArray {
                elements: Vec::new(),
            },
        );
        for argument in arguments {
            if let oxc_ast::ast::Argument::SpreadElement(element) = argument {
                let value = self.expression(&element.argument);
                let extended = self.emit(
                    Type::Undefined,
                    Op::ArrayExtend {
                        array,
                        value,
                        spread: true,
                    },
                );
                self.propagate(extended);
            } else if let Some(expression) = argument.as_expression() {
                let value = self.expression(expression);
                self.emit_effect(Op::ArrayExtend {
                    array,
                    value,
                    spread: false,
                });
            }
        }
        array
    }

    /// Whether assigning to `name` here is an **assignment to an unresolvable reference**: no
    /// binding in any scope, not `arguments` about to be bound, not a module import. Such an
    /// assignment writes the global object's property — in strict code only when it exists, else a
    /// `ReferenceError` (D-385); in sloppy code creating it, the implicit global (D-403). Sloppy code
    /// made a hidden local of the assigning function instead.
    fn strict_unresolved(&self, name: &str) -> bool {
        !self.resolves(name)
            && !(name == "arguments" && !self.binds_arguments.is_empty())
            && !self.module_imports.contains_key(name)
    }

    /// Whether evaluating `expression` can run no code of the program's and so cannot create a
    /// global (D-451): a literal, a template without substitutions, a function or arrow, a binding
    /// read that resolves to a slot, the immutable globals, and arrays and plain objects of those.
    /// A strict assignment to an undeclared name asks the global object first only when its right
    /// side is not inert.
    fn inert_value(&self, expression: &Expression<'_>) -> bool {
        match expression {
            Expression::NumericLiteral(_)
            | Expression::StringLiteral(_)
            | Expression::BooleanLiteral(_)
            | Expression::NullLiteral(_)
            | Expression::BigIntLiteral(_)
            | Expression::RegExpLiteral(_)
            | Expression::FunctionExpression(_)
            | Expression::ArrowFunctionExpression(_) => true,
            Expression::TemplateLiteral(template) => template.expressions.is_empty(),
            Expression::Identifier(identifier) => {
                let name = identifier.name.as_str();
                self.with_scopes.is_empty()
                    && (!self.strict_unresolved(name)
                        || matches!(name, "undefined" | "NaN" | "Infinity"))
            }
            Expression::ParenthesizedExpression(inner) => self.inert_value(&inner.expression),
            Expression::UnaryExpression(unary) => {
                matches!(
                    unary.operator,
                    UnaryOperator::UnaryNegation
                        | UnaryOperator::LogicalNot
                        | UnaryOperator::Void
                        | UnaryOperator::Typeof
                ) && matches!(
                    unary.argument,
                    Expression::NumericLiteral(_)
                        | Expression::StringLiteral(_)
                        | Expression::BooleanLiteral(_)
                        | Expression::NullLiteral(_)
                )
            }
            Expression::ArrayExpression(array) => array.elements.iter().all(|element| {
                element
                    .as_expression()
                    .map_or(element.is_elision(), |inner| self.inert_value(inner))
            }),
            Expression::ObjectExpression(object) => object.properties.iter().all(|property| {
                matches!(
                    property,
                    ObjectPropertyKind::ObjectProperty(property)
                        if !property.computed
                            && property.kind == oxc_ast::ast::PropertyKind::Init
                            && self.inert_value(&property.value)
                )
            }),
            _ => false,
        }
    }

    /// Assigns `value` to the variable `name` — a slot, or the global in the strict unresolved case.
    /// Inside a `with` body the name is resolved against the statement's objects first (D-405) — at
    /// the write, which for a destructuring target is after its value was read.
    fn assign_name(&mut self, name: &str, value: ValueId) {
        let target = self.with_reference(name);
        self.name_put(name, target, value);
    }

    /// [`Lowering::assign_name`] once no `with` object has the name.
    fn assign_binding(&mut self, name: &str, value: ValueId) {
        if self.assignment_refused(name) {
            return;
        }
        if self.strict_unresolved(name) {
            self.global_store(name, value);
        } else {
            let slot = self.slot(name);
            self.write(slot, value);
        }
    }

    /// Reads the global `name`, raising a `ReferenceError` when there is none.
    fn global_read(&mut self, name: &str) -> ValueId {
        let value = self.emit(
            Type::Unknown,
            Op::GlobalLoad {
                name: PropertyKey::new(name),
            },
        );
        self.propagate(value)
    }

    /// A strict assignment to the unresolved name `name` (D-385).
    fn global_store(&mut self, name: &str, value: ValueId) {
        let stored = self.emit(
            Type::Unknown,
            Op::GlobalStore {
                name: PropertyKey::new(name),
                value,
                strict: self.strict,
                resolved: None,
            },
        );
        self.propagate(stored);
    }

    /// Whether `arguments` already resolves to a binding of the function that owns it here — that
    /// function's own (bound lazily) or a parameter or variable named `arguments` from it inward.
    /// An *enclosing* function's `arguments` does not count: a nested function has its own, so
    /// `function f() { arguments; return function () { return arguments.length; }; }` used to read
    /// `f`'s from the inner function (D-423).
    fn arguments_bound(&self) -> bool {
        let Some(owner) = self.binds_arguments.last() else {
            return self.resolves("arguments");
        };
        let Some(depth) = self
            .scopes
            .iter()
            .rposition(|scope| scope.function == *owner)
        else {
            return self.resolves("arguments");
        };
        self.scopes[depth..]
            .iter()
            .any(|scope| scope.slots.contains_key("arguments"))
    }

    /// Whether `name` here is a module import — not shadowed by a nearer binding (D-420).
    fn imported(&self, name: &str) -> bool {
        self.module_imports.contains_key(name) && !self.resolves(name)
    }

    fn resolves(&self, name: &str) -> bool {
        self.scopes
            .iter()
            .any(|scope| scope.slots.contains_key(name))
    }

    fn slot(&mut self, name: &str) -> u32 {
        if name == "arguments"
            && !self.arguments_bound()
            && let Some(slot) = self.bind_arguments()
        {
            return slot;
        }
        if let Some(slot) = self.scope().slots.get(name) {
            return *slot;
        }
        // Not local. If an enclosing function has it, reading it here is a **capture** — and
        // that is the whole analysis: a name is captured exactly when resolving it walks out
        // of this scope, so no separate free-variable pass is needed.
        let captured = self
            .scopes
            .iter()
            .rev()
            .skip(1)
            .any(|outer| outer.slots.contains_key(name));
        // A parameter of a mapped-`arguments` function (or an alias of one further out) is not
        // captured as a value: this function captures that `arguments` object and reads and
        // writes the parameter through it (D-479).
        if captured && let Some((owner, index)) = self.mapped_owner(name) {
            // **Fails closed** (D-479): the owner's hidden `arguments` must resolve in an outer
            // scope. Were it missing, `slot` would declare a fresh local and the closure would read
            // and write a parameter through `undefined` — refuse the program instead.
            let hidden_name = mapped_arguments_name(owner);
            if !self
                .scopes
                .iter()
                .rev()
                .skip(1)
                .any(|outer| outer.slots.contains_key(&hidden_name))
            {
                self.note(
                    "a closure over a mapped parameter with no arguments object",
                    0,
                );
            }
            let hidden = self.slot(&hidden_name);
            let slot = self.declare(name);
            if let Some(generator) = self.scope_mut().generator.as_mut() {
                generator.locals.remove(&slot);
            }
            self.scope_mut()
                .mapped_aliases
                .insert(slot, (hidden, index));
            return slot;
        }

        let slot = self.declare(name);
        if captured {
            // A capture is not a generator local: it re-loads from the closure at every resume, so
            // it must not be redirected onto the generator's frame (where nothing stores it).
            if let Some(generator) = self.scope_mut().generator.as_mut() {
                generator.locals.remove(&slot);
            }
            self.scope_mut().captures.push((name.to_owned(), slot));
            // A home object and an active class are always cells (D-430), whatever the escape
            // analysis — which never sees these hidden names — said.
            // A function's own `arguments` object (`bind_arguments`) is a plain slot even when the
            // escape analysis shares the *name* — another function's `var arguments` is assigned —
            // so its capture is a cell only when the binding found is one (D-447).
            let cell = if name == "arguments" {
                self.scopes
                    .iter()
                    .rev()
                    .skip(1)
                    .find_map(|outer| {
                        outer
                            .slots
                            .get(name)
                            .map(|outer_slot| outer.cells.contains(outer_slot))
                    })
                    .unwrap_or(false)
            } else {
                self.shared.contains(name)
            };
            if cell || name == HOME || name == ACTIVE_CLASS {
                // The value arriving is the *cell* the enclosing scope made, not a copy of
                // what was in it — which is what makes a write here visible out there.
                self.scope_mut().cells.insert(slot);
            }
        }
        slot
    }

    // ---- `with` (D-405) -----------------------------------------------------------------

    /// `with (object) body`: the object, `ToObject`ed, goes into a hidden slot of this function
    /// for the body's identifiers to ask first. A function nested in the body captures the slot
    /// like any other outer name, so its free identifiers ask the same object at call time.
    fn with_statement(&mut self, statement: &oxc_ast::ast::WithStatement<'_>) {
        self.reset_completion();
        // An early error in strict code, which the parser leaves to semantic analysis: the unit is
        // a `SyntaxError`, as a parse error makes it.
        if self.strict {
            self.early_errors.push(format!(
                "`with` is not allowed in strict mode (byte {})",
                statement.span.start
            ));
            return;
        }
        let value = self.expression(&statement.object);
        let object = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::ToObject,
                operand: value,
            },
        );
        let object = self.propagate(object);
        let slot_name = format!(" with{}", self.with_counter);
        self.with_counter += 1;
        // Taken before the hidden slot exists, so the slot is not mistaken for a name the body
        // declared — though no identifier can spell it anyway.
        let outer = self.scope().slots.clone();
        let slot = self.declare(&slot_name);
        self.write(slot, object);
        self.with_scopes.push(WithScope {
            slot_name,
            depth: self.scopes.len() - 1,
            outer,
            declarative: false,
            names: None,
        });
        self.statement(&statement.body);
        self.with_scopes.pop();
    }

    /// The `with` objects a reference to `name` here asks first, innermost first, by hidden slot
    /// name. Empty — and free — outside every `with` body, and for a name an inner binding
    /// answers: a declaration in the body's blocks, or a nested function's own local, parameter
    /// or `arguments`. Such a binding sits inside the object environment, so neither it nor any
    /// `with` further out is consulted.
    fn with_objects(&self, name: &str) -> Vec<(String, bool)> {
        let mut objects = Vec::new();
        for with in self.with_scopes.iter().rev() {
            if self.bound_inside(with, name) {
                break;
            }
            if with
                .names
                .as_ref()
                .is_some_and(|names| !names.contains(name))
            {
                continue;
            }
            objects.push((with.slot_name.clone(), with.declarative));
        }
        objects
    }

    /// Whether `name` has a binding declared inside `with`'s body — one that shadows the object.
    fn bound_inside(&self, with: &WithScope, name: &str) -> bool {
        let own = |scope: &Scope| {
            scope.slots.contains_key(name)
                && !scope.captures.iter().any(|(captured, _)| captured == name)
        };
        if self.scopes[with.depth + 1..].iter().any(own) {
            return true;
        }
        // `arguments` is bound lazily, on first mention: it is inner when the function it would
        // belong to is nested in the body.
        if name == "arguments" {
            return self
                .binds_arguments
                .last()
                .and_then(|owner| {
                    self.scopes
                        .iter()
                        .rposition(|scope| scope.function == *owner)
                })
                .is_some_and(|depth| depth > with.depth);
        }
        let owner = &self.scopes[with.depth];
        owner.slots.get(name).is_some_and(|slot| {
            with.outer.get(name) != Some(slot)
                && !owner.captures.iter().any(|(captured, _)| captured == name)
        })
    }

    /// Resolves the identifier `name` against the enclosing `with` objects — `HasBinding`, once,
    /// when the reference is evaluated: a temporary holding the first object that has the name,
    /// or `undefined` when none does and the name resolves as it would outside the `with` (the
    /// object is never `undefined`, having been through `ToObject`). Also exactly the `this` a
    /// call through the reference passes. `None`, emitting nothing, when no `with` applies.
    fn with_reference(&mut self, name: &str) -> Option<u32> {
        let objects = self.with_objects(name);
        if objects.is_empty() {
            return None;
        }
        let target = self.temporary();
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        self.write(target, undefined);
        // A declarative object among them (D-438): a call through the name passes `undefined`
        // when that is the one that has it, so the `this` is kept apart.
        let this_target = objects
            .iter()
            .any(|(_, declarative)| *declarative)
            .then(|| {
                let this_target = self.temporary();
                self.write(this_target, undefined);
                self.with_this.insert(target, this_target);
                this_target
            });
        let done = self.new_block();
        for (slot_name, declarative) in &objects {
            let slot = self.slot(slot_name);
            let object = self.read(slot);
            let has = self.emit(
                Type::Unknown,
                Op::WithHas {
                    object,
                    name: PropertyKey::new(name),
                },
            );
            let has = self.propagate(has);
            let hit = self.new_block();
            let miss = self.new_block();
            self.terminate(Terminator::Branch {
                condition: has,
                then_block: hit,
                then_args: Vec::new(),
                else_block: miss,
                else_args: Vec::new(),
            });
            self.switch_to(hit);
            self.write(target, object);
            if let Some(this_target) = this_target
                && !declarative
            {
                self.write(this_target, object);
            }
            self.terminate(Terminator::Jump {
                target: done,
                args: Vec::new(),
            });
            self.switch_to(miss);
        }
        self.terminate(Terminator::Jump {
            target: done,
            args: Vec::new(),
        });
        self.switch_to(done);
        Some(target)
    }

    /// The `this` a call through the `with` reference `target` passes: the object that has the
    /// name, or `undefined` — also when a declarative one has it (D-438).
    fn with_call_this(&mut self, target: Option<u32>) -> ValueId {
        match target {
            Some(target) => {
                let held = self.with_this.get(&target).copied().unwrap_or(target);
                self.read(held)
            }
            None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
        }
    }

    /// Branches on what [`Lowering::with_reference`] resolved: `on_object` with the `with` object
    /// when one has the name, `on_binding` when none does. Answers the value of the path taken.
    fn with_split(
        &mut self,
        target: u32,
        on_object: impl FnOnce(&mut Self, ValueId) -> ValueId,
        on_binding: impl FnOnce(&mut Self) -> ValueId,
    ) -> ValueId {
        let result = self.temporary();
        let held = self.read(target);
        let hit = self.new_block();
        let miss = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: held,
            then_block: hit,
            then_args: Vec::new(),
            else_block: miss,
            else_args: Vec::new(),
        });
        self.switch_to(hit);
        let object = self.read(target);
        let value = on_object(self, object);
        self.write(result, value);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(miss);
        let value = on_binding(self);
        self.write(result, value);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
        self.read(result)
    }

    /// The value of the identifier `name`, through the `with` object `target` resolved, if any.
    fn name_get(&mut self, name: &str, target: Option<u32>) -> ValueId {
        let Some(target) = target else {
            return self.identifier_value(name);
        };
        self.with_split(
            target,
            |me, object| {
                me.require_binding_still_exists(object, name);
                let value = me.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object,
                        key: PropertyKey::new(name),
                    },
                );
                me.propagate(value)
            },
            |me| me.identifier_value(name),
        )
    }

    /// An object environment's `GetBindingValue`/`SetMutableBinding` first asks `HasProperty`
    /// again (a proxy's `has` trap sees it) — the binding resolved when the reference was evaluated
    /// may have been deleted since, by a getter or an `@@unscopables` lookup — and in strict code a
    /// vanished one is a `ReferenceError` (§9.1.1.2.5–6, D-432). Sloppy code goes on to the plain
    /// access, which reads `undefined` or recreates the property.
    fn require_binding_still_exists(&mut self, object: ValueId, name: &str) {
        let key = self.emit(Type::String, Op::Const(Constant::String(name.to_owned())));
        let exists = self.emit(
            Type::Bool,
            Op::Binary {
                op: BinaryOp::In,
                left: key,
                right: object,
            },
        );
        let exists = self.propagate(exists);
        let missing = self.new_block();
        let present = self.new_block();
        self.terminate(Terminator::Branch {
            condition: exists,
            then_block: present,
            then_args: Vec::new(),
            else_block: missing,
            else_args: Vec::new(),
        });
        self.switch_to(missing);
        if !self.strict {
            self.terminate(Terminator::Jump {
                target: present,
                args: Vec::new(),
            });
            self.switch_to(present);
            return;
        }
        let text = self.emit(
            Type::String,
            Op::Const(Constant::String(format!("{name} is not defined"))),
        );
        let thrown = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::ThrowReferenceError,
                operand: text,
            },
        );
        self.propagate(thrown);
        self.terminate(Terminator::Jump {
            target: present,
            args: Vec::new(),
        });
        self.switch_to(present);
    }

    /// Writes `value` to the identifier `name`: `Set` on the `with` object `target` resolved (its
    /// proxy `set` trap, its setter), or the binding when none did.
    fn name_put(&mut self, name: &str, target: Option<u32>, value: ValueId) {
        let Some(target) = target else {
            self.assign_binding(name, value);
            return;
        };
        self.with_split(
            target,
            |me, object| {
                me.require_binding_still_exists(object, name);
                let stored = me.emit(
                    Type::Unknown,
                    Op::PropertyStore {
                        object,
                        key: PropertyKey::new(name),
                        value,
                        strict: me.strict,
                    },
                );
                me.propagate(stored)
            },
            |me| {
                me.assign_binding(name, value);
                me.emit(Type::Undefined, Op::Const(Constant::Undefined))
            },
        );
    }

    /// A hoisted `var`'s write — its initialiser, or a `for (var x in …)` step. The binding is the
    /// function's, but inside a `with` body the name still asks the object first (D-405), so
    /// `with ({x: 1}) { var x = 2; }` writes the object's `x`.
    fn write_var(&mut self, name: &str, target: Option<u32>, value: ValueId) {
        // A binding outside the unit (D-438): through the `with` objects in between, then there.
        if self.is_dynamic_var(name) {
            match target {
                Some(_) => {
                    let place = self.dynamic_vars.get(name).cloned();
                    self.with_split(
                        target.unwrap_or_default(),
                        |me, object| {
                            me.require_binding_still_exists(object, name);
                            let stored = me.emit(
                                Type::Unknown,
                                Op::PropertyStore {
                                    object,
                                    key: PropertyKey::new(name),
                                    value,
                                    strict: me.strict,
                                },
                            );
                            me.propagate(stored)
                        },
                        |me| {
                            if place.is_some() {
                                me.dynamic_store(name, value);
                            }
                            me.emit(Type::Undefined, Op::Const(Constant::Undefined))
                        },
                    );
                }
                None => self.dynamic_store(name, value),
            }
            return;
        }
        // A `var` the hoist did not see (a `for (var x in …)` head) is declared on first write.
        // It is still the function's binding, not one the body introduced, so the enclosing
        // `with`s this function owns record it as outer.
        if !self.with_scopes.is_empty() && !self.resolves(name) {
            let slot = self.declare(name);
            let depth = self.scopes.len() - 1;
            for with in &mut self.with_scopes {
                if with.depth == depth {
                    with.outer.insert(name.to_owned(), slot);
                }
            }
        }
        if target.is_some() {
            self.name_put(name, target, value);
        } else {
            let slot = self.slot(name);
            self.write(slot, value);
        }
    }

    /// Reads the identifier `name` with no `with` object in the way: an import, a local or capture,
    /// or a global (a missing one a `ReferenceError`).
    fn identifier_value(&mut self, name: &str) -> ValueId {
        if name == "undefined" {
            return self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        }
        // An imported binding is a live read from the exporting module's exports object in the
        // registry, not a variable or a global (D-294). Checked before `resolves` because an
        // import is never a local slot, and before the global load so it does not look missing.
        if let Some(value) = self.module_import_read(name) {
            return value;
        }
        // `arguments` resolves to a binding that does not exist until it is asked for, so the
        // check has to admit it — otherwise the first mention falls through to a global load and
        // reports the binding missing that it was about to create.
        if self.resolves(name) || (name == "arguments" && !self.binds_arguments.is_empty()) {
            let slot = self.slot(name);
            let value = self.read(slot);
            self.check_tdz(name, value);
            return value;
        }
        let value = self.emit(
            Type::Unknown,
            Op::GlobalLoad {
                name: PropertyKey::new(name),
            },
        );
        // A missing global is a `ReferenceError`, so the read can throw and has to be followed by
        // the same check a call is.
        self.propagate(value)
    }

    /// Makes a name local to the current function, whatever it meant outside.
    ///
    /// Used for `let`/`const`/`var` and for parameters, where the declaration *shadows* an
    /// outer binding rather than capturing it. Going through `slot` there would capture the
    /// outer one and then immediately overwrite it, which is the difference between
    /// `let x = 1` inside a closure and `x = 1`.
    /// Enters a lexical environment for a block (D-384): every `let`/`const`/`class` name in `names`
    /// that already has a binding in this function gets a **fresh slot** for the block's lifetime,
    /// so the block's declaration shadows the outer one instead of overwriting it — `let x = 1;
    /// { let x = 2; } x` was `2`, because slots were keyed by name per function. Returns what each
    /// name meant before, for [`Lowering::leave_lexical`]; a name new to the block is recorded too,
    /// so it stops resolving once the block ends.
    fn enter_lexical(&mut self, names: Vec<String>) -> Vec<(String, Option<u32>)> {
        self.enter_lexical_cells(names, true)
    }

    /// [`Lowering::enter_lexical`] for a `for-in`/`for-of` head (D-437). Its bindings are made
    /// afresh by each iteration's own `bind` — `CreatePerIterationEnvironment` — so no cell is made
    /// at entry for the first iteration to fill: one made there, filled by a `bind` emitted once in
    /// the body, was the one cell every iteration wrote, and closures from different iterations
    /// all saw the last value whenever the head name shadowed an outer shared one.
    fn enter_loop_head(
        &mut self,
        left: &oxc_ast::ast::ForStatementLeft<'_>,
    ) -> Vec<(String, Option<u32>)> {
        self.enter_lexical_cells(loop_head_names(left), false)
    }

    fn enter_lexical_cells(
        &mut self,
        names: Vec<String>,
        precell: bool,
    ) -> Vec<(String, Option<u32>)> {
        let function = self.scope().function;
        self.lexical_stack.push((function, names.clone(), true));
        let mut saved: Vec<(String, Option<u32>)> = Vec::new();
        for name in names {
            if saved.iter().any(|(known, _)| *known == name) {
                continue;
            }
            let previous = self.scope().slots.get(&name).copied();
            if previous.is_some() {
                let scope = self.scope_mut();
                let slot = scope.next_slot;
                scope.next_slot += 1;
                scope.slots.insert(name.clone(), slot);
                // A generator local lives on the generator's frame under a key; the shadowing slot
                // needs a key of its own or the two bindings would share the property.
                if let Some(generator) = scope.generator.as_mut() {
                    generator.locals.insert(slot, format!("$g_{name}#{slot}"));
                }
                // As `hoist` does for a lexical name a sibling function may capture: the cell is
                // made at block entry and the declaration's own binding fills it.
                if precell && self.shared.contains(&name) {
                    self.make_cell(slot);
                    self.scope_mut().predeclared.insert(slot);
                }
            }
            saved.push((name, previous));
        }
        saved
    }

    /// Marks the environment just entered as a catch clause's parameters, which a sloppy eval's
    /// `var` may name (B.3.4, D-431).
    fn catch_parameters_allow_var(&mut self) {
        if let Some(top) = self.lexical_stack.last_mut() {
            top.2 = false;
        }
    }

    /// Whether a sloppy direct eval here declaring `var name` would hoist it over a lexical
    /// declaration between the eval and its variable environment (the current function) — the
    /// `SyntaxError` of EvalDeclarationInstantiation step 3.d (D-431).
    fn var_hoists_over_lexical(&self, name: &str) -> bool {
        let function = self.scope().function;
        self.lexical_stack.iter().any(|(owner, names, blocks)| {
            *owner == function && *blocks && names.iter().any(|known| known == name)
        }) || self
            .top_lexical
            .get(&function)
            .is_some_and(|names| names.iter().any(|known| known == name))
    }

    /// Leaves a lexical environment entered with [`Lowering::enter_lexical`]: each name means again
    /// what it meant before the block, or nothing at all.
    fn leave_lexical(&mut self, saved: Vec<(String, Option<u32>)>) {
        self.lexical_stack.pop();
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

    /// Annex B.3.3 (D-418): declares the function-level `var` each qualifying block-level function
    /// declaration in `statements` also creates — `undefined` until the declaration is evaluated,
    /// which then copies the function into it — and answers their names. Sloppy code only; a name
    /// in `excluded` (a parameter) or already bound here keeps its binding.
    fn hoist_annexb(
        &mut self,
        statements: &[Statement<'_>],
        excluded: &std::collections::HashSet<String>,
    ) -> Vec<String> {
        self.hoist_annexb_from(statements, excluded, false)
    }

    /// [`Lowering::hoist_annexb`]; with `from_global` (a sloppy `eval` at a script's top level) each
    /// `var` starts from the global object's current value, which an existing global keeps rather
    /// than being reset to `undefined` (B.3.3.3).
    fn hoist_annexb_from(
        &mut self,
        statements: &[Statement<'_>],
        excluded: &std::collections::HashSet<String>,
        from_global: bool,
    ) -> Vec<String> {
        if self.strict {
            return Vec::new();
        }
        let found = annexb_functions(statements, excluded);
        let mut names = Vec::new();
        let function = self.scope().function;
        for (name, span) in found {
            self.annexb_spans.insert(span);
            if self.is_dynamic_var(&name) {
                self.annexb_dynamic.insert((function, name.clone()));
                if !names.contains(&name) {
                    names.push(name);
                }
                continue;
            }
            // `arguments` in a function with an `arguments` object is that binding: no new `var`
            // (step 32.a.i.2.b), so it starts as the object, not `undefined` (D-450).
            if name == "arguments"
                && !self.scope().slots.contains_key(&name)
                && self.binds_arguments.last() == Some(&function)
            {
                let _ = self.slot("arguments");
            }
            if !self.scope().slots.contains_key(&name) {
                let slot = self.declare(&name);
                let initial = if from_global {
                    let current = self.emit(
                        Type::Unknown,
                        Op::GlobalLoadOptional {
                            name: PropertyKey::new(&name),
                        },
                    );
                    self.propagate(current)
                } else {
                    self.emit(Type::Undefined, Op::Const(Constant::Undefined))
                };
                self.write(slot, initial);
                if self.shared.contains(&name) {
                    self.make_cell(slot);
                }
            }
            if let Some(slot) = self.scope().slots.get(&name).copied() {
                self.annexb_slots.insert((function, name.clone()), slot);
            }
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }

    /// An `if` branch: a sloppy function declaration there is as if wrapped in a block (Annex
    /// B.3.4), so it binds its name for the branch and, per B.3.3, the function's `var`.
    fn branch(&mut self, statement: &Statement<'_>) {
        if let Statement::FunctionDeclaration(declaration) = statement
            && let Some(id) = &declaration.id
        {
            let saved = self.enter_lexical(vec![id.name.to_string()]);
            self.hoist(std::slice::from_ref(statement));
            self.statement(statement);
            self.leave_lexical(saved);
        } else {
            self.statement(statement);
        }
    }

    /// Marks the binding `name` currently maps to in this function as immutable (D-408).
    fn mark_immutable(&mut self, name: &str, how: Immutable) {
        let function = self.scope().function;
        if let Some(slot) = self.scope().slots.get(name).copied() {
            self.immutable.insert((function, slot), how);
        }
    }

    /// The mapped-`arguments` function owning the parameter `name` resolves to from here, when it
    /// is one, and the parameter's position (D-479): the nearest enclosing function that has the
    /// name, if it is a mapped parameter there or an alias of one.
    fn mapped_owner(&self, name: &str) -> Option<(usize, u32)> {
        let outer = self
            .scopes
            .iter()
            .rev()
            .skip(1)
            .find(|outer| outer.slots.contains_key(name))?;
        let slot = outer.slots[name];
        if let Some(mapped) = self.mapped.get(&outer.function)
            && let Some(position) = mapped.slots.iter().position(|known| *known == slot)
        {
            return Some((outer.function, u32::try_from(position).ok()?));
        }
        let (arguments, index) = outer.mapped_aliases.get(&slot).copied()?;
        // The alias's `arguments` capture names the owner it came from.
        let owner = outer.slots.iter().find_map(|(hidden, held)| {
            (*held == arguments)
                .then(|| hidden.strip_prefix(MAPPED_ARGUMENTS_PREFIX))
                .flatten()
                .and_then(|owner| owner.parse::<usize>().ok())
        })?;
        Some((owner, index))
    }

    /// How the binding `name` resolves to here refuses an assignment, if it is immutable: the
    /// innermost scope that owns the name (a capture is a reference, not an owner) decides.
    fn immutability(&self, name: &str) -> Option<Immutable> {
        for scope in self.scopes.iter().rev() {
            let Some(slot) = scope.slots.get(name) else {
                continue;
            };
            if scope.captures.iter().any(|(captured, _)| captured == name)
                || scope.mapped_aliases.contains_key(slot)
            {
                continue;
            }
            return self.immutable.get(&(scope.function, *slot)).copied();
        }
        None
    }

    /// The (function, slot) owning the binding `name` resolves to here: the innermost scope that
    /// has the name as its own (a capture is a reference to an outer owner, not an owner).
    fn binding_owner(&self, name: &str) -> Option<(usize, u32)> {
        for scope in self.scopes.iter().rev() {
            let Some(slot) = scope.slots.get(name) else {
                continue;
            };
            if scope.captures.iter().any(|(captured, _)| captured == name)
                || scope.mapped_aliases.contains_key(slot)
            {
                continue;
            }
            return Some((scope.function, *slot));
        }
        None
    }

    /// Puts the lexical binding `name` (just declared in this function) in its temporal dead zone
    /// (D-409): its slot holds the hole marker until the declaration runs.
    fn enter_tdz(&mut self, name: &str) {
        let function = self.scope().function;
        let Some(slot) = self.scope().slots.get(name).copied() else {
            return;
        };
        let block = self.scope().current;
        let length = |me: &mut Self| {
            me.functions[function]
                .get_mut(block)
                .map_or(0, |block| block.instructions.len())
        };
        let constant_at = length(self);
        let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
        self.write(slot, hole);
        let end = length(self);
        // Recorded only when the constant and its store landed in this block, last.
        if end > constant_at + 1 && self.scope().current == block {
            self.hole_stores
                .insert((function, slot), (function, block, constant_at, end - 1));
        }
        self.tdz.insert((function, slot), false);
    }

    /// Puts the parameters a non-simple list binds through a pattern or a default in their dead
    /// zone before any default runs, so `(x = x)` throws a `ReferenceError` rather than reading an
    /// outer `x` (D-423), and answers their names for [`Self::leave_tdz`] once all are bound. A plain
    /// parameter's slot is where the argument arrives, so it is left alone; a simple list has no
    /// default to observe anything.
    fn enter_parameter_tdz(&mut self, params: &oxc_ast::ast::FormalParameters<'_>) -> Vec<String> {
        let mut names = Vec::new();
        for param in &params.items {
            if param.initializer.is_some()
                || !matches!(
                    param.pattern,
                    oxc_ast::ast::BindingPattern::BindingIdentifier(_)
                )
            {
                collect_binding_names(&param.pattern, &mut names);
            }
        }
        if let Some(rest) = &params.rest
            && !names.is_empty()
        {
            collect_binding_names(&rest.rest.argument, &mut names);
        }
        if !params.items.iter().any(|param| param.initializer.is_some()) {
            return Vec::new();
        }
        for name in &names {
            let slot = self.declare(name);
            if self.shared.contains(name) {
                self.make_cell(slot);
                self.scope_mut().predeclared.insert(slot);
            }
            self.enter_tdz(name);
        }
        names
    }

    /// Records that the declaration of the lexical binding `name` has run, so uses lowered from
    /// here on need no dead-zone check (D-409).
    fn leave_tdz(&mut self, name: &str) {
        let function = self.scope().function;
        if let Some(slot) = self.scope().slots.get(name).copied()
            && let Some(initialised) = self.tdz.get_mut(&(function, slot))
        {
            *initialised = true;
        }
    }

    /// A `ReferenceError` when `value`, just read from the binding `name`, is still the hole marker
    /// — emitted only while the lowering cannot tell the declaration has run (D-409).
    fn check_tdz(&mut self, name: &str, value: ValueId) {
        let Some(owner) = self.binding_owner(name) else {
            return;
        };
        if self.tdz.get(&owner) != Some(&false) {
            return;
        }
        self.needs_hole.insert(owner);
        let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
        let uninitialised = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: value,
                right: hole,
            },
        );
        let throw = self.new_block();
        let fine = self.new_block();
        self.terminate(Terminator::Branch {
            condition: uninitialised,
            then_block: throw,
            then_args: Vec::new(),
            else_block: fine,
            else_args: Vec::new(),
        });
        self.switch_to(throw);
        let text = self.emit(Type::String, Op::Const(Constant::String(name.to_owned())));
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

    /// Whether an assignment to the binding `name` must not write it (D-408): when it is
    /// immutable, a `TypeError` is thrown here where the specification's `SetMutableBinding` would
    /// throw, or — for a sloppy write to a function expression's own name — nothing happens.
    fn assignment_refused(&mut self, name: &str) -> bool {
        // An imported binding is immutable: assigning it is a `TypeError` (D-420).
        if self.imported(name) {
            let text = self.emit(Type::String, Op::Const(Constant::String(name.to_owned())));
            let thrown = self.emit(
                Type::Unknown,
                Op::Unary {
                    op: UnaryOp::ThrowConstAssign,
                    operand: text,
                },
            );
            self.propagate(thrown);
            return true;
        }
        // An assignment in the dead zone is a `ReferenceError` too (D-409).
        if let Some(owner) = self.binding_owner(name)
            && self.tdz.get(&owner) == Some(&false)
        {
            let slot = self.slot(name);
            let current = self.read(slot);
            self.check_tdz(name, current);
        }
        let Some(how) = self.immutability(name) else {
            return false;
        };
        if how == Immutable::Const || self.strict {
            let text = self.emit(Type::String, Op::Const(Constant::String(name.to_owned())));
            let thrown = self.emit(
                Type::Unknown,
                Op::Unary {
                    op: UnaryOp::ThrowConstAssign,
                    operand: text,
                },
            );
            self.propagate(thrown);
        }
        true
    }

    fn declare(&mut self, name: &str) -> u32 {
        let scope = self.scope_mut();
        if let Some(slot) = scope.slots.get(name) {
            return *slot;
        }
        let slot = scope.next_slot;
        scope.next_slot += 1;
        scope.slots.insert(name.to_owned(), slot);
        // In a generator body a newly declared local lives on the generator's frame, so it survives
        // a suspension. `this` is the object itself and is never redirected; captures are removed
        // from this set again in `slot`, since they re-load from the closure on their own.
        if name != "this"
            && let Some(generator) = scope.generator.as_mut()
        {
            generator.locals.insert(slot, format!("$g_{name}"));
        }
        slot
    }

    fn note(&mut self, what: &str, at: u32) {
        self.unsupported.push(Unsupported {
            what: what.to_owned(),
            at,
        });
    }

    /// A placeholder for something that was not understood.
    ///
    /// `undefined` rather than nothing, so the IR stays well-formed and the verifier still has
    /// something to check. It is only ever reached alongside an entry in `unsupported`.
    fn placeholder(&mut self) -> ValueId {
        self.emit(Type::Undefined, Op::Const(Constant::Undefined))
    }

    // ---- statements ---------------------------------------------------------------------

    fn statement(&mut self, statement: &Statement<'_>) {
        if self.scope().terminated {
            // Everything after a `return` in the same block is unreachable. Lowering it would
            // produce instructions no path can execute, which the verifier would accept and a
            // reader of the dump would rightly find baffling.
            return;
        }
        match statement {
            Statement::ExpressionStatement(statement) => {
                // A `yield e;` at statement level suspends and discards the sent value — the safe,
                // common position where nothing is live across the suspension.
                if self.is_plain_yield(&statement.expression) {
                    let Expression::YieldExpression(yield_expression) = &statement.expression
                    else {
                        unreachable!("is_plain_yield checked the shape")
                    };
                    self.lower_yield(yield_expression.argument.as_ref(), false);
                } else if self.is_plain_await(&statement.expression) {
                    // `await e;` suspends and discards the settled value.
                    let Expression::AwaitExpression(await_expression) = &statement.expression
                    else {
                        unreachable!("is_plain_await checked the shape")
                    };
                    self.lower_yield(Some(&await_expression.argument), true);
                } else if matches!(&statement.expression,
                    Expression::YieldExpression(delegating) if delegating.delegate)
                    && self.scope().generator.is_some()
                {
                    // `yield* inner;` at statement level: delegate to the iterable (D-262).
                    let Expression::YieldExpression(delegating) = &statement.expression else {
                        unreachable!("matched the shape just above")
                    };
                    self.lower_yield_delegate(delegating.argument.as_ref());
                } else if let Expression::UpdateExpression(update) = &statement.expression
                    && self.completion.is_none()
                {
                    // `i++;` — nobody reads the value, so it steps as `++i` does (D-427).
                    self.update(update, true);
                } else {
                    // `value_expression`: nothing is live at a statement's start, so the expression
                    // may suspend where that shape allows it (`yield 1, yield 2;`, D-423).
                    let value = self.value_expression(&statement.expression);
                    // Run-time code's result is the last expression statement's value (D-381) —
                    // only one in the program function itself, not in a nested function's body.
                    if let Some(slot) = self.completion
                        && self.scopes.len() == self.completion_depth
                    {
                        self.write(slot, value);
                    }
                }
            }
            Statement::VariableDeclaration(declaration) => {
                self.variable_declaration(declaration);
            }
            Statement::ReturnStatement(statement) => {
                // `value_expression` so `return await p` / `return yield x` suspend first. The
                // value is `None` for a bare `return;`, which `emit_return` keeps as such (a plain
                // `Return(None)`) unless a finally or generator needs a concrete value. `emit_return`
                // routes through any active finally, then finishes a generator or returns (D-253).
                let value = statement
                    .argument
                    .as_ref()
                    .map(|argument| self.value_expression(argument));
                // An async generator's `return e` awaits `e` in the body (D-389), so the consumer
                // gets the settled value and a rejection meets the body's own `try`.
                let value = match value {
                    Some(value)
                        if self
                            .scope()
                            .generator
                            .as_ref()
                            .is_some_and(|generator| generator.is_async_generator) =>
                    {
                        Some(self.yield_value(value, true))
                    }
                    other => other,
                };
                self.emit_return(value);
            }
            Statement::IfStatement(statement) => {
                self.reset_completion();
                let condition = self.value_expression(&statement.test);
                let then_block = self.new_block();
                let else_block = self.new_block();
                let join = self.new_block();
                self.terminate(Terminator::Branch {
                    condition,
                    then_block,
                    then_args: Vec::new(),
                    else_block,
                    else_args: Vec::new(),
                });

                self.switch_to(then_block);
                self.branch(&statement.consequent);
                self.terminate(Terminator::Jump {
                    target: join,
                    args: Vec::new(),
                });

                self.switch_to(else_block);
                if let Some(alternate) = &statement.alternate {
                    self.branch(alternate);
                }
                self.terminate(Terminator::Jump {
                    target: join,
                    args: Vec::new(),
                });

                self.switch_to(join);
            }
            Statement::WhileStatement(statement) => {
                self.reset_completion();
                let header = self.new_block();
                let body = self.new_block();
                let exit = self.new_block();
                self.terminate(Terminator::Jump {
                    target: header,
                    args: Vec::new(),
                });

                // The test goes in its own block because it runs again on every iteration —
                // putting it before the jump would run it once.
                self.switch_to(header);
                let condition = self.value_expression(&statement.test);
                self.terminate(Terminator::Branch {
                    condition,
                    then_block: body,
                    then_args: Vec::new(),
                    else_block: exit,
                    else_args: Vec::new(),
                });

                self.switch_to(body);
                let labeled = self.enter_loop(exit, header);
                self.statement(&statement.body);
                self.leave_loop(labeled);
                self.terminate(Terminator::Jump {
                    target: header,
                    args: Vec::new(),
                });

                self.switch_to(exit);
            }
            Statement::ForStatement(statement) => self.for_statement(statement),
            Statement::ForInStatement(statement) => self.for_in_statement(statement),
            Statement::ForOfStatement(statement) => self.for_of_statement(statement),
            Statement::DoWhileStatement(statement) => {
                self.reset_completion();
                let body = self.new_block();
                let header = self.new_block();
                let exit = self.new_block();
                // Straight into the body: `do … while` runs it once before testing anything,
                // which is the whole difference from `while`.
                self.terminate(Terminator::Jump {
                    target: body,
                    args: Vec::new(),
                });

                self.switch_to(body);
                // `continue` goes to the *test*, not back to the top — it ends this iteration
                // rather than skipping the condition.
                let labeled = self.enter_loop(exit, header);
                self.statement(&statement.body);
                self.leave_loop(labeled);
                self.terminate(Terminator::Jump {
                    target: header,
                    args: Vec::new(),
                });

                self.switch_to(header);
                let condition = self.value_expression(&statement.test);
                self.terminate(Terminator::Branch {
                    condition,
                    then_block: body,
                    then_args: Vec::new(),
                    else_block: exit,
                    else_args: Vec::new(),
                });

                self.switch_to(exit);
            }
            Statement::ContinueStatement(statement) => match &statement.label {
                // `continue label` resumes the named loop (D-262); the label must name a loop, not
                // a switch or a plain block.
                Some(label) => match self.label_targets(label.name.as_str()) {
                    Some((_, Some(target))) => self.exit_loop(target, true),
                    Some((_, None)) => {
                        self.note("continue to a non-loop label", statement.span.start);
                    }
                    None => self.note("continue to an unknown label", statement.span.start),
                },
                None => {
                    if let Some(target) = self.scope().continues.last().copied() {
                        // Runs any finallys the jump crosses first (D-253).
                        self.exit_loop(target, true);
                    } else {
                        self.note("continue outside a loop", statement.span.start);
                    }
                }
            },
            Statement::BlockStatement(block) => {
                // No scope of its own: locals are slots keyed by name, so a shadowing `let`
                // inside a block would reuse the outer slot. Recorded rather than pretended
                // away — see the note in `slot`.
                //
                // **Its function declarations are hoisted to the top of the block**, as at the top
                // of a function: `Statement::FunctionDeclaration` lowers to nothing on the
                // understanding that `hoist` bound it, so a block that skipped `hoist` dropped every
                // function it declared — `{ function f() {} f(); }` read `f is not defined`.
                let saved = self.enter_lexical(block_lexical_names(&block.body));
                self.scoped_statements(&block.body);
                self.leave_lexical(saved);
            }
            Statement::ThrowStatement(statement) => {
                let value = self.expression(&statement.argument);
                // An operation and then the ordinary propagation, rather than a terminator of
                // its own. A `throw` inside a `try` has to reach the handler, and giving it a
                // second path to there is how one of them ends up missing a case.
                let signal = self.emit(
                    Type::Unknown,
                    Op::Unary {
                        op: UnaryOp::Throw,
                        operand: value,
                    },
                );
                self.propagate(signal);
            }
            Statement::TryStatement(statement) => self.try_statement(statement),
            // Already bound by `hoist`, before any statement in this list ran. A sloppy block-level
            // one also assigns the function's `var` of its name here (Annex B.3.3, D-418).
            Statement::FunctionDeclaration(declaration) => {
                if self.annexb_spans.contains(&declaration.span.start)
                    && let Some(id) = &declaration.id
                {
                    let name = id.name.to_string();
                    let function = self.scope().function;
                    if self.annexb_dynamic.contains(&(function, name.clone())) {
                        let slot = self.slot(&name);
                        let value = self.read(slot);
                        self.dynamic_store(&name, value);
                    } else if let Some(var_slot) =
                        self.annexb_slots.get(&(function, name.clone())).copied()
                    {
                        let slot = self.slot(&name);
                        let value = self.read(slot);
                        self.write(var_slot, value);
                    }
                }
            }
            Statement::SwitchStatement(switch) => self.switch_statement(switch),
            Statement::BreakStatement(statement) => match &statement.label {
                // `break label` leaves the named loop, switch, or block (D-262).
                Some(label) => match self.label_targets(label.name.as_str()) {
                    Some((target, _)) => self.exit_loop(target, false),
                    None => self.note("break to an unknown label", statement.span.start),
                },
                None => {
                    if let Some(target) = self.scope().breaks.last().copied() {
                        // Runs any finallys the jump crosses first (D-253).
                        self.exit_loop(target, false);
                    } else {
                        self.note("break outside a switch or loop", statement.span.start);
                    }
                }
            },
            Statement::ClassDeclaration(class) => {
                let name = class
                    .id
                    .as_ref()
                    .map_or_else(|| "anonymous".to_owned(), |id| id.name.to_string());
                // `hoist` already made a named class's slot (D-273); reuse it so the write-back
                // fills the cell a sibling may have captured.
                let reuse = class
                    .id
                    .as_ref()
                    .and_then(|_| self.scope().slots.get(&name).copied());
                let value = self.class(class, &name, reuse, false);
                self.leave_tdz(&name);
                // A *named* class already bound its name, in this scope, as the inner binding its
                // methods capture (D-271) — so binding it again here would shadow that with a
                // second slot the methods do not share. Only an anonymous one (`export default
                // class {}`) still needs its synthesised name bound.
                if class.id.is_none() {
                    let slot = self.declare(&name);
                    self.bind(&name, slot, value);
                }
            }
            Statement::LabeledStatement(labeled) => {
                let label = labeled.label.name.to_string();
                // A label on a loop or switch is attached to that construct's own `break`/`continue`
                // targets, which it registers as it is lowered. A label on anything else is a
                // `break`-only target that leaves the statement (D-262). A label set (`a: b: for
                // …`) labels the loop with every one of its labels, so `continue a` resumes it too
                // (D-446): the labels down to the construct all wait for it.
                let mut construct = &labeled.body;
                while let Statement::LabeledStatement(inner) = construct {
                    construct = &inner.body;
                }
                if matches!(
                    construct,
                    Statement::ForStatement(_)
                        | Statement::ForInStatement(_)
                        | Statement::ForOfStatement(_)
                        | Statement::WhileStatement(_)
                        | Statement::DoWhileStatement(_)
                        | Statement::SwitchStatement(_)
                ) {
                    self.pending_labels.push(label.clone());
                    self.statement(&labeled.body);
                    // The construct drains the pending labels; this drops ours only if an early
                    // refusal left it, so it cannot wrongly attach to a later loop.
                    self.pending_labels.retain(|pending| pending != &label);
                } else {
                    let after = self.new_block();
                    self.scope_mut().labels.push((label, after, None));
                    self.statement(&labeled.body);
                    self.scope_mut().labels.pop();
                    if !self.scope().terminated {
                        self.terminate(Terminator::Jump {
                            target: after,
                            args: Vec::new(),
                        });
                    }
                    self.switch_to(after);
                }
            }
            Statement::EmptyStatement(_) => {}
            Statement::WithStatement(statement) => self.with_statement(statement),
            // `debugger;` is a breakpoint hint with no runtime effect — a no-op, like the empty
            // statement above (D-285).
            Statement::DebuggerStatement(_) => {}
            other => {
                self.note(kind_of(other), 0);
            }
        }
    }

    // ---- expressions ---------------------------------------------------------------------

    fn expression(&mut self, expression: &Expression<'_>) -> ValueId {
        match expression {
            Expression::NumericLiteral(literal) => {
                self.emit(Type::Number, Op::Const(Constant::Number(literal.value)))
            }
            Expression::StringLiteral(literal) => self.emit(
                Type::String,
                Op::Const(string_constant(
                    &literal.value,
                    literal.lone_surrogates || self.escaped(&literal.value),
                )),
            ),
            // `literal.value` is already the base-10 digits the parser normalised `0xFFn` and
            // `0b101n` down to, so the runtime parses one radix and the frontend needs no
            // arbitrary-precision arithmetic of its own.
            Expression::BigIntLiteral(literal) => self.emit(
                Type::Unknown,
                Op::Const(Constant::BigInt(literal.value.to_string())),
            ),
            Expression::BooleanLiteral(literal) => {
                self.emit(Type::Bool, Op::Const(Constant::Bool(literal.value)))
            }
            Expression::NullLiteral(_) => self.emit(Type::Null, Op::Const(Constant::Null)),
            // Inside a `with` body the name asks the statement's objects first (D-405); everywhere
            // else `with_reference` is `None` and emits nothing.
            Expression::Identifier(identifier) => {
                let name = identifier.name.as_str();
                let target = self.with_reference(name);
                self.name_get(name, target)
            }
            Expression::BinaryExpression(binary) => self.binary(binary),
            Expression::AssignmentExpression(assignment) => {
                use oxc_ast::ast::AssignmentOperator as AsgOp;
                // `f() = v` / `f() += v` (Annex B, D-447): the call, then a `ReferenceError` —
                // before the right side.
                if let oxc_ast::ast::AssignmentTarget::TSNonNullExpression(call) = &assignment.left
                {
                    return self.call_target(call);
                }
                // `&&=`, `||=`, `??=` short-circuit — the right side runs only conditionally.
                if matches!(
                    assignment.operator,
                    AsgOp::LogicalAnd | AsgOp::LogicalOr | AsgOp::LogicalNullish
                ) {
                    return self.logical_assignment(assignment);
                }
                // `+=`, `-=`, … read the target, combine with the right side, and store — the
                // operator was being ignored, so `x += 1` compiled as `x = 1` (D-254).
                if let Some(binop) = compound_binop(assignment.operator) {
                    return self.compound_assignment(assignment, binop);
                }
                // `x = v` inside a `with` body: the reference — which object, if any, has `x` — is
                // resolved before the right side runs, as the specification orders it (D-405).
                // That includes a function's eval-variables object (D-438), so a parenthesized
                // target is checked here too: `(x) = function () {}` names nothing.
                if let oxc_ast::ast::AssignmentTarget::AssignmentTargetIdentifier(identifier) =
                    &assignment.left
                    && let Some(target) = self.with_reference(identifier.name.as_str())
                {
                    let value = if identifier.span.start == assignment.span.start {
                        self.named_value(&assignment.right, identifier.name.as_str())
                    } else {
                        self.value_expression(&assignment.right)
                    };
                    self.name_put(identifier.name.as_str(), Some(target), value);
                    return value;
                }
                // `super.x = v` / `super[k] = v`: the reference — `this`, the key, the home object's
                // prototype — is made before the right side runs; the key is converted after (D-430).
                if let Some(key) = super_target(&assignment.left) {
                    let reference = self.super_reference(&key);
                    let spilled = (self.scope().generator.is_some()
                        && self.expression_may_yield(&assignment.right))
                    .then(|| self.spill_super(reference));
                    let value = self.value_expression(&assignment.right);
                    let reference = match spilled {
                        Some(slots) => self.reload_super(slots),
                        None => reference,
                    };
                    self.super_put(reference, value);
                    return value;
                }
                // A strict `x = v` to a name no declaration binds (D-451): the reference is resolved
                // — the global object asked whether it has `x` — *before* the right side runs, and
                // an unresolvable one is the `ReferenceError` even if the right side made the
                // property (`x = (this.x = 5)`). Only a right side that can run code can make it,
                // so an inert one (a literal, a function, a local) keeps the single checked store.
                if self.strict
                    && let oxc_ast::ast::AssignmentTarget::AssignmentTargetIdentifier(identifier) =
                        &assignment.left
                    && self.strict_unresolved(identifier.name.as_str())
                    && !self.is_dynamic_var(identifier.name.as_str())
                    && !self.inert_value(&assignment.right)
                {
                    // Asked cheaply: the global object's shape before (one field read), handed to the
                    // store after — an unchanged shape means the right side added no property, and
                    // a writable own one is written in place; only a changed shape is asked whether
                    // it had the name.
                    let name = identifier.name.as_str();
                    let nothing = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                    let before = self.emit(
                        Type::Number,
                        Op::Unary {
                            op: UnaryOp::GlobalShape,
                            operand: nothing,
                        },
                    );
                    let parked = (self.scope().generator.is_some()
                        && self.expression_may_yield(&assignment.right))
                    .then(|| self.spill(before));
                    let value = if identifier.span.start == assignment.span.start {
                        self.named_value(&assignment.right, name)
                    } else {
                        self.value_expression(&assignment.right)
                    };
                    let before = match parked {
                        Some(slot) => self.reload(slot),
                        None => before,
                    };
                    let stored = self.emit(
                        Type::Unknown,
                        Op::GlobalStore {
                            name: PropertyKey::new(name),
                            value,
                            strict: true,
                            resolved: Some(before),
                        },
                    );
                    self.propagate(stored);
                    return value;
                }
                // Plain `=`. The right side is evaluated first, so a `yield` there is safe: the
                // target is resolved afterwards, with nothing live across the suspension. An
                // identifier target names an anonymous function or class on the right (D-407).
                // A parenthesized target (`(fn) = function () {}`) is not an identifier reference
                // for NamedEvaluation; the parentheses are gone from the AST but not from the span.
                // A member target's object and key are evaluated before the right side
                // (§13.15.2); `PutValue` — with the key's `ToPropertyKey` — comes after it.
                if let Some(reference) = self.target_reference(&assignment.left) {
                    let value = self.value_expression(&assignment.right);
                    self.put_reference(&assignment.left, reference, value);
                    return value;
                }
                let value = match &assignment.left {
                    oxc_ast::ast::AssignmentTarget::AssignmentTargetIdentifier(identifier)
                        if identifier.span.start == assignment.span.start =>
                    {
                        self.named_value(&assignment.right, identifier.name.as_str())
                    }
                    _ => self.value_expression(&assignment.right),
                };
                // `assign_to` matches on the target's *shape* — never `get_identifier_name`, which
                // reports the **property** name for `this.x` and would turn `this.x = x` into
                // `x = x` — and handles identifiers, members, and destructuring targets alike
                // (D-260).
                self.assign_to(&assignment.left, value, assignment.span.start);
                value
            }
            Expression::StaticMemberExpression(member) => {
                // `super.x` reads the home object's prototype for the current `this` (D-430).
                if matches!(member.object, Expression::Super(_)) {
                    let reference =
                        self.super_reference(&SuperKey::Named(member.property.name.as_str()));
                    return self.super_get(reference);
                }
                // The object is evaluated first, so nothing is live if it suspends:
                // `(await p).value` (D-420).
                let object = self.value_expression(&member.object);
                let value = self.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object,
                        key: PropertyKey::new(member.property.name.as_str()),
                    },
                );
                // Reading a property of `null` throws, so this is followed by the same check a
                // call is. Every operation that can raise gets one — that is what makes the
                // unwinding visible in the graph rather than implied (D-104).
                self.propagate(value)
            }
            Expression::CallExpression(call) => {
                if let Some(value) = self.precompiled_dynamic(&call.callee, &call.arguments, false)
                {
                    return value;
                }
                if let Some(value) = self.run_time_direct_eval(&call.callee, &call.arguments) {
                    return value;
                }
                if let Some(value) = self.script_call(&call.callee, &call.arguments) {
                    return value;
                }
                // A method call must pass its receiver. `o.m()` has `this === o` inside `m`,
                // and losing that is **silent** — the call still happens and still returns
                // something, it is only `this` that is wrong.
                //
                // The object is evaluated once and reused, because `f().m()` must not call
                // `f` twice. Parentheses keep the reference: `(o.m)()` passes `o` (D-432).
                let (callee, this_value) = match unparenthesized_reference(&call.callee) {
                    // `super(...)`: call the captured parent constructor with the current `this`,
                    // which its body then initialises (crisol allocates `this` up front, so
                    // `super` initialises rather than allocates — the this-before-super TDZ is not
                    // enforced, D-243).
                    // `super(...)`: the active class's parent *now* (`GetSuperConstructor`, D-430),
                    // called with the receiver crisol allocated up front (D-243), which its body
                    // initialises. Whether it is a constructor is checked once the arguments ran.
                    Expression::Super(_) => {
                        let super_ctor = self.super_constructor();
                        let this_slot = self.slot("this");
                        let this_value = self.read(this_slot);
                        (super_ctor, this_value)
                    }
                    // `super.m(...)`: the method comes from the home object's prototype, but the
                    // receiver is the current `this` (D-430).
                    Expression::StaticMemberExpression(member)
                        if matches!(member.object, Expression::Super(_)) =>
                    {
                        let reference =
                            self.super_reference(&SuperKey::Named(member.property.name.as_str()));
                        (self.super_get(reference), reference.this)
                    }
                    Expression::ComputedMemberExpression(member)
                        if matches!(member.object, Expression::Super(_)) =>
                    {
                        let reference =
                            self.super_reference(&SuperKey::Computed(&member.expression));
                        (self.super_get(reference), reference.this)
                    }
                    Expression::StaticMemberExpression(member) => {
                        let object = self.value_expression(&member.object);
                        let method = self.emit(
                            Type::Unknown,
                            Op::PropertyLoad {
                                object,
                                key: PropertyKey::new(member.property.name.as_str()),
                            },
                        );
                        (
                            self.method_before_arguments(method, &call.arguments),
                            object,
                        )
                    }
                    // `(a?.b)()`: the chain's last member keeps its receiver — `undefined`, like
                    // the method, when the chain short-circuits (D-432).
                    Expression::ChainExpression(chain)
                        if chain.expression.is_member_expression() =>
                    {
                        self.chain_reference(chain)
                    }
                    // **`o[k]()` is a method call too.** Only the dotted form passed a
                    // receiver, so `a["push"](1)` and `it[Symbol.iterator]()` ran with `this`
                    // as `undefined` — and, as the note above says, losing it is silent: the
                    // call happens, something comes back, and only `this` is wrong.
                    Expression::ComputedMemberExpression(member) => {
                        let object = self.expression(&member.object);
                        let (object, key) = self.computed_key_after(object, &member.expression);
                        let method = self.emit(Type::Unknown, Op::ComputedLoad { object, key });
                        (
                            self.method_before_arguments(method, &call.arguments),
                            object,
                        )
                    }
                    // `this.#m()` is a method call too, so it passes its receiver — otherwise a
                    // private method that calls another (`this.#a()` inside `#b`) would run with
                    // `this` undefined (D-274, D-417).
                    Expression::PrivateFieldExpression(member) => {
                        let object = self.expression(&member.object);
                        let method = self.private_get(object, &member.field);
                        (method, object)
                    }
                    // `f()` inside a `with` body whose object has `f` calls it with the object as
                    // `this`; the resolved target is the object, or `undefined` (D-405).
                    Expression::Identifier(identifier) if !self.with_scopes.is_empty() => {
                        let name = identifier.name.as_str();
                        let target = self.with_reference(name);
                        let callee = self.name_get(name, target);
                        let this_value = self.with_call_this(target);
                        (callee, this_value)
                    }
                    other => {
                        let callee = self.expression(other);
                        // A plain call passes `undefined` explicitly rather than omitting a
                        // receiver, because the two are the same thing in the language.
                        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                        (callee, undefined)
                    }
                };
                // A spread argument (`f(...xs)`) makes the count dynamic, so the arguments are
                // gathered into an array and the call goes through `crisol_apply` (D-250). A call
                // with none stays a fixed-operand `Op::Call` and costs exactly what it did before.
                let spread = call
                    .arguments
                    .iter()
                    .any(|argument| matches!(argument, oxc_ast::ast::Argument::SpreadElement(_)));
                // A `yield` among the arguments (fixed-arity only) leaves the callee, the receiver,
                // and any earlier argument live across the suspension — so each is spilled to a
                // generator local before the `yield` and read back after (D-276). `value_expression`
                // lowers a plain `yield`/`await` argument; a nested one recurses into its own
                // handler, which spills for itself. A spread with a `yield` stays refused.
                if !spread
                    && self.scope().generator.is_some()
                    && call.arguments.iter().any(|argument| {
                        argument
                            .as_expression()
                            .is_some_and(|expression| self.expression_may_yield(expression))
                    })
                {
                    let callee_slot = self.spill(callee);
                    let this_slot = self.spill(this_value);
                    let mut arg_slots = Vec::with_capacity(call.arguments.len());
                    for argument in &call.arguments {
                        if let Some(expression) = argument.as_expression() {
                            let value = self.value_expression(expression);
                            arg_slots.push(self.spill(value));
                        }
                    }
                    let callee = self.reload(callee_slot);
                    let this_value = self.reload(this_slot);
                    let args: Vec<ValueId> =
                        arg_slots.iter().map(|slot| self.reload(*slot)).collect();
                    let result = self.emit(
                        Type::Unknown,
                        Op::Call {
                            callee,
                            this_value,
                            args,
                        },
                    );
                    return self.propagate(result);
                }
                // A `yield` in a *spread* call's arguments — the source `f(...(yield xs))` or a
                // plain argument beside a spread — keeps the callee, the receiver, and the array
                // being gathered alive across the suspension, each spilled to a generator local and
                // read back (D-283). The array is extended one argument at a time, reloaded around
                // each `yield`, exactly as the array literal does (D-277).
                if spread
                    && self.scope().generator.is_some()
                    && call.arguments.iter().any(|argument| match argument {
                        oxc_ast::ast::Argument::SpreadElement(element) => {
                            self.expression_may_yield(&element.argument)
                        }
                        other => other
                            .as_expression()
                            .is_some_and(|expression| self.expression_may_yield(expression)),
                    })
                {
                    let callee_slot = self.spill(callee);
                    let this_slot = self.spill(this_value);
                    let array = self.emit(
                        Type::Object(None),
                        Op::CreateArray {
                            elements: Vec::new(),
                        },
                    );
                    let array_slot = self.spill(array);
                    for argument in &call.arguments {
                        if let oxc_ast::ast::Argument::SpreadElement(element) = argument {
                            let value = self.value_expression(&element.argument);
                            let array = self.reload(array_slot);
                            let extended = self.emit(
                                Type::Undefined,
                                Op::ArrayExtend {
                                    array,
                                    value,
                                    spread: true,
                                },
                            );
                            self.propagate(extended);
                        } else if let Some(expression) = argument.as_expression() {
                            let value = self.value_expression(expression);
                            let array = self.reload(array_slot);
                            self.emit_effect(Op::ArrayExtend {
                                array,
                                value,
                                spread: false,
                            });
                        }
                    }
                    let callee = self.reload(callee_slot);
                    let this_value = self.reload(this_slot);
                    let array = self.reload(array_slot);
                    let result = self.emit(
                        Type::Unknown,
                        Op::CallSpread {
                            callee,
                            this_value,
                            arguments: array,
                        },
                    );
                    return self.propagate(result);
                }
                let result = if spread {
                    let array = self.emit(
                        Type::Object(None),
                        Op::CreateArray {
                            elements: Vec::new(),
                        },
                    );
                    for argument in &call.arguments {
                        if let oxc_ast::ast::Argument::SpreadElement(element) = argument {
                            let value = self.expression(&element.argument);
                            let extended = self.emit(
                                Type::Undefined,
                                Op::ArrayExtend {
                                    array,
                                    value,
                                    spread: true,
                                },
                            );
                            self.propagate(extended);
                        } else if let Some(expression) = argument.as_expression() {
                            let value = self.expression(expression);
                            self.emit_effect(Op::ArrayExtend {
                                array,
                                value,
                                spread: false,
                            });
                        }
                    }
                    // `super(...xs)` forwards this frame's `new.target`, exactly as the
                    // non-spread `super(args)` below does.
                    if matches!(call.callee, Expression::Super(_)) {
                        let new_target = match self.new_target_slot() {
                            Some(slot) => self.read(slot),
                            None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
                        };
                        let callee = self.require_super_constructor(callee);
                        self.emit(
                            Type::Unknown,
                            Op::SuperCallSpread {
                                callee,
                                this_value,
                                new_target,
                                arguments: array,
                            },
                        )
                    } else {
                        self.emit(
                            Type::Unknown,
                            Op::CallSpread {
                                callee,
                                this_value,
                                arguments: array,
                            },
                        )
                    }
                } else {
                    let mut args = Vec::with_capacity(call.arguments.len());
                    for argument in &call.arguments {
                        if let Some(expression) = argument.as_expression() {
                            args.push(self.expression(expression));
                        }
                    }
                    // `super(args)` forwards this frame's own `new.target`, so a base constructor
                    // reached through it sees the derived class that was `new`ed rather than
                    // `undefined` (D-284). Every other call passes the `undefined` a plain call does.
                    if matches!(call.callee, Expression::Super(_)) {
                        let new_target = match self.new_target_slot() {
                            Some(slot) => self.read(slot),
                            None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
                        };
                        let callee = self.require_super_constructor(callee);
                        self.emit(
                            Type::Unknown,
                            Op::SuperCall {
                                callee,
                                this_value,
                                new_target,
                                args,
                            },
                        )
                    } else {
                        self.emit(
                            Type::Unknown,
                            Op::Call {
                                callee,
                                this_value,
                                args,
                            },
                        )
                    }
                };
                let value = self.propagate(result);
                // **`super(...)` binds `this`** to what it evaluates to — the receiver, or the object
                // the parent constructor returned instead (D-375).
                if matches!(call.callee, Expression::Super(_)) {
                    // A second `super()` is a `ReferenceError`, once the parent has run (D-430).
                    self.bind_derived_this(value);
                    let this_slot = self.slot("this");
                    self.write(this_slot, value);
                }
                value
            }
            Expression::ObjectExpression(object) => self.object(object),
            // A named function expression whose body refers to its own name binds that name to
            // itself, in an environment between the enclosing scope and the function (D-408): a
            // fresh cell the function captures, filled once the closure exists, immutable, and gone
            // again after the expression — so it neither leaks nor clobbers an enclosing binding.
            Expression::FunctionExpression(function)
                if !std::mem::take(&mut self.dynamic_function)
                    && function
                        .id
                        .as_ref()
                        .is_some_and(|id| function_mentions(function, id.name.as_str())) =>
            {
                let name = function
                    .id
                    .as_ref()
                    .map(|id| id.name.to_string())
                    .unwrap_or_default();
                let previous = self.scope().slots.get(&name).copied();
                let slot = {
                    let scope = self.scope_mut();
                    let fresh = scope.next_slot;
                    scope.next_slot += 1;
                    scope.slots.insert(name.clone(), fresh);
                    fresh
                };
                if let Some(generator) = self.scope_mut().generator.as_mut() {
                    generator.locals.insert(slot, format!("$g_{name}#{slot}"));
                }
                // Always a cell: the closure captures the binding before the binding holds it.
                // **Only while the expression is lowered** (D-479): `shared` is by name and the
                // escape pass now decides it per binding, so leaving the name in it made a later
                // enclosing binding of the same name — a generator's parameter read after the
                // expression, its slot never a cell — be read as one.
                let newly_shared = self.shared.insert(name.clone());
                self.make_cell(slot);
                let function_index = self.scope().function;
                self.immutable
                    .insert((function_index, slot), Immutable::FunctionName);
                let closure = self.anonymous_function_expression(function, &name);
                self.write(slot, closure);
                if newly_shared {
                    self.shared.remove(&name);
                }
                match previous {
                    Some(previous) => {
                        self.scope_mut().slots.insert(name, previous);
                    }
                    None => {
                        self.scope_mut().slots.remove(&name);
                    }
                }
                closure
            }
            Expression::FunctionExpression(function) => {
                let name = function
                    .id
                    .as_ref()
                    .map_or_else(|| "anonymous".to_owned(), |id| id.name.to_string());
                self.anonymous_function_expression(function, &name)
            }
            Expression::ArrowFunctionExpression(arrow) => {
                // A concise body — `x => x + 1` — and a block body are distinct shapes in the
                // AST, so the distinction is read off the type rather than reconstructed from
                // a boolean plus a guess at the single statement inside.
                let (block, expression) = match (arrow.get_expression(), arrow.get_function_body())
                {
                    (Some(expression), _) => (None, Some(expression)),
                    (None, Some(body)) => (Some(body), None),
                    (None, None) => {
                        self.note("arrow with no body", arrow.span.start);
                        return self.placeholder();
                    }
                };
                self.pending_source = Some((arrow.span.start, arrow.span.end));
                let (id, names) = if arrow.r#async {
                    // An async arrow is an async function with lexical `this`: the generator
                    // machinery (so `await` works), `binds_this: false` (so a `this` inside resolves
                    // outward and is captured, exactly as a plain arrow's), and never a generator —
                    // there is no `async *` arrow (D-291).
                    self.lower_generator(
                        "arrow",
                        &arrow.params,
                        block,
                        expression,
                        true,
                        false,
                        false,
                    )
                } else {
                    self.lower_function("arrow", &arrow.params, block, expression, false, &[])
                };
                // An arrow has no `[[Construct]]` (D-428); an async one is marked as async.
                self.non_constructors.insert(id.0);
                self.close_over(id, &names)
            }
            Expression::NewExpression(new) => {
                if let Some(value) = self.precompiled_dynamic(&new.callee, &new.arguments, true) {
                    return value;
                }
                // The callee is evaluated first, with nothing live: `new (await C)` suspends there.
                let callee = self.value_expression(&new.callee);
                let spread = new
                    .arguments
                    .iter()
                    .any(|argument| matches!(argument, oxc_ast::ast::Argument::SpreadElement(_)));
                if spread {
                    // `new F(...xs)` gathers its arguments into an array — as a spread call does —
                    // and constructs through `Reflect.construct(F, array)`, whose default new-target
                    // is the target, which is what `new` uses (D-264). (This reads the `Reflect`
                    // global, so replacing it is observed — a narrow deviation noted rather than a
                    // new IR op for a rare form.)
                    let array = self.emit(
                        Type::Object(None),
                        Op::CreateArray {
                            elements: Vec::new(),
                        },
                    );
                    for argument in &new.arguments {
                        if let oxc_ast::ast::Argument::SpreadElement(element) = argument {
                            let value = self.expression(&element.argument);
                            let extended = self.emit(
                                Type::Undefined,
                                Op::ArrayExtend {
                                    array,
                                    value,
                                    spread: true,
                                },
                            );
                            self.propagate(extended);
                        } else if let Some(expression) = argument.as_expression() {
                            let value = self.expression(expression);
                            self.emit_effect(Op::ArrayExtend {
                                array,
                                value,
                                spread: false,
                            });
                        }
                    }
                    let reflect = self.emit(
                        Type::Unknown,
                        Op::GlobalLoad {
                            name: PropertyKey::new("Reflect"),
                        },
                    );
                    let reflect = self.propagate(reflect);
                    let construct = self.emit(
                        Type::Unknown,
                        Op::PropertyLoad {
                            object: reflect,
                            key: PropertyKey::new("construct"),
                        },
                    );
                    let construct = self.propagate(construct);
                    let result = self.emit(
                        Type::Object(None),
                        Op::Call {
                            callee: construct,
                            this_value: reflect,
                            args: vec![callee, array],
                        },
                    );
                    return self.propagate(result);
                }
                // A `yield` among the arguments (fixed-arity) needs the callee and any earlier
                // argument to survive the suspension, so each is spilled and read back, exactly as a
                // call does (D-281). A spread with a `yield` stays refused.
                if self.scope().generator.is_some()
                    && new.arguments.iter().any(|argument| {
                        argument
                            .as_expression()
                            .is_some_and(|expression| self.expression_may_yield(expression))
                    })
                {
                    let callee_slot = self.spill(callee);
                    let mut arg_slots = Vec::with_capacity(new.arguments.len());
                    for argument in &new.arguments {
                        if let Some(expression) = argument.as_expression() {
                            let value = self.value_expression(expression);
                            arg_slots.push(self.spill(value));
                        }
                    }
                    let callee = self.reload(callee_slot);
                    let args: Vec<ValueId> =
                        arg_slots.iter().map(|slot| self.reload(*slot)).collect();
                    let result = self.emit(Type::Object(None), Op::Construct { callee, args });
                    return self.propagate(result);
                }
                let mut args = Vec::with_capacity(new.arguments.len());
                for argument in &new.arguments {
                    if let Some(expression) = argument.as_expression() {
                        args.push(self.expression(expression));
                    }
                }
                let result = self.emit(Type::Object(None), Op::Construct { callee, args });
                self.propagate(result)
            }
            Expression::ClassExpression(class) => {
                // An anonymous class's `.name` is empty unless a binding names it (D-407).
                let name = class
                    .id
                    .as_ref()
                    .map_or_else(String::new, |id| id.name.to_string());
                // An expression's inner name is scoped to the body, so it never reuses a slot the
                // surrounding scope already holds — a fresh one, always (D-273).
                self.class(class, &name, None, true)
            }
            // In a generator body the `this` slot is the generator's frame, and in a derived
            // constructor `this` is unbound until `super()` (D-430) — `this_value` knows both.
            Expression::ThisExpression(_) => self.this_value(),
            // A `yield` (or `await`) anywhere in an expression: whatever the surrounding expression
            // computed before it and still needs after is an SSA value the resume no longer
            // dominates, and `suspend::spill_across_suspensions` parks exactly those on the
            // generator frame once the body is lowered (D-432).
            Expression::YieldExpression(_) | Expression::AwaitExpression(_)
                if self.scope().generator.is_some()
                    && (matches!(expression, Expression::YieldExpression(_))
                        || self.is_plain_await(expression)) =>
            {
                self.value_expression(expression)
            }
            Expression::YieldExpression(yield_expression) => {
                self.note("yield outside a generator", yield_expression.span.start);
                self.placeholder()
            }
            Expression::UnaryExpression(unary) => self.unary(unary),
            Expression::TemplateLiteral(template) => self.template(template),
            Expression::RegExpLiteral(literal) => {
                // The pattern is compiled when the literal is evaluated, so an invalid one
                // raises a `SyntaxError` there rather than inside whatever later called `test`.
                let source = literal.regex.pattern.text.to_string();
                let escaped = self.escaped(&source);
                let regexp = self.emit(
                    Type::Object(None),
                    Op::CreateRegExp {
                        source,
                        flags: literal.regex.flags.to_string(),
                        escaped,
                    },
                );
                self.propagate(regexp)
            }
            Expression::LogicalExpression(logical) => self.logical(logical),
            Expression::ConditionalExpression(conditional) => self.conditional(conditional),
            Expression::ArrayExpression(array) => {
                // **A long literal of constants is one runtime call over a table** (D-449): no IR,
                // no machine code and no safepoint per element, so a generated data table costs a
                // few bytes of data per element to compile. A short one keeps the inline build.
                let mut count = 0;
                if let Some(elements) = self.constant_table(array, &mut count)
                    && count >= LITERAL_RUN
                {
                    return self.emit(Type::Object(None), Op::CreateConstantArray { elements });
                }
                // A `yield` among the elements needs the array being built, and every element
                // already in it, to survive the suspension — so the array is kept in a
                // generator-local slot and extended one element at a time, reloaded around each
                // `yield` (D-276). The value just computed is appended before the next element runs,
                // so it never crosses a later suspension. A hole stays refused.
                if self.scope().generator.is_some()
                    && array.elements.iter().any(|element| match element {
                        ArrayExpressionElement::SpreadElement(spread) => {
                            self.expression_may_yield(&spread.argument)
                        }
                        ArrayExpressionElement::Elision(_) => false,
                        other => other
                            .as_expression()
                            .is_some_and(|expression| self.expression_may_yield(expression)),
                    })
                {
                    let created = self.emit(
                        Type::Object(None),
                        Op::CreateArray {
                            elements: Vec::new(),
                        },
                    );
                    let array_slot = self.spill(created);
                    for element in &array.elements {
                        match element {
                            ArrayExpressionElement::SpreadElement(spread) => {
                                let value = self.value_expression(&spread.argument);
                                let array = self.reload(array_slot);
                                let extended = self.emit(
                                    Type::Undefined,
                                    Op::ArrayExtend {
                                        array,
                                        value,
                                        spread: true,
                                    },
                                );
                                self.propagate(extended);
                            }
                            ArrayExpressionElement::Elision(_) => {
                                // A hole — appended as the hole marker so the array stays sparse
                                // (D-282).
                                let empty = self.emit(Type::Undefined, Op::Const(Constant::Empty));
                                let array = self.reload(array_slot);
                                self.emit_effect(Op::ArrayExtend {
                                    array,
                                    value: empty,
                                    spread: false,
                                });
                            }
                            other => {
                                let Some(expression) = other.as_expression() else {
                                    continue;
                                };
                                let value = self.value_expression(expression);
                                let array = self.reload(array_slot);
                                self.emit_effect(Op::ArrayExtend {
                                    array,
                                    value,
                                    spread: false,
                                });
                            }
                        }
                    }
                    return self.reload(array_slot);
                }
                let mut elements = Vec::with_capacity(array.elements.len());
                // **The leading run is built in one go and the rest is appended.** An array
                // with no spread costs exactly what it did before — one `CreateArray` — and
                // only what follows a spread pays for being appended one piece at a time.
                // `result` is `Some` exactly once a spread (or a later hole) has forced the array
                // into existence, which is the one bit of state the elements after it need.
                let mut result = None;
                // The index the next element is defined at, while no spread has made it unknown.
                let mut next: Option<u32> = None;
                let spreads = array
                    .elements
                    .iter()
                    .any(|element| matches!(element, ArrayExpressionElement::SpreadElement(_)));
                for element in &array.elements {
                    // **A long literal is stored element by element past its first `LITERAL_RUN`**
                    // (D-449). Every element held for one `CreateArray` is an SSA value live across
                    // each later element's allocations, and each is a stack-map entry at every one
                    // of those safepoints — quadratic in the literal's length, which a 65,536-element
                    // table took past 11 GB of compiler. Stored at its index as soon as it is made,
                    // an element is held by nothing, so at most `LITERAL_RUN` values ever are.
                    if result.is_none() && elements.len() >= LITERAL_RUN {
                        next = u32::try_from(elements.len()).ok();
                        let mut run = std::mem::take(&mut elements);
                        // With no spread the final length is known, so the array is made at it,
                        // the rest holes — which a fresh array already is, and the backend does not
                        // write — and the elements after are stored in place rather than each
                        // growing the store: the cost `CreateArray`'s own elements have.
                        if !spreads {
                            let empty = self.emit(Type::Undefined, Op::Const(Constant::Empty));
                            run.resize(array.elements.len(), empty);
                        }
                        result =
                            Some(self.emit(Type::Object(None), Op::CreateArray { elements: run }));
                    }
                    match element {
                        ArrayExpressionElement::SpreadElement(spread) => {
                            next = None;
                            let array = *result.get_or_insert_with(|| {
                                self.emit(
                                    Type::Object(None),
                                    Op::CreateArray {
                                        elements: std::mem::take(&mut elements),
                                    },
                                )
                            });
                            let value = self.expression(&spread.argument);
                            let extended = self.emit(
                                Type::Undefined,
                                Op::ArrayExtend {
                                    array,
                                    value,
                                    spread: true,
                                },
                            );
                            self.propagate(extended);
                        }
                        // A hole in `[1, , 3]` — the hole marker, so the array stays sparse: it reads
                        // back as `undefined` but `in` and the hole-skipping methods tell it apart
                        // from a stored `undefined` (D-282, which the runtime now represents). An
                        // array made at its final length already has it.
                        ArrayExpressionElement::Elision(_) => match (result, next) {
                            (Some(_), Some(index)) if !spreads => next = index.checked_add(1),
                            _ => {
                                let empty = self.emit(Type::Undefined, Op::Const(Constant::Empty));
                                self.literal_element(result, &mut next, &mut elements, empty);
                            }
                        },
                        other => {
                            let Some(expression) = other.as_expression() else {
                                continue;
                            };
                            let value = self.expression(expression);
                            self.literal_element(result, &mut next, &mut elements, value);
                        }
                    }
                }
                result
                    .unwrap_or_else(|| self.emit(Type::Object(None), Op::CreateArray { elements }))
            }
            Expression::ComputedMemberExpression(member) => {
                if matches!(member.object, Expression::Super(_)) {
                    let reference = self.super_reference(&SuperKey::Computed(&member.expression));
                    return self.super_get(reference);
                }
                let object = self.expression(&member.object);
                let (object, key) = self.computed_key_after(object, &member.expression);
                let value = self.emit(Type::Unknown, Op::ComputedLoad { object, key });
                self.propagate(value)
            }
            Expression::UpdateExpression(update) => self.update(update, false),
            Expression::ParenthesizedExpression(inner) => self.expression(&inner.expression),
            Expression::ChainExpression(chain) => self.chain(chain),
            // `(a, b, c)` — evaluate each for its effects, answer the last (D-268).
            Expression::SequenceExpression(sequence) => {
                let mut result = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                for expression in &sequence.expressions {
                    result = self.expression(expression);
                }
                result
            }
            Expression::TaggedTemplateExpression(tagged) => self.tagged_template(tagged),
            // `obj.#x` — `PrivateGet` under the class's private name for `#x` (D-417).
            Expression::PrivateFieldExpression(member) => {
                let object = self.expression(&member.object);
                self.private_get(object, &member.field)
            }
            // `new.target`: the constructor for a `new` call, `undefined` otherwise. A generator or
            // async body can never be constructed, so it is `undefined` there; the top level has no
            // function to own it, likewise `undefined`. Elsewhere it reads the slot the backend
            // fills from the third incoming argument, which an arrow captures from its enclosing
            // function (D-279).
            Expression::NewTarget(_) => {
                // A field initialiser is evaluated as a method of its own: `new.target` there (or
                // in an arrow or `eval` inside it) is `undefined`, though crisol runs it inside the
                // constructor (D-430).
                if self.scope().generator.is_some() || self.eval_permits.in_field {
                    self.emit(Type::Undefined, Op::Const(Constant::Undefined))
                } else {
                    match self.new_target_slot() {
                        Some(slot) => self.read(slot),
                        None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
                    }
                }
            }
            // `import(specifier [, options])` and `import.meta` (D-411).
            Expression::ImportExpression(import) => self.dynamic_import(import),
            Expression::ImportMeta(meta) => self.import_meta(meta.span.start),
            // `#x in obj` — the ergonomic brand check (D-417). Nothing is live before the right
            // side, so it may suspend: `#x in (yield)`, `#x in await v` (D-423).
            Expression::PrivateInExpression(expression) => {
                let object = self.value_expression(&expression.right);
                self.private_in(&expression.left, object)
            }
            other => {
                self.note(expression_kind(other), 0);
                self.placeholder()
            }
        }
    }

    /// Evaluates a binary operator's two operands, left then right, spilling the left across the
    /// right when the right can suspend — `a + (yield b)` must keep `a` while the `yield` returns,
    /// and a plain `yield` in either position is lowered rather than refused (D-276).
    fn binary_operands(
        &mut self,
        left: &Expression<'_>,
        right: &Expression<'_>,
    ) -> (ValueId, ValueId) {
        if self.scope().generator.is_some() && self.expression_may_yield(right) {
            let left_value = self.value_expression(left);
            let left_slot = self.spill(left_value);
            let right_value = self.value_expression(right);
            let left_value = self.reload(left_slot);
            return (left_value, right_value);
        }
        let left_value = self.value_expression(left);
        let right_value = self.value_expression(right);
        (left_value, right_value)
    }

    fn binary(&mut self, binary: &BinaryExpression<'_>) -> ValueId {
        let op = match binary.operator {
            BinaryOperator::StrictEquality => CompareOp::StrictEqual,
            BinaryOperator::StrictInequality => CompareOp::StrictNotEqual,
            BinaryOperator::LessThan => CompareOp::Less,
            BinaryOperator::LessEqualThan => CompareOp::LessEqual,
            BinaryOperator::GreaterThan => CompareOp::Greater,
            BinaryOperator::GreaterEqualThan => CompareOp::GreaterEqual,
            other => return self.arithmetic(binary, other),
        };
        let (left, right) = self.binary_operands(&binary.left, &binary.right);
        let both_numbers =
            self.type_of(left) == Type::Number && self.type_of(right) == Type::Number;
        let result = self.emit(Type::Bool, Op::Compare { op, left, right });
        // **`<` and its kin can raise** unless both operands are proven Numbers: `ToPrimitive` runs
        // user code, and a symbol meeting `ToNumeric` is a `TypeError`. The numeric case stays a
        // plain instruction with no unwind branch.
        let relational = matches!(
            op,
            CompareOp::Less | CompareOp::LessEqual | CompareOp::Greater | CompareOp::GreaterEqual
        );
        if relational && !both_numbers {
            return self.propagate(result);
        }
        result
    }

    /// The operators that produce a value rather than a boolean.
    fn arithmetic(&mut self, binary: &BinaryExpression<'_>, operator: BinaryOperator) -> ValueId {
        let op = match operator {
            BinaryOperator::Addition => BinaryOp::Add,
            BinaryOperator::Subtraction => BinaryOp::Subtract,
            BinaryOperator::Multiplication => BinaryOp::Multiply,
            BinaryOperator::Division => BinaryOp::Divide,
            BinaryOperator::Remainder => BinaryOp::Remainder,
            BinaryOperator::Exponential => BinaryOp::Exponent,
            BinaryOperator::BitwiseAnd => BinaryOp::BitAnd,
            BinaryOperator::BitwiseOR => BinaryOp::BitOr,
            BinaryOperator::BitwiseXOR => BinaryOp::BitXor,
            BinaryOperator::ShiftLeft => BinaryOp::ShiftLeft,
            BinaryOperator::ShiftRight => BinaryOp::ShiftRight,
            BinaryOperator::ShiftRightZeroFill => BinaryOp::UnsignedShiftRight,
            BinaryOperator::Instanceof => BinaryOp::InstanceOf,
            BinaryOperator::Equality => BinaryOp::LooseEqual,
            BinaryOperator::Inequality => BinaryOp::LooseNotEqual,
            BinaryOperator::In => BinaryOp::In,
            _ => {
                self.note(
                    &format!("binary operator {}", operator.as_str()),
                    binary.span.start,
                );
                return self.placeholder();
            }
        };
        let (left, right) = self.binary_operands(&binary.left, &binary.right);
        // **A result is a Number only when both operands are provably Numbers.** Then it cannot be
        // a BigInt or a string, so codegen may inline it and the collector need not root it. With
        // anything else an operand could be a BigInt — and every arithmetic operator on two
        // BigInts *produces* one (D-248), a heap reference the collector has to see — so the result
        // is `Unknown` and gets rooted. Typing it `Number` unconditionally, as this once did, left
        // a BigInt result invisible to the collector and freed under GC stress.
        let both_numbers =
            self.type_of(left) == Type::Number && self.type_of(right) == Type::Number;
        let ty = if op.is_always_boolean() {
            Type::Bool
        } else if both_numbers {
            // `+` included (D-462): on two proven Numbers it can neither concatenate nor meet a
            // BigInt, so its result is a Number too, and codegen makes it one `fadd`. With any
            // other operand it may concatenate or add BigInts, and stays `Unknown` below.
            Type::Number
        } else {
            Type::Unknown
        };
        let result = self.emit(ty, Op::Binary { op, left, right });
        // **`in` can always raise**, so it always checks — and so can `instanceof`, whose walk
        // asks a proxy's `getPrototypeOf` trap.
        if matches!(op, BinaryOp::In | BinaryOp::InstanceOf) {
            return self.propagate(result);
        }
        // `==` converts an object operand with `ToPrimitive`, whose `valueOf` may throw; two proven
        // Numbers cannot.
        if matches!(op, BinaryOp::LooseEqual | BinaryOp::LooseNotEqual) && !both_numbers {
            return self.propagate(result);
        }
        // A BigInt operator raises on a type mismatch (`1n + 1`), a zero divisor (`1n / 0n`) or an
        // unsigned right shift. It cannot when both operands are proven Numbers — then `ty` is
        // `Number` — so the common numeric path stays a plain instruction with no unwind branch,
        // and only the `Unknown` case pays for the check.
        let arithmetic = matches!(
            op,
            BinaryOp::Add
                | BinaryOp::Subtract
                | BinaryOp::Multiply
                | BinaryOp::Divide
                | BinaryOp::Remainder
                | BinaryOp::Exponent
                | BinaryOp::BitAnd
                | BinaryOp::BitOr
                | BinaryOp::BitXor
                | BinaryOp::ShiftLeft
                | BinaryOp::ShiftRight
                | BinaryOp::UnsignedShiftRight
        );
        if arithmetic && ty == Type::Unknown {
            return self.propagate(result);
        }
        result
    }

    fn unary(&mut self, unary: &UnaryExpression<'_>) -> ValueId {
        let (op, ty) = match unary.operator {
            UnaryOperator::UnaryNegation => {
                let operand = self.value_expression(&unary.argument);
                // `-x` is a Number when `x` is one; on a BigInt it stays a BigInt — a reference
                // the collector must see — so an unproven operand yields `Unknown`, which roots it.
                let ty = if self.type_of(operand) == Type::Number {
                    Type::Number
                } else {
                    Type::Unknown
                };
                let negated = self.emit(
                    ty,
                    Op::Unary {
                        op: UnaryOp::Negate,
                        operand,
                    },
                );
                // An unproven operand may be an object whose `valueOf` throws, or a symbol.
                return if ty == Type::Number {
                    negated
                } else {
                    self.propagate(negated)
                };
            }
            // `+` is always a Number: on a BigInt it throws, and the exception signal is a
            // singleton that needs no rooting, so `Number` stays sound.
            UnaryOperator::UnaryPlus => (UnaryOp::ToNumber, Type::Number),
            // `!` is `ToBoolean` inverted, so it always produces a boolean and never fails.
            UnaryOperator::LogicalNot => (UnaryOp::Not, Type::Bool),
            // `~x` is a Number when `x` is one; on a BigInt it is a BigInt, so an unproven operand
            // yields `Unknown`, and may throw (an object's `valueOf`, a symbol).
            UnaryOperator::BitwiseNot => {
                let operand = self.value_expression(&unary.argument);
                let numeric = self.type_of(operand) == Type::Number;
                let ty = if numeric { Type::Number } else { Type::Unknown };
                let inverted = self.emit(
                    ty,
                    Op::Unary {
                        op: UnaryOp::BitNot,
                        operand,
                    },
                );
                return if numeric {
                    inverted
                } else {
                    self.propagate(inverted)
                };
            }
            // `typeof` produces one of a fixed set of strings, and is the only operator that
            // does not throw on an undeclared identifier.
            // **`typeof` is the one operator that does not throw on an undeclared name.** The
            // comment here said so long before the code did: the operand went through the
            // ordinary global load, which raises, so `typeof nothing` was a `ReferenceError`
            // instead of the string `"undefined"`.
            UnaryOperator::Typeof => {
                // `typeof (x)` asks about the reference `x` just as `typeof x` does (D-432).
                let mut bare = &unary.argument;
                while let Expression::ParenthesizedExpression(inner) = bare {
                    bare = &inner.expression;
                }
                // `typeof x` inside a `with` body: the object's property when it has the name, and
                // otherwise the ordinary answer — `"undefined"` for a missing global (D-405).
                if let Expression::Identifier(identifier) = bare
                    && let Some(target) = self.with_reference(identifier.name.as_str())
                {
                    let name = identifier.name.as_str();
                    let value = self.with_split(
                        target,
                        |me, object| {
                            let value = me.emit(
                                Type::Unknown,
                                Op::PropertyLoad {
                                    object,
                                    key: PropertyKey::new(name),
                                },
                            );
                            me.propagate(value)
                        },
                        |me| {
                            if me.resolves(name)
                                || me.imported(name)
                                || (name == "arguments" && !me.binds_arguments.is_empty())
                            {
                                me.identifier_value(name)
                            } else {
                                me.emit(
                                    Type::Unknown,
                                    Op::GlobalLoadOptional {
                                        name: PropertyKey::new(name),
                                    },
                                )
                            }
                        },
                    );
                    return self.emit(
                        Type::String,
                        Op::Unary {
                            op: UnaryOp::TypeOf,
                            operand: value,
                        },
                    );
                }
                // `typeof arguments` in a function names its (lazily bound) `arguments` object
                // even when nothing else mentions it (D-447).
                if let Expression::Identifier(identifier) = bare
                    && !self.resolves(identifier.name.as_str())
                    && !self.imported(identifier.name.as_str())
                    && !(identifier.name == "arguments" && !self.binds_arguments.is_empty())
                {
                    let name = PropertyKey::new(identifier.name.as_str());
                    let value = self.emit(Type::Unknown, Op::GlobalLoadOptional { name });
                    return self.emit(
                        Type::String,
                        Op::Unary {
                            op: UnaryOp::TypeOf,
                            operand: value,
                        },
                    );
                }
                (UnaryOp::TypeOf, Type::String)
            }
            UnaryOperator::Void => (UnaryOp::Void, Type::Undefined),
            UnaryOperator::Delete => return self.delete(unary),
        };
        let operand = self.value_expression(&unary.argument);
        let result = self.emit(ty, Op::Unary { op, operand });
        // `+x` raises a `TypeError` on a BigInt — the one coercion the language forbids. A proven
        // Number cannot, so only the unproven case checks.
        if matches!(op, UnaryOp::ToNumber) && self.type_of(operand) != Type::Number {
            return self.propagate(result);
        }
        result
    }

    /// `&&`, `||` and `??`, which are **control flow rather than operators**.
    ///
    /// `a && b` must not evaluate `b` when `a` is falsy. Lowering them as a two-operand
    /// instruction would evaluate both, which changes what the program *does* — a side effect
    /// in `b` would run when the source says it must not. So each becomes a branch, and the
    /// result travels through a slot.
    ///
    /// **`??` is not `||`.** It tests for `null` or `undefined`, not falsiness, so `0 ?? 1` is
    /// `0` where `0 || 1` is `1`. Treating them alike is the bug that made `??` worth adding to
    /// the language in the first place.
    fn logical(&mut self, logical: &LogicalExpression<'_>) -> ValueId {
        let slot = self.temporary();
        // `value_expression` for both sides, so a `yield` in either lowers (D-276). No spill: the
        // left is consumed by the branch before any suspension, and when the right is evaluated its
        // `yield` resumes and overwrites `slot` before the join reads it — so nothing of this
        // expression is live across a suspension. The short-circuit path has no `yield` at all.
        let left = self.value_expression(&logical.left);
        self.emit_effect(Op::Store { slot, value: left });

        let right_block = self.new_block();
        let join = self.new_block();

        let condition = match logical.operator {
            // Truthiness of the left operand decides, in opposite directions.
            LogicalOperator::And | LogicalOperator::Or => left,
            // Nullishness, which needs an explicit comparison rather than the value itself.
            LogicalOperator::Coalesce => self.is_nullish(left),
        };
        let (then_block, else_block) = match logical.operator {
            // `a && b`: evaluate `b` only when `a` is truthy.
            LogicalOperator::And => (right_block, join),
            // `a || b`: evaluate `b` only when `a` is falsy.
            LogicalOperator::Or => (join, right_block),
            // `a ?? b`: evaluate `b` only when `a` is nullish.
            LogicalOperator::Coalesce => (right_block, join),
        };
        self.terminate(Terminator::Branch {
            condition,
            then_block,
            then_args: Vec::new(),
            else_block,
            else_args: Vec::new(),
        });

        self.switch_to(right_block);
        let right = self.value_expression(&logical.right);
        self.emit_effect(Op::Store { slot, value: right });
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });

        self.switch_to(join);
        self.emit(Type::Unknown, Op::Load { slot })
    }

    /// `a === null || a === undefined`, as `??` and `?.` need it — two bit compares in the
    /// generated code. Not `a == null`: the `[[IsHTMLDDA]]` object is loosely equal to `null` but is
    /// not nullish, so `document.all ?? x` keeps it (D-428).
    fn is_nullish(&mut self, value: ValueId) -> ValueId {
        self.emit(
            Type::Bool,
            Op::Unary {
                op: UnaryOp::IsNullish,
                operand: value,
            },
        )
    }

    /// `target op= rhs` — reads the target, combines it with the right side under `op`, stores the
    /// result and answers it (D-254). The target reference is evaluated once: `o[k()] += v` calls
    /// `k` a single time. The combine can throw (a BigInt mix, a getter), so its result propagates.
    fn compound_assignment(
        &mut self,
        assignment: &oxc_ast::ast::AssignmentExpression<'_>,
        binop: BinaryOp,
    ) -> ValueId {
        // `super.x += v`: one reference, read and then written for the same `this` (D-430).
        if let Some(key) = super_target(&assignment.left) {
            let reference = self.super_reference_for_update(&key);
            let current = self.super_get(reference);
            let spills = (self.scope().generator.is_some()
                && self.expression_may_yield(&assignment.right))
            .then(|| (self.spill_super(reference), self.spill(current)));
            let rhs = self.value_expression(&assignment.right);
            let (reference, current) = match spills {
                Some((reference, current)) => (self.reload_super(reference), self.reload(current)),
                None => (reference, current),
            };
            let combined = self.emit(
                Type::Unknown,
                Op::Binary {
                    op: binop,
                    left: current,
                    right: rhs,
                },
            );
            let combined = self.propagate(combined);
            self.super_put(reference, combined);
            return combined;
        }
        match &assignment.left {
            oxc_ast::ast::AssignmentTarget::AssignmentTargetIdentifier(identifier) => {
                let name = identifier.name.as_str();
                // Inside a `with` body: resolved once, read and written through what it found
                // (D-405). The current value is parked, as it may have to outlive a suspension.
                if let Some(target) = self.with_reference(name) {
                    let current = self.name_get(name, Some(target));
                    let parked = self.spill(current);
                    let rhs = self.value_expression(&assignment.right);
                    let current = self.reload(parked);
                    let combined = self.emit(
                        Type::Unknown,
                        Op::Binary {
                            op: binop,
                            left: current,
                            right: rhs,
                        },
                    );
                    let combined = self.propagate(combined);
                    self.name_put(name, Some(target), combined);
                    return combined;
                }
                // A strict assignment to an unbound name reads and writes the global (D-385).
                let slot = (!self.strict_unresolved(name)).then(|| self.slot(name));
                // A read in the dead zone throws, as any read of the binding does (D-432).
                let current = match slot {
                    Some(slot) => {
                        let current = self.read(slot);
                        self.check_tdz(name, current);
                        current
                    }
                    None => self.global_read(name),
                };
                // `s += await x` / `s += yield x`: the current value is live across the suspension
                // the right side contains, so it is spilled and read back — the same rule a binary
                // operand follows (D-289).
                let spilled = (self.scope().generator.is_some()
                    && self.expression_may_yield(&assignment.right))
                .then(|| self.spill(current));
                let rhs = self.value_expression(&assignment.right);
                let current = match spilled {
                    Some(slot) => self.reload(slot),
                    None => current,
                };
                let combined = self.emit(
                    Type::Unknown,
                    Op::Binary {
                        op: binop,
                        left: current,
                        right: rhs,
                    },
                );
                let combined = self.propagate(combined);
                match slot {
                    Some(_) if self.assignment_refused(name) => {}
                    Some(slot) => self.write(slot, combined),
                    None => self.global_store(name, combined),
                }
                combined
            }
            oxc_ast::ast::AssignmentTarget::StaticMemberExpression(member) => {
                let object = self.expression(&member.object);
                let current = self.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object,
                        key: PropertyKey::new(member.property.name.as_str()),
                    },
                );
                let current = self.propagate(current);
                // `o.x += await y`: the receiver and the loaded value are both live across the
                // suspension on the right, so both are spilled and read back (D-289).
                let spills = (self.scope().generator.is_some()
                    && self.expression_may_yield(&assignment.right))
                .then(|| (self.spill(object), self.spill(current)));
                let rhs = self.value_expression(&assignment.right);
                let (object, current) = match spills {
                    Some((object_slot, current_slot)) => {
                        (self.reload(object_slot), self.reload(current_slot))
                    }
                    None => (object, current),
                };
                let combined = self.emit(
                    Type::Unknown,
                    Op::Binary {
                        op: binop,
                        left: current,
                        right: rhs,
                    },
                );
                let combined = self.propagate(combined);
                let outcome = self.emit(
                    Type::Unknown,
                    Op::PropertyStore {
                        object,
                        key: PropertyKey::new(member.property.name.as_str()),
                        value: combined,
                        strict: self.strict,
                    },
                );
                self.propagate(outcome);
                combined
            }
            oxc_ast::ast::AssignmentTarget::ComputedMemberExpression(member) => {
                let object = self.expression(&member.object);
                let key = self.expression(&member.expression);
                let key = self.key_once(object, key);
                let current = self.emit(Type::Unknown, Op::ComputedLoad { object, key });
                let current = self.propagate(current);
                // `o[k] += await v`: receiver, key, and loaded value all survive the suspension on
                // the right (D-289).
                let spills = (self.scope().generator.is_some()
                    && self.expression_may_yield(&assignment.right))
                .then(|| (self.spill(object), self.spill(key), self.spill(current)));
                let rhs = self.value_expression(&assignment.right);
                let (object, key, current) = match spills {
                    Some((object_slot, key_slot, current_slot)) => (
                        self.reload(object_slot),
                        self.reload(key_slot),
                        self.reload(current_slot),
                    ),
                    None => (object, key, current),
                };
                let combined = self.emit(
                    Type::Unknown,
                    Op::Binary {
                        op: binop,
                        left: current,
                        right: rhs,
                    },
                );
                let combined = self.propagate(combined);
                let outcome = self.emit(
                    Type::Unknown,
                    Op::ComputedStore {
                        object,
                        key,
                        value: combined,
                        strict: self.strict,
                    },
                );
                self.propagate(outcome);
                combined
            }
            // `this.#x += y` — `PrivateGet`, combine, `PrivateSet` (D-417). The object is evaluated
            // once, so a side-effecting receiver runs a single time.
            oxc_ast::ast::AssignmentTarget::PrivateFieldExpression(member) => {
                let object = self.expression(&member.object);
                let current = self.private_get(object, &member.field);
                // `this.#x += await v`: receiver and loaded value survive the suspension (D-289).
                let spills = (self.scope().generator.is_some()
                    && self.expression_may_yield(&assignment.right))
                .then(|| (self.spill(object), self.spill(current)));
                let rhs = self.value_expression(&assignment.right);
                let (object, current) = match spills {
                    Some((object_slot, current_slot)) => {
                        (self.reload(object_slot), self.reload(current_slot))
                    }
                    None => (object, current),
                };
                let combined = self.emit(
                    Type::Unknown,
                    Op::Binary {
                        op: binop,
                        left: current,
                        right: rhs,
                    },
                );
                let combined = self.propagate(combined);
                self.private_set(object, &member.field, combined);
                combined
            }
            _ => {
                self.note("assignment target", assignment.span.start);
                self.value_expression(&assignment.right)
            }
        }
    }

    /// `x &&= y`, `x ||= y`, `x ??= y` — the right side is evaluated and stored only when the
    /// current value permits it (truthy, falsy, nullish), and the expression answers the final
    /// value (D-254). An identifier, member or private-field (D-423) target.
    fn logical_assignment(
        &mut self,
        assignment: &oxc_ast::ast::AssignmentExpression<'_>,
    ) -> ValueId {
        use oxc_ast::ast::AssignmentOperator as AsgOp;
        // The target is resolved once — the object and any computed key are evaluated a single time,
        // before the branch — so `o[k()] ||= v` runs `k` once whether or not it assigns (D-264).
        let target = match &assignment.left {
            left if let Some(key) = super_target(left) => {
                LogicalTarget::Super(self.super_reference_for_update(&key))
            }
            oxc_ast::ast::AssignmentTarget::AssignmentTargetIdentifier(identifier) => {
                let name = identifier.name.as_str();
                if let Some(target) = self.with_reference(name) {
                    LogicalTarget::With {
                        name: name.to_owned(),
                        target,
                    }
                } else if self.strict_unresolved(name) {
                    LogicalTarget::Global(name.to_owned())
                } else {
                    LogicalTarget::Slot(self.slot(name))
                }
            }
            oxc_ast::ast::AssignmentTarget::StaticMemberExpression(member) => {
                let object = self.expression(&member.object);
                LogicalTarget::Static {
                    object,
                    name: member.property.name.to_string(),
                }
            }
            oxc_ast::ast::AssignmentTarget::ComputedMemberExpression(member) => {
                let object = self.expression(&member.object);
                let key = self.expression(&member.expression);
                let key = self.key_once(object, key);
                LogicalTarget::Computed { object, key }
            }
            oxc_ast::ast::AssignmentTarget::PrivateFieldExpression(member) => {
                LogicalTarget::Private(self.expression(&member.object))
            }
            _ => {
                self.note("logical assignment target", assignment.span.start);
                return self.value_expression(&assignment.right);
            }
        };
        // The current value, through the ordinary read for the kind of target.
        let current = match &target {
            LogicalTarget::Slot(slot) => {
                let current = self.read(*slot);
                if let oxc_ast::ast::AssignmentTarget::AssignmentTargetIdentifier(identifier) =
                    &assignment.left
                {
                    self.check_tdz(identifier.name.as_str(), current);
                }
                current
            }
            LogicalTarget::Global(name) => self.global_read(name),
            LogicalTarget::With { name, target } => self.name_get(name, Some(*target)),
            LogicalTarget::Static { object, name } => {
                let read = self.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object: *object,
                        key: PropertyKey::new(name),
                    },
                );
                self.propagate(read)
            }
            LogicalTarget::Computed { object, key } => {
                let read = self.emit(
                    Type::Unknown,
                    Op::ComputedLoad {
                        object: *object,
                        key: *key,
                    },
                );
                self.propagate(read)
            }
            LogicalTarget::Super(reference) => self.super_get(*reference),
            LogicalTarget::Private(object) => match &assignment.left {
                oxc_ast::ast::AssignmentTarget::PrivateFieldExpression(member) => {
                    self.private_get(*object, &member.field)
                }
                _ => unreachable!("a private logical target comes from a private field"),
            },
        };
        // The result travels through a slot, so the short-circuit and the assignment both write one
        // place — a member target has no slot of its own to re-read.
        let result = self.temporary();
        self.write(result, current);
        let assign = self.new_block();
        let skip = self.new_block();
        let join = self.new_block();
        // The branch runs the assignment only when the operator says to: `&&=` on a truthy value,
        // `||=` on a falsy one, `??=` on a nullish one.
        match assignment.operator {
            AsgOp::LogicalAnd => self.terminate(Terminator::Branch {
                condition: current,
                then_block: assign,
                then_args: Vec::new(),
                else_block: skip,
                else_args: Vec::new(),
            }),
            AsgOp::LogicalOr => self.terminate(Terminator::Branch {
                condition: current,
                then_block: skip,
                then_args: Vec::new(),
                else_block: assign,
                else_args: Vec::new(),
            }),
            _ => {
                let nullish = self.is_nullish(current);
                self.terminate(Terminator::Branch {
                    condition: nullish,
                    then_block: assign,
                    then_args: Vec::new(),
                    else_block: skip,
                    else_args: Vec::new(),
                });
            }
        }
        self.switch_to(assign);
        // `super.x ??= yield v`: the reference survives the suspension (D-430).
        let super_spill = match &target {
            LogicalTarget::Super(reference)
                if self.scope().generator.is_some()
                    && self.expression_may_yield(&assignment.right) =>
            {
                Some(self.spill_super(*reference))
            }
            _ => None,
        };
        // `o.#x ??= yield v`: a member target's receiver and key survive the suspension (D-289,
        // D-423).
        let spills = (self.scope().generator.is_some()
            && self.expression_may_yield(&assignment.right))
        .then(|| match &target {
            LogicalTarget::Static { object, .. } | LogicalTarget::Private(object) => {
                (Some(self.spill(*object)), None)
            }
            LogicalTarget::Computed { object, key } => {
                (Some(self.spill(*object)), Some(self.spill(*key)))
            }
            _ => (None, None),
        });
        // `x ||= function () {}` names the function `x` (NamedEvaluation, D-407); `(x) ||= …`,
        // not an identifier reference, does not.
        let rhs = match &assignment.left {
            oxc_ast::ast::AssignmentTarget::AssignmentTargetIdentifier(identifier)
                if identifier.span.start == assignment.span.start =>
            {
                self.named_value(&assignment.right, identifier.name.as_str())
            }
            _ => self.value_expression(&assignment.right),
        };
        let target = match (spills, target) {
            (Some((Some(object), _)), LogicalTarget::Static { name, .. }) => {
                LogicalTarget::Static {
                    object: self.reload(object),
                    name,
                }
            }
            (Some((Some(object), _)), LogicalTarget::Private(_)) => {
                LogicalTarget::Private(self.reload(object))
            }
            (Some((Some(object), Some(key))), LogicalTarget::Computed { .. }) => {
                LogicalTarget::Computed {
                    object: self.reload(object),
                    key: self.reload(key),
                }
            }
            (_, target) => target,
        };
        let target = match (super_spill, target) {
            (Some(slots), LogicalTarget::Super(_)) => {
                LogicalTarget::Super(self.reload_super(slots))
            }
            (_, target) => target,
        };
        self.write(result, rhs);
        match &target {
            LogicalTarget::Slot(slot) => {
                if let oxc_ast::ast::AssignmentTarget::AssignmentTargetIdentifier(identifier) =
                    &assignment.left
                    && self.assignment_refused(identifier.name.as_str())
                {
                } else {
                    self.write(*slot, rhs);
                }
            }
            LogicalTarget::Global(name) => self.global_store(name, rhs),
            LogicalTarget::With { name, target } => self.name_put(name, Some(*target), rhs),
            LogicalTarget::Static { object, name } => {
                let stored = self.emit(
                    Type::Unknown,
                    Op::PropertyStore {
                        object: *object,
                        key: PropertyKey::new(name),
                        value: rhs,
                        strict: self.strict,
                    },
                );
                self.propagate(stored);
            }
            LogicalTarget::Computed { object, key } => {
                let stored = self.emit(
                    Type::Unknown,
                    Op::ComputedStore {
                        object: *object,
                        key: *key,
                        value: rhs,
                        strict: self.strict,
                    },
                );
                self.propagate(stored);
            }
            LogicalTarget::Private(object) => {
                if let oxc_ast::ast::AssignmentTarget::PrivateFieldExpression(member) =
                    &assignment.left
                {
                    self.private_set(*object, &member.field, rhs);
                }
            }
            LogicalTarget::Super(reference) => self.super_put(*reference, rhs),
        }
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(skip);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
        self.read(result)
    }

    /// `a?.b.c`, `a?.[k]`, `f?.()` — an optional chain (D-251). Each `?.` short-circuits the whole
    /// chain to `undefined` when its base is nullish; otherwise it evaluates as an ordinary access
    /// or call. The result travels through a slot so the short-circuit and the full evaluation both
    /// write one place.
    fn chain(&mut self, chain: &oxc_ast::ast::ChainExpression<'_>) -> ValueId {
        let result = self.temporary();
        let short = self.new_block();
        let end = self.new_block();
        let value = match &chain.expression {
            oxc_ast::ast::ChainElement::CallExpression(call) => self.chain_call(call, short),
            element => match element.as_member_expression() {
                Some(oxc_ast::ast::MemberExpression::StaticMemberExpression(member)) => {
                    self.chain_static(member, short)
                }
                Some(oxc_ast::ast::MemberExpression::ComputedMemberExpression(member)) => {
                    self.chain_computed(member, short)
                }
                // `a?.#x` — a private field at the end of a chain, keyed like any private read (D-280).
                Some(oxc_ast::ast::MemberExpression::PrivateFieldExpression(member)) => {
                    self.chain_private(member, short)
                }
                // A TS-only element (`foo?.bar!`) is not lowered.
                _ => {
                    self.note("optional chain", chain.span.start);
                    self.placeholder()
                }
            },
        };
        self.emit_effect(Op::Store {
            slot: result,
            value,
        });
        self.terminate(Terminator::Jump {
            target: end,
            args: Vec::new(),
        });

        self.switch_to(short);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        self.emit_effect(Op::Store {
            slot: result,
            value: undefined,
        });
        self.terminate(Terminator::Jump {
            target: end,
            args: Vec::new(),
        });

        self.switch_to(end);
        self.emit(Type::Unknown, Op::Load { slot: result })
    }

    /// One link of a chain: a member access or call recurses here so its own `?.`s reach the same
    /// short-circuit block; anything else is the chain's base and lowers normally.
    fn chain_expr(&mut self, expression: &Expression<'_>, short: BlockId) -> ValueId {
        match expression {
            Expression::StaticMemberExpression(member) => self.chain_static(member, short),
            Expression::ComputedMemberExpression(member) => self.chain_computed(member, short),
            Expression::PrivateFieldExpression(member) => self.chain_private(member, short),
            // `super()?.a` (D-447): `super(…)` cannot be optional itself; the ordinary call path
            // has its semantics.
            Expression::CallExpression(call) if matches!(call.callee, Expression::Super(_)) => {
                self.expression(expression)
            }
            Expression::CallExpression(call) => self.chain_call(call, short),
            Expression::ParenthesizedExpression(inner) => self.chain_expr(&inner.expression, short),
            other => self.expression(other),
        }
    }

    /// Branches to `short` when `value` is nullish, otherwise continues in a fresh block — the one
    /// `?.` link.
    fn short_circuit_if_nullish(&mut self, value: ValueId, short: BlockId) {
        let nullish = self.is_nullish(value);
        let cont = self.new_block();
        self.terminate(Terminator::Branch {
            condition: nullish,
            then_block: short,
            then_args: Vec::new(),
            else_block: cont,
            else_args: Vec::new(),
        });
        self.switch_to(cont);
    }

    fn chain_static(
        &mut self,
        member: &oxc_ast::ast::StaticMemberExpression<'_>,
        short: BlockId,
    ) -> ValueId {
        // `super.x?.y` — the `super` reference itself is never optional (D-430).
        if matches!(member.object, Expression::Super(_)) {
            let reference = self.super_reference(&SuperKey::Named(member.property.name.as_str()));
            return self.super_get(reference);
        }
        let object = self.chain_expr(&member.object, short);
        if member.optional {
            self.short_circuit_if_nullish(object, short);
        }
        let value = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object,
                key: PropertyKey::new(member.property.name.as_str()),
            },
        );
        self.propagate(value)
    }

    fn chain_computed(
        &mut self,
        member: &oxc_ast::ast::ComputedMemberExpression<'_>,
        short: BlockId,
    ) -> ValueId {
        if matches!(member.object, Expression::Super(_)) {
            let reference = self.super_reference(&SuperKey::Computed(&member.expression));
            return self.super_get(reference);
        }
        let object = self.chain_expr(&member.object, short);
        if member.optional {
            self.short_circuit_if_nullish(object, short);
        }
        let key = self.expression(&member.expression);
        let value = self.emit(Type::Unknown, Op::ComputedLoad { object, key });
        self.propagate(value)
    }

    fn chain_private(
        &mut self,
        member: &oxc_ast::ast::PrivateFieldExpression<'_>,
        short: BlockId,
    ) -> ValueId {
        let object = self.chain_expr(&member.object, short);
        if member.optional {
            self.short_circuit_if_nullish(object, short);
        }
        // The same `PrivateGet` a non-optional `this.#x` read is (D-280, D-417).
        self.private_get(object, &member.field)
    }

    /// An optional chain ending in a member access, as a call's callee — `(a?.b)()`: the value and
    /// the receiver it was read from, both `undefined` when the chain short-circuits.
    fn chain_reference(&mut self, chain: &oxc_ast::ast::ChainExpression<'_>) -> (ValueId, ValueId) {
        let result = self.temporary();
        let receiver = self.temporary();
        let short = self.new_block();
        let end = self.new_block();
        let (value, object) = match chain.expression.as_member_expression() {
            Some(oxc_ast::ast::MemberExpression::StaticMemberExpression(member)) => {
                let object = self.chain_expr(&member.object, short);
                if member.optional {
                    self.short_circuit_if_nullish(object, short);
                }
                let value = self.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object,
                        key: PropertyKey::new(member.property.name.as_str()),
                    },
                );
                (self.propagate(value), object)
            }
            Some(oxc_ast::ast::MemberExpression::ComputedMemberExpression(member)) => {
                let object = self.chain_expr(&member.object, short);
                if member.optional {
                    self.short_circuit_if_nullish(object, short);
                }
                let key = self.expression(&member.expression);
                let value = self.emit(Type::Unknown, Op::ComputedLoad { object, key });
                (self.propagate(value), object)
            }
            Some(oxc_ast::ast::MemberExpression::PrivateFieldExpression(member)) => {
                let object = self.chain_expr(&member.object, short);
                if member.optional {
                    self.short_circuit_if_nullish(object, short);
                }
                (self.private_get(object, &member.field), object)
            }
            None => {
                let value = self.chain(chain);
                let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                (value, undefined)
            }
        };
        self.write(result, value);
        self.write(receiver, object);
        self.terminate(Terminator::Jump {
            target: end,
            args: Vec::new(),
        });
        self.switch_to(short);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        self.write(result, undefined);
        self.write(receiver, undefined);
        self.terminate(Terminator::Jump {
            target: end,
            args: Vec::new(),
        });
        self.switch_to(end);
        (self.read(result), self.read(receiver))
    }

    fn chain_call(&mut self, call: &oxc_ast::ast::CallExpression<'_>, short: BlockId) -> ValueId {
        // The callee, and the receiver a method call must pass — the same shapes the plain call
        // path handles, but with each member's `?.` short-circuiting the chain. Parentheses keep
        // the reference: `(a.b)?.()` passes `a` (D-432).
        let (callee, this_value) = match unparenthesized_reference(&call.callee) {
            // `super.m?.()` — called with the current `this` (D-430).
            Expression::StaticMemberExpression(member)
                if matches!(member.object, Expression::Super(_)) =>
            {
                let reference =
                    self.super_reference(&SuperKey::Named(member.property.name.as_str()));
                (self.super_get(reference), reference.this)
            }
            Expression::ComputedMemberExpression(member)
                if matches!(member.object, Expression::Super(_)) =>
            {
                let reference = self.super_reference(&SuperKey::Computed(&member.expression));
                (self.super_get(reference), reference.this)
            }
            Expression::StaticMemberExpression(member) => {
                let object = self.chain_expr(&member.object, short);
                if member.optional {
                    self.short_circuit_if_nullish(object, short);
                }
                let method = self.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object,
                        key: PropertyKey::new(member.property.name.as_str()),
                    },
                );
                (self.propagate(method), object)
            }
            Expression::ComputedMemberExpression(member) => {
                let object = self.chain_expr(&member.object, short);
                if member.optional {
                    self.short_circuit_if_nullish(object, short);
                }
                let key = self.expression(&member.expression);
                let method = self.emit(Type::Unknown, Op::ComputedLoad { object, key });
                (self.propagate(method), object)
            }
            // `(a?.b)?.()` — the inner chain's receiver (D-432).
            Expression::ChainExpression(chain) if chain.expression.is_member_expression() => {
                self.chain_reference(chain)
            }
            // `o?.#m()` / `o.#m?.()` — a private method called on its receiver (D-417).
            Expression::PrivateFieldExpression(member) => {
                let object = self.chain_expr(&member.object, short);
                if member.optional {
                    self.short_circuit_if_nullish(object, short);
                }
                (self.private_get(object, &member.field), object)
            }
            // `f?.()` inside a `with` body: the object as `this` when it has `f` (D-405).
            Expression::Identifier(identifier) if !self.with_scopes.is_empty() => {
                let name = identifier.name.as_str();
                let target = self.with_reference(name);
                let callee = self.name_get(name, target);
                let this_value = self.with_call_this(target);
                (callee, this_value)
            }
            other => {
                let callee = self.chain_expr(other, short);
                let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                (callee, undefined)
            }
        };
        if call.optional {
            self.short_circuit_if_nullish(callee, short);
        }
        // A spread argument gathers the arguments into an array and goes through `CallSpread`, as a
        // non-optional call's does (D-269); without one the fixed-operand `Op::Call` is unchanged.
        let spread = call
            .arguments
            .iter()
            .any(|argument| matches!(argument, oxc_ast::ast::Argument::SpreadElement(_)));
        let result = if spread {
            let array = self.emit(
                Type::Object(None),
                Op::CreateArray {
                    elements: Vec::new(),
                },
            );
            for argument in &call.arguments {
                if let oxc_ast::ast::Argument::SpreadElement(element) = argument {
                    let value = self.expression(&element.argument);
                    let extended = self.emit(
                        Type::Undefined,
                        Op::ArrayExtend {
                            array,
                            value,
                            spread: true,
                        },
                    );
                    self.propagate(extended);
                } else if let Some(expression) = argument.as_expression() {
                    let value = self.expression(expression);
                    self.emit_effect(Op::ArrayExtend {
                        array,
                        value,
                        spread: false,
                    });
                }
            }
            self.emit(
                Type::Unknown,
                Op::CallSpread {
                    callee,
                    this_value,
                    arguments: array,
                },
            )
        } else {
            let mut args = Vec::with_capacity(call.arguments.len());
            for argument in &call.arguments {
                if let Some(expression) = argument.as_expression() {
                    args.push(self.expression(expression));
                }
            }
            self.emit(
                Type::Unknown,
                Op::Call {
                    callee,
                    this_value,
                    args,
                },
            )
        };
        self.propagate(result)
    }

    /// `test ? consequent : alternate`, which is control flow for the same reason as `&&`.
    fn conditional(&mut self, conditional: &oxc_ast::ast::ConditionalExpression<'_>) -> ValueId {
        let slot = self.temporary();
        // `value_expression` throughout, so a `yield` in the test or either branch lowers (D-276).
        // No operand is spilled: the test is consumed by the branch before any suspension, and a
        // branch writes its value to `slot` *after* its own `yield` resumes, so nothing of this
        // expression is live across one — the block structure already separates the three parts.
        let condition = self.value_expression(&conditional.test);
        let then_block = self.new_block();
        let else_block = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition,
            then_block,
            then_args: Vec::new(),
            else_block,
            else_args: Vec::new(),
        });

        self.switch_to(then_block);
        let consequent = self.value_expression(&conditional.consequent);
        self.emit_effect(Op::Store {
            slot,
            value: consequent,
        });
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });

        self.switch_to(else_block);
        let alternate = self.value_expression(&conditional.alternate);
        self.emit_effect(Op::Store {
            slot,
            value: alternate,
        });
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });

        self.switch_to(join);
        self.emit(Type::Unknown, Op::Load { slot })
    }

    /// Lowers `function* name(params) { body }` and returns the **outer** function — the one a call
    /// runs — plus the names it captures. The outer builds a generator object and returns it
    /// without running the body; a separate *body* function is the state machine `next` steps
    /// (D-246). Locals and parameters live on that object, so a loop counter survives a `yield`; a
    /// `yield` is handled in statement or simple-assignment position, and refused elsewhere (where a
    /// compiler temporary could be live across the suspension).
    #[expect(
        clippy::too_many_arguments,
        reason = "name, params, the two body shapes, and the three flags a generator/async/arrow \
                  form varies over — bundling them into a struct would obscure the call sites"
    )]
    fn lower_generator(
        &mut self,
        name: &str,
        params: &oxc_ast::ast::FormalParameters<'_>,
        body: Option<&oxc_ast::ast::FunctionBody<'_>>,
        // A concise arrow body — `async x => await y` — whose single expression is the return value.
        // `None` for every block-bodied form; exactly one of `body`/`expression_body` is `Some`.
        expression_body: Option<&Expression<'_>>,
        is_async: bool,
        is_async_generator: bool,
        // `false` for an async arrow: it does not bind its own `this`, so the outer stub captures the
        // enclosing `this` rather than reading an incoming argument — lexical `this`, like a plain
        // arrow's (D-291). Every non-arrow form passes `true`.
        binds_this: bool,
    ) -> (FunctionId, Vec<String>) {
        let source = self.pending_source.take();
        let strict = self.strict || body.is_some_and(|body| has_use_strict(&body.directives));
        let was = std::mem::replace(&mut self.strict, strict);
        let permits = self.eval_permits;
        let method = std::mem::take(&mut self.method_pending);
        if binds_this {
            self.eval_permits = EvalPermits {
                super_property: method,
                ..EvalPermits::default()
            };
        }
        if binds_this {
            self.binds_new_target.push(NO_NEW_TARGET);
        }
        let lowered = self.lower_generator_inner(
            name,
            params,
            body,
            expression_body,
            is_async,
            is_async_generator,
            binds_this,
        );
        if binds_this {
            self.binds_new_target.pop();
        }
        self.eval_permits = permits;
        self.strict = was;
        let kind = if is_async_generator {
            3
        } else if is_async {
            2
        } else {
            1
        };
        self.function_kinds.insert(lowered.0.0, kind);
        self.non_constructors.insert(lowered.0.0);
        self.stamp_source(lowered.0, source);
        // The outer stub binds the caller's `this`; the body's `this` is the generator's frame.
        if binds_this && !strict {
            self.functions[lowered.0.0 as usize].sloppy_this = true;
        }
        lowered
    }

    /// [`Lowering::lower_generator`] once its strictness is settled.
    #[expect(clippy::too_many_arguments, reason = "mirrors lower_generator")]
    fn lower_generator_inner(
        &mut self,
        name: &str,
        params: &oxc_ast::ast::FormalParameters<'_>,
        body: Option<&oxc_ast::ast::FunctionBody<'_>>,
        expression_body: Option<&Expression<'_>>,
        is_async: bool,
        is_async_generator: bool,
        binds_this: bool,
    ) -> (FunctionId, Vec<String>) {
        // A generator or async function that names `arguments` gets its own (D-414): the stub builds
        // the arguments object in its prologue and hands it to the body like a parameter. An async
        // arrow has none of its own, and a body that never names it pays nothing.
        let wants_arguments = binds_this && mentions_arguments(params, body);
        // **A sloppy generator or async function with simple parameters maps its `arguments`**
        // (D-450), under D-399's rule: the stub builds the mapped object, and the body reads and
        // writes each parameter through it (`ParamGet`/`ParamSet`) instead of its own frame key.
        let maps = wants_arguments
            && !self.strict
            && body.is_some_and(|body| maps_arguments(params, body));
        let (body_id, body_captures) = self.lower_generator_body(
            name,
            params,
            body,
            expression_body,
            is_async,
            is_async_generator,
            wants_arguments,
            maps,
        );

        let index = self.functions.len();
        let mut outer = Function::new(name);
        outer.id = FunctionId(u32::try_from(index).unwrap_or(u32::MAX));
        // The user's closure is this outer stub, so `.length`/`.name` go on it (D-298).
        outer.arity = arity_of(params);
        outer.js_name = self.js_name(name);
        let entry = outer.entry;
        self.functions.push(outer);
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
        // A non-arrow declares `this` as slot 0, so codegen binds the incoming `this` argument to it.
        // An async arrow does not: its `this` is lexical, so it is left to resolve outward and be
        // captured when the stub reads it below (D-291).
        if binds_this {
            let this_slot = self.declare("this");
            self.functions[index].this_slot = Some(this_slot);
        }
        if wants_arguments {
            self.binds_arguments.push(index);
            let simple = params.rest.is_none()
                && params.items.iter().all(|param| {
                    param.initializer.is_none()
                        && matches!(
                            param.pattern,
                            oxc_ast::ast::BindingPattern::BindingIdentifier(_)
                        )
                });
            // A sloppy simple list keeps a callable `callee`; a mapped one (D-450) aliases the
            // parameters, which the body then reads through the object.
            self.functions[index].strict_arguments = self.strict || !simple;
            if maps {
                self.functions[index].mapped_parameters =
                    u32::try_from(params.items.len()).unwrap_or(u32::MAX);
            }
        }
        // The outer stub binds its parameters exactly as an ordinary function does — defaults
        // applied, patterns destructured, the rest gathered — into its own locals, then copies each
        // resulting binding onto the generator's frame for the body to read (D-259).
        let mut parameter_slots = Vec::with_capacity(params.items.len());
        let mut parameter_names = Vec::new();
        // An async function's parameters are evaluated as part of its body: a default or a pattern
        // that throws rejects the promise it returns rather than throwing at the call (D-423).
        let rejects = (is_async && !is_async_generator)
            && (params.rest.is_some()
                || params.items.iter().any(|param| {
                    param.initializer.is_some()
                        || !matches!(
                            param.pattern,
                            oxc_ast::ast::BindingPattern::BindingIdentifier(_)
                        )
                }));
        let reject_block = rejects.then(|| self.new_block());
        if let Some(block) = reject_block {
            self.scope_mut().handlers.push(block);
        }
        let pending = self.enter_parameter_tdz(params);
        let outer_parameters =
            self.in_parameters
                .replace((index, binds_this, names_arguments(params)));
        let outer_names = std::mem::replace(&mut self.parameter_names, parameter_names_of(params));
        for param in &params.items {
            match (&param.pattern, &param.initializer) {
                (oxc_ast::ast::BindingPattern::BindingIdentifier(identifier), None) => {
                    let slot = self.declare(identifier.name.as_str());
                    // **A shared parameter gets its cell here, in the stub** (D-457), before any
                    // default can capture it, and the stub hands the body that cell rather than
                    // the value in it — so a closure in a default and a closure in the body share
                    // one binding. The body treats the parameter as the cell it is
                    // (`lower_generator_body`); before, it captured the bare argument where a cell
                    // belongs, and read `undefined`. A mapped parameter never shares (D-450).
                    if self.shared.contains(identifier.name.as_str()) && !maps {
                        self.wrap_parameter_in_cell(slot);
                    }
                    parameter_slots.push(slot);
                    parameter_names.push(identifier.name.to_string());
                }
                (pattern, initializer) => {
                    let slot = self.temporary();
                    parameter_slots.push(slot);
                    let mut arrived = self.emit(Type::Unknown, Op::Load { slot });
                    if let Some(default) = initializer {
                        let name = pattern.get_binding_identifier().map(|id| id.name.as_str());
                        arrived = self.default_if_undefined_named(arrived, default, name);
                    }
                    self.bind_pattern(pattern, arrived, false, param.span.start);
                    self.collect_binding_names(pattern, &mut parameter_names);
                }
            }
        }
        if let Some(rest) = &params.rest {
            let gathered = self.rest_parameter(index, params.items.len());
            self.bind_pattern(&rest.rest.argument, gathered, false, rest.rest.span.start);
            self.collect_binding_names(&rest.rest.argument, &mut parameter_names);
        }
        self.in_parameters = outer_parameters;
        self.parameter_names = outer_names;
        for name in pending {
            self.leave_tdz(&name);
        }
        if reject_block.is_some() {
            self.scope_mut().handlers.pop();
        }
        // The names the parameter list itself binds, ahead of an implicit `arguments`.
        let bound_by_parameters = parameter_names.len();
        if wants_arguments {
            // Bound now if a default did not already (`slot` binds it lazily), and passed on.
            let _ = self.slot("arguments");
            if !parameter_names.iter().any(|name| name == "arguments") {
                parameter_names.push("arguments".to_owned());
            }
            self.binds_arguments.pop();
        }
        // Build the generator object over the body closure and the caller's `this`, store each
        // bound name on it under the key the body reads it by, and return it. `slot("this")` reads
        // the local the stub declared (a non-arrow), or resolves outward and captures the enclosing
        // `this` (an async arrow) — either way it is the `this` the body sees under `GEN_THIS_KEY`.
        let body_closure = self.close_over(body_id, &body_captures);
        let this_slot = self.slot("this");
        let this_value = self.read(this_slot);
        let generator = self.emit(
            Type::Object(None),
            Op::MakeGenerator {
                body: body_closure,
                this_value,
            },
        );
        // The parameters go on the generator's frame, the engine-owned object the body runs on —
        // never on the generator object the program holds (D-435).
        let frame = (!parameter_names.is_empty()).then(|| {
            self.emit(
                Type::Object(None),
                Op::Unary {
                    op: UnaryOp::GeneratorFrame,
                    operand: generator,
                },
            )
        });
        for (position, name) in parameter_names.iter().enumerate() {
            let Some(frame) = frame else { break };
            let slot = self.slot(name);
            // A shared parameter's **cell** goes on the frame, not the value in it (D-457): the body
            // reads and writes it as a cell, and a closure in a default holds the same one.
            let value = if position < bound_by_parameters && self.scope().cells.contains(&slot) {
                self.emit(Type::Unknown, Op::Load { slot })
            } else {
                self.read(slot)
            };
            self.emit_effect(Op::PropertyStore {
                object: frame,
                key: PropertyKey::new(&format!("$g_{name}")),
                value,
                strict: false,
            });
        }
        self.functions[index].parameters = parameter_slots;
        // A sync generator returns the generator object; an async function returns the promise
        // `crisol_async_start` settles as it drives the body to completion (D-249); an async
        // generator returns the body made into an async generator, whose methods answer promises
        // (D-267).
        let result = if is_async_generator {
            self.emit(
                Type::Object(None),
                Op::Unary {
                    op: UnaryOp::AsyncGenerator,
                    operand: generator,
                },
            )
        } else if is_async {
            self.emit(
                Type::Object(None),
                Op::Unary {
                    op: UnaryOp::AsyncStart,
                    operand: generator,
                },
            )
        } else {
            generator
        };
        self.terminate(Terminator::Return(Some(result)));
        if let Some(block) = reject_block {
            // `Promise.reject(error)` for a parameter that threw.
            self.switch_to(block);
            let error = self.emit(Type::Unknown, Op::CaughtValue);
            let promise = self.emit(
                Type::Unknown,
                Op::GlobalLoad {
                    name: PropertyKey::new("Promise"),
                },
            );
            let promise = self.propagate(promise);
            let reject = self.emit(
                Type::Unknown,
                Op::PropertyLoad {
                    object: promise,
                    key: PropertyKey::new("reject"),
                },
            );
            let reject = self.propagate(reject);
            let rejected = self.emit(
                Type::Unknown,
                Op::Call {
                    callee: reject,
                    this_value: promise,
                    args: vec![error],
                },
            );
            let rejected = self.propagate(rejected);
            self.terminate(Terminator::Return(Some(rejected)));
        }

        let scope = self.scopes.pop().expect("just pushed");
        let names: Vec<String> = scope
            .captures
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let slots: Vec<u32> = scope.captures.iter().map(|(_, slot)| *slot).collect();
        self.functions[index].captures = slots;
        (
            FunctionId(u32::try_from(index).expect("functions fit in u32")),
            names,
        )
    }

    /// The state-machine body of a generator. Its `this` is the generator's frame (D-435); `yield` stores
    /// the value and the next state on it and returns a signal; the entry dispatches on the stored
    /// state to the block after the `yield` that suspended.
    #[expect(clippy::too_many_arguments, reason = "mirrors lower_generator")]
    fn lower_generator_body(
        &mut self,
        name: &str,
        params: &oxc_ast::ast::FormalParameters<'_>,
        body: Option<&oxc_ast::ast::FunctionBody<'_>>,
        expression_body: Option<&Expression<'_>>,
        is_async: bool,
        is_async_generator: bool,
        wants_arguments: bool,
        // The stub maps `arguments` (D-450): the parameters are read through it.
        maps: bool,
    ) -> (FunctionId, Vec<String>) {
        let mut parameters = Vec::new();
        for param in &params.items {
            collect_binding_names(&param.pattern, &mut parameters);
        }
        if let Some(rest) = &params.rest {
            collect_binding_names(&rest.rest.argument, &mut parameters);
        }
        // Annex B consults the parameter names only, not the implicit `arguments` (D-450): a block
        // `function arguments() {}` replaces the `arguments` object when it is evaluated.
        let parameters: std::collections::HashSet<String> = parameters.into_iter().collect();
        let parameter_expressions = has_parameter_expressions(params);
        self.lower_generator_body_with(
            name,
            Some(params),
            is_async,
            is_async_generator,
            wants_arguments,
            |lowering| {
                // **A shared parameter arrives as its cell** (D-457): the stub made it and put it on
                // the frame, so the body reads and writes it through the cell rather than making a
                // second one. Exactly the names the stub gave cells — the parameter list's own, when
                // shared and not mapped (D-450) — so the two agree without looking at each other.
                if !maps {
                    for name in &parameters {
                        if lowering.shared.contains(name) {
                            let slot = lowering.slot(name);
                            lowering.scope_mut().cells.insert(slot);
                        }
                    }
                }
                if let Some(body) = body {
                    if maps {
                        lowering.map_generator_parameters(params);
                    }
                    // Its `var`s an environment apart from the parameters', as an ordinary
                    // function's are (D-458): the stub's closures hold the parameter's cell, never
                    // the frame key the body rebinds.
                    if parameter_expressions {
                        lowering.separate_body_variables(&body.statements, &parameters);
                    }
                    let variables = lowering.enter_eval_variables(&body.statements);
                    lowering.hoist_annexb(&body.statements, &parameters);
                    // Hoist here, exactly as an ordinary function body does (D-291): a `var` read
                    // before its declaration is `undefined`, a nested `function` is visible above its
                    // own line, and — the reason this was missing mattered — a *shared* local is given
                    // its cell now, on the start path so it is made once. `make_cell` stores that cell
                    // on the generator's frame, so it survives a suspension and a closure can capture
                    // it; without the hoist a captured `var` read `undefined`. Runs in the start block,
                    // not the entry dispatch, so a resume skips it.
                    lowering.hoist(&body.statements);
                    let mut lower = |this: &mut Self| {
                        for statement in &body.statements {
                            this.statement(statement);
                        }
                    };
                    // A body declaring a `using` disposes its resources however it is left (D-419).
                    match using_declarations(&body.statements) {
                        Some(is_async) => lowering.disposal_scope(is_async, &mut lower),
                        None => lower(lowering),
                    }
                    lowering.leave_eval_variables(variables);
                } else if let Some(expression) = expression_body {
                    // A concise arrow body — `async x => EXPR` — is `return EXPR`: `value_expression`
                    // so a bare `await` in it suspends first, then `emit_return` finishes the
                    // generator with it (storing `GEN_RETURN_KEY` and signalling done) exactly as a
                    // `return` statement does.
                    let value = lowering.value_expression(expression);
                    lowering.emit_return(Some(value));
                }
            },
        )
    }

    /// In a generator or async body whose stub maps `arguments` (D-450): keeps a private copy of the
    /// object on the frame — so a sloppy `arguments = …` does not move the parameters, and the copy
    /// survives suspension — and routes every parameter's read and write through it, as D-399 does
    /// for an ordinary function's slots. Runs in the start block, so a resumption skips it.
    fn map_generator_parameters(&mut self, params: &oxc_ast::ast::FormalParameters<'_>) {
        let slots: Vec<u32> = params
            .items
            .iter()
            .filter_map(|param| param.pattern.get_binding_identifier())
            .map(|identifier| self.slot(identifier.name.as_str()))
            .collect();
        let arguments_slot = self.slot("arguments");
        let object = self.read(arguments_slot);
        let function = self.scope().function;
        // The hidden name a closure over a parameter captures (D-479), as for a plain function.
        let private = self.declare(&mapped_arguments_name(function));
        self.write(private, object);
        self.mapped.insert(
            function,
            MappedParameters {
                arguments: private,
                slots,
            },
        );
    }

    /// [`Lowering::lower_generator_body`] with what the start block runs given as `contents` — a
    /// function's statements, or a module body that awaits at top level (D-411), which has no
    /// parameters.
    fn lower_generator_body_with(
        &mut self,
        name: &str,
        params: Option<&oxc_ast::ast::FormalParameters<'_>>,
        is_async: bool,
        is_async_generator: bool,
        wants_arguments: bool,
        contents: impl FnOnce(&mut Self),
    ) -> (FunctionId, Vec<String>) {
        let index = self.functions.len();
        let mut function = Function::new(&format!("{name}~body"));
        function.id = FunctionId(u32::try_from(index).unwrap_or(u32::MAX));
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
            generator: Some(GenState {
                next_state: 1,
                resumes: Vec::new(),
                locals: HashMap::new(),
                is_async,
                is_async_generator,
            }),
            value_types: Vec::new(),
            finalizers: Vec::new(),
            labels: Vec::new(),
            predeclared: std::collections::HashSet::new(),
            mapped_aliases: HashMap::new(),
            returns_this: false,
        });
        // The body's `this` is the generator's frame — how it reaches its resume state and its
        // locals. The runtime keeps the frame in the generator object's internal slots (D-435).
        let this_slot = self.declare("this");
        self.functions[index].this_slot = Some(this_slot);
        self.generator_bodies.push((index, this_slot));
        // Declare every name the parameters introduce as a generator local (`declare` marks them,
        // so reads redirect to the generator's frame). The outer stub stores each incoming value
        // under the matching key, so the body sees them and they survive suspension. Destructuring
        // and rest parameters contribute every name they bind, not just a single identifier
        // (D-259).
        let mut parameter_names = Vec::new();
        if let Some(params) = params {
            for param in &params.items {
                self.collect_binding_names(&param.pattern, &mut parameter_names);
            }
            if let Some(rest) = &params.rest {
                self.collect_binding_names(&rest.rest.argument, &mut parameter_names);
            }
        }
        if wants_arguments && !parameter_names.iter().any(|name| name == "arguments") {
            parameter_names.push("arguments".to_owned());
        }
        for name in &parameter_names {
            self.declare(name);
        }

        // Lower the body into a start block; the entry (block zero) becomes the dispatch below.
        let start = self.new_block();
        self.switch_to(start);
        contents(self);
        // Falling off the end finishes with `undefined`.
        if !self.scope().terminated {
            let this = self.read(this_slot);
            let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            self.emit_effect(Op::PropertyStore {
                object: this,
                key: PropertyKey::new(GEN_RETURN_KEY),
                value: undefined,
                strict: false,
            });
            let done = self.emit(Type::Number, Op::Const(Constant::Number(GEN_DONE_SIGNAL)));
            self.terminate(Terminator::Return(Some(done)));
        }

        // The entry dispatch: read the stored state and jump to the matching resume block. State 0
        // is the start; each `yield` recorded its own. Re-read `this`/state per comparison so no
        // value has to live across the chain's blocks.
        let resumes = self
            .scope()
            .generator
            .as_ref()
            .map(|generator| generator.resumes.clone())
            .unwrap_or_default();
        self.switch_to(entry);
        let mut targets = vec![(0u32, start)];
        targets.extend(resumes);
        for (state, block) in targets {
            let this = self.read(this_slot);
            let stored = self.emit(
                Type::Unknown,
                Op::PropertyLoad {
                    object: this,
                    key: PropertyKey::new(GEN_STATE_KEY),
                },
            );
            let wanted = self.emit(Type::Number, Op::Const(Constant::Number(f64::from(state))));
            let matches = self.emit(
                Type::Bool,
                Op::Compare {
                    op: CompareOp::StrictEqual,
                    left: stored,
                    right: wanted,
                },
            );
            let next = self.new_block();
            self.terminate(Terminator::Branch {
                condition: matches,
                then_block: block,
                then_args: Vec::new(),
                else_block: next,
                else_args: Vec::new(),
            });
            self.switch_to(next);
        }
        // An unreachable state (or an exhausted generator re-entered) simply finishes.
        let done = self.emit(Type::Number, Op::Const(Constant::Number(GEN_DONE_SIGNAL)));
        self.terminate(Terminator::Return(Some(done)));

        let scope = self.scopes.pop().expect("just pushed");
        let names: Vec<String> = scope
            .captures
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let slots: Vec<u32> = scope.captures.iter().map(|(_, slot)| *slot).collect();
        self.functions[index].captures = slots;
        (
            FunctionId(u32::try_from(index).expect("functions fit in u32")),
            names,
        )
    }

    /// The mechanics of one `yield`: store the value and the next resume state on the generator,
    /// return the yield signal, then continue in a fresh resume block whose value is what `next`
    /// sent in. The caller must be in statement or simple-assignment position, so no compiler
    /// temporary is live across the suspension (the resume block is entered from the entry
    /// dispatch, not from before the `yield`).
    fn lower_yield(&mut self, argument: Option<&Expression<'_>>, is_await: bool) -> ValueId {
        // The operand is the first thing evaluated, so it may itself suspend — `yield await v`,
        // `yield yield v`, `await await x` (D-420, D-423).
        let value = match argument {
            Some(argument) => self.value_expression(argument),
            None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
        };
        // **An async generator's `yield v` awaits `v` first** (`AsyncGeneratorYield`, D-389): the
        // consumer's `next()` settles with the fulfilled value, never the promise, and a rejection is
        // thrown into the generator at the `yield`. The await is its own suspension, and the settled
        // value it resumes with is what the yield then hands out.
        let value = if !is_await
            && self
                .scope()
                .generator
                .as_ref()
                .is_some_and(|generator| generator.is_async_generator)
        {
            self.yield_value(value, true)
        } else {
            value
        };
        self.yield_value(value, is_await)
    }

    /// Suspends the generator on an already-evaluated `value` and resumes with the sent value — the
    /// core of [`Self::lower_yield`], shared with `yield*` delegation (D-262). `is_await` records
    /// whether the suspension is an `await` rather than a `yield`, which an async generator's driver
    /// reads (D-267).
    fn yield_value(&mut self, value: ValueId, is_await: bool) -> ValueId {
        let this_slot = self.slot("this");
        let this = self.read(this_slot);
        self.emit_effect(Op::PropertyStore {
            object: this,
            key: PropertyKey::new(GEN_YIELDED_KEY),
            value,
            strict: false,
        });
        // In an async generator, record which kind of suspension this is so the driver can tell a
        // yield (surface to the consumer) from an await (chain and resume). Elsewhere it is unread.
        if self
            .scope()
            .generator
            .as_ref()
            .is_some_and(|generator| generator.is_async_generator)
        {
            let this = self.read(this_slot);
            let flag = self.emit(Type::Bool, Op::Const(Constant::Bool(is_await)));
            self.emit_effect(Op::PropertyStore {
                object: this,
                key: PropertyKey::new(GEN_AWAITING_KEY),
                value: flag,
                strict: false,
            });
        }
        let state = {
            let generator = self
                .scope_mut()
                .generator
                .as_mut()
                .expect("a yield outside a generator is refused by the caller");
            let state = generator.next_state;
            generator.next_state += 1;
            state
        };
        let this = self.read(this_slot);
        let state_const = self.emit(Type::Number, Op::Const(Constant::Number(f64::from(state))));
        self.emit_effect(Op::PropertyStore {
            object: this,
            key: PropertyKey::new(GEN_STATE_KEY),
            value: state_const,
            strict: false,
        });
        let signal = self.emit(Type::Number, Op::Const(Constant::Number(GEN_YIELD_SIGNAL)));
        self.terminate(Terminator::Return(Some(signal)));

        let resume = self.new_block();
        self.scope_mut()
            .generator
            .as_mut()
            .expect("checked above")
            .resumes
            .push((state, resume));
        self.switch_to(resume);
        let this = self.read(this_slot);
        let sent = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: this,
                key: PropertyKey::new(GEN_SENT_KEY),
            },
        );
        // A resume may be a *throw* rather than a value — a rejected `await` or `generator.throw()`
        // sets the flag on the generator's frame (D-293). Read and clear it; when it was set, raise the
        // sent value *here*, at the suspension point, so the body's own `try`/`catch` catches it (and
        // when nothing does, route it out as the body's result exactly as `propagate` would). A normal
        // resume falls through to `cont` and returns the sent value, as before.
        let this = self.read(this_slot);
        let throwing = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: this,
                key: PropertyKey::new(GEN_THROW_KEY),
            },
        );
        let this = self.read(this_slot);
        let cleared = self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
        self.emit_effect(Op::PropertyStore {
            object: this,
            key: PropertyKey::new(GEN_THROW_KEY),
            value: cleared,
            strict: false,
        });
        let not_throwing = self.emit(
            Type::Bool,
            Op::Unary {
                op: UnaryOp::Not,
                operand: throwing,
            },
        );
        let is_throwing = self.emit(
            Type::Bool,
            Op::Unary {
                op: UnaryOp::Not,
                operand: not_throwing,
            },
        );
        let raise = self.new_block();
        let cont = self.new_block();
        self.terminate(Terminator::Branch {
            condition: is_throwing,
            then_block: raise,
            then_args: Vec::new(),
            else_block: cont,
            else_args: Vec::new(),
        });
        self.switch_to(raise);
        let signal = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::Throw,
                operand: sent,
            },
        );
        // Route through `propagate`, the same path a `throw` statement takes — an `is_exception`
        // branch into the enclosing `catch`, or out of the body when none — rather than an outright
        // jump to the handler. The signal is always the exception, so `propagate`'s non-exception
        // continuation is unreachable; close it off into `cont` to keep the block terminated.
        self.propagate(signal);
        self.terminate(Terminator::Jump {
            target: cont,
            args: Vec::new(),
        });
        self.switch_to(cont);
        // **A `yield` can also be resumed as a `return`** — the generator's `return(v)`, which a
        // `for-of` left early calls to close it (D-392). The suspension becomes `return v` right here,
        // routed through every `finally` around it. Only a yield: an await is never resumed that way.
        // The runtime sets and clears the flag around the resume, so reading it is all this costs.
        if !is_await {
            let this = self.read(this_slot);
            let returning = self.emit(
                Type::Unknown,
                Op::PropertyLoad {
                    object: this,
                    key: PropertyKey::new(GEN_RETURNING_KEY),
                },
            );
            let finish = self.new_block();
            let resume = self.new_block();
            self.terminate(Terminator::Branch {
                condition: returning,
                then_block: finish,
                then_args: Vec::new(),
                else_block: resume,
                else_args: Vec::new(),
            });
            self.switch_to(finish);
            self.emit_return(Some(sent));
            if !self.scope().terminated {
                self.terminate(Terminator::Jump {
                    target: resume,
                    args: Vec::new(),
                });
            }
            self.switch_to(resume);
        }
        sent
    }

    /// `yield* inner` (D-423), the specification's delegation loop: the inner iterator and its
    /// `next` are read once; each `next(v)` the delegating generator receives is forwarded as
    /// `next(v)`, a `throw(e)` to the inner `throw` (closing the iterator and throwing a `TypeError`
    /// when it has none), a `return(v)` to the inner `return` (returning `v` when it has none); each
    /// result must be an object, and the value of the inner result that is `done` is the value of
    /// the expression — or, under a forwarded `return`, what the delegating generator returns.
    ///
    /// In an async generator the inner iterator is `inner[Symbol.asyncIterator]()` and every result
    /// is awaited; a sync iterator standing in for a missing async one gets the effect of
    /// `CreateAsyncFromSyncIterator` instead — its results are not awaited, their values are. The
    /// loop's state lives in generator locals, since every turn suspends.
    ///
    /// Recorded shortcut: a sync generator yields the inner result's `value` rather than handing the
    /// inner result object itself through.
    fn lower_yield_delegate(&mut self, argument: Option<&Expression<'_>>) -> ValueId {
        let is_async = self
            .scope()
            .generator
            .as_ref()
            .is_some_and(|generator| generator.is_async_generator);
        let source = match argument {
            Some(argument) => self.value_expression(argument),
            None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
        };
        let source_slot = self.temporary();
        self.write(source_slot, source);
        let iterator_slot = self.temporary();
        let wrapped_slot = is_async.then(|| self.temporary());
        if let Some(wrapped_slot) = wrapped_slot {
            // `GetIterator(inner, async)`: `inner[Symbol.asyncIterator]`, or a sync iterator from
            // `inner[Symbol.iterator]` when that is nullish.
            let source = self.read(source_slot);
            let key = self.well_known_symbol_value("asyncIterator");
            let method = self.emit(
                Type::Unknown,
                Op::ComputedLoad {
                    object: source,
                    key,
                },
            );
            let method = self.propagate(method);
            let method_slot = self.temporary();
            self.write(method_slot, method);
            let nullish = self.is_nullish(method);
            let sync_block = self.new_block();
            let async_block = self.new_block();
            let join = self.new_block();
            self.terminate(Terminator::Branch {
                condition: nullish,
                then_block: sync_block,
                then_args: Vec::new(),
                else_block: async_block,
                else_args: Vec::new(),
            });
            for (block, wrapped) in [(sync_block, true), (async_block, false)] {
                self.switch_to(block);
                let method = if wrapped {
                    let source = self.read(source_slot);
                    let key = self.well_known_symbol_value("iterator");
                    let method = self.emit(
                        Type::Unknown,
                        Op::ComputedLoad {
                            object: source,
                            key,
                        },
                    );
                    self.propagate(method)
                } else {
                    self.read(method_slot)
                };
                let source = self.read(source_slot);
                let iterator = self.emit(
                    Type::Unknown,
                    Op::Call {
                        callee: method,
                        this_value: source,
                        args: Vec::new(),
                    },
                );
                let iterator = self.propagate(iterator);
                // A sync iterator is wrapped by `CreateAsyncFromSyncIterator` (D-433), after which
                // it is an async iterator like any other.
                let iterator = if wrapped {
                    let wrapped = self.emit(
                        Type::Unknown,
                        Op::Unary {
                            op: UnaryOp::AsyncFromSyncIterator,
                            operand: iterator,
                        },
                    );
                    self.propagate(wrapped)
                } else {
                    iterator
                };
                self.write(iterator_slot, iterator);
                let flag = self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
                self.write(wrapped_slot, flag);
                self.terminate(Terminator::Jump {
                    target: join,
                    args: Vec::new(),
                });
            }
            self.switch_to(join);
        } else {
            let source = self.read(source_slot);
            let key = self.well_known_symbol_value("iterator");
            let method = self.emit(
                Type::Unknown,
                Op::ComputedLoad {
                    object: source,
                    key,
                },
            );
            let method = self.propagate(method);
            let source = self.read(source_slot);
            let iterator = self.emit(
                Type::Unknown,
                Op::Call {
                    callee: method,
                    this_value: source,
                    args: Vec::new(),
                },
            );
            let iterator = self.propagate(iterator);
            self.write(iterator_slot, iterator);
        }
        let iterator = self.read(iterator_slot);
        self.require_object(iterator, "the iterator is not an object");
        let iterator = self.read(iterator_slot);
        let next = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: iterator,
                key: PropertyKey::new("next"),
            },
        );
        let next = self.propagate(next);
        let next_slot = self.temporary();
        self.write(next_slot, next);
        // What the delegating generator was resumed with, and how: 0 `next`, 1 `throw`, 2 `return`.
        let received_slot = self.temporary();
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        self.write(received_slot, undefined);
        let mode_slot = self.temporary();
        let zero = self.emit(Type::Number, Op::Const(Constant::Number(0.0)));
        self.write(mode_slot, zero);
        let inner_slot = self.temporary();
        let result_slot = self.temporary();

        let head = self.new_block();
        let got = self.new_block();
        let exit = self.new_block();
        self.terminate(Terminator::Jump {
            target: head,
            args: Vec::new(),
        });
        self.switch_to(head);
        let forward_next = self.new_block();
        let other = self.new_block();
        let forward_throw = self.new_block();
        let forward_return = self.new_block();
        let is_next = self.mode_is(mode_slot, 0.0);
        self.terminate(Terminator::Branch {
            condition: is_next,
            then_block: forward_next,
            then_args: Vec::new(),
            else_block: other,
            else_args: Vec::new(),
        });
        self.switch_to(other);
        let is_throw = self.mode_is(mode_slot, 1.0);
        self.terminate(Terminator::Branch {
            condition: is_throw,
            then_block: forward_throw,
            then_args: Vec::new(),
            else_block: forward_return,
            else_args: Vec::new(),
        });

        // `next(received)`, through the `next` read once.
        self.switch_to(forward_next);
        let next = self.read(next_slot);
        self.delegate_call(next, iterator_slot, received_slot, inner_slot);
        self.terminate(Terminator::Jump {
            target: got,
            args: Vec::new(),
        });

        // `throw(received)`: forwarded, or — with no `throw` to forward to — the iterator closed and
        // a `TypeError` raised, since the inner iterator never learned of the error.
        self.switch_to(forward_throw);
        let iterator = self.read(iterator_slot);
        let method = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: iterator,
                key: PropertyKey::new("throw"),
            },
        );
        let method = self.propagate(method);
        let method_slot = self.temporary();
        self.write(method_slot, method);
        let missing = self.is_nullish(method);
        let call_throw = self.new_block();
        let no_throw = self.new_block();
        self.terminate(Terminator::Branch {
            condition: missing,
            then_block: no_throw,
            then_args: Vec::new(),
            else_block: call_throw,
            else_args: Vec::new(),
        });
        self.switch_to(call_throw);
        let method = self.read(method_slot);
        self.delegate_call(method, iterator_slot, received_slot, inner_slot);
        self.terminate(Terminator::Jump {
            target: got,
            args: Vec::new(),
        });
        self.switch_to(no_throw);
        self.delegate_close(iterator_slot, wrapped_slot);
        self.throw_type_error("the delegated iterator has no throw method");
        self.terminate(Terminator::Jump {
            target: exit,
            args: Vec::new(),
        });

        // `return(received)`: forwarded, or — with no `return` — the delegating generator returns.
        // An async generator's value was awaited once already, by the runtime before it resumed the
        // body (`AsyncGeneratorUnwrapYieldResumption`, D-423); awaiting it here too was a second
        // `then` lookup and a tick ahead of `GetMethod(iterator, "return")` (D-451).
        self.switch_to(forward_return);
        let iterator = self.read(iterator_slot);
        let method = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: iterator,
                key: PropertyKey::new("return"),
            },
        );
        let method = self.propagate(method);
        self.write(method_slot, method);
        let missing = self.is_nullish(method);
        let call_return = self.new_block();
        let no_return = self.new_block();
        self.terminate(Terminator::Branch {
            condition: missing,
            then_block: no_return,
            then_args: Vec::new(),
            else_block: call_return,
            else_args: Vec::new(),
        });
        self.switch_to(call_return);
        let method = self.read(method_slot);
        self.delegate_call(method, iterator_slot, received_slot, inner_slot);
        self.terminate(Terminator::Jump {
            target: got,
            args: Vec::new(),
        });
        self.switch_to(no_return);
        let received = self.read(received_slot);
        let received = if is_async {
            self.yield_value(received, true)
        } else {
            received
        };
        self.emit_return(Some(received));
        if !self.scope().terminated {
            self.terminate(Terminator::Jump {
                target: exit,
                args: Vec::new(),
            });
        }

        // The inner result: awaited (an async iterator's), required to be an object, then `done`.
        self.switch_to(got);
        if let Some(wrapped_slot) = wrapped_slot {
            let wrapped = self.read(wrapped_slot);
            let awaiting = self.new_block();
            let checked = self.new_block();
            self.terminate(Terminator::Branch {
                condition: wrapped,
                then_block: checked,
                then_args: Vec::new(),
                else_block: awaiting,
                else_args: Vec::new(),
            });
            self.switch_to(awaiting);
            let inner = self.read(inner_slot);
            let inner = self.yield_value(inner, true);
            self.write(inner_slot, inner);
            self.terminate(Terminator::Jump {
                target: checked,
                args: Vec::new(),
            });
            self.switch_to(checked);
        }
        let inner = self.read(inner_slot);
        self.require_object(inner, "the iterator result is not an object");
        let inner = self.read(inner_slot);
        let done = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: inner,
                key: PropertyKey::new("done"),
            },
        );
        let done = self.propagate(done);
        let finished = self.new_block();
        let more = self.new_block();
        self.terminate(Terminator::Branch {
            condition: done,
            then_block: finished,
            then_args: Vec::new(),
            else_block: more,
            else_args: Vec::new(),
        });

        // Done: the value is the expression's — or, under a forwarded `return`, the generator's.
        self.switch_to(finished);
        let value = self.delegate_value(inner_slot, wrapped_slot);
        self.write(result_slot, value);
        let returning = self.mode_is(mode_slot, 2.0);
        let finish_return = self.new_block();
        self.terminate(Terminator::Branch {
            condition: returning,
            then_block: finish_return,
            then_args: Vec::new(),
            else_block: exit,
            else_args: Vec::new(),
        });
        self.switch_to(finish_return);
        let value = self.read(result_slot);
        let value = if is_async {
            self.yield_value(value, true)
        } else {
            value
        };
        self.emit_return(Some(value));
        if !self.scope().terminated {
            self.terminate(Terminator::Jump {
                target: exit,
                args: Vec::new(),
            });
        }

        // Not done: yield the value — not awaited again in an async generator — and loop with what
        // the generator is resumed with. A sync generator hands the inner result object through
        // untouched (its `value` is not read), as `GeneratorYield(innerResult)` does (D-432).
        self.switch_to(more);
        if is_async {
            let value = self.delegate_value(inner_slot, wrapped_slot);
            self.delegate_suspend(value, received_slot, mode_slot, GEN_YIELD_SIGNAL);
        } else {
            let inner = self.read(inner_slot);
            self.delegate_suspend(inner, received_slot, mode_slot, GEN_YIELD_RAW_SIGNAL);
        }
        self.terminate(Terminator::Jump {
            target: head,
            args: Vec::new(),
        });

        self.switch_to(exit);
        self.read(result_slot)
    }

    /// Whether the `yield*` resumption mode in `slot` is `mode`.
    fn mode_is(&mut self, slot: u32, mode: f64) -> ValueId {
        let held = self.read(slot);
        let wanted = self.emit(Type::Number, Op::Const(Constant::Number(mode)));
        self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: held,
                right: wanted,
            },
        )
    }

    /// `method.call(iterator, received)` for `yield*`, its result left in `inner_slot`.
    fn delegate_call(
        &mut self,
        method: ValueId,
        iterator_slot: u32,
        received_slot: u32,
        inner_slot: u32,
    ) {
        let iterator = self.read(iterator_slot);
        let received = self.read(received_slot);
        let inner = self.emit(
            Type::Unknown,
            Op::Call {
                callee: method,
                this_value: iterator,
                args: vec![received],
            },
        );
        let inner = self.propagate(inner);
        self.write(inner_slot, inner);
    }

    /// The `value` of the inner result in `inner_slot` — awaited when a sync iterator stands in for
    /// an async one (`CreateAsyncFromSyncIterator`).
    fn delegate_value(&mut self, inner_slot: u32, wrapped_slot: Option<u32>) -> ValueId {
        let inner = self.read(inner_slot);
        let value = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: inner,
                key: PropertyKey::new("value"),
            },
        );
        let value = self.propagate(value);
        let Some(wrapped_slot) = wrapped_slot else {
            return value;
        };
        let out = self.temporary();
        self.write(out, value);
        let wrapped = self.read(wrapped_slot);
        let awaiting = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: wrapped,
            then_block: awaiting,
            then_args: Vec::new(),
            else_block: join,
            else_args: Vec::new(),
        });
        self.switch_to(awaiting);
        let value = self.read(out);
        let value = self.yield_value(value, true);
        self.write(out, value);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
        self.read(out)
    }

    /// Closes the `yield*` iterator in `iterator_slot` with a normal completion — its `return()`
    /// called when it has one, the result awaited for an async iterator and required to be an object.
    fn delegate_close(&mut self, iterator_slot: u32, wrapped_slot: Option<u32>) {
        let iterator = self.read(iterator_slot);
        let method = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: iterator,
                key: PropertyKey::new("return"),
            },
        );
        let method = self.propagate(method);
        let method_slot = self.temporary();
        self.write(method_slot, method);
        let missing = self.is_nullish(method);
        let call = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: missing,
            then_block: join,
            then_args: Vec::new(),
            else_block: call,
            else_args: Vec::new(),
        });
        self.switch_to(call);
        let method = self.read(method_slot);
        let iterator = self.read(iterator_slot);
        let result = self.emit(
            Type::Unknown,
            Op::Call {
                callee: method,
                this_value: iterator,
                args: Vec::new(),
            },
        );
        let result = self.propagate(result);
        let result_slot = self.temporary();
        self.write(result_slot, result);
        if let Some(wrapped_slot) = wrapped_slot {
            let wrapped = self.read(wrapped_slot);
            let awaiting = self.new_block();
            let checked = self.new_block();
            self.terminate(Terminator::Branch {
                condition: wrapped,
                then_block: checked,
                then_args: Vec::new(),
                else_block: awaiting,
                else_args: Vec::new(),
            });
            self.switch_to(awaiting);
            let result = self.read(result_slot);
            let result = self.yield_value(result, true);
            self.write(result_slot, result);
            self.terminate(Terminator::Jump {
                target: checked,
                args: Vec::new(),
            });
            self.switch_to(checked);
        }
        let result = self.read(result_slot);
        self.require_object(result, "the iterator's return() result is not an object");
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
    }

    /// Suspends a `yield*` on `value` — a `yield` the delegation loop resumes itself: what the
    /// generator was resumed with goes to `received_slot` and how (0 `next`, 1 `throw`, 2 `return`)
    /// to `mode_slot`, where [`Self::yield_value`] would raise or return on the spot.
    fn delegate_suspend(
        &mut self,
        value: ValueId,
        received_slot: u32,
        mode_slot: u32,
        signal: f64,
    ) {
        let this_slot = self.slot("this");
        let this = self.read(this_slot);
        self.emit_effect(Op::PropertyStore {
            object: this,
            key: PropertyKey::new(GEN_YIELDED_KEY),
            value,
            strict: false,
        });
        if self
            .scope()
            .generator
            .as_ref()
            .is_some_and(|generator| generator.is_async_generator)
        {
            let this = self.read(this_slot);
            let flag = self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
            self.emit_effect(Op::PropertyStore {
                object: this,
                key: PropertyKey::new(GEN_AWAITING_KEY),
                value: flag,
                strict: false,
            });
        }
        let state = {
            let generator = self
                .scope_mut()
                .generator
                .as_mut()
                .expect("yield* is lowered only inside a generator");
            let state = generator.next_state;
            generator.next_state += 1;
            state
        };
        let this = self.read(this_slot);
        let state_const = self.emit(Type::Number, Op::Const(Constant::Number(f64::from(state))));
        self.emit_effect(Op::PropertyStore {
            object: this,
            key: PropertyKey::new(GEN_STATE_KEY),
            value: state_const,
            strict: false,
        });
        let signal = self.emit(Type::Number, Op::Const(Constant::Number(signal)));
        self.terminate(Terminator::Return(Some(signal)));

        let resume = self.new_block();
        self.scope_mut()
            .generator
            .as_mut()
            .expect("checked above")
            .resumes
            .push((state, resume));
        self.switch_to(resume);
        let this = self.read(this_slot);
        let sent = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: this,
                key: PropertyKey::new(GEN_SENT_KEY),
            },
        );
        self.write(received_slot, sent);
        let this = self.read(this_slot);
        let throwing = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: this,
                key: PropertyKey::new(GEN_THROW_KEY),
            },
        );
        let this = self.read(this_slot);
        let cleared = self.emit(Type::Bool, Op::Const(Constant::Bool(false)));
        self.emit_effect(Op::PropertyStore {
            object: this,
            key: PropertyKey::new(GEN_THROW_KEY),
            value: cleared,
            strict: false,
        });
        let this = self.read(this_slot);
        let returning = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: this,
                key: PropertyKey::new(GEN_RETURNING_KEY),
            },
        );
        let join = self.new_block();
        for (condition, mode) in [(throwing, 1.0), (returning, 2.0)] {
            let set = self.new_block();
            let rest = self.new_block();
            self.terminate(Terminator::Branch {
                condition,
                then_block: set,
                then_args: Vec::new(),
                else_block: rest,
                else_args: Vec::new(),
            });
            self.switch_to(set);
            let mode = self.emit(Type::Number, Op::Const(Constant::Number(mode)));
            self.write(mode_slot, mode);
            self.terminate(Terminator::Jump {
                target: join,
                args: Vec::new(),
            });
            self.switch_to(rest);
        }
        let mode = self.emit(Type::Number, Op::Const(Constant::Number(0.0)));
        self.write(mode_slot, mode);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
    }

    /// Throws a `TypeError` when `value` is `null` or `undefined` — `RequireObjectCoercible`.
    fn require_coercible(&mut self, value: ValueId) {
        self.require_coercible_for(value, "cannot destructure null or undefined");
    }

    /// [`Self::require_coercible`] with the `TypeError`'s message.
    fn require_coercible_for(&mut self, value: ValueId, message: &str) {
        let nullish = self.is_nullish(value);
        let fail = self.new_block();
        let ok = self.new_block();
        self.terminate(Terminator::Branch {
            condition: nullish,
            then_block: fail,
            then_args: Vec::new(),
            else_block: ok,
            else_args: Vec::new(),
        });
        self.switch_to(fail);
        self.throw_type_error(message);
        self.terminate(Terminator::Jump {
            target: ok,
            args: Vec::new(),
        });
        self.switch_to(ok);
    }

    /// Throws a `TypeError` carrying `message` unless `value` is an object (or a function).
    fn require_object(&mut self, value: ValueId, message: &str) {
        let kind = self.emit(
            Type::String,
            Op::Unary {
                op: UnaryOp::TypeOf,
                operand: value,
            },
        );
        let function = self.emit(
            Type::String,
            Op::Const(Constant::String("function".to_owned())),
        );
        let is_function = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: kind,
                right: function,
            },
        );
        let ok = self.new_block();
        let not_function = self.new_block();
        let maybe_null = self.new_block();
        let fail = self.new_block();
        self.terminate(Terminator::Branch {
            condition: is_function,
            then_block: ok,
            then_args: Vec::new(),
            else_block: not_function,
            else_args: Vec::new(),
        });
        self.switch_to(not_function);
        let object = self.emit(
            Type::String,
            Op::Const(Constant::String("object".to_owned())),
        );
        let is_object = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: kind,
                right: object,
            },
        );
        self.terminate(Terminator::Branch {
            condition: is_object,
            then_block: maybe_null,
            then_args: Vec::new(),
            else_block: fail,
            else_args: Vec::new(),
        });
        self.switch_to(maybe_null);
        let null = self.emit(Type::Null, Op::Const(Constant::Null));
        let is_null = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: value,
                right: null,
            },
        );
        self.terminate(Terminator::Branch {
            condition: is_null,
            then_block: fail,
            then_args: Vec::new(),
            else_block: ok,
            else_args: Vec::new(),
        });
        self.switch_to(fail);
        self.throw_type_error(message);
        self.terminate(Terminator::Jump {
            target: ok,
            args: Vec::new(),
        });
        self.switch_to(ok);
    }

    /// Whether an expression is a `yield` that [`Self::lower_yield`] can handle here (not a
    /// delegating `yield*`, and inside a generator).
    fn is_plain_yield(&self, expression: &Expression<'_>) -> bool {
        matches!(expression, Expression::YieldExpression(yield_expression)
            if !yield_expression.delegate)
            && self.scope().generator.is_some()
    }

    /// Whether an expression is an `await` this position can suspend on (D-249) — inside an async
    /// body, where `await` reuses the `yield` machinery. Like `yield`, only the simple positions
    /// below take it; a complex one keeps no compiler temporary live across the suspension only
    /// because it is refused.
    fn is_plain_await(&self, expression: &Expression<'_>) -> bool {
        matches!(expression, Expression::AwaitExpression(_))
            && self
                .scope()
                .generator
                .as_ref()
                .is_some_and(|generator| generator.is_async)
    }

    /// Parks `value` in a generator-local slot — a property of the generator's frame — so it
    /// survives a suspension, returning the slot to read it back with [`Self::reload`]. A `yield`
    /// in expression position leaves the operands evaluated before it live across the return the
    /// suspension compiles to; as compiler temporaries they would be gone when the generator is
    /// re-entered, so they are spilled here and reloaded after (D-276).
    fn spill(&mut self, value: ValueId) -> u32 {
        let name = format!(" spill{}", self.spill_counter);
        self.spill_counter += 1;
        let slot = self.declare(&name);
        self.write(slot, value);
        slot
    }

    /// `object[key]`'s key, evaluated after `object` — which, when the key may suspend (`o[yield]`),
    /// is spilled across the suspension and read back (D-423). Answers both.
    fn computed_key_after(&mut self, object: ValueId, key: &Expression<'_>) -> (ValueId, ValueId) {
        if self.scope().generator.is_some() && self.expression_may_yield(key) {
            let slot = self.spill(object);
            let key = self.value_expression(key);
            return (self.reload(slot), key);
        }
        (object, self.expression(key))
    }

    /// Reads back a value [`Self::spill`] parked, after the suspension it had to survive (D-276).
    fn reload(&mut self, slot: u32) -> ValueId {
        self.read(slot)
    }

    /// Whether evaluating `expression` could suspend here — a `yield`, or an `await` in an async
    /// body — not counting one inside a nested function or class, which belongs to that body. Used
    /// to decide whether a compound expression must spill its earlier operands before this one
    /// (D-276). **Conservative in the safe direction:** an unrecognised shape answers `false`, and
    /// the cost of a missed suspension is only that the plain path refuses it rather than a value
    /// lost across a resume — the general `yield`-in-expression arm still refuses what no handler
    /// has spilled for.
    fn expression_may_yield(&self, expression: &Expression<'_>) -> bool {
        use Expression as E;
        use oxc_ast::ast::Argument;
        use oxc_ast::ast::ArrayExpressionElement as Element;
        let is_async = self
            .scope()
            .generator
            .as_ref()
            .is_some_and(|generator| generator.is_async);
        let yields = |me: &Self, expression: &Expression<'_>| me.expression_may_yield(expression);
        let argument_yields = |me: &Self, argument: &Argument<'_>| {
            argument
                .as_expression()
                .is_some_and(|expression| me.expression_may_yield(expression))
        };
        match expression {
            E::YieldExpression(_) => true,
            E::AwaitExpression(_) => is_async,
            E::ParenthesizedExpression(inner) => yields(self, &inner.expression),
            E::UnaryExpression(unary) => yields(self, &unary.argument),
            E::BinaryExpression(binary) => {
                yields(self, &binary.left) || yields(self, &binary.right)
            }
            E::LogicalExpression(logical) => {
                yields(self, &logical.left) || yields(self, &logical.right)
            }
            E::PrivateInExpression(private_in) => yields(self, &private_in.right),
            E::ConditionalExpression(conditional) => {
                yields(self, &conditional.test)
                    || yields(self, &conditional.consequent)
                    || yields(self, &conditional.alternate)
            }
            E::SequenceExpression(sequence) => sequence.expressions.iter().any(|e| yields(self, e)),
            E::AssignmentExpression(assignment) => yields(self, &assignment.right),
            E::StaticMemberExpression(member) => yields(self, &member.object),
            E::ComputedMemberExpression(member) => {
                yields(self, &member.object) || yields(self, &member.expression)
            }
            E::CallExpression(call) => {
                yields(self, &call.callee)
                    || call.arguments.iter().any(|a| argument_yields(self, a))
            }
            E::NewExpression(new) => {
                yields(self, &new.callee) || new.arguments.iter().any(|a| argument_yields(self, a))
            }
            E::ArrayExpression(array) => array.elements.iter().any(|element| match element {
                Element::SpreadElement(spread) => yields(self, &spread.argument),
                Element::Elision(_) => false,
                other => other
                    .as_expression()
                    .is_some_and(|expression| yields(self, expression)),
            }),
            E::ObjectExpression(object) => self.object_may_yield(object),
            _ => false,
        }
    }

    /// Whether an object literal has a `yield`/`await` in a property value, a computed key, or a
    /// spread source — the parts that are evaluated as the object is built (D-281). An accessor's
    /// value is a function literal, built synchronously, so it is not one; its computed *key* is.
    fn object_may_yield(&self, object: &oxc_ast::ast::ObjectExpression<'_>) -> bool {
        object.properties.iter().any(|property| match property {
            ObjectPropertyKind::ObjectProperty(property) => {
                let value_yields = matches!(property.kind, oxc_ast::ast::PropertyKind::Init)
                    && self.expression_may_yield(&property.value);
                let key_yields = property.computed
                    && property
                        .key
                        .as_expression()
                        .is_some_and(|expression| self.expression_may_yield(expression));
                value_yields || key_yields
            }
            ObjectPropertyKind::SpreadProperty(spread) => {
                self.expression_may_yield(&spread.argument)
            }
        })
    }

    /// A value expression that may itself be a `yield` or an `await` — the right side of an
    /// initialiser or a simple assignment, the positions where the sent/awaited value is bound
    /// with nothing else live across the suspension.
    fn value_expression(&mut self, expression: &Expression<'_>) -> ValueId {
        // See through parentheses: `(yield x)`, which is how a `yield` reaches an operand position
        // at all — its precedence needs them — wraps the yield this handles (D-276).
        if let Expression::ParenthesizedExpression(inner) = expression {
            return self.value_expression(&inner.expression);
        }
        // `a, b`: each operand's value is dropped before the next runs, so any may suspend.
        if let Expression::SequenceExpression(sequence) = expression {
            let mut result = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            for expression in &sequence.expressions {
                result = self.value_expression(expression);
            }
            return result;
        }
        if self.is_plain_yield(expression) {
            let Expression::YieldExpression(yield_expression) = expression else {
                unreachable!("is_plain_yield checked the shape")
            };
            return self.lower_yield(yield_expression.argument.as_ref(), false);
        }
        // `v = yield* inner`: the delegation keeps its state in generator locals, so it is safe
        // wherever a plain `yield` is (D-423).
        if let Expression::YieldExpression(delegating) = expression
            && delegating.delegate
            && self.scope().generator.is_some()
        {
            return self.lower_yield_delegate(delegating.argument.as_ref());
        }
        if self.is_plain_await(expression) {
            let Expression::AwaitExpression(await_expression) = expression else {
                unreachable!("is_plain_await checked the shape")
            };
            // `await e` suspends exactly as `yield e` does; the driver resumes with the settled
            // value, which becomes the expression's result.
            return self.lower_yield(Some(&await_expression.argument), true);
        }
        self.expression(expression)
    }

    /// Lowers a nested function and returns its id plus the names it captured.
    ///
    /// The captures come back as *names* because they must be resolved again in the **enclosing**
    /// scope — the inner function knows which slot a capture lands in, and the outer one knows
    /// which value to put there. Pairing those two lists by position is the contract
    /// [`Function::captures`] describes, and building them anywhere but together is how a
    /// closure ends up reading an uninitialised slot.
    ///
    /// `binds_this` is false for an arrow function, and that one flag is the whole of
    /// `this`-binding semantics. A non-arrow **declares** `this`, so it shadows. An arrow does
    /// not, so a `this` inside it resolves outward and becomes an ordinary capture (D-81) —
    /// which is exactly what the language specifies, and it falls out of the scope machinery
    /// rather than needing a rule of its own.
    /// A class method's source text (D-431): the `MethodDefinition`, which a `static` prefix is
    /// not part of — `static m() {}` is `"m() {}"`.
    fn method_source(&self, method: &oxc_ast::ast::MethodDefinition<'_>) -> Option<(u32, u32)> {
        let mut start = method.span.start;
        // A decorator is part of the class element, not of the method's source text (D-436).
        if let Some(last) = method.decorators.last()
            && let Some(text) = &self.source_text
            && let Some(rest) = text.get(last.span.end as usize..)
        {
            let skipped = rest.len() - skip_trivia(rest).len();
            start = last.span.end + u32::try_from(skipped).unwrap_or(0);
        }
        if method.r#static
            && let Some(text) = &self.source_text
            && let Some(rest) = text.get(start as usize..)
            && let Some(after) = rest.strip_prefix("static")
        {
            let skipped = after.len() - skip_trivia(after).len() + "static".len();
            start += u32::try_from(skipped).unwrap_or(0);
        }
        Some((start, method.span.end))
    }

    /// A class or object method's function, routed to the generator machinery when it is `async`,
    /// `*`, or both — exactly as a `function` declaration is. The class member loop used to call
    /// `lower_function` unconditionally, so `async m() { await x }`, `*g() { yield }`, and
    /// `static async m()` refused `await`/`yield`; an object literal's methods already took this
    /// path, so only class bodies were wrong (D-289).
    fn lower_method(
        &mut self,
        name: &str,
        function: &oxc_ast::ast::Function<'_>,
    ) -> (FunctionId, Vec<String>) {
        // A class method or accessor has no `[[Construct]]` (D-428), and has a home object.
        self.method_pending = true;
        let lowered = {
            if function.generator || function.r#async {
                self.lower_generator(
                    name,
                    &function.params,
                    function.body.as_deref(),
                    None,
                    function.r#async,
                    function.r#async && function.generator,
                    true,
                )
            } else {
                self.lower_function(
                    name,
                    &function.params,
                    function.body.as_deref(),
                    None,
                    true,
                    &[],
                )
            }
        };
        self.non_constructors.insert(lowered.0.0);
        lowered
    }

    fn lower_function(
        &mut self,
        name: &str,
        params: &oxc_ast::ast::FormalParameters<'_>,
        body: Option<&oxc_ast::ast::FunctionBody<'_>>,
        expression_body: Option<&Expression<'_>>,
        binds_this: bool,
        // Instance fields to run before the body — non-empty only for a base class's explicit
        // constructor, where they initialise each instance ahead of the user's code (D-263).
        constructor_fields: &[(FieldKey, Option<&Expression<'_>>)],
    ) -> (FunctionId, Vec<String>) {
        let source = self.pending_source.take();
        // Strict if the enclosing code is, or its own directive prologue says so.
        let strict = self.strict || body.is_some_and(|body| has_use_strict(&body.directives));
        let was = std::mem::replace(&mut self.strict, strict);
        let permits = self.eval_permits;
        let method = std::mem::take(&mut self.method_pending);
        if binds_this {
            self.eval_permits = EvalPermits {
                super_call: self.derived_constructor_pending,
                in_field: false,
                super_property: method,
            };
        }
        let lowered = self.lower_function_inner(
            name,
            params,
            body,
            expression_body,
            binds_this,
            constructor_fields,
        );
        self.eval_permits = permits;
        self.strict = was;
        if binds_this && !strict {
            self.functions[lowered.0.0 as usize].sloppy_this = true;
        }
        self.stamp_source(lowered.0, source);
        lowered
    }

    /// Records `range` of the current source text as `function`'s `[[SourceText]]` (D-431).
    fn stamp_source(&mut self, function: FunctionId, range: Option<(u32, u32)>) {
        // **Only a range inside the text it names**: the backend copies `start..end` of `text` into
        // the binary and the runtime reads it back unchecked, so a range from some other text is
        // dropped (the function then prints as native code) rather than stored.
        if let (Some((start, end)), Some(text)) = (range, &self.source_text)
            && start <= end
            && text.is_char_boundary(start as usize)
            && end as usize <= text.len()
            && text.is_char_boundary(end as usize)
            && let Some(slot) = self.functions.get_mut(function.0 as usize)
        {
            slot.source = Some(crisol_ir::SourceText {
                text: text.clone(),
                start,
                end,
            });
        }
    }

    /// [`Lowering::lower_function`] once its strictness is settled.
    fn lower_function_inner(
        &mut self,
        name: &str,
        params: &oxc_ast::ast::FormalParameters<'_>,
        body: Option<&oxc_ast::ast::FunctionBody<'_>>,
        expression_body: Option<&Expression<'_>>,
        binds_this: bool,
        constructor_fields: &[(FieldKey, Option<&Expression<'_>>)],
    ) -> (FunctionId, Vec<String>) {
        let returns_this = std::mem::take(&mut self.derived_constructor_pending);
        let class_constructor = std::mem::take(&mut self.class_constructor_pending);
        let index = self.functions.len();
        let mut function = Function::new(name);
        // Stamped here rather than left at zero: `verify_module` checks it against the
        // position, so a missed one fails the build instead of producing a closure that runs
        // whichever function happens to be first.
        function.id = FunctionId(u32::try_from(index).unwrap_or(u32::MAX));
        // The JS-visible `.length` and `.name` the runtime stamps on the closure (D-298).
        function.arity = arity_of(params);
        function.js_name = self.js_name(name);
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
            returns_this,
        });

        if binds_this {
            // Ahead of the parameters so it is slot 0 in every ordinary function. `this` is a
            // reserved word, so no source name can collide with it.
            //
            // Recorded on the function rather than left to that ordering: the backend has to
            // know which slot to bind the incoming `this` to, and inferring it from the
            // position would break silently the day anything is declared earlier.
            let this_slot = self.declare("this");
            self.functions[index].this_slot = Some(this_slot);

            // `arguments` is **not** declared here. It is bound lazily, the first time a body
            // names it (see `slot`), so a function that never mentions it has exactly the slot
            // numbering it had before `arguments` existed. Declaring it eagerly shifted every
            // parameter down by one in every function, which broke closures in a way that only
            // showed under GC stress.
            self.binds_arguments.push(index);
            // A strict function, or one whose parameter list is not simple, gets the unmapped
            // `arguments` object whose `callee` throws (§10.4.4.6); a sloppy simple one gets
            // `callee` = itself.
            let simple = params.rest.is_none()
                && params.items.iter().all(|param| {
                    param.initializer.is_none()
                        && matches!(
                            param.pattern,
                            oxc_ast::ast::BindingPattern::BindingIdentifier(_)
                        )
                });
            self.functions[index].strict_arguments = self.strict || !simple;
            // Same ownership for `new.target`: this non-arrow function is where one reached from
            // here binds, and an arrow lowered inside it walks out to this (D-279).
            self.binds_new_target.push(index);
        }
        // A class constructor called rather than constructed is a `TypeError`, before anything
        // else — its fields, its parameters (D-430).
        if class_constructor {
            self.require_new();
        }
        // A derived constructor's `this` is unbound until `super()` (D-430) — a cell only when an
        // arrow inside may read or bind it, the only way another function reaches it.
        let derived_this_was_shared = self.shared.contains(DERIVED_THIS);
        if returns_this && binds_this {
            let shared = function_has_arrow(params, body);
            if shared {
                self.shared.insert(DERIVED_THIS.to_owned());
            } else {
                self.shared.remove(DERIVED_THIS);
            }
            self.declare_derived_this(shared);
        }

        // Whether this function gets the **mapped** `arguments` object (D-399): a sloppy plain
        // function (not a class constructor) whose simple parameters and body pass `maps_arguments`.
        let maps = binds_this
            && !self.strict
            && constructor_fields.is_empty()
            && !returns_this
            && body.is_some_and(|body| maps_arguments(params, body));
        // A constructor's instance-field initialisers run before the user's body in a base class
        // (D-263) and immediately after `super()` returns in a derived one (D-266), which is where
        // `this` first exists. Which it is falls out of whether the body calls `super`. In a base
        // class they run before the parameters are bound, too — `InitializeInstanceElements`
        // precedes the body's evaluation, defaults included — so `constructor(o = this.#x)` sees
        // the field, and no initialiser can name a parameter (D-423).
        let fields_after_super = !constructor_fields.is_empty()
            && body.is_some_and(|body| body.statements.iter().any(is_super_call_statement));
        if !constructor_fields.is_empty() && !fields_after_super {
            let this_slot = self.slot("this");
            self.emit_field_inits(this_slot, constructor_fields);
            // An initialiser naming an outer binding the parameters shadow captured it under that
            // name; the parameters get slots of their own, the capture keeps its slot.
            let mut names = Vec::new();
            for param in &params.items {
                collect_binding_names(&param.pattern, &mut names);
            }
            if let Some(rest) = &params.rest {
                collect_binding_names(&rest.rest.argument, &mut names);
            }
            let scope = self.scope_mut();
            for name in names {
                scope.slots.remove(&name);
            }
        }

        let mut parameter_slots = Vec::with_capacity(params.items.len());
        let mut shared_parameters = Vec::new();
        let parameter_expressions = has_parameter_expressions(params);
        let pending = self.enter_parameter_tdz(params);
        let outer_parameters =
            self.in_parameters
                .replace((index, binds_this, names_arguments(params)));
        let outer_names = std::mem::replace(&mut self.parameter_names, parameter_names_of(params));
        for param in &params.items {
            match (&param.pattern, &param.initializer) {
                // A plain parameter with no default: its slot *is* the binding, and the incoming
                // argument lands there directly. `declare`, not `slot`: a parameter shadows an
                // outer binding. A mapped function's parameter never needs a cell — it holds no
                // closure that could share it, whatever the by-name escape pass guessed.
                (oxc_ast::ast::BindingPattern::BindingIdentifier(identifier), None) => {
                    let slot = self.declare(identifier.name.as_str());
                    if self.shared.contains(identifier.name.as_str()) && !maps {
                        // **Into its cell now, before a later parameter's code runs** (D-457): a
                        // closure in a default — `(a, b = () => a)` — captures `a` as the cell it
                        // is, and wrapping it only after every default ran left that closure
                        // holding the bare argument where a cell belongs, so it read `undefined`.
                        if parameter_expressions {
                            self.wrap_parameter_in_cell(slot);
                        } else {
                            shared_parameters.push(slot);
                        }
                    }
                    parameter_slots.push(slot);
                }
                // A default (`a = 1` — oxc keeps the default in `initializer`, not the pattern),
                // an object, or an array parameter: a fresh slot receives the argument, the
                // default is applied if the argument was `undefined`, then `bind_pattern`
                // destructures it into the real bindings — the machinery a destructuring `let`
                // already uses (D-259).
                (pattern, initializer) => {
                    let slot = self.temporary();
                    parameter_slots.push(slot);
                    let mut arrived = self.emit(Type::Unknown, Op::Load { slot });
                    if let Some(default) = initializer {
                        let name = pattern.get_binding_identifier().map(|id| id.name.as_str());
                        arrived = self.default_if_undefined_named(arrived, default, name);
                    }
                    self.bind_pattern(pattern, arrived, false, param.span.start);
                }
            }
        }
        // A rest parameter (`...rest`) gathers the arguments past the fixed ones into a fresh
        // `Array`, built by the prologue from the function's own `argc`/`argv` — **not** from the
        // `arguments` object, which is an ordinary object the program can change (and an arrow
        // has none of its own).
        if let Some(rest) = &params.rest {
            let gathered = self.rest_parameter(index, params.items.len());
            self.bind_pattern(&rest.rest.argument, gathered, false, rest.rest.span.start);
        }
        self.in_parameters = outer_parameters;
        self.parameter_names = outer_names;
        for name in pending {
            self.leave_tdz(&name);
        }

        // A shared parameter arrives as a plain value — the caller has no cell to pass — so it
        // is wrapped here, before any of the body can read it. Read first, then make the cell:
        // `make_cell` overwrites the slot, and the incoming argument is what goes inside.
        for slot in shared_parameters {
            self.wrap_parameter_in_cell(slot);
        }

        // A sloppy plain function with simple parameters whose body names `arguments` gets the
        // **mapped** object (D-399): its parameters live on it from here on. Bound now rather than
        // at the first mention, so the object exists before any parameter is read, and copied into
        // a private slot so a sloppy `arguments = …` cannot move the parameters with it.
        if maps && let Some(arguments_slot) = self.bind_arguments() {
            let object = self.emit(
                Type::Object(None),
                Op::Load {
                    slot: arguments_slot,
                },
            );
            // Named, so a nested function that names a parameter can capture it (D-479).
            let arguments = self.declare(&mapped_arguments_name(index));
            self.emit_effect(Op::Store {
                slot: arguments,
                value: object,
            });
            self.functions[index].mapped_parameters =
                u32::try_from(parameter_slots.len()).unwrap_or(u32::MAX);
            self.mapped.insert(
                index,
                MappedParameters {
                    arguments,
                    slots: parameter_slots.clone(),
                },
            );
        }

        if let Some(body) = body {
            let mut parameters = Vec::new();
            for param in &params.items {
                collect_binding_names(&param.pattern, &mut parameters);
            }
            if let Some(rest) = &params.rest {
                collect_binding_names(&rest.rest.argument, &mut parameters);
            }
            let parameters: std::collections::HashSet<String> = parameters.into_iter().collect();
            // A body `var` that is not a parameter is a binding of the body's own environment,
            // never the outer one a parameter default captured under the same name (D-430): the
            // capture keeps its slot for the closure that holds it, and the name is declared
            // afresh here — `m(f = () => x) { var x; }` leaves `f` reading the outer `x`.
            let mut body_vars = Vec::new();
            collect_var_names(&body.statements, &mut body_vars);
            // Nor the binding a direct eval in the parameter list declared (D-450): that eval's
            // `var`s live in the parameters' environment, which a closure among the parameters
            // keeps, and the body's `var` of the name is a new binding of its own, `undefined`.
            for name in body_vars {
                if !parameters.contains(&name)
                    && (self
                        .scope()
                        .captures
                        .iter()
                        .any(|(captured, _)| *captured == name)
                        || self.parameter_eval_vars.contains(&(index, name.clone())))
                {
                    self.scope_mut().slots.remove(&name);
                }
            }
            // And a parameter's own name, when the parameters have expressions: then the body's
            // `var`s are an environment apart from the parameters' (D-458).
            if parameter_expressions {
                self.separate_body_variables(&body.statements, &parameters);
            }
            let variables = self.enter_eval_variables(&body.statements);
            // **Annex B asks for the parameter names only** (FunctionDeclarationInstantiation step
            // 32.a.i.2 consults `paramNames`, not `paramBindings`; D-450): a block `function
            // arguments() {}` gets no new `var` — the binding is the `arguments` object's — and
            // replaces the object when its declaration is evaluated. A parameter named
            // `arguments` is a parameter name, and keeps its value.
            self.hoist_annexb(&body.statements, &parameters);
            self.hoist(&body.statements);
            let mut fields_injected = !fields_after_super;
            let mut lower = |this: &mut Self| {
                for statement in &body.statements {
                    this.statement(statement);
                    if !fields_injected && is_super_call_statement(statement) {
                        let this_slot = this.slot("this");
                        this.emit_field_inits(this_slot, constructor_fields);
                        fields_injected = true;
                    }
                }
            };
            // A body declaring a `using` disposes its resources however it is left (D-419).
            match using_declarations(&body.statements) {
                Some(is_async) => self.disposal_scope(is_async, &mut lower),
                None => lower(self),
            }
            self.leave_eval_variables(variables);
        } else if let Some(expression) = expression_body {
            // A concise arrow body is an implicit return, not a statement.
            let value = self.expression(expression);
            self.terminate(Terminator::Return(Some(value)));
        }
        if !self.scope().terminated {
            if self.scope().returns_this {
                // A derived constructor that runs off the end answers its `this` binding (D-375) —
                // a `ReferenceError` if `super()` never bound it (D-430).
                let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                let this = self.derived_return(undefined);
                self.terminate(Terminator::Return(Some(this)));
            } else {
                // A function that runs off the end returns `undefined`.
                self.terminate(Terminator::Return(None));
            }
        }

        if binds_this {
            // Paired with the push above. Without this an arrow lowered after a nested function
            // would look up `arguments` in a function that had already finished.
            self.binds_arguments.pop();
            self.binds_new_target.pop();
        }
        if returns_this && binds_this {
            if derived_this_was_shared {
                self.shared.insert(DERIVED_THIS.to_owned());
            } else {
                self.shared.remove(DERIVED_THIS);
            }
        }
        let scope = self.scopes.pop().expect("just pushed");
        let names: Vec<String> = scope
            .captures
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let slots: Vec<u32> = scope.captures.iter().map(|(_, slot)| *slot).collect();
        self.functions[index].parameters = parameter_slots;
        self.functions[index].captures = slots;
        (
            FunctionId(u32::try_from(index).expect("functions fit in u32")),
            names,
        )
    }

    /// Emits the closure that binds a lowered function to its captured values.
    fn close_over(&mut self, function: FunctionId, names: &[String]) -> ValueId {
        let captures = names
            .iter()
            .map(|name| {
                // Resolved in the *enclosing* scope, which may itself capture it — a variable
                // read two functions down is captured at each level, which is what makes a
                // chain of closures work.
                let slot = self.slot(name);
                // Capture from where the variable actually lives: a generator local is on the
                // generator frame (its raw slot holds nothing), everything else in its slot. Either
                // way this yields the value for a plain variable and the *cell* for a shared one, so a
                // write through the capture stays visible and a capture of a generator's local reads
                // the value it holds rather than `undefined` (D-291).
                if let Some(key) = self.gen_local_key(slot) {
                    let this_slot = self.this_slot();
                    let this = self.emit(Type::Unknown, Op::Load { slot: this_slot });
                    self.emit(
                        Type::Unknown,
                        Op::PropertyLoad {
                            object: this,
                            key: PropertyKey::new(&key),
                        },
                    )
                } else {
                    self.emit(Type::Unknown, Op::Load { slot })
                }
            })
            .collect();
        // An arrow, a method, an accessor, a generator or an async function has no
        // `[[Construct]]` (D-428).
        let constructor = !self.non_constructors.contains(&function.0);
        // A non-strict ordinary function: the legacy `caller`/`arguments` apply (D-431).
        let sloppy = constructor && self.functions[function.index() as usize].sloppy_this;
        // Its active calls are what `f.caller`/`f.arguments` report (D-450).
        if sloppy {
            self.functions[function.index() as usize].legacy_reflection = true;
        }
        let closure = self.emit(
            Type::Object(None),
            Op::Closure {
                function,
                captures,
                constructor,
                sloppy,
            },
        );
        // Stamp the closure with its `.length` and `.name` (D-298). Read from the function the frontend
        // just lowered; a user function had neither property before this.
        let js_name = self.functions[function.index() as usize].js_name.clone();
        let arity = self.functions[function.index() as usize].arity;
        let name = self.emit(Type::String, Op::Const(Constant::String(js_name)));
        let length = self.emit(Type::Number, Op::Const(Constant::Number(f64::from(arity))));
        self.emit_effect(Op::NameClosure {
            closure,
            name,
            length,
        });
        if let Some(&kind) = self.function_kinds.get(&function.0) {
            self.emit_effect(Op::FunctionKind { closure, kind });
        }
        closure
    }

    /// Lowers a class to the two objects it is made of.
    ///
    /// A `class` is sugar, and desugaring it here rather than inventing an IR node keeps the
    /// object model honest: a class **is** a constructor function whose `prototype` property
    /// holds an object carrying the methods. Every instance shares that one prototype object,
    /// which is why methods are stored on it once rather than copied per instance — an
    /// implementation that stored them on the instance would work until someone compared two
    /// objects' methods for identity, or counted `Object.keys`.
    fn class(
        &mut self,
        class: &oxc_ast::ast::Class<'_>,
        name: &str,
        reuse_slot: Option<u32>,
        is_expression: bool,
    ) -> ValueId {
        // **All parts of a class are strict code**, whatever surrounds it.
        let was = std::mem::replace(&mut self.strict, true);
        let value = self.class_body(class, name, reuse_slot, is_expression);
        self.strict = was;
        value
    }

    /// [`Lowering::class`] under strict mode.
    fn class_body(
        &mut self,
        class: &oxc_ast::ast::Class<'_>,
        name: &str,
        reuse_slot: Option<u32>,
        is_expression: bool,
    ) -> ValueId {
        let name_key = self.class_name_key.take();
        // **Decorators** (D-436): the class's own are evaluated first, outside the class scope —
        // before its name is bound and before its heritage — and the decorator runtime is made for
        // this evaluation. The array the runtime answers lives in a hidden cell the constructor and
        // the static initialiser capture.
        let decorated = decorators::class_is_decorated(class);
        let decoration = decorated.then(|| {
            let suspends = self.scope().generator.is_some();
            let runtime = self.decorator_runtime();
            let runtime = self.hold(runtime, suspends);
            let class_decorators = self.decorator_list(&class.decorators, suspends);
            let cell_name = format!(" decorations{}", self.scope().next_slot);
            let slot = self.declare(&cell_name);
            self.make_cell(slot);
            self.shared.insert(cell_name.clone());
            let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            self.write(slot, undefined);
            (runtime, class_decorators, cell_name, slot)
        });
        let decoration_cell = decoration.as_ref().map(|(_, _, name, _)| name.clone());
        let member_index = if decorated {
            decorators::member_indices(class)
        } else {
            HashMap::new()
        };
        let mut members: Vec<Option<decorators::Decorated<'_, '_>>> =
            (0..member_index.len()).map(|_| None).collect();
        // A field's key, wrapped when the field at `position` is decorated.
        let decorate_field = |position: usize, key: FieldKey| match (
            member_index.get(&position),
            &decoration_cell,
        ) {
            (Some(&member), Some(cell)) => {
                FieldKey::Decorated(Box::new(key), cell.clone(), decorators::member_base(member))
            }
            _ => key,
        };
        // A named class binds its own name for its methods to see — `class C { m() { return C; }
        // }`. The binding is made here, before any method is lowered, so a method captures it; a
        // cell when the name is shared, exactly as a named function's own name is (see `hoist`),
        // because the value it will hold — the constructor — does not exist until the bottom of
        // this function, where it is written back (D-271).
        //
        // **It is the class scope's own binding, not the outer one** (D-430): immutable (`C = 1`
        // inside the class is a `TypeError`), in its dead zone through the heritage and the
        // computed keys (`class C extends C {}` is a `ReferenceError`), and independent of a
        // declaration's outer binding, which code outside may reassign. Its name is scoped to the
        // body: what the name meant outside is remembered and restored below, so the class does
        // not leak or clobber an enclosing binding (D-273); a declaration then writes its outer
        // binding — the slot `hoist` made, which a sibling may have captured.
        let shadowed = class
            .id
            .as_ref()
            .map(|_| self.scope().slots.get(name).copied());
        let name_slot = class.id.as_ref().map(|_| {
            // A slot of its own under a hidden name — `declare`d, so a generator keeps it across a
            // suspension — that the class's name then points at.
            let hidden = format!(" classname{}", self.scope().next_slot);
            let slot = self.declare(&hidden);
            self.scope_mut().slots.insert(name.to_owned(), slot);
            if self.shared.contains(name) {
                self.make_cell(slot);
            }
            let hole = self.emit(Type::Unknown, Op::Const(Constant::Empty));
            self.write(slot, hole);
            let function = self.scope().function;
            self.tdz.insert((function, slot), false);
            self.mark_immutable(name, Immutable::Const);
            slot
        });
        // While a member's function is lowered the name counts as initialised: no member can run
        // before the class exists, so it needs no dead-zone check (D-430).
        let inner = name_slot.map(|slot| (self.scope().function, slot));
        // `extends`: evaluate the parent once and expose it to the methods as the grammar-illegal
        // names ` super` (the parent constructor) and ` superproto` (its prototype), which a
        // method or the constructor captures exactly when it writes `super`.
        // `value_expression`: nothing is live yet, so `class extends (yield) {}` may suspend here.
        let parent = class
            .heritage
            .as_ref()
            .map(|heritage| self.value_expression(&heritage.expression));
        let mut parent_prototype = None;
        if let Some(parent) = parent {
            // `null`, or a constructor whose `prototype` is an object or `null`; anything else is
            // a `TypeError` before any member is defined (D-428).
            let proto = self.emit(
                Type::Unknown,
                Op::Unary {
                    op: UnaryOp::ClassHeritage,
                    operand: parent,
                },
            );
            let proto = self.propagate(proto);
            parent_prototype = Some(proto);
        }
        // The class's private names, made fresh for this evaluation — so a class expression evaluated
        // twice has two distinct `#x`s — and in scope for every member, the heritage aside (D-417).
        let (private_names, instance_brand, static_brand) = self.declare_private_names(class);
        self.private_scopes.push(private_names);

        // Inside a generator a computed key may suspend (`[yield]`), so what the class keeps live
        // across its members — the prototype, the parent, the static members awaiting the
        // constructor — is held in generator locals there and read back at each use (D-423).
        // Elsewhere a value is held as itself, which costs nothing.
        let suspends = self.scope().generator.is_some();
        let parent = parent.map(|parent| self.hold(parent, suspends));
        let shape = crisol_value::ShapeId::from_index(0);
        let prototype = self.emit(Type::Object(None), Op::CreateObject { shape });
        // An instance inherits the parent's methods through the prototype chain:
        // `B.prototype.[[Prototype]] = A.prototype`.
        if let Some(parent_prototype) = parent_prototype {
            self.emit_effect(Op::SetPrototype {
                object: prototype,
                prototype: parent_prototype,
            });
        }
        let prototype = self.hold(prototype, suspends);
        // The home objects (D-430): the prototype for an instance member, and the constructor —
        // written once it exists — for a static one, which is also what `super(...)` asks for its
        // parent. Made only when a member can name `super` (a derived class's constructor always
        // does, if only implicitly).
        let uses_super = class_uses_super(class);
        let home_slot = uses_super.then(|| {
            let prototype = self.fetch(prototype);
            self.home_cell(prototype)
        });
        let class_slot = (uses_super || parent.is_some()).then(|| {
            let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            self.home_cell(undefined)
        });
        // **The constructor is made before any member is evaluated**, as the specification makes it
        // (D-430): `C.prototype.constructor` is the prototype's first property — which a computed
        // `['constructor']()` method then replaces — and `length`, `name` and `prototype` lead the
        // constructor's own. Its instance fields are known from the source alone; a computed key,
        // evaluated in source order in the loop below, reaches it through a cell made here.
        let mut constructor_method: Option<&oxc_ast::ast::MethodDefinition<'_>> = None;
        let mut fields: Vec<(FieldKey, Option<&Expression<'_>>)> = Vec::new();
        // Every instance gains the brand before its first field (D-417).
        if let Some(brand) = instance_brand {
            fields.push((FieldKey::Brand(brand), None));
        }
        // A method decorator's `addInitializer` runs on each instance before its fields (D-436).
        if let Some(cell) = &decoration_cell
            && class.body.body.iter().any(|element| {
                matches!(element, oxc_ast::ast::ClassElement::MethodDefinition(method)
                    if !method.r#static && !method.decorators.is_empty())
            })
        {
            fields.push((
                FieldKey::DecoratorExtras(cell.clone(), decorators::RESULT_PROTO_EXTRAS),
                None,
            ));
        }
        let mut instance_key_cells: Vec<u32> = Vec::new();
        for (position, element) in class.body.body.iter().enumerate() {
            let before = fields.len();
            match element {
                oxc_ast::ast::ClassElement::MethodDefinition(method)
                    if !method.r#static
                        && !method.computed
                        && method.key.static_name().as_deref() == Some("constructor")
                        && !matches!(method.key, Key::NumericLiteral(_)) =>
                {
                    constructor_method = Some(method);
                }
                oxc_ast::ast::ClassElement::PropertyDefinition(property) if !property.r#static => {
                    if let oxc_ast::ast::PropertyKey::PrivateIdentifier(field) = &property.key {
                        if let Some(binding) = self.private_binding(field.name.as_str()) {
                            fields.push((
                                FieldKey::Private(binding.key, private_key(field)),
                                property.value.as_ref(),
                            ));
                        }
                    } else {
                        let named = property
                            .key
                            .static_name()
                            .filter(|_| !matches!(property.key, Key::NumericLiteral(_)))
                            .map(|key| key.to_string());
                        match named {
                            Some(name) => {
                                fields.push((FieldKey::Named(name), property.value.as_ref()))
                            }
                            None => {
                                // A cell, since the constructor captures it before the loop writes it.
                                let slot_name = format!(" fieldkey{}", self.scope().next_slot);
                                let slot = self.declare(&slot_name);
                                self.make_cell(slot);
                                self.shared.insert(slot_name.clone());
                                instance_key_cells.push(slot);
                                fields
                                    .push((FieldKey::Computed(slot_name), property.value.as_ref()));
                            }
                        }
                    }
                }
                // An auto-accessor's storage is an instance field, in source order (D-430).
                oxc_ast::ast::ClassElement::AccessorProperty(accessor) if !accessor.r#static => {
                    if let Some(storage) = self.private_binding(&accessor_storage_name(accessor)) {
                        fields.push((
                            FieldKey::Private(storage.key, accessor_label(accessor)),
                            accessor.value.as_ref(),
                        ));
                    }
                }
                _ => {}
            }
            // A decorated field's definition runs through its decorators' initialisers (D-436).
            if fields.len() > before
                && let Some((key, initialiser)) = fields.pop()
            {
                fields.push((decorate_field(position, key), initialiser));
            }
        }
        let has_parent = parent.is_some();
        let home = self.enter_constructor_home(home_slot, class_slot);
        self.set_initialised(inner, true);
        let constructor = match constructor_method {
            Some(method) => {
                // The fields are injected into the constructor body — at the top for a base class,
                // after `super()` for a derived one, which `lower_function` tells apart by whether
                // the body calls `super` (D-263/D-266).
                self.derived_constructor_pending = has_parent;
                self.class_constructor_pending = true;
                self.method_pending = true;
                let (id, captures) = self.lower_function(
                    &format!("{name}.constructor"),
                    &method.value.params,
                    method.value.body.as_deref(),
                    None,
                    true,
                    &fields,
                );
                // A class's source text is the whole class (D-431).
                self.stamp_source(id, Some((class.span.start, class.span.end)));
                self.close_over(id, &captures)
            }
            None => {
                // No explicit constructor: the class still needs one, because `new` has to call
                // something. A base class's runs the field initialisers; a derived class's calls
                // `super()` first so the parent runs before the fields (D-252).
                let (id, captures) = if has_parent {
                    self.implicit_derived_constructor(name, &fields)
                } else {
                    self.implicit_constructor(name, &fields)
                };
                self.stamp_source(id, Some((class.span.start, class.span.end)));
                self.close_over(id, &captures)
            }
        };
        self.leave_names(home);
        self.set_initialised(inner, false);
        // `{ [k]: class {} }` names the class from the key, before any static member (D-430).
        if let Some(key) = name_key {
            self.emit_effect(Op::NameComputed {
                closure: constructor,
                key,
            });
        }
        // The static home object and `super(...)`'s active function (D-430).
        if let Some(slot) = class_slot {
            self.write(slot, constructor);
        }
        {
            let prototype = self.fetch(prototype);
            self.emit_effect(Op::PropertyStore {
                object: constructor,
                key: PropertyKey::new("prototype"),
                value: prototype,
                strict: false,
            });
            // `C.prototype.constructor === C` (made non-enumerable with the methods below).
            self.emit_effect(Op::PropertyStore {
                object: prototype,
                key: PropertyKey::new("constructor"),
                value: constructor,
                strict: false,
            });
        }
        // A static call reaches the parent's statics through the constructor's own chain:
        // `B.[[Prototype]] = A` — but `class extends null` keeps `Function.prototype` (D-430).
        if let Some(parent) = parent {
            let parent = self.fetch(parent);
            let null = self.emit(Type::Null, Op::Const(Constant::Null));
            let is_null = self.emit(
                Type::Bool,
                Op::Compare {
                    op: CompareOp::StrictEqual,
                    left: parent,
                    right: null,
                },
            );
            let link = self.new_block();
            let after = self.new_block();
            self.terminate(Terminator::Branch {
                condition: is_null,
                then_block: after,
                then_args: Vec::new(),
                else_block: link,
                else_args: Vec::new(),
            });
            self.switch_to(link);
            self.emit_effect(Op::SetPrototype {
                object: constructor,
                prototype: parent,
            });
            self.terminate(Terminator::Jump {
                target: after,
                args: Vec::new(),
            });
            self.switch_to(after);
        }
        let constructor = self.hold(constructor, suspends);
        // Static methods, accessors and computed members, in source order, installed on the
        // constructor once every member is evaluated (D-261, D-270).
        let mut statics: Vec<(StaticKey, oxc_ast::ast::MethodDefinitionKind, Held)> = Vec::new();
        // Static fields and `static {}` blocks, in source order, for the static initialiser (D-417).
        let mut static_fields: Vec<StaticElement<'_, '_>> = Vec::new();
        // One synthetic slot per static computed field key, named apart from any identifier by its
        // space; the instance ones are the cells made above, filled in the same order.
        let mut instance_key_cells = instance_key_cells.into_iter();
        for (position, element) in class.body.body.iter().enumerate() {
            // An element's decorators are evaluated before its key, in source order (D-436); what
            // the element makes is recorded below for the runtime.
            let element_decorators = member_index.get(&position).map(|&member| {
                let list = decorators::element_decorators(element);
                (member, self.decorator_list(list, suspends))
            });
            let method = match element {
                oxc_ast::ast::ClassElement::MethodDefinition(method) => method,
                // `x = 1;` / `static x = 1;` / `#x = 1;` — an instance or static field, named,
                // private, or computed. A private name keeps its `#` and is otherwise an ordinary
                // named field (D-274).
                oxc_ast::ast::ClassElement::PropertyDefinition(property) => {
                    // `#x = v`: added under the class's private name for `#x` (D-417).
                    if let oxc_ast::ast::PropertyKey::PrivateIdentifier(field) = &property.key {
                        let Some(binding) = self.private_binding(field.name.as_str()) else {
                            continue;
                        };
                        if property.r#static {
                            let key = FieldKey::Private(binding.key, private_key(field));
                            let key = decorate_field(position, key);
                            static_fields.push(StaticElement::Field(key, property.value.as_ref()));
                        }
                        decorators::record(
                            &mut members,
                            element_decorators,
                            decorators::ElementKind::Field,
                            property.r#static,
                            Some(field),
                            decorators::DecoratedKey::Private,
                            None,
                            None,
                        );
                        continue;
                    }
                    // A numeric key is named by its canonical string (`0.0000001` is `"1e-7"`), which the
                    // computed path's `ToPropertyKey` produces (D-423).
                    let named = property
                        .key
                        .static_name()
                        .filter(|_| !matches!(property.key, Key::NumericLiteral(_)))
                        .map(|key| key.to_string());
                    let decorated_key = named
                        .as_ref()
                        .map(|name| decorators::DecoratedKey::Named(name.clone()));
                    match named {
                        Some(name) if property.r#static => {
                            static_fields.push(StaticElement::Field(
                                decorate_field(position, FieldKey::Named(name)),
                                property.value.as_ref(),
                            ));
                        }
                        Some(_) => {}
                        // `[k] = v` / `static [k] = v` (and a numeric key, which is a name not
                        // known until coerced). The key is evaluated here, in source order, and
                        // parked in a slot the constructor reads so it is computed once rather than
                        // per instance (D-270).
                        None => {
                            let Some(key_value) = self.class_key_value(&property.key) else {
                                self.note("computed class field", property.span.start);
                                continue;
                            };
                            if element_decorators.is_some() {
                                let held = self.hold(key_value, suspends);
                                decorators::record(
                                    &mut members,
                                    element_decorators,
                                    decorators::ElementKind::Field,
                                    property.r#static,
                                    None,
                                    decorators::DecoratedKey::Computed(held),
                                    None,
                                    None,
                                );
                            }
                            if property.r#static {
                                let slot_name = format!(" sfieldkey{}", self.scope().next_slot);
                                let slot = self.declare(&slot_name);
                                self.bind(&slot_name, slot, key_value);
                                static_fields.push(StaticElement::Field(
                                    decorate_field(position, FieldKey::Computed(slot_name)),
                                    property.value.as_ref(),
                                ));
                            } else if let Some(slot) = instance_key_cells.next() {
                                self.write(slot, key_value);
                            }
                        }
                    }
                    if let Some(key) = decorated_key {
                        decorators::record(
                            &mut members,
                            element_decorators,
                            decorators::ElementKind::Field,
                            property.r#static,
                            None,
                            key,
                            None,
                            None,
                        );
                    }
                    continue;
                }
                // `static { … }` — run with the static fields, in source order (D-417).
                oxc_ast::ast::ClassElement::StaticBlock(block) => {
                    static_fields.push(StaticElement::Block(block));
                    continue;
                }
                // `accessor x = v` / `static accessor [k]` / `accessor #x` (D-430).
                oxc_ast::ast::ClassElement::AccessorProperty(accessor) => {
                    let Some(storage) = self.private_binding(&accessor_storage_name(accessor))
                    else {
                        continue;
                    };
                    let storage = storage.key;
                    let label = accessor_label(accessor);
                    if let oxc_ast::ast::PropertyKey::PrivateIdentifier(field) = &accessor.key {
                        let getter =
                            self.auto_accessor(&format!("get #{}", field.name), &storage, false);
                        let setter =
                            self.auto_accessor(&format!("set #{}", field.name), &storage, true);
                        if element_decorators.is_some() {
                            let first = self.hold(getter, suspends);
                            let second = self.hold(setter, suspends);
                            decorators::record(
                                &mut members,
                                element_decorators,
                                decorators::ElementKind::Accessor,
                                accessor.r#static,
                                Some(field),
                                decorators::DecoratedKey::Private,
                                Some(first),
                                Some(second),
                            );
                        }
                        if let Some(binding) = self.private_binding(field.name.as_str()) {
                            for (cell, closure) in
                                [(binding.getter, getter), (binding.setter, setter)]
                            {
                                if let Some(cell) = cell {
                                    let slot = self.slot(&cell);
                                    self.write(slot, closure);
                                }
                            }
                        }
                    } else {
                        let named = accessor
                            .key
                            .static_name()
                            .filter(|_| !matches!(accessor.key, Key::NumericLiteral(_)))
                            .map(|key| key.to_string());
                        let key = match named {
                            Some(_) => None,
                            None => {
                                let Some(key) = self.class_key_value(&accessor.key) else {
                                    self.note("computed accessor name", accessor.span.start);
                                    continue;
                                };
                                Some(key)
                            }
                        };
                        let getter = self.auto_accessor(&label, &storage, false);
                        let setter = self.auto_accessor(&label, &storage, true);
                        if element_decorators.is_some() {
                            let decorated_key = match (&named, key) {
                                (Some(name), _) => decorators::DecoratedKey::Named(name.clone()),
                                (None, Some(key)) => {
                                    decorators::DecoratedKey::Computed(self.hold(key, suspends))
                                }
                                (None, None) => decorators::DecoratedKey::Private,
                            };
                            let first = self.hold(getter, suspends);
                            let second = self.hold(setter, suspends);
                            decorators::record(
                                &mut members,
                                element_decorators,
                                decorators::ElementKind::Accessor,
                                accessor.r#static,
                                None,
                                decorated_key,
                                Some(first),
                                Some(second),
                            );
                        }
                        if accessor.r#static {
                            let static_key = |me: &mut Self| match (&named, key) {
                                (Some(name), _) => StaticKey::Named(name.clone()),
                                (None, Some(key)) => StaticKey::Computed(me.hold(key, suspends)),
                                (None, None) => unreachable!("a computed key was evaluated"),
                            };
                            let first = static_key(self);
                            let getter = self.hold(getter, suspends);
                            statics.push((first, oxc_ast::ast::MethodDefinitionKind::Get, getter));
                            let second = static_key(self);
                            let setter = self.hold(setter, suspends);
                            statics.push((second, oxc_ast::ast::MethodDefinitionKind::Set, setter));
                        } else {
                            let prototype = self.fetch(prototype);
                            match (&named, key) {
                                (Some(name), _) => self.emit_effect(Op::DefineAccessor {
                                    object: prototype,
                                    key: PropertyKey::new(name),
                                    getter,
                                    setter,
                                }),
                                (None, Some(key)) => self.emit_effect(Op::ComputedDefineAccessor {
                                    object: prototype,
                                    key,
                                    getter,
                                    setter,
                                }),
                                (None, None) => {}
                            }
                        }
                    }
                    if accessor.r#static {
                        static_fields.push(StaticElement::Field(
                            decorate_field(position, FieldKey::Private(storage, label)),
                            accessor.value.as_ref(),
                        ));
                    }
                    continue;
                }
                _ => {
                    self.note("class member that is not a method", class.span.start);
                    continue;
                }
            };
            // `#m() {}`, `get #x() {}`: the closure goes into the cell `declare_private_names` made
            // for it, never onto the prototype or the constructor — an object reaches it only by
            // passing the class's brand check (D-417).
            if let oxc_ast::ast::PropertyKey::PrivateIdentifier(field) = &method.key {
                let binding = self.private_binding(field.name.as_str());
                let (cell, label) = match method.kind {
                    oxc_ast::ast::MethodDefinitionKind::Get => (
                        binding.and_then(|binding| binding.getter),
                        format!("get #{}", field.name),
                    ),
                    oxc_ast::ast::MethodDefinitionKind::Set => (
                        binding.and_then(|binding| binding.setter),
                        format!("set #{}", field.name),
                    ),
                    _ => (
                        binding.and_then(|binding| binding.method),
                        format!("#{}", field.name),
                    ),
                };
                self.next_js_name = Some(label);
                let home = self.enter_member_home(method.r#static, home_slot, class_slot);
                self.set_initialised(inner, true);
                self.pending_source = self.method_source(method);
                let (id, captures) =
                    self.lower_method(&format!("{name}.#{}", field.name), &method.value);
                let closure = self.close_over(id, &captures);
                self.leave_names(home);
                self.set_initialised(inner, false);
                if element_decorators.is_some() {
                    let held = self.hold(closure, suspends);
                    decorators::record(
                        &mut members,
                        element_decorators,
                        decorators::method_kind(method.kind),
                        method.r#static,
                        Some(field),
                        decorators::DecoratedKey::Private,
                        Some(held),
                        None,
                    );
                }
                if let Some(cell) = cell {
                    let slot = self.slot(&cell);
                    self.write(slot, closure);
                }
                continue;
            }
            // A method name, or a computed one that falls to the `else`.
            // A numeric key is named by its canonical string (`0.0000001` is `"1e-7"`), which the
            // computed path's `ToPropertyKey` produces (D-423).
            let named = method
                .key
                .static_name()
                .filter(|_| !matches!(method.key, Key::NumericLiteral(_)))
                .map(|key| key.to_string());
            let Some(method_name) = named else {
                // A computed member — `[k]() {}`, `get [k]() {}`, `static [k]() {}`. The key is
                // evaluated here, in source order with the other members, whatever it lands on: a
                // method goes through the computed store, an accessor through the computed accessor
                // operation (D-270), and a `static` one is parked until the constructor it belongs
                // on exists (D-261).
                let Some(computed_key) = self.class_key_value(&method.key) else {
                    self.note("computed method name", method.span.start);
                    continue;
                };
                let home = self.enter_member_home(method.r#static, home_slot, class_slot);
                self.set_initialised(inner, true);
                self.pending_source = self.method_source(method);
                let (id, captures) =
                    self.lower_method(&format!("{name}.<computed>"), &method.value);
                let closure = self.close_over(id, &captures);
                self.leave_names(home);
                self.set_initialised(inner, false);
                // A computed *method* is named from its key at run time (D-324) — a computed accessor
                // is named by the runtime define-accessor op instead (D-323), so this is only the
                // plain-method case. Named here, before a `static` one is parked, so the stamp travels
                // with the closure to wherever it is installed.
                if matches!(method.kind, oxc_ast::ast::MethodDefinitionKind::Method) {
                    self.emit_effect(Op::NameComputed {
                        closure,
                        key: computed_key,
                    });
                }
                if element_decorators.is_some() {
                    let key = self.hold(computed_key, suspends);
                    let held = self.hold(closure, suspends);
                    decorators::record(
                        &mut members,
                        element_decorators,
                        decorators::method_kind(method.kind),
                        method.r#static,
                        None,
                        decorators::DecoratedKey::Computed(key),
                        Some(held),
                        None,
                    );
                }
                if method.r#static {
                    let key = self.hold(computed_key, suspends);
                    let closure = self.hold(closure, suspends);
                    statics.push((StaticKey::Computed(key), method.kind, closure));
                    continue;
                }
                let prototype = self.fetch(prototype);
                let absent = self.placeholder();
                match method.kind {
                    oxc_ast::ast::MethodDefinitionKind::Get => {
                        self.emit_effect(Op::ComputedDefineAccessor {
                            object: prototype,
                            key: computed_key,
                            getter: closure,
                            setter: absent,
                        });
                    }
                    oxc_ast::ast::MethodDefinitionKind::Set => {
                        self.emit_effect(Op::ComputedDefineAccessor {
                            object: prototype,
                            key: computed_key,
                            getter: absent,
                            setter: closure,
                        });
                    }
                    _ => {
                        self.emit_effect(Op::ComputedDefine {
                            object: prototype,
                            key: computed_key,
                            value: closure,
                        });
                    }
                }
                continue;
            };
            if method_name == "constructor" && !method.r#static && !method.computed {
                // Already lowered, ahead of every member (D-430).
                continue;
            }
            let home = self.enter_member_home(method.r#static, home_slot, class_slot);
            self.set_initialised(inner, true);
            self.pending_source = self.method_source(method);
            let (id, captures) = self.lower_method(&format!("{name}.{method_name}"), &method.value);
            let closure = self.close_over(id, &captures);
            self.leave_names(home);
            self.set_initialised(inner, false);
            if element_decorators.is_some() {
                let held = self.hold(closure, suspends);
                decorators::record(
                    &mut members,
                    element_decorators,
                    decorators::method_kind(method.kind),
                    method.r#static,
                    None,
                    decorators::DecoratedKey::Named(method_name.clone()),
                    Some(held),
                    None,
                );
            }
            // A static method goes on the constructor, which is not built yet — collected and
            // installed below (D-261).
            if method.r#static {
                let closure = self.hold(closure, suspends);
                statics.push((StaticKey::Named(method_name), method.kind, closure));
                continue;
            }
            let prototype = self.fetch(prototype);
            // A class body's accessors are accessors, exactly as a literal's are — and a
            // class method is **not** enumerable, which `crisol_define_accessor` does not
            // arrange, so that difference is recorded rather than quietly wrong (D-213).
            match method.kind {
                oxc_ast::ast::MethodDefinitionKind::Get => {
                    let absent = self.placeholder();
                    self.emit_effect(Op::DefineAccessor {
                        object: prototype,
                        key: PropertyKey::new(&method_name),
                        getter: closure,
                        setter: absent,
                    });
                }
                oxc_ast::ast::MethodDefinitionKind::Set => {
                    let absent = self.placeholder();
                    self.emit_effect(Op::DefineAccessor {
                        object: prototype,
                        key: PropertyKey::new(&method_name),
                        getter: absent,
                        setter: closure,
                    });
                }
                _ => {
                    self.emit_effect(Op::PropertyDefine {
                        object: prototype,
                        key: PropertyKey::new(&method_name),
                        value: closure,
                    });
                }
            }
        }

        let constructor = self.fetch(constructor);
        let prototype = self.fetch(prototype);
        // Static members live on the constructor (D-261). The parent-chain link above already lets a
        // static method reach an inherited one. A static field's initialiser runs here, at class
        // definition — in the class scope, so `this` is the enclosing one rather than the
        // constructor, which is right for the `static x = 5` and `static y = Name.other` that make up
        // nearly all of them and recorded as a gap for the rest.
        for (key, kind, closure) in statics {
            let method_name = match key {
                StaticKey::Named(method_name) => method_name,
                StaticKey::Computed(key) => {
                    self.define_static_computed(constructor, key, kind, closure);
                    continue;
                }
            };
            // `static ['prototype']() {}` — a computed key spelled as a string, which the early
            // errors let through: defining over the non-configurable `prototype` is a `TypeError`
            // (D-423).
            if method_name == "prototype" {
                self.throw_type_error("Classes may not have a static property named 'prototype'");
                break;
            }
            let closure = self.fetch(closure);
            match kind {
                oxc_ast::ast::MethodDefinitionKind::Get => {
                    let absent = self.placeholder();
                    self.emit_effect(Op::DefineAccessor {
                        object: constructor,
                        key: PropertyKey::new(&method_name),
                        getter: closure,
                        setter: absent,
                    });
                }
                oxc_ast::ast::MethodDefinitionKind::Set => {
                    let absent = self.placeholder();
                    self.emit_effect(Op::DefineAccessor {
                        object: constructor,
                        key: PropertyKey::new(&method_name),
                        getter: absent,
                        setter: closure,
                    });
                }
                _ => {
                    self.emit_effect(Op::PropertyDefine {
                        object: constructor,
                        key: PropertyKey::new(&method_name),
                        value: closure,
                    });
                }
            }
        }
        // **Every method is defined before any static field runs**, and a class's members are
        // non-enumerable (unlike an object literal's) with `C.prototype` locked — done here, after
        // the last method and before the first static field, which stays an ordinary enumerable
        // property (D-377).
        self.emit_effect(Op::HideMembers {
            object: prototype,
            lock_prototype: false,
        });
        self.emit_effect(Op::HideMembers {
            object: constructor,
            lock_prototype: true,
        });
        // **The decorators are applied** to the members now in place, then to the class (D-436).
        // A private method or accessor's cell gets the function its decorators left; the class the
        // program sees is the class decorators' answer.
        let mut decorated_class = None;
        if let Some((runtime, class_decorators, _, cell_slot)) = &decoration {
            let result = self.apply_decorators(
                *runtime,
                *class_decorators,
                constructor,
                prototype,
                parent,
                &members,
                name,
                *cell_slot,
            );
            for (index, member) in members.iter().enumerate() {
                let Some(member) = member else { continue };
                let Some(field) = member.private else {
                    continue;
                };
                let Some(binding) = self.private_binding(field.name.as_str()) else {
                    continue;
                };
                let base = decorators::member_base(index);
                let cells = match member.kind {
                    decorators::ElementKind::Field => [None, None],
                    decorators::ElementKind::Method => [binding.method, None],
                    decorators::ElementKind::Getter => [binding.getter, None],
                    decorators::ElementKind::Setter => [binding.setter, None],
                    decorators::ElementKind::Accessor => [binding.getter, binding.setter],
                };
                for (offset, cell) in (2..).zip(cells) {
                    if let Some(cell) = cell {
                        let function = self.decoration_entry(result, base + offset);
                        let slot = self.slot(&cell);
                        self.write(slot, function);
                    }
                }
            }
            decorated_class = Some((
                result,
                self.decoration_entry(result, decorators::RESULT_CLASS),
            ));
        }
        let final_class = decorated_class.map_or(constructor, |(_, class)| class);
        // The inner name now has its value: written through the cell the methods captured, so a
        // method reading the class name sees the finished constructor (D-271) — and before the
        // static elements run, which may name it (`static y = C.#x`), as the specification
        // initialises the binding (D-417). With decorators it is the decorated class (D-436).
        if let Some(slot) = name_slot {
            self.write(slot, final_class);
        }
        // A static method decorator's `addInitializer` runs with the class before its static
        // fields (D-436).
        if let Some(cell) = &decoration_cell
            && class.body.body.iter().any(|element| {
                matches!(element, oxc_ast::ast::ClassElement::MethodDefinition(method)
                    if method.r#static && !method.decorators.is_empty())
            })
        {
            static_fields.insert(
                0,
                StaticElement::Field(
                    FieldKey::DecoratorExtras(cell.clone(), decorators::RESULT_STATIC_EXTRAS),
                    None,
                ),
            );
        }
        self.set_initialised(inner, true);
        // The static brand, then the static fields and blocks in source order, run by a static
        // initialiser called with the constructor as `this` — what a static initialiser's `this`
        // and an arrow inside one see (D-417).
        if static_brand.is_some() || !static_fields.is_empty() {
            // A static element's home object is the constructor (D-430).
            let home = match class_slot {
                Some(slot) => self.enter_names(&[(HOME, slot)]),
                None => Vec::new(),
            };
            let (id, captures) =
                self.static_initializer(name, static_brand.as_ref(), &static_fields);
            let initialiser = self.close_over(id, &captures);
            self.leave_names(home);
            let ran = self.emit(
                Type::Unknown,
                Op::Call {
                    callee: initialiser,
                    this_value: constructor,
                    args: Vec::new(),
                },
            );
            self.propagate(ran);
        }
        // A class decorator's `addInitializer` runs with the decorated class, last (D-436).
        if let Some((result, class)) = decorated_class {
            let extras = self.decoration_entry(result, decorators::RESULT_CLASS_EXTRAS);
            let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            let ran = self.emit(
                Type::Unknown,
                Op::Call {
                    callee: extras,
                    this_value: undefined,
                    args: vec![class],
                },
            );
            self.propagate(ran);
        }
        self.private_scopes.pop();
        // The inner name was scoped to the body: put the enclosing meaning back, so `var C = 1;
        // (class C {}); C` is still `1` and the name does not escape (D-273). The slot and its cell
        // live on, reachable only through the methods that captured them. A declaration's outer
        // binding then gets the class.
        if let Some(previous) = shadowed {
            match previous {
                Some(slot) => {
                    self.scope_mut().slots.insert(name.to_owned(), slot);
                }
                None => {
                    self.scope_mut().slots.remove(name);
                }
            }
            if !is_expression {
                let outer = match reuse_slot {
                    Some(slot) => slot,
                    None => self.declare(name),
                };
                self.write(outer, final_class);
            }
        }
        final_class
    }

    /// Static computed members, their keys already evaluated at definition — installed on the
    /// constructor now that it exists, an accessor through the computed accessor operation and a
    /// method through the computed store (D-270).
    fn define_static_computed(
        &mut self,
        constructor: ValueId,
        key: Held,
        kind: oxc_ast::ast::MethodDefinitionKind,
        closure: Held,
    ) {
        {
            let key = self.fetch(key);
            // `static ['prototype']() {}`: the constructor's `prototype` is non-configurable from
            // the moment the class exists, so defining over it is a `TypeError` (D-423). Crisol
            // locks it only once the members are in place, so the refusal is checked here.
            let prototype = self.emit(
                Type::String,
                Op::Const(Constant::String("prototype".to_owned())),
            );
            let is_prototype = self.emit(
                Type::Bool,
                Op::Compare {
                    op: CompareOp::StrictEqual,
                    left: key,
                    right: prototype,
                },
            );
            let fail = self.new_block();
            let ok = self.new_block();
            self.terminate(Terminator::Branch {
                condition: is_prototype,
                then_block: fail,
                then_args: Vec::new(),
                else_block: ok,
                else_args: Vec::new(),
            });
            self.switch_to(fail);
            self.throw_type_error("Classes may not have a static property named 'prototype'");
            self.terminate(Terminator::Jump {
                target: ok,
                args: Vec::new(),
            });
            self.switch_to(ok);
            let closure = self.fetch(closure);
            let absent = self.placeholder();
            match kind {
                oxc_ast::ast::MethodDefinitionKind::Get => {
                    self.emit_effect(Op::ComputedDefineAccessor {
                        object: constructor,
                        key,
                        getter: closure,
                        setter: absent,
                    });
                }
                oxc_ast::ast::MethodDefinitionKind::Set => {
                    self.emit_effect(Op::ComputedDefineAccessor {
                        object: constructor,
                        key,
                        getter: absent,
                        setter: closure,
                    });
                }
                _ => {
                    self.emit_effect(Op::ComputedDefine {
                        object: constructor,
                        key,
                        value: closure,
                    });
                }
            }
        }
    }

    /// Marks a class's inner name binding initialised or not for the code lowered next (D-430).
    fn set_initialised(&mut self, binding: Option<(usize, u32)>, initialised: bool) {
        if let Some(binding) = binding {
            self.tdz.insert(binding, initialised);
        }
    }

    /// Keeps `value` for use later in the same class definition: as itself, or — when something in
    /// between may suspend a generator — in a generator local (D-423).
    fn hold(&mut self, value: ValueId, suspends: bool) -> Held {
        if suspends {
            Held::Slot(self.spill(value))
        } else {
            Held::Value(value)
        }
    }

    /// The value [`Self::hold`] kept, read back where it is used.
    /// Points [`HOME`] at a class member's home object while it is lowered and closed over (D-430):
    /// the prototype for an instance member, the constructor for a static one. Answers what to
    /// restore with [`Self::leave_names`].
    fn enter_member_home(
        &mut self,
        is_static: bool,
        home_slot: Option<u32>,
        class_slot: Option<u32>,
    ) -> Vec<(String, Option<u32>)> {
        match if is_static { class_slot } else { home_slot } {
            Some(slot) => self.enter_names(&[(HOME, slot)]),
            None => Vec::new(),
        }
    }

    /// [`Self::enter_member_home`] for the constructor, which also reaches the class itself — what
    /// `super(...)` asks for its parent (D-430).
    fn enter_constructor_home(
        &mut self,
        home_slot: Option<u32>,
        class_slot: Option<u32>,
    ) -> Vec<(String, Option<u32>)> {
        let mut names = Vec::new();
        if let Some(slot) = home_slot {
            names.push((HOME, slot));
        }
        if let Some(slot) = class_slot {
            names.push((ACTIVE_CLASS, slot));
        }
        self.enter_names(&names)
    }

    fn fetch(&mut self, held: Held) -> ValueId {
        match held {
            Held::Value(value) => value,
            Held::Slot(slot) => self.reload(slot),
        }
    }

    /// A class member's computed key — which inside a generator may suspend, since the class holds
    /// its live values in generator locals there (D-423).
    ///
    /// Coerced with `ToPropertyKey` here, where the class is defined, so a key whose conversion
    /// throws throws now and in source order — not when a field is first initialised.
    fn class_key_value(&mut self, key: &Key<'_>) -> Option<ValueId> {
        let value = match key.as_expression() {
            Some(expression) if self.scope().generator.is_some() => {
                self.value_expression(expression)
            }
            _ => self.property_key_value(key)?,
        };
        if matches!(key, Key::NumericLiteral(_) | Key::StringLiteral(_)) {
            return Some(value);
        }
        Some(self.property_key_of(value))
    }

    /// A computed key that is read and then written through (`o[k] += v`, `o[k]++`, `o[k] ??= v`):
    /// converted **once**, before the read, so an object key's `toString` runs a single time
    /// (D-432). A key the IR knows is a number or a string is already as good as converted.
    /// `object` is the reference's base: `GetValue`'s `ToObject` comes first, so a nullish one is
    /// its `TypeError` before the key is converted.
    fn key_once(&mut self, object: ValueId, key: ValueId) -> ValueId {
        if matches!(self.type_of(key), Type::Number | Type::String) {
            return key;
        }
        self.require_coercible_for(object, "cannot read a property of null or undefined");
        let converted = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::ToKey,
                operand: key,
            },
        );
        self.propagate(converted)
    }

    /// `ToPropertyKey(value)`: `ToPrimitive` with the string hint, then a symbol as it is and
    /// anything else converted to a string (D-423).
    fn property_key_of(&mut self, value: ValueId) -> ValueId {
        let key = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::ToPropertyKey,
                operand: value,
            },
        );
        self.propagate(key)
    }

    // ---- Private names (D-417) -----------------------------------------------------------------

    /// Makes the private names a class declares, before any of its members is lowered, and answers
    /// what each private identifier binds to: a field gets a fresh private name in a hidden slot; a
    /// method or accessor gets a cell for its closure (written when the member is lowered — a cell,
    /// because a sibling method lowered earlier captures it) and is reached through the class's
    /// instance or static **brand**, one private name per class per placement. Also answers the
    /// brand slots, instance then static, when the class has any.
    fn declare_private_names(
        &mut self,
        class: &oxc_ast::ast::Class<'_>,
    ) -> (
        HashMap<String, PrivateBinding>,
        Option<PrivateKey>,
        Option<PrivateKey>,
    ) {
        let id = self.private_counter;
        self.private_counter += 1;
        // No `#`: every `" #…"` hidden name is a private method or accessor cell, so a member
        // named `#names` must not be able to spell the table's slot.
        let table = format!(" private-names@{id}");
        let mut count = 0u32;
        let mut fresh = || {
            let key = PrivateKey {
                table: table.clone(),
                index: count,
            };
            count += 1;
            key
        };
        let mut names: HashMap<String, PrivateBinding> = HashMap::new();
        let mut instance_brand: Option<PrivateKey> = None;
        let mut static_brand: Option<PrivateKey> = None;
        for element in &class.body.body {
            match element {
                oxc_ast::ast::ClassElement::PropertyDefinition(property) => {
                    let oxc_ast::ast::PropertyKey::PrivateIdentifier(field) = &property.key else {
                        continue;
                    };
                    names.insert(
                        field.name.to_string(),
                        PrivateBinding {
                            key: fresh(),
                            field: true,
                            method: None,
                            getter: None,
                            setter: None,
                        },
                    );
                }
                oxc_ast::ast::ClassElement::MethodDefinition(method) => {
                    let oxc_ast::ast::PropertyKey::PrivateIdentifier(field) = &method.key else {
                        continue;
                    };
                    let brand = if method.r#static {
                        &mut static_brand
                    } else {
                        &mut instance_brand
                    };
                    let brand = brand.get_or_insert_with(&mut fresh).clone();
                    let suffix = match method.kind {
                        oxc_ast::ast::MethodDefinitionKind::Get => " get",
                        oxc_ast::ast::MethodDefinitionKind::Set => " set",
                        _ => "",
                    };
                    let cell_name = format!(" #{}@{id}{suffix}", field.name);
                    self.shared.insert(cell_name.clone());
                    let slot = self.declare(&cell_name);
                    self.make_cell(slot);
                    let binding =
                        names
                            .entry(field.name.to_string())
                            .or_insert_with(|| PrivateBinding {
                                key: brand,
                                field: false,
                                method: None,
                                getter: None,
                                setter: None,
                            });
                    match method.kind {
                        oxc_ast::ast::MethodDefinitionKind::Get => binding.getter = Some(cell_name),
                        oxc_ast::ast::MethodDefinitionKind::Set => binding.setter = Some(cell_name),
                        _ => binding.method = Some(cell_name),
                    }
                }
                // `accessor x = v` (D-430): a private storage field under a name no source spells,
                // and — for `accessor #x` — the getter and setter cells of the private accessor.
                oxc_ast::ast::ClassElement::AccessorProperty(accessor) => {
                    names.insert(
                        accessor_storage_name(accessor),
                        PrivateBinding {
                            key: fresh(),
                            field: true,
                            method: None,
                            getter: None,
                            setter: None,
                        },
                    );
                    let oxc_ast::ast::PropertyKey::PrivateIdentifier(field) = &accessor.key else {
                        continue;
                    };
                    let brand = if accessor.r#static {
                        &mut static_brand
                    } else {
                        &mut instance_brand
                    };
                    let brand = brand.get_or_insert_with(&mut fresh).clone();
                    let getter = format!(" #{}@{id} get", field.name);
                    let setter = format!(" #{}@{id} set", field.name);
                    for cell in [&getter, &setter] {
                        self.shared.insert(cell.clone());
                        let slot = self.declare(cell);
                        self.make_cell(slot);
                    }
                    names.insert(
                        field.name.to_string(),
                        PrivateBinding {
                            key: brand,
                            field: false,
                            method: None,
                            getter: Some(getter),
                            setter: Some(setter),
                        },
                    );
                }
                _ => {}
            }
        }
        if count > 0 {
            // All of this evaluation's private names, made in one call (D-423).
            let count = self.emit(Type::Number, Op::Const(Constant::Number(f64::from(count))));
            let table_value = self.emit(
                Type::Unknown,
                Op::Unary {
                    op: UnaryOp::PrivateNames,
                    operand: count,
                },
            );
            let slot = self.declare(&table);
            self.write(slot, table_value);
        }
        (names, instance_brand, static_brand)
    }

    /// The private name `key` locates: its table read (captured as any outer name is) and indexed.
    fn private_name(&mut self, key: &PrivateKey) -> ValueId {
        let table = self.read_hidden(&key.table);
        let index = self.emit(
            Type::Number,
            Op::Const(Constant::Number(f64::from(key.index))),
        );
        self.emit(
            Type::Unknown,
            Op::ComputedLoad {
                object: table,
                key: index,
            },
        )
    }

    /// `PrivateFieldAdd(object, name, value)` for the private name `key` — a field's initial value,
    /// or (with `None`) the brand, whose value is never read.
    fn private_add(&mut self, object: ValueId, key: &PrivateKey, value: Option<ValueId>) {
        let name = self.private_name(key);
        let added = self.emit(
            Type::Unknown,
            Op::PrivateStore {
                object,
                name,
                value: value.unwrap_or(name),
                add: true,
            },
        );
        self.propagate(added);
    }

    /// The binding `#name` resolves to — the nearest enclosing class that declares it.
    fn private_binding(&self, name: &str) -> Option<PrivateBinding> {
        self.private_scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
            .cloned()
    }

    /// Reads a hidden class-scope binding, capturing it as any outer name is.
    fn read_hidden(&mut self, name: &str) -> ValueId {
        let slot = self.slot(name);
        self.read(slot)
    }

    /// Throws a `TypeError` carrying `message`, as the next step of the current block.
    fn throw_type_error(&mut self, message: &str) -> ValueId {
        let text = self.emit(
            Type::String,
            Op::Const(Constant::String(self.epilogue_message(message))),
        );
        let thrown = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::ThrowTypeError,
                operand: text,
            },
        );
        self.propagate(thrown)
    }

    /// Annex B's call target (`f() = v`, `f() += v`, `f()++`, `for (f() in o)`; D-447): the
    /// parser marks it with a `TSNonNullExpression` around the call, which JavaScript otherwise
    /// never has. The call is evaluated — it may throw first — and then, since its value is not a
    /// reference, `PutValue` (or `GetValue` of a compound target) is a `ReferenceError`; nothing
    /// is read from the value, so a `valueOf` never runs. Answers the (unreachable) result.
    fn call_target(&mut self, target: &oxc_ast::ast::TSNonNullExpression<'_>) -> ValueId {
        let called = self.value_expression(&target.expression);
        let _ = self.propagate(called);
        let text = self.emit(
            Type::String,
            Op::Const(Constant::String(
                "Invalid left-hand side in assignment: a call is not a reference".to_owned(),
            )),
        );
        let thrown = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::ThrowReferenceError,
                operand: text,
            },
        );
        self.propagate(thrown)
    }

    /// The private name `#name` is checked against, or a `TypeError` when no enclosing class
    /// declares it — which only a standalone lowering of `eval` code can reach; the early errors
    /// refuse it everywhere else, and the eval is lowered again inline, inside its class.
    fn private_key_value(&mut self, name: &str) -> Result<(PrivateBinding, ValueId), ValueId> {
        let Some(binding) = self.private_binding(name) else {
            return Err(self.throw_type_error(&format!("#{name} is not declared by a class")));
        };
        let key = self.private_name(&binding.key);
        Ok((binding, key))
    }

    /// `object.#name` — `PrivateGet`: a field's value; a method's closure, or an accessor's getter
    /// called on `object`, once `object` has passed the class's brand check (D-417).
    fn private_get(
        &mut self,
        object: ValueId,
        field: &oxc_ast::ast::PrivateIdentifier<'_>,
    ) -> ValueId {
        let name = field.name.as_str();
        let (binding, key) = match self.private_key_value(name) {
            Ok(found) => found,
            Err(thrown) => return thrown,
        };
        let found = self.emit(
            Type::Unknown,
            Op::Binary {
                op: BinaryOp::PrivateGet,
                left: object,
                right: key,
            },
        );
        let found = self.propagate(found);
        if binding.field {
            return found;
        }
        if let Some(method) = &binding.method {
            return self.read_hidden(method);
        }
        match &binding.getter {
            Some(getter) => {
                let getter = self.read_hidden(getter);
                let result = self.emit(
                    Type::Unknown,
                    Op::Call {
                        callee: getter,
                        this_value: object,
                        args: Vec::new(),
                    },
                );
                self.propagate(result)
            }
            None => self.throw_type_error(&format!("#{name} was defined without a getter")),
        }
    }

    /// `object.#name = value` — `PrivateSet`: a field written; an accessor's setter called on
    /// `object` once it has passed the brand check; a method, or an accessor without a setter, a
    /// `TypeError` (D-417).
    fn private_set(
        &mut self,
        object: ValueId,
        field: &oxc_ast::ast::PrivateIdentifier<'_>,
        value: ValueId,
    ) {
        let name = field.name.as_str();
        let Ok((binding, key)) = self.private_key_value(name) else {
            return;
        };
        if binding.field {
            let stored = self.emit(
                Type::Unknown,
                Op::PrivateStore {
                    object,
                    name: key,
                    value,
                    add: false,
                },
            );
            self.propagate(stored);
            return;
        }
        let found = self.emit(
            Type::Unknown,
            Op::Binary {
                op: BinaryOp::PrivateGet,
                left: object,
                right: key,
            },
        );
        self.propagate(found);
        match &binding.setter {
            Some(setter) => {
                let setter = self.read_hidden(setter);
                let result = self.emit(
                    Type::Unknown,
                    Op::Call {
                        callee: setter,
                        this_value: object,
                        args: vec![value],
                    },
                );
                self.propagate(result);
            }
            None if binding.method.is_some() => {
                self.throw_type_error(&format!("#{name} is a private method, not writable"));
            }
            None => {
                self.throw_type_error(&format!("#{name} was defined without a setter"));
            }
        }
    }

    /// `#name in object` — whether `object` has the field, or the brand of the class that declares
    /// the method or accessor; a `TypeError` for a non-object (D-417).
    fn private_in(
        &mut self,
        field: &oxc_ast::ast::PrivateIdentifier<'_>,
        object: ValueId,
    ) -> ValueId {
        let key = match self.private_key_value(field.name.as_str()) {
            Ok((_, key)) => key,
            Err(thrown) => return thrown,
        };
        let result = self.emit(
            Type::Bool,
            Op::Binary {
                op: BinaryOp::PrivateIn,
                left: key,
                right: object,
            },
        );
        self.propagate(result)
    }

    /// A class's static initialiser (D-417): a method-like function, called once with the constructor
    /// as `this`, that adds the static brand and then runs the static fields and `static {}` blocks in
    /// source order. A function rather than code inline in the class's scope because each of those is,
    /// in the specification, evaluated as a method of the class: `this` is the constructor, and an
    /// arrow or a direct `eval` inside sees that `this` too.
    fn static_initializer(
        &mut self,
        name: &str,
        brand: Option<&PrivateKey>,
        elements: &[StaticElement<'_, '_>],
    ) -> (FunctionId, Vec<String>) {
        let index = self.functions.len();
        let mut function = Function::new(&format!("{name}.<static>"));
        function.id = FunctionId(u32::try_from(index).unwrap_or(u32::MAX));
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
        // A static block is method-like: `super.x` but not `super()` (D-445).
        let permits = std::mem::replace(
            &mut self.eval_permits,
            EvalPermits {
                super_property: true,
                ..EvalPermits::default()
            },
        );
        if let Some(brand) = brand {
            let this = self.read(this_slot);
            self.private_add(this, brand, None);
        }
        for element in elements {
            match element {
                StaticElement::Field(key, initialiser) => {
                    self.emit_field_init(this_slot, key, *initialiser);
                }
                StaticElement::Block(block) => {
                    // A `static {}` block is a var scope of its own (`ClassStaticBlockBody`'s
                    // `VarScopedDeclarations`): its `var`s are gone when it ends, so the next block
                    // sees the outer binding again (D-423).
                    let mut names = lexical_names(&block.body);
                    collect_var_names(&block.body, &mut names);
                    let saved = self.enter_lexical(names);
                    self.scoped_statements(&block.body);
                    self.leave_lexical(saved);
                }
            }
            if self.scope().terminated {
                break;
            }
        }
        self.eval_permits = permits;
        if !self.scope().terminated {
            self.terminate(Terminator::Return(None));
        }
        let scope = self.scopes.pop().expect("just pushed");
        let names: Vec<String> = scope
            .captures
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let slots: Vec<u32> = scope.captures.iter().map(|(_, slot)| *slot).collect();
        self.functions[index].captures = slots;
        (
            FunctionId(u32::try_from(index).expect("functions fit in u32")),
            names,
        )
    }

    /// The empty constructor a class without one still has.
    fn implicit_constructor(
        &mut self,
        name: &str,
        fields: &[(FieldKey, Option<&Expression<'_>>)],
    ) -> (FunctionId, Vec<String>) {
        let index = self.functions.len();
        let mut function = Function::new(&format!("{name}.constructor"));
        function.id = FunctionId(u32::try_from(index).unwrap_or(u32::MAX));
        // An implicit constructor's `.name` is the class name and its `.length` is zero (D-298).
        function.js_name = name.to_owned();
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
        // `this_slot` recorded so the backend binds the incoming receiver — the base constructor did
        // not need it while its body was empty, but a field store writes through `this`.
        let this_slot = self.declare("this");
        self.functions[index].this_slot = Some(this_slot);
        let new_target_slot = self.declare(" newtarget");
        self.functions[index].new_target_slot = Some(new_target_slot);
        self.require_new();
        self.emit_field_inits(this_slot, fields);
        self.terminate(Terminator::Return(None));
        // A field initialiser can read an enclosing variable — the class name, a captured local —
        // so the constructor's real captures are returned, not an empty list.
        let scope = self.scopes.pop().expect("just pushed");
        let names: Vec<String> = scope
            .captures
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let slots: Vec<u32> = scope.captures.iter().map(|(_, slot)| *slot).collect();
        self.functions[index].captures = slots;
        (
            FunctionId(u32::try_from(index).expect("functions fit in u32")),
            names,
        )
    }

    /// Emits `this.field = <initialiser>` for each instance field, `undefined` when a field has no
    /// initialiser. Run at the top of a class's constructor (D-252).
    fn emit_field_inits(&mut self, this_slot: u32, fields: &[(FieldKey, Option<&Expression<'_>>)]) {
        for (field_name, initialiser) in fields {
            self.emit_field_init(this_slot, field_name, *initialiser);
        }
    }

    /// One field of [`Lowering::emit_field_inits`] — an instance field in the constructor, or a static
    /// one in the static initialiser (D-417), `this` being the object either way.
    fn emit_field_init(
        &mut self,
        this_slot: u32,
        field_name: &FieldKey,
        initialiser: Option<&Expression<'_>>,
    ) {
        // The brand goes on first — `PrivateMethodOrAccessorAdd` for the class's private methods and
        // accessors, ahead of every field (D-417).
        match field_name {
            FieldKey::Brand(slot_name) => {
                let this = self.read(this_slot);
                self.private_add(this, slot_name, None);
                return;
            }
            // `addInitializer` from a method decorator: run before any field (D-436).
            FieldKey::DecoratorExtras(cell, index) => {
                let this = self.read(this_slot);
                let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                self.call_decoration(cell, *index, vec![this], undefined);
                return;
            }
            // `DefineField` with decorators (D-436): the initial value through the decorators'
            // initialisers, the field defined, then the field's extra initialisers.
            FieldKey::Decorated(inner, cell, base) => {
                let value = self.field_value(inner, initialiser);
                let this = self.read(this_slot);
                let value = self.call_decoration(cell, *base, vec![this, value], value);
                let this = self.read(this_slot);
                self.define_field(this, inner, value);
                let this = self.read(this_slot);
                let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                self.call_decoration(cell, *base + 1, vec![this], undefined);
                return;
            }
            _ => {}
        }
        let value = self.field_value(field_name, initialiser);
        let this = self.read(this_slot);
        self.define_field(this, field_name, value);
    }

    /// A field's initial value: its initialiser run as a field initialiser (no `super()`, no
    /// `arguments`), an anonymous function named from the field, or `undefined`.
    fn field_value(
        &mut self,
        field_name: &FieldKey,
        initialiser: Option<&Expression<'_>>,
    ) -> ValueId {
        let permits = std::mem::replace(
            &mut self.eval_permits,
            EvalPermits {
                super_call: false,
                in_field: true,
                super_property: true,
            },
        );
        let value = match (initialiser, field_name) {
            (Some(expression), FieldKey::Named(name) | FieldKey::Private(_, name))
                if is_anonymous_definition(expression) =>
            {
                self.named_value(expression, name)
            }
            // `[k] = () => {}` / `[k] = class {}`: named from the key computed at definition,
            // `NamedEvaluation` at run time (D-447), as an object literal's computed property is.
            (Some(expression), FieldKey::Computed(slot_name))
                if is_anonymous_definition(expression) =>
            {
                let slot = self.slot(slot_name);
                let key = self.read(slot);
                self.name_class_from(expression, key);
                let value = self.value_expression(expression);
                if anonymous_function_arity(expression).is_some() {
                    self.emit_effect(Op::NameComputed {
                        closure: value,
                        key,
                    });
                }
                value
            }
            (Some(expression), _) => self.expression(expression),
            (None, _) => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
        };
        self.eval_permits = permits;
        value
    }

    /// Defines the field `field_name` on `this` with `value`.
    fn define_field(&mut self, this: ValueId, field_name: &FieldKey, value: ValueId) {
        match field_name {
            FieldKey::Private(slot_name, _) => {
                self.private_add(this, slot_name, Some(value));
            }
            FieldKey::Brand(_) | FieldKey::DecoratorExtras(..) => {}
            FieldKey::Decorated(inner, ..) => self.define_field(this, inner, value),
            // `CreateDataPropertyOrThrow`: a refusal — a frozen receiver, a non-configurable
            // `prototype` under a static field, a proxy's `defineProperty` trap — throws (D-423).
            FieldKey::Named(name) => {
                let defined = self.emit(
                    Type::Unknown,
                    Op::PropertyDefine {
                        object: this,
                        key: PropertyKey::new(name),
                        value,
                    },
                );
                self.propagate(defined);
            }
            // The key was computed once at definition and left in this slot; the constructor
            // captures it by reading it here (D-270).
            FieldKey::Computed(slot_name) => {
                let slot = self.slot(slot_name);
                let key = self.read(slot);
                let defined = self.emit(
                    Type::Unknown,
                    Op::ComputedDefine {
                        object: this,
                        key,
                        value,
                    },
                );
                self.propagate(defined);
            }
        }
    }

    /// The constructor a *derived* class without an explicit one still gets: `constructor(...args) {
    /// super(...args); }`. **It forwards every argument** through its own `arguments` array and a
    /// [`Op::SuperCallSpread`] — `new B(x)` used to drop `x` (D-243, from before spread existed),
    /// which made `class R extends RegExp {}; new R("a")` an empty pattern and
    /// `class B extends A {}; new B(5)` run `A` with nothing. The forwarding reads the array's
    /// elements directly, not through `%Array.prototype%[@@iterator]`, as the specification's
    /// default constructor does. It captures ` super` the same way any method that writes `super`
    /// does.
    fn implicit_derived_constructor(
        &mut self,
        name: &str,
        fields: &[(FieldKey, Option<&Expression<'_>>)],
    ) -> (FunctionId, Vec<String>) {
        let index = self.functions.len();
        let mut function = Function::new(&format!("{name}.constructor"));
        function.id = FunctionId(u32::try_from(index).unwrap_or(u32::MAX));
        // An implicit constructor's `.name` is the class name and its `.length` is zero (D-298).
        function.js_name = name.to_owned();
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
        // **Recorded on the function**, exactly as `lower_function` does, so the backend binds the
        // incoming receiver to this slot — without it `this` reads `undefined` and `super()`
        // initialises nothing.
        let this_slot = self.declare("this");
        self.functions[index].this_slot = Some(this_slot);
        // `new.target` arrives the same way `this` does (incoming[2]); recorded so the backend
        // binds it, and forwarded to the parent through `super` so a base constructor sees the
        // derived class that was `new`ed (D-284).
        let new_target_slot = self.declare(" newtarget");
        self.functions[index].new_target_slot = Some(new_target_slot);
        // The incoming arguments, as the array the prologue builds for any function that names
        // `arguments` — this one does, implicitly.
        // Gathered by the prologue into a plain internal `Array` — not the `arguments` object,
        // which the program could observe — exactly as a rest parameter from index 0 would be.
        let arguments_slot = self.declare(" arguments");
        self.functions[index].rest = Some(RestParameter {
            slot: arguments_slot,
            start: 0,
        });
        self.require_new();
        // `super(...arguments)`: call the captured parent constructor with the `this` being built,
        // passing on this frame's `new.target` and every argument.
        let super_ctor = self.super_constructor();
        let super_ctor = self.require_super_constructor(super_ctor);
        let this_value = self.read(this_slot);
        let new_target = self.read(new_target_slot);
        let arguments = self.read(arguments_slot);
        let call = self.emit(
            Type::Unknown,
            Op::SuperCallSpread {
                callee: super_ctor,
                this_value,
                new_target,
                arguments,
            },
        );
        let bound = self.propagate(call);
        // `super(...)` binds `this` — the receiver, or the object the parent returned (D-375).
        self.write(this_slot, bound);
        // Fields initialise **after** `super()` returns, when `this` exists (D-252).
        self.emit_field_inits(this_slot, fields);
        let this = self.read(this_slot);
        self.terminate(Terminator::Return(Some(this)));
        let scope = self.scopes.pop().expect("just pushed");
        let names: Vec<String> = scope
            .captures
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let slots: Vec<u32> = scope.captures.iter().map(|(_, slot)| *slot).collect();
        self.functions[index].captures = slots;
        (
            FunctionId(u32::try_from(index).expect("functions fit in u32")),
            names,
        )
    }

    /// A slot no source name can collide with.
    ///
    /// Named with a character the grammar does not allow in an identifier, so a program cannot
    /// declare a variable that shadows a compiler temporary.
    fn temporary(&mut self) -> u32 {
        let name = format!(" tmp{}", self.scope().next_slot);
        self.declare(&name)
    }

    /// A template literal: `` `a${b}c` ``.
    ///
    /// Lowered as concatenation, which is what it is. **The first piece is always a string**,
    /// even when the template starts with a substitution — `` `${1}${2}` `` is `"12"` and not
    /// `3`, and starting from the empty string rather than the first substitution is the whole
    /// of why.
    ///
    /// A template with no substitutions is a single constant, so `` `abc` `` costs nothing that
    /// `"abc"` does not.
    fn template(&mut self, template: &oxc_ast::ast::TemplateLiteral<'_>) -> ValueId {
        let escaped_source = self.escaped_source;
        let piece = |quasi: &oxc_ast::ast::TemplateElement<'_>| {
            quasi.value.cooked.as_ref().map_or_else(
                || Constant::String(quasi.value.raw.to_string()),
                |cooked| {
                    string_constant(
                        cooked,
                        quasi.lone_surrogates || (escaped_source && cooked.contains('\u{FFFD}')),
                    )
                },
            )
        };
        let mut quasis = template.quasis.iter();
        let first = quasis
            .next()
            .map_or_else(|| Constant::String(String::new()), piece);
        let mut result = self.emit(Type::String, Op::Const(first));

        for (expression, quasi) in template.expressions.iter().zip(quasis) {
            let value = self.expression(expression);
            // `ToString` of the substitution (D-398): an object is asked `toString` first, and a
            // symbol or a throwing coercion raises — so anything not already a string is checked.
            let proven_string = self.type_of(value) == Type::String;
            result = self.emit(
                Type::String,
                Op::Binary {
                    op: BinaryOp::Concat,
                    left: result,
                    right: value,
                },
            );
            if !proven_string {
                result = self.propagate(result);
            }
            let text = piece(quasi);
            // An empty trailing piece adds nothing, so it is not emitted — `` `${a}${b}` ``
            // should not cost two concatenations with `""`.
            if !matches!(&text, Constant::String(text) if text.is_empty()) {
                let tail = self.emit(Type::String, Op::Const(text));
                result = self.emit(
                    Type::String,
                    Op::Binary {
                        op: BinaryOp::Add,
                        left: result,
                        right: tail,
                    },
                );
            }
        }
        result
    }

    /// `` tag`a${x}b` `` — calls `tag(strings, x, …)` where `strings` is the array of cooked pieces
    /// carrying a `raw` array of the uncooked ones (D-268). The template object is not frozen or
    /// cached across evaluations — a recorded shortcut with no effect on a tag that only reads it.
    fn tagged_template(&mut self, tagged: &oxc_ast::ast::TaggedTemplateExpression<'_>) -> ValueId {
        // The tag is called like any other callee: a member tag passes its object as `this`.
        let (callee, this_value) = match &tagged.tag {
            Expression::StaticMemberExpression(member) => {
                let object = self.expression(&member.object);
                let callee = self.emit(
                    Type::Unknown,
                    Op::PropertyLoad {
                        object,
                        key: PropertyKey::new(member.property.name.as_str()),
                    },
                );
                (self.propagate(callee), object)
            }
            Expression::ComputedMemberExpression(member) => {
                let object = self.expression(&member.object);
                let key = self.expression(&member.expression);
                let callee = self.emit(Type::Unknown, Op::ComputedLoad { object, key });
                (self.propagate(callee), object)
            }
            // A tag named inside a `with` body that its object has is called with the object as
            // `this`, as a call through the same reference is (D-405).
            Expression::Identifier(identifier) if !self.with_scopes.is_empty() => {
                let name = identifier.name.as_str();
                let target = self.with_reference(name);
                let callee = self.name_get(name, target);
                let this_value = self.with_call_this(target);
                (callee, this_value)
            }
            other => {
                let callee = self.expression(other);
                let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                (callee, undefined)
            }
        };
        // **One template object per site** (`GetTemplateObject`, D-432): the realm's registry
        // answers it after the site's first evaluation, frozen, with a non-enumerable `raw` — so
        // only that first evaluation builds the arrays. Sites are numbered across the process;
        // code compiled at run time numbers from a range of its own (see
        // [`begin_run_time_compilation`]), so no `eval` site meets one of the program's.
        let site_number =
            f64::from(TEMPLATE_SITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let site = self.emit(Type::Number, Op::Const(Constant::Number(site_number)));
        // In an inline direct eval, the eval's own table at the site's index (D-451): a full array
        // of `undefined`s, so the read never reaches `Array.prototype`.
        let in_eval = self
            .eval_template_sites
            .last()
            .and_then(|sites| sites.binary_search(&tagged.span.start).ok())
            .filter(|_| self.resolves(EVAL_TEMPLATES));
        let eval_table = in_eval.map(|index| {
            let slot = self.slot(EVAL_TEMPLATES);
            let table = self.read(slot);
            #[expect(clippy::cast_precision_loss, reason = "a count of template sites")]
            let index = self.emit(Type::Number, Op::Const(Constant::Number(index as f64)));
            (table, index)
        });
        let cached = match eval_table {
            Some((table, index)) => {
                let cached = self.emit(
                    Type::Unknown,
                    Op::ComputedLoad {
                        object: table,
                        key: index,
                    },
                );
                self.propagate(cached)
            }
            None => self.emit(
                Type::Unknown,
                Op::Unary {
                    op: UnaryOp::TemplateCached,
                    operand: site,
                },
            ),
        };
        let template_slot = self.temporary();
        self.write(template_slot, cached);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let missing = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: cached,
                right: undefined,
            },
        );
        let create = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::Branch {
            condition: missing,
            then_block: create,
            then_args: Vec::new(),
            else_block: join,
            else_args: Vec::new(),
        });
        self.switch_to(create);
        // The cooked pieces — `undefined` where an escape is invalid, which a tag is allowed to see
        // — and the raw pieces.
        let cooked: Vec<ValueId> = tagged
            .quasi
            .quasis
            .iter()
            .map(|quasi| match &quasi.value.cooked {
                Some(text) => self.emit(
                    Type::String,
                    Op::Const(string_constant(
                        text,
                        quasi.lone_surrogates || self.escaped(text),
                    )),
                ),
                None => self.emit(Type::Undefined, Op::Const(Constant::Undefined)),
            })
            .collect();
        let raw: Vec<ValueId> = tagged
            .quasi
            .quasis
            .iter()
            .map(|quasi| {
                self.emit(
                    Type::String,
                    Op::Const(Constant::String(quasi.value.raw.to_string())),
                )
            })
            .collect();
        let strings = self.emit(Type::Object(None), Op::CreateArray { elements: cooked });
        let raw_array = self.emit(Type::Object(None), Op::CreateArray { elements: raw });
        self.emit_effect(Op::PropertyStore {
            object: strings,
            key: PropertyKey::new("raw"),
            value: raw_array,
            strict: false,
        });
        let sealed = self.emit(
            Type::Object(None),
            Op::Binary {
                op: BinaryOp::TemplateObject,
                left: site,
                right: strings,
            },
        );
        let sealed = self.propagate(sealed);
        if let Some((table, index)) = eval_table {
            let stored = self.emit(
                Type::Unknown,
                Op::ComputedStore {
                    object: table,
                    key: index,
                    value: sealed,
                    strict: false,
                },
            );
            self.propagate(stored);
        }
        self.write(template_slot, sealed);
        self.terminate(Terminator::Jump {
            target: join,
            args: Vec::new(),
        });
        self.switch_to(join);
        let strings = self.read(template_slot);
        let mut args = Vec::with_capacity(tagged.quasi.expressions.len() + 1);
        args.push(strings);
        for expression in &tagged.quasi.expressions {
            args.push(self.expression(expression));
        }
        let result = self.emit(
            Type::Unknown,
            Op::Call {
                callee,
                this_value,
                args,
            },
        );
        self.propagate(result)
    }

    /// A property key that has to be evaluated: `{[expr]: v}` or `{1: v}`.
    ///
    /// `None` for a key this cannot evaluate, which the caller reports.
    fn property_key_value(&mut self, key: &Key<'_>) -> Option<ValueId> {
        match key {
            Key::NumericLiteral(literal) => {
                Some(self.emit(Type::Number, Op::Const(Constant::Number(literal.value))))
            }
            // `{ 1n: v }` names `"1"`: the parser's digits are the key (D-446).
            Key::BigIntLiteral(literal) => Some(self.emit(
                Type::String,
                Op::Const(Constant::String(literal.value.to_string())),
            )),
            other => other
                .as_expression()
                .map(|expression| self.expression(expression)),
        }
    }

    /// Points [`HOME`] at an object literal while one of its methods or accessors is lowered
    /// (D-430) — not while a plain property's value is, whose arrows see the enclosing method's.
    fn literal_home(
        &mut self,
        property: &oxc_ast::ast::ObjectProperty<'_>,
        home_slot: Option<u32>,
    ) -> Vec<(String, Option<u32>)> {
        match home_slot {
            Some(slot) if is_literal_method(property) => self.enter_names(&[(HOME, slot)]),
            _ => Vec::new(),
        }
    }

    /// A literal's computed key, converted with `ToPropertyKey` where it is evaluated — before the
    /// property's value, as the specification orders it (D-430). A literal key needs no conversion.
    fn literal_key(
        &mut self,
        property: &oxc_ast::ast::ObjectProperty<'_>,
        key: ValueId,
    ) -> ValueId {
        let literal = matches!(
            property
                .key
                .as_expression()
                .map(Expression::without_parentheses),
            Some(
                Expression::StringLiteral(_)
                    | Expression::NumericLiteral(_)
                    | Expression::BigIntLiteral(_)
            ) | None
        );
        if literal {
            return key;
        }
        let converted = self.emit(
            Type::Unknown,
            Op::Unary {
                op: UnaryOp::ToPropertyKey,
                operand: key,
            },
        );
        self.propagate(converted)
    }

    /// When `value` is an anonymous class, has it named from the computed `key` (D-430).
    fn name_class_from(&mut self, value: &Expression<'_>, key: ValueId) {
        if let Expression::ClassExpression(class) = value.without_parentheses()
            && class.id.is_none()
        {
            self.class_name_key = Some(key);
        }
    }

    fn object(&mut self, object: &oxc_ast::ast::ObjectExpression<'_>) -> ValueId {
        // Its methods and accessors are not constructors; their function expressions are lowered
        // through the ordinary path, which reads this (D-428).
        for property in &object.properties {
            if let ObjectPropertyKind::ObjectProperty(property) = property
                && (property.method || property.kind != oxc_ast::ast::PropertyKind::Init)
                && let Expression::FunctionExpression(function) = &property.value
            {
                self.method_functions.insert(function.span.start);
                self.method_sources.insert(
                    function.span.start,
                    (property.span.start, property.span.end),
                );
            }
        }
        // The allocation starts from the empty shape, which is true: an object literal *is*
        // empty until its first property is stored.
        //
        // **The value's type is `Object(None)`, not `Object(Some(root))`, and that difference
        // is soundness rather than precision.** A type in SSA is fixed for the value's whole
        // life, but an object's shape changes as properties are added — so a value typed
        // `object#root` after two `PropertyStore`s claims the object is still empty, and a
        // pass trusting it would resolve `.a` to no slot at all. `Object(None)` says the one
        // thing that stays true: it is an object, and which shape is not known here.
        //
        // Recovering the precise shape needs either shape transitions modelled in the IR or
        // types attached to program points rather than to values. Both are M12's problem, and
        // both are better than guessing now.
        // Plain `name: value` literals are made at their final shape in one operation (D-476).
        if let Some(names) = plain_literal_names(object)
            && !(self.scope().generator.is_some() && self.object_may_yield(object))
        {
            let mut values = Vec::with_capacity(names.len());
            for (property, name) in object.properties.iter().zip(&names) {
                let ObjectPropertyKind::ObjectProperty(property) = property else {
                    unreachable!("plain_literal_names admits only plain properties");
                };
                let value = if is_anonymous_definition(&property.value) {
                    self.named_value(&property.value, name)
                } else {
                    self.expression(&property.value)
                };
                if let Some(arity) = anonymous_function_arity(&property.value) {
                    let name_value =
                        self.emit(Type::String, Op::Const(Constant::String(name.clone())));
                    let length =
                        self.emit(Type::Number, Op::Const(Constant::Number(f64::from(arity))));
                    self.emit_effect(Op::NameClosure {
                        closure: value,
                        name: name_value,
                        length,
                    });
                }
                values.push(value);
            }
            let keys = names.iter().map(|name| PropertyKey::new(name)).collect();
            return self.emit(Type::Object(None), Op::CreateLiteral { keys, values });
        }
        let shape = crisol_value::ShapeId::from_index(0);
        let result = self.emit(Type::Object(None), Op::CreateObject { shape });
        // The literal is its methods' home object, so their `super` is its prototype (D-430).
        let home_slot = object
            .properties
            .iter()
            .any(|property| {
                matches!(property, ObjectPropertyKind::ObjectProperty(property)
                    if is_literal_method(property)
                        && matches!(&property.value, Expression::FunctionExpression(function)
                            if function_uses_super(function)))
            })
            .then(|| self.home_cell(result));
        // A `yield` in a value, a computed key, or a spread source leaves the half-built object live
        // across the suspension, so it is kept in a generator-local slot and each property added
        // after reloading it (D-281). A computed key is spilled too, so a value that yields does not
        // lose it; the value just stored is used before the next property runs, so it never crosses a
        // later suspension.
        if self.scope().generator.is_some() && self.object_may_yield(object) {
            let object_slot = self.spill(result);
            for property in &object.properties {
                match property {
                    ObjectPropertyKind::ObjectProperty(property) => {
                        let name = match &property.key {
                            Key::StaticIdentifier(identifier) => Some(identifier.name.to_string()),
                            Key::StringLiteral(literal) if !needs_computed_key(literal) => {
                                Some(literal.value.to_string())
                            }
                            _ => None,
                        };
                        match name {
                            Some(name) => {
                                let home = self.literal_home(property, home_slot);
                                let value = if property.kind == oxc_ast::ast::PropertyKind::Init
                                    && !(name == "__proto__" && !property.shorthand)
                                {
                                    self.named_value(&property.value, &name)
                                } else {
                                    self.value_expression(&property.value)
                                };
                                self.leave_names(home);
                                let result = self.reload(object_slot);
                                let absent = self.placeholder();
                                match property.kind {
                                    oxc_ast::ast::PropertyKind::Init => {
                                        // A method shorthand or an anonymous function/arrow value takes
                                        // the property name as its `.name` — NamedEvaluation (D-298).
                                        if let Some(arity) =
                                            anonymous_function_arity(&property.value).filter(|_| {
                                                !(name == "__proto__"
                                                    && !property.shorthand
                                                    && !property.method)
                                            })
                                        {
                                            let name_value = self.emit(
                                                Type::String,
                                                Op::Const(Constant::String(name.clone())),
                                            );
                                            let length = self.emit(
                                                Type::Number,
                                                Op::Const(Constant::Number(f64::from(arity))),
                                            );
                                            self.emit_effect(Op::NameClosure {
                                                closure: value,
                                                name: name_value,
                                                length,
                                            });
                                        }
                                        // `__proto__: v` sets the prototype (Annex B); every other
                                        // literal property is defined, not assigned (D-379).
                                        if name == "__proto__"
                                            && !property.shorthand
                                            && !property.computed
                                            && !property.method
                                        {
                                            // `[[SetPrototypeOf]]` itself, not the inherited `__proto__` setter — and a
                                            // primitive is ignored (D-430).
                                            self.emit_effect(Op::SetPrototype {
                                                object: result,
                                                prototype: value,
                                            });
                                        } else {
                                            self.emit_effect(Op::PropertyDefine {
                                                object: result,
                                                key: PropertyKey::new(&name),
                                                value,
                                            });
                                        }
                                    }
                                    oxc_ast::ast::PropertyKind::Get => {
                                        self.emit_effect(Op::DefineAccessor {
                                            object: result,
                                            key: PropertyKey::new(&name),
                                            getter: value,
                                            setter: absent,
                                        });
                                    }
                                    oxc_ast::ast::PropertyKind::Set => {
                                        self.emit_effect(Op::DefineAccessor {
                                            object: result,
                                            key: PropertyKey::new(&name),
                                            getter: absent,
                                            setter: value,
                                        });
                                    }
                                }
                            }
                            None => {
                                // Through `value_expression`, not `property_key_value`, so a `yield`
                                // in the key itself (`{ [yield k]: v }`) lowers rather than refuses.
                                let key = match &property.key {
                                    Key::NumericLiteral(literal) => self.emit(
                                        Type::Number,
                                        Op::Const(Constant::Number(literal.value)),
                                    ),
                                    other => match other.as_expression() {
                                        Some(expression) => self.value_expression(expression),
                                        None => {
                                            self.note("property key", property.span.start);
                                            continue;
                                        }
                                    },
                                };
                                let key = self.literal_key(property, key);
                                let key_slot = self.spill(key);
                                let home = self.literal_home(property, home_slot);
                                let value = self.value_expression(&property.value);
                                self.leave_names(home);
                                let key = self.reload(key_slot);
                                let result = self.reload(object_slot);
                                let absent = self.placeholder();
                                match property.kind {
                                    oxc_ast::ast::PropertyKind::Init => {
                                        // A computed method shorthand or an anonymous function value
                                        // is named from the key — `NamedEvaluation` at run time (D-324).
                                        if anonymous_function_arity(&property.value).is_some() {
                                            self.emit_effect(Op::NameComputed {
                                                closure: value,
                                                key,
                                            });
                                        }
                                        self.emit_effect(Op::ComputedDefine {
                                            object: result,
                                            key,
                                            value,
                                        });
                                    }
                                    oxc_ast::ast::PropertyKind::Get => {
                                        self.emit_effect(Op::ComputedDefineAccessor {
                                            object: result,
                                            key,
                                            getter: value,
                                            setter: absent,
                                        });
                                    }
                                    oxc_ast::ast::PropertyKind::Set => {
                                        self.emit_effect(Op::ComputedDefineAccessor {
                                            object: result,
                                            key,
                                            getter: absent,
                                            setter: value,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    ObjectPropertyKind::SpreadProperty(spread) => {
                        let source = self.value_expression(&spread.argument);
                        let result = self.reload(object_slot);
                        let extended = self.emit(
                            Type::Undefined,
                            Op::ObjectExtend {
                                object: result,
                                source,
                            },
                        );
                        self.propagate(extended);
                    }
                }
            }
            return self.reload(object_slot);
        }
        for property in &object.properties {
            match property {
                ObjectPropertyKind::ObjectProperty(property) => {
                    let name = match &property.key {
                        Key::StaticIdentifier(identifier) => Some(identifier.name.to_string()),
                        // A key with a lone surrogate has no `String` spelling (D-395), so it
                        // takes the computed path, which evaluates it as a value.
                        Key::StringLiteral(literal) if !needs_computed_key(literal) => {
                            Some(literal.value.to_string())
                        }
                        // A computed or numeric key is not known here, so it is stored through
                        // the computed path — which is also where the number-to-name rule
                        // lives, so `{1: x}` and `o[1] = x` cannot disagree about the name.
                        _ => None,
                    };
                    match name {
                        Some(name) => {
                            // An anonymous function or class value takes the key as its name
                            // (NamedEvaluation, D-407) — not under the `__proto__:` setter form.
                            let home = self.literal_home(property, home_slot);
                            let value = if property.kind == oxc_ast::ast::PropertyKind::Init
                                && !(name == "__proto__" && !property.shorthand)
                                && is_anonymous_definition(&property.value)
                            {
                                self.named_value(&property.value, &name)
                            } else {
                                self.expression(&property.value)
                            };
                            self.leave_names(home);
                            // **A getter is called on read and a data property is not**, so
                            // storing the function would be a wrong answer rather than a
                            // missing feature — `({get x() { return 1; }}).x` was the
                            // function, and nothing said so (D-213).
                            match property.kind {
                                oxc_ast::ast::PropertyKind::Init => {
                                    // A method shorthand or an anonymous function/arrow value takes the
                                    // property name as its `.name` — NamedEvaluation (D-298).
                                    if let Some(arity) = anonymous_function_arity(&property.value)
                                        .filter(|_| {
                                            !(name == "__proto__"
                                                && !property.shorthand
                                                && !property.method)
                                        })
                                    {
                                        let name_value = self.emit(
                                            Type::String,
                                            Op::Const(Constant::String(name.clone())),
                                        );
                                        let length = self.emit(
                                            Type::Number,
                                            Op::Const(Constant::Number(f64::from(arity))),
                                        );
                                        self.emit_effect(Op::NameClosure {
                                            closure: value,
                                            name: name_value,
                                            length,
                                        });
                                    }
                                    // `__proto__: v` sets the prototype (Annex B); every other
                                    // literal property is defined, not assigned (D-379).
                                    if name == "__proto__"
                                        && !property.shorthand
                                        && !property.computed
                                        && !property.method
                                    {
                                        // `[[SetPrototypeOf]]` itself, not the inherited `__proto__` setter — and a
                                        // primitive is ignored (D-430).
                                        self.emit_effect(Op::SetPrototype {
                                            object: result,
                                            prototype: value,
                                        });
                                    } else {
                                        self.emit_effect(Op::PropertyDefine {
                                            object: result,
                                            key: PropertyKey::new(&name),
                                            value,
                                        });
                                    }
                                }
                                oxc_ast::ast::PropertyKind::Get => {
                                    let absent = self.placeholder();
                                    self.emit_effect(Op::DefineAccessor {
                                        object: result,
                                        key: PropertyKey::new(&name),
                                        getter: value,
                                        setter: absent,
                                    });
                                }
                                oxc_ast::ast::PropertyKind::Set => {
                                    let absent = self.placeholder();
                                    self.emit_effect(Op::DefineAccessor {
                                        object: result,
                                        key: PropertyKey::new(&name),
                                        getter: absent,
                                        setter: value,
                                    });
                                }
                            }
                        }
                        None => {
                            let Some(key) = self.property_key_value(&property.key) else {
                                self.note("property key", property.span.start);
                                continue;
                            };
                            // **The key is evaluated before the value**, which is the order the
                            // specification gives and is observable whenever either has an
                            // effect.
                            // `ToPropertyKey` too, before the value runs (D-430).
                            let key = self.literal_key(property, key);
                            let home = self.literal_home(property, home_slot);
                            self.name_class_from(&property.value, key);
                            let value = self.expression(&property.value);
                            self.leave_names(home);
                            match property.kind {
                                oxc_ast::ast::PropertyKind::Init => {
                                    // A computed method shorthand or an anonymous function value is
                                    // named from the key — `NamedEvaluation` at run time (D-324).
                                    if anonymous_function_arity(&property.value).is_some() {
                                        self.emit_effect(Op::NameComputed {
                                            closure: value,
                                            key,
                                        });
                                    }
                                    self.emit_effect(Op::ComputedDefine {
                                        object: result,
                                        key,
                                        value,
                                    });
                                }
                                // `{ get [k]() {…} }` / `{ set [k]() {…} }` — the key is a value, so
                                // it goes through the computed accessor operation (D-270).
                                oxc_ast::ast::PropertyKind::Get => {
                                    let absent = self.placeholder();
                                    self.emit_effect(Op::ComputedDefineAccessor {
                                        object: result,
                                        key,
                                        getter: value,
                                        setter: absent,
                                    });
                                }
                                oxc_ast::ast::PropertyKind::Set => {
                                    let absent = self.placeholder();
                                    self.emit_effect(Op::ComputedDefineAccessor {
                                        object: result,
                                        key,
                                        getter: absent,
                                        setter: value,
                                    });
                                }
                            }
                        }
                    }
                }
                ObjectPropertyKind::SpreadProperty(spread) => {
                    // `{ ...src }`: copy src's own enumerable properties onto the literal. A getter
                    // on src can throw, so the copy's result is propagated.
                    let source = self.expression(&spread.argument);
                    let extended = self.emit(
                        Type::Undefined,
                        Op::ObjectExtend {
                            object: result,
                            source,
                        },
                    );
                    self.propagate(extended);
                }
            }
        }
        result
    }
}

/// A private identifier's source spelling, `#` included — the name a field initialiser's anonymous
/// function takes, and a private name's diagnostic text. Not a key: a private element is keyed by its
/// class evaluation's private name (D-417).
fn private_key(field: &oxc_ast::ast::PrivateIdentifier<'_>) -> String {
    format!("#{}", field.name)
}

/// The binary operator a compound assignment applies, or `None` for plain `=` and the logical
/// forms (`&&=`/`||=`/`??=`, which short-circuit and are handled separately). D-254.
fn compound_binop(operator: oxc_ast::ast::AssignmentOperator) -> Option<BinaryOp> {
    use oxc_ast::ast::AssignmentOperator as A;
    Some(match operator {
        A::Addition => BinaryOp::Add,
        A::Subtraction => BinaryOp::Subtract,
        A::Multiplication => BinaryOp::Multiply,
        A::Division => BinaryOp::Divide,
        A::Remainder => BinaryOp::Remainder,
        A::Exponential => BinaryOp::Exponent,
        A::ShiftLeft => BinaryOp::ShiftLeft,
        A::ShiftRight => BinaryOp::ShiftRight,
        A::ShiftRightZeroFill => BinaryOp::UnsignedShiftRight,
        A::BitwiseOR => BinaryOp::BitOr,
        A::BitwiseXOR => BinaryOp::BitXor,
        A::BitwiseAnd => BinaryOp::BitAnd,
        A::Assign | A::LogicalAnd | A::LogicalOr | A::LogicalNullish => return None,
    })
}

/// Whether a function's parameters or body hold an arrow — which, in a derived constructor, may read
/// or bind its `this` (D-430), so the binding has to be a cell.
fn function_has_arrow(
    params: &oxc_ast::ast::FormalParameters<'_>,
    body: Option<&oxc_ast::ast::FunctionBody<'_>>,
) -> bool {
    use oxc_ast_visit::Visit;

    struct HasArrow(bool);

    impl<'a> Visit<'a> for HasArrow {
        fn visit_arrow_function_expression(
            &mut self,
            _arrow: &oxc_ast::ast::ArrowFunctionExpression<'a>,
        ) {
            self.0 = true;
        }
    }

    let mut visitor = HasArrow(false);
    visitor.visit_formal_parameters(params);
    if let Some(body) = body {
        visitor.visit_function_body(body);
    }
    visitor.0
}

/// Whether a statement is a bare `super(...)` call — where a derived class's field initialisers run
/// right after it returns (D-266).
fn is_super_call_statement(statement: &Statement<'_>) -> bool {
    matches!(statement, Statement::ExpressionStatement(expression)
        if matches!(&expression.expression, Expression::CallExpression(call)
            if matches!(call.callee, Expression::Super(_))))
}

/// A callee seen through the parentheses that keep its reference — `(o.m)()` and `((o.m))()` are
/// method calls, `(a?.b)()` too — but not through a comma or anything else that takes its value.
fn unparenthesized_reference<'b, 'a>(expression: &'b Expression<'a>) -> &'b Expression<'a> {
    let mut at = expression;
    while let Expression::ParenthesizedExpression(inner) = at {
        match &inner.expression {
            Expression::ParenthesizedExpression(_)
            | Expression::StaticMemberExpression(_)
            | Expression::ComputedMemberExpression(_)
            | Expression::PrivateFieldExpression(_)
            | Expression::Identifier(_) => at = &inner.expression,
            Expression::ChainExpression(chain) if chain.expression.is_member_expression() => {
                at = &inner.expression;
            }
            _ => break,
        }
    }
    at
}

/// A statement's kind, for the unsupported list.
fn kind_of(statement: &Statement<'_>) -> &'static str {
    match statement {
        Statement::FunctionDeclaration(_) => "function declaration",
        Statement::ClassDeclaration(_) => "class declaration",
        Statement::ImportDeclaration(_) => "import declaration",
        _ => "statement",
    }
}

/// An expression's kind, for the unsupported list.
fn expression_kind(expression: &Expression<'_>) -> &'static str {
    match expression {
        Expression::ArrowFunctionExpression(_) => "arrow function",
        Expression::FunctionExpression(_) => "function expression",
        Expression::ArrayExpression(_) => "array literal",
        Expression::UnaryExpression(_) => "unary expression",
        Expression::UpdateExpression(_) => "update expression",
        Expression::LogicalExpression(_) => "logical expression",
        Expression::ConditionalExpression(_) => "conditional expression",
        Expression::AwaitExpression(_) => "await expression",
        Expression::NewExpression(_) => "new expression",
        Expression::StringLiteral(_) => "string literal",
        Expression::BigIntLiteral(_) => "bigint literal",
        Expression::SequenceExpression(_) => "comma expression",
        Expression::TaggedTemplateExpression(_) => "tagged template",
        Expression::PrivateFieldExpression(_) => "private field",
        Expression::Super(_) => "super",
        Expression::YieldExpression(_) => "yield expression",
        Expression::ChainExpression(_) => "optional chain",
        // A name rather than "expression": the unsupported list is read to decide what to
        // implement next, and a bucket everything unrecognised falls into says nothing.
        _ => "an expression this compiler does not name yet",
    }
}

/// Every name a `var` declares in `statements`, including inside nested blocks and loops.
///
/// **Through blocks but not through functions.** A `var` is scoped to the nearest enclosing
/// *function*, so one inside an `if` belongs to the function around it — and one inside a nested
/// function belongs to that function, not this one. Walking into a function body would hoist its
/// locals into the wrong scope, which is worse than not hoisting at all.
pub(crate) fn collect_var_names(statements: &[Statement<'_>], into: &mut Vec<String>) {
    for statement in statements {
        collect_var_names_of(statement, into);
    }
}

/// The names a `for (let/const x of/in …)` head binds — the loop's own lexical environment.
/// Whether a slot's name is a source binding a run-time direct eval can name (D-437): an
/// identifier, not one of the lowering's hidden slots (which carry a space or another character no
/// identifier has), and not `this`/`arguments`/a reserved word, which an accessor cannot spell.
fn is_plain_binding_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_alphabetic() || first == '_' || first == '$')
        && chars.all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$')
        && !matches!(
            name,
            "this"
                | "arguments"
                | "eval"
                | "yield"
                | "await"
                | "let"
                | "static"
                | "implements"
                | "interface"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "new"
                | "super"
        )
}

fn loop_head_names(left: &oxc_ast::ast::ForStatementLeft<'_>) -> Vec<String> {
    let mut names = Vec::new();
    if let oxc_ast::ast::ForStatementLeft::VariableDeclaration(declaration) = left
        && !declaration.kind.is_var()
    {
        for declarator in &declaration.declarations {
            collect_binding_names(&declarator.id, &mut names);
        }
    }
    names
}

/// One element of an array destructuring (D-393): an elision, a binding pattern, or an assignment
/// target with its default.
enum ArrayElement<'p, 'a> {
    Hole,
    Binding(&'p oxc_ast::ast::BindingPattern<'a>),
    Assign(&'p oxc_ast::ast::AssignmentTargetMaybeDefault<'a>),
}

/// Whether any element of an array destructuring — a target, a default, a nested pattern — may
/// `yield` or `await` (not counting a nested function's own), so a `return` can leave through it.
fn destructuring_may_suspend(
    elements: &[ArrayElement<'_, '_>],
    rest: Option<&ArrayRest<'_, '_>>,
) -> bool {
    use oxc_ast_visit::Visit;

    struct Suspends(bool);

    impl<'a> Visit<'a> for Suspends {
        fn visit_yield_expression(&mut self, _expression: &oxc_ast::ast::YieldExpression<'a>) {
            self.0 = true;
        }
        fn visit_await_expression(&mut self, _expression: &oxc_ast::ast::AwaitExpression<'a>) {
            self.0 = true;
        }
        fn visit_function(
            &mut self,
            _function: &oxc_ast::ast::Function<'a>,
            _flags: oxc_syntax::scope::ScopeFlags,
        ) {
        }
        fn visit_arrow_function_expression(
            &mut self,
            _arrow: &oxc_ast::ast::ArrowFunctionExpression<'a>,
        ) {
        }
    }

    let mut finder = Suspends(false);
    for element in elements {
        match element {
            ArrayElement::Hole => {}
            ArrayElement::Binding(pattern) => finder.visit_binding_pattern(pattern),
            ArrayElement::Assign(target) => finder.visit_assignment_target_maybe_default(target),
        }
    }
    match rest {
        Some(ArrayRest::Binding(pattern)) => finder.visit_binding_pattern(pattern),
        Some(ArrayRest::Assign(target)) => finder.visit_assignment_target(target),
        None => {}
    }
    finder.0
}

/// The rest element of an array destructuring (D-393).
#[derive(Clone, Copy)]
enum ArrayRest<'p, 'a> {
    Binding(&'p oxc_ast::ast::BindingPattern<'a>),
    Assign(&'p oxc_ast::ast::AssignmentTarget<'a>),
}

/// The names a `catch (…)` parameter binds — a block-scoped binding of the catch clause.
fn catch_parameter_names(catch: &oxc_ast::ast::CatchClause<'_>) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(parameter) = &catch.param {
        collect_binding_names(&parameter.pattern, &mut names);
    }
    names
}

/// The property a `super.x` or `super[k]` assignment target names; `None` for any other target.
fn super_target<'e, 'a>(
    target: &'e oxc_ast::ast::AssignmentTarget<'a>,
) -> Option<SuperKey<'e, 'a>> {
    match target {
        oxc_ast::ast::AssignmentTarget::StaticMemberExpression(member)
            if matches!(member.object, Expression::Super(_)) =>
        {
            Some(SuperKey::Named(member.property.name.as_str()))
        }
        oxc_ast::ast::AssignmentTarget::ComputedMemberExpression(member)
            if matches!(member.object, Expression::Super(_)) =>
        {
            Some(SuperKey::Computed(&member.expression))
        }
        _ => None,
    }
}

/// The hidden private name an auto-accessor's storage field is declared under (D-430).
fn accessor_storage_name(accessor: &oxc_ast::ast::AccessorProperty<'_>) -> String {
    format!(" accessor@{}", accessor.span.start)
}

/// The name an auto-accessor's getter, setter and initialiser take: the property name, `#x` for a
/// private one, and empty for a computed one, which the runtime names (D-430).
fn accessor_label(accessor: &oxc_ast::ast::AccessorProperty<'_>) -> String {
    match &accessor.key {
        oxc_ast::ast::PropertyKey::PrivateIdentifier(field) => format!("#{}", field.name),
        key if accessor.computed || matches!(key, Key::NumericLiteral(_)) => String::new(),
        key => key
            .static_name()
            .map(|name| name.to_string())
            .unwrap_or_default(),
    }
}

/// The names of an object literal made only of plain data properties (D-476) — `name: value` or the
/// shorthand `name` — each an ordinary name given once, or `None` for any other literal.
///
/// Ordinary means what the runtime's own-property fast path treats as a plain named slot: it starts
/// with a letter, `_` or `$` (so it is no index and no canonical numeric string), and it is not
/// `__proto__` (whose `name: value` form sets the prototype) or `length`. Methods, accessors,
/// computed keys, spreads and repeated names keep the general lowering.
fn plain_literal_names(object: &oxc_ast::ast::ObjectExpression<'_>) -> Option<Vec<String>> {
    const MOST: usize = 64;
    if object.properties.is_empty() || object.properties.len() > MOST {
        return None;
    }
    let mut names: Vec<String> = Vec::with_capacity(object.properties.len());
    for property in &object.properties {
        let ObjectPropertyKind::ObjectProperty(property) = property else {
            return None;
        };
        if property.method || property.computed || property.kind != oxc_ast::ast::PropertyKind::Init
        {
            return None;
        }
        let name = match &property.key {
            Key::StaticIdentifier(identifier) => identifier.name.as_str(),
            Key::StringLiteral(literal) if !needs_computed_key(literal) => literal.value.as_str(),
            _ => return None,
        };
        let ordinary = name
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_' || first == b'$')
            && !matches!(name, "__proto__" | "length" | "Infinity" | "NaN");
        if !ordinary || names.iter().any(|seen| seen == name) {
            return None;
        }
        names.push(name.to_owned());
    }
    Some(names)
}

/// Whether an object literal's property is a method or an accessor — a function with a home object.
fn is_literal_method(property: &oxc_ast::ast::ObjectProperty<'_>) -> bool {
    (property.method || property.kind != oxc_ast::ast::PropertyKind::Init)
        && matches!(property.value, Expression::FunctionExpression(_))
}

/// Whether a method can name `super` — directly, or through a direct `eval` (D-430).
fn function_uses_super(function: &oxc_ast::ast::Function<'_>) -> bool {
    use oxc_ast_visit::Visit;
    let mut visitor = UsesSuper(false);
    visitor.visit_function(function, oxc_syntax::scope::ScopeFlags::empty());
    visitor.0
}

/// Finds a `super`, or a direct `eval` that may spell one.
struct UsesSuper(bool);

impl<'a> oxc_ast_visit::Visit<'a> for UsesSuper {
    fn visit_super(&mut self, _super: &oxc_ast::ast::Super) {
        self.0 = true;
    }

    fn visit_call_expression(&mut self, call: &oxc_ast::ast::CallExpression<'a>) {
        if matches!(call.callee.without_parentheses(), Expression::Identifier(callee) if callee.name == "eval")
        {
            self.0 = true;
        }
        oxc_ast_visit::walk::walk_call_expression(self, call);
    }
}

/// Whether a class's body can name `super` — directly, or through a direct `eval` whose source the
/// lowering may inline (D-430). Not its heritage, which is evaluated outside the class.
fn class_uses_super(class: &oxc_ast::ast::Class<'_>) -> bool {
    use oxc_ast_visit::Visit;
    let mut visitor = UsesSuper(false);
    visitor.visit_class_body(&class.body);
    visitor.0
}

fn lexical_names(statements: &[Statement<'_>]) -> Vec<String> {
    let mut names = Vec::new();
    for statement in statements {
        match statement {
            Statement::VariableDeclaration(declaration) if !declaration.kind.is_var() => {
                for declarator in &declaration.declarations {
                    collect_binding_names(&declarator.id, &mut names);
                }
            }
            Statement::ClassDeclaration(class) => {
                if let Some(id) = &class.id {
                    names.push(id.name.to_string());
                }
            }
            _ => {}
        }
    }
    names
}

/// Whether `statements` declare a `using` directly — `Some(true)` when any of them is an
/// `await using` — which makes their scope a disposal scope (D-419). `None` keeps the scope's
/// lowering exactly what it was.
fn using_declarations(statements: &[Statement<'_>]) -> Option<bool> {
    statements
        .iter()
        .filter_map(|statement| match statement {
            Statement::VariableDeclaration(declaration) if declaration.kind.is_using() => {
                Some(declaration.kind.is_await())
            }
            _ => None,
        })
        .reduce(|first, second| first || second)
}

/// A block's lexically declared names (§14.2.2): [`lexical_names`] plus its function declarations,
/// which are block-scoped — so a block's function has its own binding, distinct from any
/// function-level `var` of the same name (Annex B.3.3, D-418) or an outer binding it shadows.
fn block_lexical_names(statements: &[Statement<'_>]) -> Vec<String> {
    let mut names = lexical_names(statements);
    for statement in statements {
        if let Some(function) = declared_function(statement)
            && let Some(id) = &function.id
        {
            names.push(id.name.to_string());
        }
    }
    names
}

/// The names sloppy eval code `source` declares in its variable environment — its `var`s and
/// top-level functions (D-431). Strict code, or text that does not parse, declares none there.
/// [`eval_var_names`] and the `var`s its Annex B block functions declare (B.3.3.3) — every name the
/// eval may add to its caller's variable environment (D-450).
fn eval_var_and_annexb_names(source: &str) -> Vec<String> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::cjs()).parse();
    let program = &parsed.program;
    if !parsed.diagnostics.is_empty() || has_use_strict(&program.directives) {
        return Vec::new();
    }
    eval_declared_names(&program.body)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

fn eval_var_names(source: &str) -> Vec<String> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::cjs()).parse();
    let program = &parsed.program;
    if !parsed.diagnostics.is_empty() || has_use_strict(&program.directives) {
        return Vec::new();
    }
    let mut vars = Vec::new();
    collect_var_names(&program.body, &mut vars);
    for statement in &program.body {
        if let Some(declaration) = declared_function(statement)
            && let Some(id) = &declaration.id
        {
            vars.push(id.name.to_string());
        }
    }
    vars
}

/// Whether a directive prologue contains `"use strict"`.
fn has_use_strict(directives: &[oxc_ast::ast::Directive<'_>]) -> bool {
    directives
        .iter()
        .any(|directive| directive.directive.as_str() == "use strict")
}

/// The string an expression of literals alone evaluates to — a string literal, a template with no
/// substitutions, or a `+` of two such (D-431) — so `eval('a' + 'b')` is known at build time too.
pub(crate) fn literal_text(expression: &Expression<'_>) -> Option<String> {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => Some(literal.value.to_string()),
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => template
            .quasis
            .first()
            .and_then(|quasi| quasi.value.cooked.as_ref())
            .map(ToString::to_string),
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            let mut text = literal_text(&binary.left)?;
            text.push_str(&literal_text(&binary.right)?);
            Some(text)
        }
        _ => None,
    }
}

/// `text` past its leading white space, line terminators and comments.
fn skip_trivia(mut text: &str) -> &str {
    loop {
        let trimmed = text.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
        if let Some(rest) = trimmed.strip_prefix("//") {
            text = rest
                .find(['\n', '\r', '\u{2028}', '\u{2029}'])
                .map_or("", |at| &rest[at..]);
        } else if let Some(rest) = trimmed.strip_prefix("/*") {
            text = rest.find("*/").map_or("", |at| &rest[at + 2..]);
        } else {
            return trimmed;
        }
    }
}

/// Whether a parameter list binds the name `arguments` (D-431).
fn parameter_names_of(params: &oxc_ast::ast::FormalParameters<'_>) -> Vec<String> {
    let mut names = Vec::new();
    for param in &params.items {
        collect_binding_names(&param.pattern, &mut names);
    }
    if let Some(rest) = &params.rest {
        collect_binding_names(&rest.rest.argument, &mut names);
    }
    names
}

fn names_arguments(params: &oxc_ast::ast::FormalParameters<'_>) -> bool {
    let mut names = Vec::new();
    for param in &params.items {
        collect_binding_names(&param.pattern, &mut names);
    }
    if let Some(rest) = &params.rest {
        collect_binding_names(&rest.rest.argument, &mut names);
    }
    names.iter().any(|name| name == "arguments")
}

/// Every name a binding pattern binds — `x`, `{a, b: [c]}`, `[d = 1, ...e]`.
pub(crate) fn collect_binding_names(
    pattern: &oxc_ast::ast::BindingPattern<'_>,
    into: &mut Vec<String>,
) {
    use oxc_ast::ast::BindingPattern;
    match pattern {
        BindingPattern::BindingIdentifier(identifier) => into.push(identifier.name.to_string()),
        BindingPattern::AssignmentPattern(assignment) => {
            collect_binding_names(&assignment.left, into);
        }
        BindingPattern::ObjectPattern(object) => {
            for property in &object.properties {
                collect_binding_names(&property.value, into);
            }
            if let Some(rest) = &object.rest {
                collect_binding_names(&rest.argument, into);
            }
        }
        BindingPattern::ArrayPattern(array) => {
            for element in array.elements.iter().flatten() {
                collect_binding_names(element, into);
            }
            if let Some(rest) = &array.rest {
                collect_binding_names(&rest.argument, into);
            }
        }
    }
}

/// One statement's `var` names.
fn collect_var_names_of(statement: &Statement<'_>, into: &mut Vec<String>) {
    use oxc_ast::ast::ForStatementInit;

    match statement {
        // Every name a `var` binds — destructured ones too, which were left unhoisted and so got
        // a cell-less slot on first write while a closure expected the shared cell.
        Statement::VariableDeclaration(declaration) if declaration.kind.is_var() => {
            for declarator in &declaration.declarations {
                collect_binding_names(&declarator.id, into);
            }
        }
        Statement::BlockStatement(block) => collect_var_names(&block.body, into),
        Statement::IfStatement(statement) => {
            collect_var_names_of(&statement.consequent, into);
            if let Some(alternate) = &statement.alternate {
                collect_var_names_of(alternate, into);
            }
        }
        Statement::ForStatement(statement) => {
            if let Some(ForStatementInit::VariableDeclaration(declaration)) = &statement.init
                && declaration.kind.is_var()
            {
                for declarator in &declaration.declarations {
                    collect_binding_names(&declarator.id, into);
                }
            }
            collect_var_names_of(&statement.body, into);
        }
        // A `var` in a `for-in`/`for-of` head is the function's too, and `undefined` until the
        // first iteration writes it — a loop that never runs leaves it so.
        Statement::ForInStatement(statement) => {
            if let oxc_ast::ast::ForStatementLeft::VariableDeclaration(declaration) =
                &statement.left
                && declaration.kind.is_var()
            {
                for declarator in &declaration.declarations {
                    collect_binding_names(&declarator.id, into);
                }
            }
            collect_var_names_of(&statement.body, into);
        }
        Statement::ForOfStatement(statement) => {
            if let oxc_ast::ast::ForStatementLeft::VariableDeclaration(declaration) =
                &statement.left
                && declaration.kind.is_var()
            {
                for declarator in &declaration.declarations {
                    collect_binding_names(&declarator.id, into);
                }
            }
            collect_var_names_of(&statement.body, into);
        }
        Statement::WhileStatement(statement) => collect_var_names_of(&statement.body, into),
        Statement::DoWhileStatement(statement) => collect_var_names_of(&statement.body, into),
        Statement::LabeledStatement(statement) => collect_var_names_of(&statement.body, into),
        // A `var` in a `with` body is the function's (D-405).
        Statement::WithStatement(statement) => collect_var_names_of(&statement.body, into),
        Statement::TryStatement(statement) => {
            collect_var_names(&statement.block.body, into);
            if let Some(handler) = &statement.handler {
                collect_var_names(&handler.body.body, into);
            }
            if let Some(finalizer) = &statement.finalizer {
                collect_var_names(&finalizer.body, into);
            }
        }
        Statement::SwitchStatement(statement) => {
            for case in &statement.cases {
                collect_var_names(&case.consequent, into);
            }
        }
        // A function's own `var`s belong to it, so the walk stops here.
        _ => {}
    }
}

/// The names of a `for (let|const [a, b] of …)` head whose pattern is one or two plain names, no
/// default, hole or rest — the head a `for-of` steps without making a Map or Set entry's pair
/// (D-484). `None` for any other head.
fn entry_pattern<'b, 'a>(
    left: &'b oxc_ast::ast::ForStatementLeft<'a>,
) -> Option<Vec<&'b oxc_ast::ast::BindingPattern<'a>>> {
    let oxc_ast::ast::ForStatementLeft::VariableDeclaration(declaration) = left else {
        return None;
    };
    if !matches!(
        declaration.kind,
        oxc_ast::ast::VariableDeclarationKind::Let | oxc_ast::ast::VariableDeclarationKind::Const
    ) || declaration.declarations.len() != 1
    {
        return None;
    }
    let oxc_ast::ast::BindingPattern::ArrayPattern(array) = &declaration.declarations[0].id else {
        return None;
    };
    if array.rest.is_some() || array.elements.is_empty() || array.elements.len() > 2 {
        return None;
    }
    array
        .elements
        .iter()
        .map(|element| match element {
            Some(pattern @ oxc_ast::ast::BindingPattern::BindingIdentifier(_)) => Some(pattern),
            _ => None,
        })
        .collect()
}

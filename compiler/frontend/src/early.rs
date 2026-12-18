//! **Early errors the parser leaves to semantic analysis** (D-410).
//!
//! oxc's parser reports grammar errors; the specification's *static semantics* — the "It is a Syntax
//! Error if …" rules attached to productions — are a separate pass that crisol did not run, so a
//! program that should never have started ran instead. This is that pass, over the AST, before
//! lowering:
//!
//! - **Declarations.** A block's, function's or script's lexically declared names are unique and do
//!   not meet its var-declared names (a `var` anywhere in a nested block counts at every block it
//!   passes through), nor a function's parameters, nor a catch clause's parameter. Function
//!   declarations are var-like at the top of a function or script and lexical in a block, where
//!   sloppy code may repeat a plain one (Annex B).
//! - **Strict mode.** No binding named `eval`/`arguments`, no assignment to them, no future reserved
//!   word as an identifier, no `delete` of a bare name, no legacy octal literal or escape, no
//!   duplicate parameters, no `"use strict"` in a function whose parameters are not simple.
//! - **Statement positions.** No function declaration as a loop body, a labelled one only in sloppy
//!   code, an `if` branch only for a sloppy plain function.
//! - **Labels and jumps.** No duplicate nested label, no `break`/`continue` to a label not in scope,
//!   `continue` only to an iteration, an unlabelled jump only inside what it jumps out of.
//! - **`new.target`, `super`, `arguments`.** `new.target` only in a function, `super.x` only in a
//!   method, `super()` only in a derived constructor, `arguments` not in a class field initialiser.
//! - **Classes.** One constructor, which is a plain method; no `static prototype` method; no field
//!   called `constructor`; private names declared once (a getter and setter pair excepted), never
//!   `#constructor`, every reference to one declared by an enclosing class, never `delete`d.
//!
//! Only rules whose failure is certain are encoded: a false positive refuses a correct program,
//! which is worse than the missing error it replaces.

use std::collections::{HashMap, HashSet};

use oxc_ast::ast::{
    ArrowFunctionExpression, AssignmentTarget, BindingPattern, BreakStatement, CallExpression,
    CatchClause, Class, ClassElement, ContinueStatement, Expression, ForStatementLeft,
    FormalParameters, Function, FunctionBody, IdentifierReference, LabeledStatement,
    MethodDefinitionKind, NumericLiteral, ObjectProperty, PrivateFieldExpression,
    PrivateInExpression, Program, PropertyKey, SimpleAssignmentTarget, Statement, StringLiteral,
    UnaryOperator, UpdateExpression, VariableDeclaration, VariableDeclarationKind,
};
use oxc_ast_visit::{Visit, walk};
use oxc_syntax::scope::ScopeFlags;

/// What the unit being checked is, which decides its starting context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    /// A script, sloppy unless its prologue says otherwise.
    Script,
    /// A module: strict, with `await` reserved.
    Module,
    /// Code a direct `eval` runs inline (D-387): its caller's strictness, and `new.target`,
    /// `super` and `arguments` as its caller allows them.
    DirectEval {
        /// Whether the caller is strict.
        strict: bool,
        /// Whether the caller is a derived constructor's own body, where `super()` is allowed.
        super_call: bool,
        /// Whether the caller has a `[[HomeObject]]` — a method, accessor, class constructor, field
        /// initialiser or static block, or an arrow inside one — where `super.x` is allowed
        /// (PerformEval's `inMethod`, D-445).
        super_property: bool,
        /// Whether the caller is a class field initialiser, where `arguments` is an error and
        /// `super()` is too (D-423).
        in_field: bool,
        /// Whether the caller has a `new.target` — a non-arrow function or a field initialiser,
        /// or an arrow inside one; the top level of a script has none (D-423).
        new_target: bool,
    },
    /// Code an indirect `eval` or `Function` compiles: global scope.
    Global,
}

/// An `import` or `export` declaration anywhere but a module's top level — in a block, a function, a
/// class method — is a `SyntaxError` (the grammar has them only as a `ModuleItem`, D-420). The parser
/// accepts them in any statement position, so they are counted here: every module declaration in the
/// tree against those directly in the body.
fn nested_module_declaration(program: &Program<'_>) -> Option<String> {
    struct Counter(usize);
    impl<'a> Visit<'a> for Counter {
        fn visit_module_declaration(&mut self, declaration: &oxc_ast::ast::ModuleDeclaration<'a>) {
            self.0 += 1;
            walk::walk_module_declaration(self, declaration);
        }
    }
    let top_level = program
        .body
        .iter()
        .filter(|statement| statement.is_module_declaration())
        .count();
    let mut counter = Counter(0);
    counter.visit_program(program);
    (counter.0 > top_level).then(|| {
        "an import or export declaration may only appear at the top level of a module".to_owned()
    })
}

/// An `export { x }` (no `from`) of a name the module does not declare at its top level — neither a
/// `var` anywhere in its body, nor a top-level lexical declaration, function, class or import — is
/// a `SyntaxError` (§16.2.1.1, D-420): `export { Number }` cannot reach the global.
fn unresolvable_local_export(program: &Program<'_>) -> Option<String> {
    use oxc_ast::ast::{ExportDefaultDeclarationKind as K, ImportDeclarationSpecifier as S};
    let mut declared = Vec::new();
    crate::lower::collect_var_names(&program.body, &mut declared);
    for statement in &program.body {
        match statement {
            Statement::FunctionDeclaration(function) => {
                declared.extend(function.id.as_ref().map(|id| id.name.to_string()));
            }
            Statement::ClassDeclaration(class) => {
                declared.extend(class.id.as_ref().map(|id| id.name.to_string()));
            }
            Statement::VariableDeclaration(declaration) => {
                for declarator in &declaration.declarations {
                    crate::lower::collect_binding_names(&declarator.id, &mut declared);
                }
            }
            Statement::ExportDeclaration(export) => {
                declared.extend(crate::lower::declaration_names(&export.declaration));
            }
            Statement::ExportDefaultDeclaration(export) => match &export.declaration {
                K::FunctionDeclaration(function) => {
                    declared.extend(function.id.as_ref().map(|id| id.name.to_string()));
                }
                K::ClassDeclaration(class) => {
                    declared.extend(class.id.as_ref().map(|id| id.name.to_string()));
                }
                _ => {}
            },
            Statement::ImportDeclaration(import) => {
                for specifier in import.specifiers.iter().flatten() {
                    let local = match specifier {
                        S::ImportSpecifier(specifier) => &specifier.local,
                        S::ImportDefaultSpecifier(specifier) => &specifier.local,
                        S::ImportNamespaceSpecifier(specifier) => &specifier.local,
                    };
                    declared.push(local.name.to_string());
                }
            }
            _ => {}
        }
    }
    program.body.iter().find_map(|statement| {
        let Statement::ExportNamedDeclaration(export) = statement else {
            return None;
        };
        export.specifiers.iter().find_map(|specifier| {
            let local = crate::lower::module_export_name(&specifier.local);
            (!declared.contains(&local))
                .then(|| format!("export '{local}' is not defined in the module"))
        })
    })
}

/// The early errors in `program`, as messages; empty when it has none.
#[must_use]
pub fn early_errors(program: &Program<'_>, unit: Unit) -> Vec<String> {
    early_errors_in_classes(program, unit, Vec::new())
}

/// [`early_errors`] for code nested in classes declaring `private_names` (outermost first) — a direct
/// `eval` inside a class body, which may name the class's private names (D-417).
pub fn early_errors_in_classes(
    program: &Program<'_>,
    unit: Unit,
    private_names: Vec<HashSet<String>>,
) -> Vec<String> {
    let strict = match unit {
        Unit::Module => true,
        Unit::DirectEval { strict, .. } => strict,
        Unit::Script | Unit::Global => false,
    } || has_use_strict(program);
    let mut checker = Checker {
        errors: Vec::new(),
        strict,
        module: unit == Unit::Module,
        scopes: vec![LexScope::new(ScopeKind::Function)],
        context: Context {
            new_target: matches!(
                unit,
                Unit::DirectEval {
                    new_target: true,
                    ..
                }
            ),
            super_property: matches!(
                unit,
                Unit::DirectEval {
                    super_property: true,
                    ..
                }
            ),
            super_call: match unit {
                Unit::DirectEval { super_call, .. } => super_call,
                _ => false,
            },
            in_field: matches!(unit, Unit::DirectEval { in_field: true, .. }),
            labels: Vec::new(),
            loops: 0,
            breakables: 0,
            in_parameters: false,
            in_static_block: false,
        },
        private_names,
        pending_method: None,
        call_target_allowed: false,
    };
    if unit == Unit::Module {
        if let Some(error) = nested_module_declaration(program) {
            checker.errors.push(error);
        }
        if let Some(error) = unresolvable_local_export(program) {
            checker.errors.push(error);
        }
        checker.declare_module_top_level(&program.body);
    } else {
        checker.declare_top_level(&program.body, true);
        // A `using` may not sit at the top level of a script or of `eval` code (D-419).
        if program.body.iter().any(|statement| {
            matches!(statement, Statement::VariableDeclaration(declaration)
                if declaration.kind.is_using())
        }) {
            checker.errors.push(
                "a `using` declaration is not allowed at the top level of a script".to_owned(),
            );
        }
    }
    for directive in &program.directives {
        checker.visit_string_literal(&directive.expression);
    }
    for statement in &program.body {
        checker.visit_statement(statement);
    }
    checker.errors
}

fn has_use_strict(program: &Program<'_>) -> bool {
    program
        .directives
        .iter()
        .any(|directive| directive.directive.as_str() == "use strict")
}

fn body_is_strict(body: &FunctionBody<'_>) -> bool {
    body.directives
        .iter()
        .any(|directive| directive.directive.as_str() == "use strict")
}

/// The words strict code may not use as identifiers (§13.1.1).
const STRICT_RESERVED: [&str; 9] = [
    "implements",
    "interface",
    "let",
    "package",
    "private",
    "protected",
    "public",
    "static",
    "yield",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    /// A function body, or the script/module top level: where `var`s stop.
    Function,
    /// A block, a `switch`'s case block, a loop head, or a catch clause.
    Block,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lexical {
    /// `let`, `const` or `class`.
    Binding,
    /// A plain sloppy-mode function declaration in a block — which Annex B lets repeat.
    PlainFunction,
    /// Any other function declaration in a block.
    Function,
    /// A catch clause's parameter; `simple` when it is a bare identifier, which a `var` in the
    /// body may repeat (Annex B).
    CatchParameter { simple: bool },
}

struct LexScope {
    kind: ScopeKind,
    lexical: HashMap<String, Lexical>,
    /// Var-declared names of this scope and every block nested in it.
    vars: HashSet<String>,
    /// A function's parameter names (only on a function's own scope).
    parameters: HashSet<String>,
}

impl LexScope {
    fn new(kind: ScopeKind) -> Self {
        Self {
            kind,
            lexical: HashMap::new(),
            vars: HashSet::new(),
            parameters: HashSet::new(),
        }
    }
}

/// What the code being checked may use, which a function boundary resets and an arrow inherits.
#[derive(Clone)]
struct Context {
    new_target: bool,
    super_property: bool,
    super_call: bool,
    /// Inside a class field initialiser (or static block), where `arguments` is an error.
    in_field: bool,
    /// The labels in scope: name, and whether it labels an iteration.
    labels: Vec<(String, bool)>,
    /// How many loops enclose this point (within the function).
    loops: u32,
    /// How many loops or `switch`es enclose this point.
    breakables: u32,
    /// Inside a parameter list — where a `yield` or `await` expression is an error, since the
    /// parameters are evaluated before the generator or async body can suspend (D-423).
    in_parameters: bool,
    /// Directly inside a `static {}` block — no function between — where an `await` expression is
    /// an error even inside an async function (D-423).
    in_static_block: bool,
}

/// What kind of method the next function visited is the body of.
#[derive(Clone, Copy)]
struct Method {
    /// A class constructor of a class that `extends`.
    derived_constructor: bool,
}

struct Checker {
    errors: Vec<String>,
    strict: bool,
    /// Module code, where `await` is reserved everywhere — in a nested plain function too
    /// (§13.1.1, D-447).
    module: bool,
    scopes: Vec<LexScope>,
    context: Context,
    /// The private names each enclosing class declares, innermost last.
    private_names: Vec<HashSet<String>>,
    pending_method: Option<Method>,
    /// Set just before the target of `=`, a compound assignment, `++`/`--` or a `for-in`/`for-of`
    /// head is visited: the one place Annex B lets a call be a target (D-447).
    call_target_allowed: bool,
}

impl Checker {
    fn error(&mut self, message: String) {
        self.errors.push(message);
    }

    // ---- declarations -------------------------------------------------------------------------

    /// Declares the names `statements` bind at the top of a function body or script: `var`s
    /// (from nested blocks too, via the statements' own visits), function declarations as
    /// var-like, `let`/`const`/`class` as lexical.
    fn declare_top_level(&mut self, statements: &[Statement<'_>], top: bool) {
        for statement in statements {
            match statement {
                Statement::VariableDeclaration(declaration) if !declaration.kind.is_var() => {
                    self.declare_lexical_declaration(declaration);
                }
                Statement::ClassDeclaration(class) => {
                    if let Some(id) = &class.id {
                        self.declare_lexical(id.name.as_str(), Lexical::Binding);
                    }
                }
                Statement::FunctionDeclaration(function) => {
                    if let Some(id) = &function.id {
                        if top {
                            self.declare_var(id.name.as_str());
                        } else {
                            let kind = if !self.strict && !function.generator && !function.r#async {
                                Lexical::PlainFunction
                            } else {
                                Lexical::Function
                            };
                            self.declare_lexical(id.name.as_str(), kind);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// A module's top level (D-411): its function declarations, imported names and exported
    /// `let`/`const`/`class`/function declarations are all **lexical** — a module has no var-scoped
    /// functions — so `var f; function f() {}` or `import { x } from 'm'; var x;` is a redeclaration.
    fn declare_module_top_level(&mut self, statements: &[Statement<'_>]) {
        use oxc_ast::ast::{Declaration, ExportDefaultDeclarationKind, ImportDeclarationSpecifier};
        for statement in statements {
            let declaration = match statement {
                Statement::ExportDeclaration(export) => Some(&export.declaration),
                _ => None,
            };
            match (statement, declaration) {
                (Statement::FunctionDeclaration(function), _)
                | (_, Some(Declaration::FunctionDeclaration(function))) => {
                    if let Some(id) = &function.id {
                        self.declare_lexical(id.name.as_str(), Lexical::Function);
                    }
                }
                (_, Some(Declaration::ClassDeclaration(class))) => {
                    if let Some(id) = &class.id {
                        self.declare_lexical(id.name.as_str(), Lexical::Binding);
                    }
                }
                (_, Some(Declaration::VariableDeclaration(declaration)))
                    if !declaration.kind.is_var() =>
                {
                    self.declare_lexical_declaration(declaration);
                }
                (Statement::ExportDefaultDeclaration(export), _) => match &export.declaration {
                    ExportDefaultDeclarationKind::FunctionDeclaration(function) => {
                        if let Some(id) = &function.id {
                            self.declare_lexical(id.name.as_str(), Lexical::Function);
                        }
                    }
                    ExportDefaultDeclarationKind::ClassDeclaration(class) => {
                        if let Some(id) = &class.id {
                            self.declare_lexical(id.name.as_str(), Lexical::Binding);
                        }
                    }
                    _ => {}
                },
                (Statement::ImportDeclaration(import), _) => {
                    for specifier in import.specifiers.iter().flatten() {
                        let local = match specifier {
                            ImportDeclarationSpecifier::ImportSpecifier(specifier) => {
                                &specifier.local
                            }
                            ImportDeclarationSpecifier::ImportDefaultSpecifier(specifier) => {
                                &specifier.local
                            }
                            ImportDeclarationSpecifier::ImportNamespaceSpecifier(specifier) => {
                                &specifier.local
                            }
                        };
                        self.declare_lexical(local.name.as_str(), Lexical::Binding);
                    }
                }
                _ => self.declare_top_level(std::slice::from_ref(statement), true),
            }
        }
    }

    fn declare_lexical_declaration(&mut self, declaration: &VariableDeclaration<'_>) {
        let mut names = Vec::new();
        for declarator in &declaration.declarations {
            crate::lower::collect_binding_names(&declarator.id, &mut names);
        }
        for name in names {
            if name == "let" {
                self.error("`let` cannot be a lexically bound name".to_owned());
            }
            self.declare_lexical(&name, Lexical::Binding);
        }
    }

    fn declare_lexical(&mut self, name: &str, kind: Lexical) {
        let Some(scope) = self.scopes.last_mut() else {
            return;
        };
        if let Some(existing) = scope.lexical.get(name).copied() {
            let annex_b = existing == Lexical::PlainFunction && kind == Lexical::PlainFunction;
            if !annex_b {
                self.errors
                    .push(format!("Identifier '{name}' has already been declared"));
                return;
            }
        }
        if scope.vars.contains(name) || scope.parameters.contains(name) {
            self.errors
                .push(format!("Identifier '{name}' has already been declared"));
            return;
        }
        scope.lexical.insert(name.to_owned(), kind);
    }

    /// A `var` (or a top-level function declaration): it belongs to the nearest function scope, and
    /// passes through every block on the way, each of which must not declare it lexically.
    fn declare_var(&mut self, name: &str) {
        let mut conflict = false;
        for scope in self.scopes.iter_mut().rev() {
            match scope.lexical.get(name) {
                Some(Lexical::CatchParameter { simple: true }) | None => {}
                Some(_) => conflict = true,
            }
            scope.vars.insert(name.to_owned());
            if scope.kind == ScopeKind::Function {
                break;
            }
        }
        if conflict {
            self.error(format!("Identifier '{name}' has already been declared"));
        }
    }

    fn with_scope(&mut self, scope: LexScope, body: impl FnOnce(&mut Self)) {
        self.scopes.push(scope);
        body(self);
        self.scopes.pop();
    }

    // ---- identifiers --------------------------------------------------------------------------

    fn check_binding_name(&mut self, name: &str) {
        self.check_module_await(name);
        if self.strict {
            if name == "eval" || name == "arguments" {
                self.error(format!(
                    "Unexpected eval or arguments in strict mode: {name}"
                ));
            }
            if STRICT_RESERVED.contains(&name) {
                self.error(format!("Unexpected strict mode reserved word: {name}"));
            }
        }
    }

    /// `await` as an identifier — binding, reference or label — in a module.
    fn check_module_await(&mut self, name: &str) {
        if self.module && name == "await" {
            self.error("`await` is a reserved word in module code".to_owned());
        }
    }

    fn check_assigned_name(&mut self, name: &str) {
        if self.strict && (name == "eval" || name == "arguments") {
            self.error(format!("Cannot assign to {name} in strict mode"));
        }
    }

    // ---- functions ----------------------------------------------------------------------------

    /// Checks a function's parameters and body under the strictness and context it runs with.
    fn function_like(
        &mut self,
        name: Option<&str>,
        params: &FormalParameters<'_>,
        body: Option<&FunctionBody<'_>>,
        arrow: bool,
        method: Option<Method>,
        unique_parameters: bool,
    ) {
        let was_strict = self.strict;
        let own_strict = body.is_some_and(body_is_strict);
        self.strict = was_strict || own_strict;
        let simple = params.rest.is_none()
            && params.items.iter().all(|param| {
                param.initializer.is_none()
                    && matches!(param.pattern, BindingPattern::BindingIdentifier(_))
            });
        if own_strict && !simple {
            self.error(
                "\"use strict\" not allowed in function with non-simple parameters".to_owned(),
            );
        }
        if let Some(name) = name {
            self.check_binding_name(name);
        }
        let saved_context = self.context.clone();
        if !arrow {
            self.context.new_target = true;
            self.context.super_property = method.is_some();
            self.context.super_call = method.is_some_and(|method| method.derived_constructor);
            self.context.in_field = false;
        }
        self.context.labels.clear();
        self.context.loops = 0;
        self.context.breakables = 0;
        self.context.in_static_block = false;

        let mut scope = LexScope::new(ScopeKind::Function);
        let mut names = Vec::new();
        for param in &params.items {
            crate::lower::collect_binding_names(&param.pattern, &mut names);
        }
        if let Some(rest) = &params.rest {
            crate::lower::collect_binding_names(&rest.rest.argument, &mut names);
        }
        let duplicates_refused = self.strict || arrow || unique_parameters || !simple;
        let mut seen = HashSet::new();
        for name in &names {
            if !seen.insert(name.clone()) && duplicates_refused {
                self.error(format!("Duplicate parameter name not allowed: {name}"));
            }
        }
        scope.parameters = seen;
        self.with_scope(scope, |checker| {
            checker.context.in_parameters = true;
            checker.visit_formal_parameters(params);
            checker.context.in_parameters = false;
            if let Some(body) = body {
                checker.declare_top_level(&body.statements, true);
                for directive in &body.directives {
                    checker.visit_string_literal(&directive.expression);
                }
                for statement in &body.statements {
                    checker.visit_statement(statement);
                }
            }
        });
        self.context = saved_context;
        self.strict = was_strict;
    }

    // ---- statement positions ------------------------------------------------------------------

    /// A statement in a position where a declaration is not a statement (a loop body, an `if`
    /// branch, a label's body).
    fn check_statement_position(&mut self, statement: &Statement<'_>, position: Position) {
        if let Statement::FunctionDeclaration(function) = statement {
            let allowed = match position {
                Position::Loop => false,
                Position::If => !self.strict && !function.generator && !function.r#async,
                Position::Label => !self.strict && !function.generator && !function.r#async,
            };
            if !allowed {
                self.error("function declaration not allowed in this position".to_owned());
            }
        }
        if matches!(position, Position::Loop | Position::If)
            && let Statement::LabeledStatement(labeled) = statement
        {
            // A labelled function as a loop body is still a function as a loop body; as an `if`
            // branch it is `IsLabelledFunction` (§14.6.1, D-446) — Annex B's exception is for a
            // plain function declaration only.
            let mut inner = &labeled.body;
            while let Statement::LabeledStatement(next) = inner {
                inner = &next.body;
            }
            if matches!(inner, Statement::FunctionDeclaration(_)) {
                self.error("a labelled function is not allowed in this position".to_owned());
            }
        }
    }

    fn loop_body(&mut self, body: &Statement<'_>) {
        self.check_statement_position(body, Position::Loop);
        self.context.loops += 1;
        self.context.breakables += 1;
        self.visit_statement(body);
        self.context.loops -= 1;
        self.context.breakables -= 1;
    }

    fn declare_loop_head(&mut self, declaration: &VariableDeclaration<'_>) -> LexScope {
        let mut scope = LexScope::new(ScopeKind::Block);
        if !declaration.kind.is_var() {
            let mut names = Vec::new();
            for declarator in &declaration.declarations {
                crate::lower::collect_binding_names(&declarator.id, &mut names);
            }
            for name in names {
                if name == "let" {
                    self.error("`let` cannot be a lexically bound name".to_owned());
                }
                if scope
                    .lexical
                    .insert(name.clone(), Lexical::Binding)
                    .is_some()
                {
                    self.error(format!("Identifier '{name}' has already been declared"));
                }
            }
        }
        scope
    }

    // ---- classes ------------------------------------------------------------------------------

    fn class_private_names(&mut self, class: &Class<'_>) -> HashSet<String> {
        // name -> (static, getter, setter, other)
        let mut declared: HashMap<String, (bool, bool, bool, bool)> = HashMap::new();
        let mut errors = Vec::new();
        for element in &class.body.body {
            let (key, is_static, kind) = match element {
                ClassElement::MethodDefinition(method) => {
                    (&method.key, method.r#static, Some(method.kind))
                }
                ClassElement::PropertyDefinition(property) => {
                    (&property.key, property.r#static, None)
                }
                ClassElement::AccessorProperty(accessor) => {
                    (&accessor.key, accessor.r#static, None)
                }
                _ => continue,
            };
            let PropertyKey::PrivateIdentifier(private) = key else {
                continue;
            };
            let name = private.name.to_string();
            if name == "constructor" {
                errors.push("#constructor is not a valid private name".to_owned());
            }
            let entry = declared
                .entry(name.clone())
                .or_insert((is_static, false, false, false));
            let fresh = !(entry.1 || entry.2 || entry.3);
            let ok = match kind {
                Some(MethodDefinitionKind::Get) => {
                    let ok = fresh || (!entry.1 && !entry.3 && entry.2 && entry.0 == is_static);
                    entry.1 = true;
                    ok
                }
                Some(MethodDefinitionKind::Set) => {
                    let ok = fresh || (!entry.2 && !entry.3 && entry.1 && entry.0 == is_static);
                    entry.2 = true;
                    ok
                }
                _ => {
                    let ok = fresh;
                    entry.3 = true;
                    ok
                }
            };
            if !ok {
                errors.push(format!("Identifier '#{name}' has already been declared"));
            }
        }
        for message in errors {
            self.error(message);
        }
        declared.into_keys().collect()
    }

    fn check_private_reference(&mut self, name: &str) {
        // `eval` code is checked with the private names of the classes around the call, which the
        // caller passes in (D-417), so an undeclared one is its `SyntaxError` too (D-423).
        if !self.private_names.iter().any(|names| names.contains(name)) {
            self.error(format!(
                "Private field '#{name}' must be declared in an enclosing class"
            ));
        }
    }

    fn class(&mut self, class: &Class<'_>) {
        let was_strict = self.strict;
        self.strict = true;
        if let Some(id) = &class.id {
            self.check_binding_name(id.name.as_str());
        }
        if let Some(heritage) = &class.heritage {
            self.visit_expression(&heritage.expression);
        }
        let derived = class.heritage.is_some();
        let names = self.class_private_names(class);
        self.private_names.push(names);
        let mut constructors = 0;
        for element in &class.body.body {
            match element {
                ClassElement::MethodDefinition(method) => {
                    let key_name = static_key_name(&method.key, method.computed);
                    if method.kind == MethodDefinitionKind::Constructor {
                        constructors += 1;
                    } else if !method.r#static && key_name.as_deref() == Some("constructor") {
                        self.error(
                            "Class constructor may not be an accessor, generator or async"
                                .to_owned(),
                        );
                    }
                    if method.r#static && key_name.as_deref() == Some("prototype") {
                        self.error(
                            "Classes may not have a static property named 'prototype'".to_owned(),
                        );
                    }
                    if method.computed {
                        self.visit_property_key(&method.key);
                    }
                    let derived_constructor =
                        derived && method.kind == MethodDefinitionKind::Constructor;
                    self.method_function(&method.value, derived_constructor);
                }
                ClassElement::PropertyDefinition(property) => {
                    let key_name = static_key_name(&property.key, property.computed);
                    if key_name.as_deref() == Some("constructor") {
                        self.error("Classes may not have a field named 'constructor'".to_owned());
                    }
                    if property.r#static && key_name.as_deref() == Some("prototype") {
                        self.error(
                            "Classes may not have a static property named 'prototype'".to_owned(),
                        );
                    }
                    if property.computed {
                        self.visit_property_key(&property.key);
                    }
                    if let Some(value) = &property.value {
                        self.field_initialiser(|checker| checker.visit_expression(value));
                    }
                }
                ClassElement::StaticBlock(block) => {
                    self.field_initialiser(|checker| {
                        checker.context.in_static_block = true;
                        checker.with_scope(LexScope::new(ScopeKind::Function), |checker| {
                            checker.declare_top_level(&block.body, true);
                            for statement in &block.body {
                                checker.visit_statement(statement);
                            }
                        });
                    });
                }
                other => walk::walk_class_element(self, other),
            }
        }
        if constructors > 1 {
            self.error("A class may only have one constructor".to_owned());
        }
        self.private_names.pop();
        self.strict = was_strict;
    }

    /// A field initialiser or static block: a method-like context with `new.target` and `super.x`,
    /// no `super()`, and no `arguments`.
    fn field_initialiser(&mut self, body: impl FnOnce(&mut Self)) {
        let saved = self.context.clone();
        self.context.new_target = true;
        self.context.super_property = true;
        self.context.super_call = false;
        self.context.in_field = true;
        self.context.in_static_block = false;
        self.context.labels.clear();
        self.context.loops = 0;
        self.context.breakables = 0;
        body(self);
        self.context = saved;
    }

    fn method_function(&mut self, function: &Function<'_>, derived_constructor: bool) {
        self.pending_method = Some(Method {
            derived_constructor,
        });
        self.visit_function(function, ScopeFlags::empty());
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Position {
    Loop,
    If,
    Label,
}

/// A destructuring target — where a call is never a target, not even Annex B's (D-447).
fn is_pattern_target(target: &AssignmentTarget<'_>) -> bool {
    matches!(
        target,
        AssignmentTarget::ArrayAssignmentTarget(_) | AssignmentTarget::ObjectAssignmentTarget(_)
    )
}

/// A property key's name when it is a plain (non-computed) identifier or string.
fn static_key_name(key: &PropertyKey<'_>, computed: bool) -> Option<String> {
    if computed {
        return None;
    }
    match key {
        PropertyKey::StaticIdentifier(identifier) => Some(identifier.name.to_string()),
        PropertyKey::StringLiteral(literal) => Some(literal.value.to_string()),
        _ => None,
    }
}

/// Whether a string literal's source spelling has a legacy octal escape (`\1`–`\7`, `\0` before a
/// digit) or a non-octal decimal escape (`\8`, `\9`) — both refused in strict code.
fn has_legacy_escape(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'\\' && at + 1 < bytes.len() {
            let next = bytes[at + 1];
            if (b'1'..=b'9').contains(&next) {
                return true;
            }
            if next == b'0' && bytes.get(at + 2).is_some_and(u8::is_ascii_digit) {
                return true;
            }
            at += 2;
            continue;
        }
        at += 1;
    }
    false
}

/// Whether a numeric literal's spelling is a legacy octal (`017`) or non-octal decimal (`08`)
/// integer — refused in strict code.
fn is_legacy_number(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() > 1 && bytes[0] == b'0' && bytes[1].is_ascii_digit()
}

impl<'a> Visit<'a> for Checker {
    fn visit_statement(&mut self, statement: &Statement<'a>) {
        match statement {
            Statement::BlockStatement(block) => {
                self.with_scope(LexScope::new(ScopeKind::Block), |checker| {
                    checker.declare_top_level(&block.body, false);
                    for statement in &block.body {
                        checker.visit_statement(statement);
                    }
                });
            }
            Statement::SwitchStatement(switch) => {
                self.visit_expression(&switch.discriminant);
                self.with_scope(LexScope::new(ScopeKind::Block), |checker| {
                    for case in &switch.cases {
                        checker.declare_top_level(&case.consequent, false);
                    }
                    checker.context.breakables += 1;
                    for case in &switch.cases {
                        if let Some(test) = &case.test {
                            checker.visit_expression(test);
                        }
                        for statement in &case.consequent {
                            checker.visit_statement(statement);
                        }
                    }
                    checker.context.breakables -= 1;
                });
            }
            Statement::IfStatement(statement) => {
                self.visit_expression(&statement.test);
                self.check_statement_position(&statement.consequent, Position::If);
                self.if_branch(&statement.consequent);
                if let Some(alternate) = &statement.alternate {
                    self.check_statement_position(alternate, Position::If);
                    self.if_branch(alternate);
                }
            }
            Statement::WhileStatement(statement) => {
                self.visit_expression(&statement.test);
                self.loop_body(&statement.body);
            }
            Statement::DoWhileStatement(statement) => {
                self.loop_body(&statement.body);
                self.visit_expression(&statement.test);
            }
            Statement::ForStatement(statement) => {
                let scope = match &statement.init {
                    Some(oxc_ast::ast::ForStatementInit::VariableDeclaration(declaration)) => {
                        self.declare_loop_head(declaration)
                    }
                    _ => LexScope::new(ScopeKind::Block),
                };
                self.with_scope(scope, |checker| {
                    if let Some(init) = &statement.init {
                        checker.visit_for_statement_init(init);
                    }
                    if let Some(test) = &statement.test {
                        checker.visit_expression(test);
                    }
                    if let Some(update) = &statement.update {
                        checker.visit_expression(update);
                    }
                    checker.loop_body(&statement.body);
                });
            }
            Statement::ForInStatement(statement) => {
                let scope = match &statement.left {
                    ForStatementLeft::VariableDeclaration(declaration) => {
                        // An initializer is Annex B's only (§B.3.5): a sloppy `var` of a plain
                        // name. Strict code, a pattern, or `let`/`const` may not have one (D-447).
                        let initialized = declaration
                            .declarations
                            .iter()
                            .any(|declarator| declarator.init.is_some());
                        let annex_b = !self.strict
                            && declaration.kind.is_var()
                            && declaration.declarations.iter().all(|declarator| {
                                matches!(declarator.id, BindingPattern::BindingIdentifier(_))
                            });
                        if initialized && !annex_b {
                            self.error(
                                "a `for-in` loop's declaration may not have an initializer"
                                    .to_owned(),
                            );
                        }
                        self.declare_loop_head(declaration)
                    }
                    _ => LexScope::new(ScopeKind::Block),
                };
                self.with_scope(scope, |checker| {
                    checker.visit_for_statement_left(&statement.left);
                    checker.visit_expression(&statement.right);
                    checker.loop_body(&statement.body);
                });
            }
            Statement::ForOfStatement(statement) => {
                let scope = match &statement.left {
                    ForStatementLeft::VariableDeclaration(declaration) => {
                        // No form of `for-of` head declares with an initializer (§14.7.5.1).
                        if declaration
                            .declarations
                            .iter()
                            .any(|declarator| declarator.init.is_some())
                        {
                            self.error(
                                "a `for-of` loop's declaration may not have an initializer"
                                    .to_owned(),
                            );
                        }
                        self.declare_loop_head(declaration)
                    }
                    _ => LexScope::new(ScopeKind::Block),
                };
                self.with_scope(scope, |checker| {
                    checker.visit_for_statement_left(&statement.left);
                    checker.visit_expression(&statement.right);
                    checker.loop_body(&statement.body);
                });
            }
            Statement::WithStatement(statement) => {
                if self.strict {
                    self.error("`with` is not allowed in strict mode".to_owned());
                }
                self.visit_expression(&statement.object);
                self.check_statement_position(&statement.body, Position::Loop);
                self.visit_statement(&statement.body);
            }
            Statement::LabeledStatement(labeled) => self.labeled(labeled),
            Statement::FunctionDeclaration(function) => {
                self.visit_function(function, ScopeFlags::empty());
            }
            Statement::ClassDeclaration(class) => self.class(class),
            Statement::VariableDeclaration(declaration) => {
                self.visit_variable_declaration(declaration);
            }
            other => walk::walk_statement(self, other),
        }
    }

    fn visit_variable_declaration(&mut self, declaration: &VariableDeclaration<'a>) {
        if declaration.kind == VariableDeclarationKind::Var {
            let mut names = Vec::new();
            for declarator in &declaration.declarations {
                crate::lower::collect_binding_names(&declarator.id, &mut names);
            }
            for name in names {
                self.declare_var(&name);
            }
        }
        walk::walk_variable_declaration(self, declaration);
    }

    fn visit_catch_clause(&mut self, clause: &CatchClause<'a>) {
        let mut scope = LexScope::new(ScopeKind::Block);
        if let Some(param) = &clause.param {
            let simple = matches!(param.pattern, BindingPattern::BindingIdentifier(_));
            let mut names = Vec::new();
            crate::lower::collect_binding_names(&param.pattern, &mut names);
            for name in names {
                if scope
                    .lexical
                    .insert(name.clone(), Lexical::CatchParameter { simple })
                    .is_some()
                {
                    self.error(format!("Identifier '{name}' has already been declared"));
                }
            }
        }
        // The body shares the clause's scope, so its declarations meet the parameter.
        self.with_scope(scope, |checker| {
            if let Some(param) = &clause.param {
                checker.visit_binding_pattern(&param.pattern);
            }
            checker.declare_top_level(&clause.body.body, false);
            for statement in &clause.body.body {
                checker.visit_statement(statement);
            }
        });
    }

    fn visit_function(&mut self, function: &Function<'a>, _flags: ScopeFlags) {
        let method = self.pending_method.take();
        let unique = method.is_some();
        // A generator, async function or method also refuses duplicate parameters.
        let unique = unique || function.generator || function.r#async;
        self.function_like(
            function.id.as_ref().map(|id| id.name.as_str()),
            &function.params,
            function.body.as_deref(),
            false,
            method,
            unique,
        );
    }

    fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'a>) {
        let (body, expression) = match &arrow.body {
            oxc_ast::ast::ArrowFunctionBody::FunctionBody(body) => (Some(body.as_ref()), None),
            other => (None, other.as_expression()),
        };
        self.function_like(None, &arrow.params, body, true, None, true);
        if let Some(expression) = expression {
            // A concise body sees the arrow's parameters and context; checked after them, in the
            // enclosing context, which an arrow shares for everything an expression can use.
            self.visit_expression(expression);
        }
    }

    fn visit_class(&mut self, class: &Class<'a>) {
        self.class(class);
    }

    /// An object literal may set its prototype once: two `__proto__: v` properties (not
    /// shorthand, computed or a method) are an early `SyntaxError` (§13.2.5.1, D-430). A
    /// destructuring pattern, where they are allowed, is never an `ObjectExpression` here.
    fn visit_object_expression(&mut self, object: &oxc_ast::ast::ObjectExpression<'a>) {
        let setters = object
            .properties
            .iter()
            .filter(|property| {
                matches!(property, oxc_ast::ast::ObjectPropertyKind::ObjectProperty(property)
                    if !property.computed
                        && !property.shorthand
                        && !property.method
                        && property.kind == oxc_ast::ast::PropertyKind::Init
                        && property.key.static_name().as_deref() == Some("__proto__"))
            })
            .count();
        if setters > 1 {
            self.error(format!(
                "duplicate __proto__ in an object literal (byte {})",
                object.span.start
            ));
        }
        walk::walk_object_expression(self, object);
    }

    fn visit_object_property(&mut self, property: &ObjectProperty<'a>) {
        if property.computed {
            self.visit_property_key(&property.key);
        }
        let is_method = property.method
            || matches!(
                property.kind,
                oxc_ast::ast::PropertyKind::Get | oxc_ast::ast::PropertyKind::Set
            );
        match (&property.value, is_method) {
            (Expression::FunctionExpression(function), true) => {
                self.method_function(function, false);
            }
            (value, _) => self.visit_expression(value),
        }
    }

    fn visit_binding_identifier(&mut self, identifier: &oxc_ast::ast::BindingIdentifier<'a>) {
        self.check_binding_name(identifier.name.as_str());
    }

    fn visit_identifier_reference(&mut self, identifier: &IdentifierReference<'a>) {
        let name = identifier.name.as_str();
        self.check_module_await(name);
        if self.strict && STRICT_RESERVED.contains(&name) {
            self.error(format!("Unexpected strict mode reserved word: {name}"));
        }
        if name == "arguments" && self.context.in_field {
            self.error("'arguments' is not allowed in class field initializer".to_owned());
        }
    }

    fn visit_simple_assignment_target(&mut self, target: &SimpleAssignmentTarget<'a>) {
        // The parser marks a call target `f() = 1` with a `TSNonNullExpression` (crisol's
        // `oxc_parser`, D-447): Annex B's web-compat target, sloppy code only, and never in a
        // destructuring pattern or a logical assignment.
        let allowed = std::mem::take(&mut self.call_target_allowed);
        if matches!(target, SimpleAssignmentTarget::TSNonNullExpression(_))
            && (self.strict || !allowed)
        {
            self.error("Invalid left-hand side in assignment".to_owned());
        }
        if let SimpleAssignmentTarget::AssignmentTargetIdentifier(identifier) = target {
            self.check_assigned_name(identifier.name.as_str());
        }
        walk::walk_simple_assignment_target(self, target);
    }

    fn visit_assignment_target(&mut self, target: &AssignmentTarget<'a>) {
        walk::walk_assignment_target(self, target);
    }

    fn visit_assignment_target_property_identifier(
        &mut self,
        property: &oxc_ast::ast::AssignmentTargetPropertyIdentifier<'a>,
    ) {
        self.check_assigned_name(property.binding.name.as_str());
        walk::walk_assignment_target_property_identifier(self, property);
    }

    fn visit_update_expression(&mut self, update: &UpdateExpression<'a>) {
        self.call_target_allowed = true;
        walk::walk_update_expression(self, update);
    }

    fn visit_assignment_expression(&mut self, assignment: &oxc_ast::ast::AssignmentExpression<'a>) {
        self.call_target_allowed =
            !assignment.operator.is_logical() && !is_pattern_target(&assignment.left);
        self.visit_assignment_target(&assignment.left);
        self.call_target_allowed = false;
        self.visit_expression(&assignment.right);
    }

    fn visit_for_statement_left(&mut self, left: &ForStatementLeft<'a>) {
        self.call_target_allowed = left
            .as_assignment_target()
            .is_some_and(|target| !is_pattern_target(target));
        walk::walk_for_statement_left(self, left);
        self.call_target_allowed = false;
    }

    fn visit_unary_expression(&mut self, unary: &oxc_ast::ast::UnaryExpression<'a>) {
        if unary.operator == UnaryOperator::Delete {
            let argument = unary.argument.without_parentheses();
            if self.strict && matches!(argument, Expression::Identifier(_)) {
                self.error("Delete of an unqualified identifier in strict mode".to_owned());
            }
            let private = match argument {
                Expression::PrivateFieldExpression(_) => true,
                Expression::ChainExpression(chain) => matches!(
                    chain.expression,
                    oxc_ast::ast::ChainElement::PrivateFieldExpression(_)
                ),
                _ => false,
            };
            if private {
                self.error("Private fields can not be deleted".to_owned());
            }
        }
        walk::walk_unary_expression(self, unary);
    }

    fn visit_string_literal(&mut self, literal: &StringLiteral<'a>) {
        if self.strict
            && let Some(raw) = &literal.raw
            && has_legacy_escape(raw.as_str())
        {
            self.error("Octal escape sequences are not allowed in strict mode".to_owned());
        }
    }

    fn visit_numeric_literal(&mut self, literal: &NumericLiteral<'a>) {
        if self.strict
            && let Some(raw) = &literal.raw
            && is_legacy_number(raw.as_str())
        {
            self.error("Octal literals are not allowed in strict mode".to_owned());
        }
    }

    fn visit_new_target(&mut self, _target: &oxc_ast::ast::NewTarget) {
        if !self.context.new_target {
            self.error("new.target expression is not allowed here".to_owned());
        }
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if matches!(call.callee, Expression::Super(_)) {
            if !self.context.super_call {
                self.error("'super' keyword unexpected here".to_owned());
            }
            for argument in &call.arguments {
                self.visit_argument(argument);
            }
            return;
        }
        walk::walk_call_expression(self, call);
    }

    fn visit_yield_expression(&mut self, expression: &oxc_ast::ast::YieldExpression<'a>) {
        if self.context.in_parameters {
            self.error("Yield expression not allowed in formal parameter".to_owned());
        }
        walk::walk_yield_expression(self, expression);
    }

    fn visit_await_expression(&mut self, expression: &oxc_ast::ast::AwaitExpression<'a>) {
        if self.context.in_parameters {
            self.error("Await expression not allowed in formal parameter".to_owned());
        }
        if self.context.in_static_block {
            self.error("Await expression not allowed in a class static block".to_owned());
        }
        walk::walk_await_expression(self, expression);
    }

    fn visit_super(&mut self, _super: &oxc_ast::ast::Super) {
        if !self.context.super_property {
            self.error("'super' keyword unexpected here".to_owned());
        }
    }

    fn visit_private_field_expression(&mut self, field: &PrivateFieldExpression<'a>) {
        self.check_private_reference(field.field.name.as_str());
        walk::walk_private_field_expression(self, field);
    }

    fn visit_private_in_expression(&mut self, expression: &PrivateInExpression<'a>) {
        self.check_private_reference(expression.left.name.as_str());
        walk::walk_private_in_expression(self, expression);
    }

    fn visit_break_statement(&mut self, statement: &BreakStatement<'a>) {
        match &statement.label {
            Some(label) => {
                if !self
                    .context
                    .labels
                    .iter()
                    .any(|(name, _)| name == label.name.as_str())
                {
                    self.error(format!("Undefined label '{}'", label.name));
                }
            }
            None => {
                if self.context.breakables == 0 {
                    self.error("Illegal break statement".to_owned());
                }
            }
        }
    }

    fn visit_continue_statement(&mut self, statement: &ContinueStatement<'a>) {
        match &statement.label {
            Some(label) => {
                match self
                    .context
                    .labels
                    .iter()
                    .rev()
                    .find(|(name, _)| name == label.name.as_str())
                {
                    Some((_, true)) => {}
                    Some((_, false)) => {
                        self.error(format!("Illegal continue statement: '{}' does not denote an iteration statement", label.name));
                    }
                    None => self.error(format!("Undefined label '{}'", label.name)),
                }
            }
            None => {
                if self.context.loops == 0 {
                    self.error("Illegal continue statement".to_owned());
                }
            }
        }
    }
}

impl Checker {
    fn if_branch(&mut self, statement: &Statement<'_>) {
        // A sloppy function declaration as an `if` branch is as if wrapped in a block (Annex B).
        if matches!(statement, Statement::FunctionDeclaration(_)) {
            self.with_scope(LexScope::new(ScopeKind::Block), |checker| {
                checker.declare_top_level(std::slice::from_ref(statement), false);
                checker.visit_statement(statement);
            });
        } else {
            self.visit_statement(statement);
        }
    }

    fn labeled(&mut self, labeled: &LabeledStatement<'_>) {
        let name = labeled.label.name.to_string();
        // A label is a `LabelIdentifier`: in strict code not a reserved word — `yield`, `let`,
        // `implements`, …, escaped or not (§13.1.1, D-447).
        if self.strict && STRICT_RESERVED.contains(&name.as_str()) {
            self.error(format!("Unexpected strict mode reserved word: {name}"));
        }
        self.check_module_await(&name);
        if self.context.labels.iter().any(|(known, _)| *known == name) {
            self.error(format!("Label '{name}' has already been declared"));
        }
        let mut inner = &labeled.body;
        while let Statement::LabeledStatement(next) = inner {
            inner = &next.body;
        }
        let iteration = matches!(
            inner,
            Statement::WhileStatement(_)
                | Statement::DoWhileStatement(_)
                | Statement::ForStatement(_)
                | Statement::ForInStatement(_)
                | Statement::ForOfStatement(_)
        );
        self.check_statement_position(&labeled.body, Position::Label);
        self.context.labels.push((name, iteration));
        if matches!(labeled.body, Statement::FunctionDeclaration(_)) {
            self.with_scope(LexScope::new(ScopeKind::Block), |checker| {
                checker.declare_top_level(std::slice::from_ref(&labeled.body), false);
                checker.visit_statement(&labeled.body);
            });
        } else {
            self.visit_statement(&labeled.body);
        }
        self.context.labels.pop();
    }
}

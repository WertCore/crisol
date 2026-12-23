//! Which variables a closure must *share* rather than copy.
//!
//! `Op::Closure` copies each captured value into the closure. That is right for a variable
//! nobody assigns, and wrong for one anybody does: JavaScript captures the **binding**, so
//!
//! ```js
//! let n = 0; let f = function () { n = 1; }; f(); n; // 1, not 0
//! ```
//!
//! A variable that is both captured and assigned therefore cannot live in a slot. It lives in
//! a heap cell, and the closure and the enclosing scope hold the same cell — so a write through
//! either is seen by both. This pass decides which variables those are.
//!
//! # Why it runs before lowering rather than during it
//!
//! The lowering discovers a capture *when it happens*: a name is captured exactly when
//! resolving it walks out of the current scope. By then the enclosing function's code has
//! already been emitted, and whether a variable is a cell changes every read and write of it.
//! So the question has to be answered first, over the whole program.
//!
//! # It over-approximates, on purpose
//!
//! The answer is still a set of **names**: a name assigned anywhere and mentioned, inside some
//! function, where that function does not bind it itself, is boxed everywhere it is bound. Since
//! D-479 a mention resolved to the innermost function's own parameter or local no longer counts,
//! so `function f() { let n = 2; n = 3; }` boxes nothing; two bindings of one name, one captured,
//! still both get a cell. A program with `eval` or `with`, whose scopes are not fixed by its text,
//! keeps the plain by-name rule.
//!
//! Being too eager costs a heap cell and an indirection. Being too clever costs correctness,
//! and the failure is a program that silently reads a stale value.

use std::collections::HashSet;

use oxc_ast::ast::{
    ArrowFunctionExpression, AssignmentTarget, ForStatementLeft, IdentifierReference, Program,
    SimpleAssignmentTarget, Statement, UpdateExpression,
};
use oxc_ast_visit::Visit;

/// Names that must be shared through a cell rather than copied.
#[must_use]
pub fn shared_variables(program: &Program<'_>) -> HashSet<String> {
    let mut pass = Escape::default();
    pass.visit_program(program);
    if pass.computed_eval {
        return pass.declared.union(&pass.assigned).cloned().collect();
    }
    // A program whose scopes can change at run time (`eval`, `with`) keeps the plain by-name rule:
    // a name mentioned anywhere inside a function counts (D-479).
    let mentioned = if pass.dynamic_scope {
        &pass.mentioned_anywhere_inside
    } else {
        &pass.mentioned_inside_a_function
    };
    pass.assigned.intersection(mentioned).cloned().collect()
}

/// Whether `program` can reach its **global object** (D-406) — so its top-level `var` and function
/// bindings have to be published there as well as kept in their cells.
///
/// The global object is only reachable through `this` (at the top level, or in a sloppy function
/// called without a receiver), `globalThis`, run-time code (`eval`, `Function`), or the host's
/// `$262`. A program that names none of them cannot tell whether its bindings are on the global
/// object, so it keeps them as plain slots and pays nothing.
#[must_use]
pub fn observes_global_object(program: &Program<'_>) -> bool {
    let mut pass = GlobalObserver::default();
    pass.visit_program(program);
    pass.found
}

/// What a script can do with code compiled at run time (D-438): `(compiles, runs_scripts)` —
/// whether it names `eval`, `Function` or `evalScript` (an identifier, a property or a string), so
/// run-time code may need to see its top-level lexical declarations; and whether it names
/// `evalScript`, so a script run later may add lexical declarations it must see.
#[must_use]
pub fn run_time_code(program: &Program<'_>) -> (bool, bool) {
    #[derive(Default)]
    struct Names {
        compiles: bool,
        scripts: bool,
    }
    impl Names {
        fn name(&mut self, name: &str) {
            match name {
                "eval" | "Function" => self.compiles = true,
                "evalScript" => {
                    self.compiles = true;
                    self.scripts = true;
                }
                _ => {}
            }
        }
    }
    impl<'a> Visit<'a> for Names {
        fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
            self.name(it.name.as_str());
        }
        fn visit_identifier_name(&mut self, it: &oxc_ast::ast::IdentifierName<'a>) {
            self.name(it.name.as_str());
        }
        fn visit_string_literal(&mut self, it: &oxc_ast::ast::StringLiteral<'a>) {
            self.name(it.value.as_str());
        }
    }
    let mut names = Names::default();
    names.visit_program(program);
    (names.compiles, names.scripts)
}

/// Whether `%eval%` can reach a local binding named `eval` (D-447): the program names `eval` other
/// than as the callee of a call — passes it, stores it, reads `o.eval` — or has a `with` statement,
/// through which a call `eval(…)` may find it. Only then is a call through a local `eval` given the
/// direct-eval path, whose run-time compiler a program with its own `function eval` must not link.
#[must_use]
pub fn eval_value_flows(program: &Program<'_>) -> bool {
    #[derive(Default)]
    struct Flows {
        found: bool,
    }
    impl<'a> Visit<'a> for Flows {
        fn visit_call_expression(&mut self, call: &oxc_ast::ast::CallExpression<'a>) {
            if !matches!(call.callee.without_parentheses(),
                oxc_ast::ast::Expression::Identifier(callee) if callee.name == "eval")
            {
                self.visit_expression(&call.callee);
            }
            for argument in &call.arguments {
                self.visit_argument(argument);
            }
        }
        fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
            if it.name == "eval" {
                self.found = true;
            }
        }
        fn visit_identifier_name(&mut self, it: &oxc_ast::ast::IdentifierName<'a>) {
            if it.name == "eval" {
                self.found = true;
            }
        }
        fn visit_with_statement(&mut self, _it: &oxc_ast::ast::WithStatement<'a>) {
            self.found = true;
        }
    }
    let mut flows = Flows::default();
    flows.visit_program(program);
    flows.found
}

#[derive(Default)]
struct GlobalObserver {
    found: bool,
}

impl<'a> Visit<'a> for GlobalObserver {
    fn visit_this_expression(&mut self, _it: &oxc_ast::ast::ThisExpression) {
        self.found = true;
    }

    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        if matches!(
            it.name.as_str(),
            "globalThis" | "eval" | "Function" | "$262"
        ) {
            self.found = true;
        }
    }
}

#[derive(Default)]
struct Escape {
    /// Names something writes to.
    assigned: HashSet<String>,
    /// Names mentioned inside a function body **where they are not bound by that function** — a
    /// reference that resolves to a parameter or local of the innermost function containing it is
    /// no capture, so it does not count (D-479). `for (let i …) xs.forEach(function (x, i) {…})`
    /// no longer gives every top-level `i` a cell because a callback names its own parameter `i`.
    mentioned_inside_a_function: HashSet<String>,
    /// Every name mentioned anywhere inside a function body — the by-name rule, kept for a program
    /// whose scopes are dynamic.
    mentioned_anywhere_inside: HashSet<String>,
    /// The scopes enclosing the walk, innermost last: the names each binds, and whether it is a
    /// function's own outermost scope, where resolving a reference from inside that function
    /// stops (D-479).
    scopes: Vec<(HashSet<String>, bool)>,
    /// The program names `eval` or has a `with` statement, so a reference's binding is not fixed by
    /// the source text: the by-name rule applies.
    dynamic_scope: bool,
    /// How many function bodies deep the walk currently is.
    depth: u32,
    /// How many closures (functions, arrows, classes) the walk has entered so far.
    closures: u32,
    /// The value of `closures` where each enclosing statement list (a lexical scope) began,
    /// innermost last.
    scope_starts: Vec<u32>,
    /// Every name a declaration binds.
    declared: HashSet<String>,
    /// Whether some `eval(…)` call has an argument that is not a string literal (D-437).
    computed_eval: bool,
}

impl Escape {
    fn note_assignment(&mut self, target: &AssignmentTarget<'_>) {
        // Only a plain `x = …` binds a variable. `o.x = …` and `a[i] = …` write through a
        // reference the variable already holds, which needs no sharing.
        if let AssignmentTarget::AssignmentTargetIdentifier(identifier) = target {
            self.assigned.insert(identifier.name.to_string());
        } else if let Some(SimpleAssignmentTarget::AssignmentTargetIdentifier(identifier)) =
            target.as_simple_assignment_target()
        {
            self.assigned.insert(identifier.name.to_string());
        } else if target.as_simple_assignment_target().is_none() {
            // **A destructuring target writes every name in it** (D-448): `[a] = [1]` and
            // `({ b: a } = o)` assign `a` as surely as `a = 1` does. Every identifier the pattern
            // mentions is counted — a default's or a computed key's too, over-approximating as
            // this pass does by design.
            let mut names = TargetNames::default();
            names.visit_assignment_target(target);
            self.assigned.extend(names.0);
        }
    }

    /// The names a `for-in`/`for-of` head writes each turn (D-448): a `var`'s hoisted bindings, or
    /// an assignment target's. A `let`/`const` head is a fresh binding per turn, never reassigned.
    fn note_loop_head(&mut self, left: &ForStatementLeft<'_>) {
        match left {
            ForStatementLeft::VariableDeclaration(declaration) => {
                if declaration.kind.is_var() {
                    for declarator in &declaration.declarations {
                        let mut names = Vec::new();
                        crate::lower::collect_binding_names(&declarator.id, &mut names);
                        self.assigned.extend(names);
                    }
                }
            }
            other => {
                if let Some(target) = other.as_assignment_target() {
                    self.note_assignment(target);
                }
            }
        }
    }
}

/// The names a `for-in`/`for-of` head declares with `let`/`const`: a scope of the loop's own.
fn loop_head_names(left: &ForStatementLeft<'_>) -> HashSet<String> {
    let mut found = Vec::new();
    if let ForStatementLeft::VariableDeclaration(declaration) = left
        && !declaration.kind.is_var()
    {
        for declarator in &declaration.declarations {
            crate::lower::collect_binding_names(&declarator.id, &mut found);
        }
    }
    found.into_iter().collect()
}

/// Every identifier a destructuring assignment target mentions.
#[derive(Default)]
struct TargetNames(Vec<String>);

impl<'a> Visit<'a> for TargetNames {
    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        self.0.push(it.name.to_string());
    }
}

impl Escape {
    /// **A `let`/`const` beside a function declaration is written after that function captured
    /// it.** The declaration is hoisted and its closure built at the top of the scope, before the
    /// `let`/`const` statement runs — so a copied capture saw the empty slot and
    /// `const t = 1; function f() { return t; }` read nothing. Counting such a binding as assigned
    /// gives it a cell whenever a function mentions it.
    fn beside_function_declarations(&mut self, statements: &[Statement<'_>]) {
        if statements
            .iter()
            .any(|statement| matches!(statement, Statement::FunctionDeclaration(_)))
        {
            for statement in statements {
                if let Statement::VariableDeclaration(declaration) = statement
                    && !declaration.kind.is_var()
                {
                    for declarator in &declaration.declarations {
                        let mut names = Vec::new();
                        crate::lower::collect_binding_names(&declarator.id, &mut names);
                        self.assigned.extend(names);
                    }
                }
            }
        }
    }
}

/// The names a statement list binds lexically: `let`, `const`, `class` and function declarations
/// directly in it.
fn lexical_names(statements: &[Statement<'_>]) -> HashSet<String> {
    let mut names = HashSet::new();
    for statement in statements {
        match statement {
            Statement::VariableDeclaration(declaration) if !declaration.kind.is_var() => {
                for declarator in &declaration.declarations {
                    let mut found = Vec::new();
                    crate::lower::collect_binding_names(&declarator.id, &mut found);
                    names.extend(found);
                }
            }
            Statement::FunctionDeclaration(function) => {
                if let Some(id) = &function.id {
                    names.insert(id.name.to_string());
                }
            }
            Statement::ClassDeclaration(class) => {
                if let Some(id) = &class.id {
                    names.insert(id.name.to_string());
                }
            }
            _ => {}
        }
    }
    names
}

/// The names `var` declarations bind anywhere in a function body's statements — inside blocks,
/// loops, `try` and `switch`, never inside a nested function or class.
fn var_names(statements: &[Statement<'_>], into: &mut HashSet<String>) {
    for statement in statements {
        var_names_of(statement, into);
    }
}

fn var_names_of(statement: &Statement<'_>, into: &mut HashSet<String>) {
    let mut declared = |declaration: &oxc_ast::ast::VariableDeclaration<'_>| {
        if declaration.kind.is_var() {
            for declarator in &declaration.declarations {
                let mut found = Vec::new();
                crate::lower::collect_binding_names(&declarator.id, &mut found);
                into.extend(found);
            }
        }
    };
    match statement {
        Statement::VariableDeclaration(declaration) => declared(declaration),
        Statement::ForStatement(statement) => {
            if let Some(oxc_ast::ast::ForStatementInit::VariableDeclaration(declaration)) =
                &statement.init
            {
                declared(declaration);
            }
            var_names_of(&statement.body, into);
        }
        Statement::ForInStatement(statement) => {
            if let ForStatementLeft::VariableDeclaration(declaration) = &statement.left {
                declared(declaration);
            }
            var_names_of(&statement.body, into);
        }
        Statement::ForOfStatement(statement) => {
            if let ForStatementLeft::VariableDeclaration(declaration) = &statement.left {
                declared(declaration);
            }
            var_names_of(&statement.body, into);
        }
        Statement::BlockStatement(block) => var_names(&block.body, into),
        Statement::IfStatement(statement) => {
            var_names_of(&statement.consequent, into);
            if let Some(alternate) = &statement.alternate {
                var_names_of(alternate, into);
            }
        }
        Statement::WhileStatement(statement) => var_names_of(&statement.body, into),
        Statement::DoWhileStatement(statement) => var_names_of(&statement.body, into),
        Statement::LabeledStatement(statement) => var_names_of(&statement.body, into),
        Statement::WithStatement(statement) => var_names_of(&statement.body, into),
        Statement::TryStatement(statement) => {
            var_names(&statement.block.body, into);
            if let Some(handler) = &statement.handler {
                var_names(&handler.body.body, into);
            }
            if let Some(finalizer) = &statement.finalizer {
                var_names(&finalizer.body, into);
            }
        }
        Statement::SwitchStatement(statement) => {
            for case in &statement.cases {
                var_names(&case.consequent, into);
            }
        }
        _ => {}
    }
}

impl Escape {
    /// Whether `name`, referenced here, is bound by the innermost function containing the
    /// reference — its parameters, its locals, or a block inside it. Only a positive answer is
    /// trusted; anything not found is treated as a capture.
    fn bound_locally(&self, name: &str) -> bool {
        for (names, boundary) in self.scopes.iter().rev() {
            if names.contains(name) {
                return true;
            }
            if *boundary {
                return false;
            }
        }
        false
    }

    /// Walks `walk` inside a scope binding `names`.
    fn within(&mut self, names: HashSet<String>, boundary: bool, walk: impl FnOnce(&mut Self)) {
        self.scopes.push((names, boundary));
        walk(self);
        self.scopes.pop();
    }
}

/// The names a parameter list binds.
fn parameter_names(params: &oxc_ast::ast::FormalParameters<'_>) -> HashSet<String> {
    let mut found = Vec::new();
    for param in &params.items {
        crate::lower::collect_binding_names(&param.pattern, &mut found);
    }
    if let Some(rest) = &params.rest {
        crate::lower::collect_binding_names(&rest.rest.argument, &mut found);
    }
    found.into_iter().collect()
}

impl<'a> Visit<'a> for Escape {
    fn visit_identifier_reference(&mut self, identifier: &IdentifierReference<'a>) {
        if identifier.name == "eval" {
            self.dynamic_scope = true;
        }
        if self.depth > 0 {
            self.mentioned_anywhere_inside
                .insert(identifier.name.to_string());
            if !self.bound_locally(identifier.name.as_str()) {
                self.mentioned_inside_a_function
                    .insert(identifier.name.to_string());
            }
        }
    }

    fn visit_with_statement(&mut self, statement: &oxc_ast::ast::WithStatement<'a>) {
        self.dynamic_scope = true;
        oxc_ast_visit::walk::walk_with_statement(self, statement);
    }

    fn visit_statements(&mut self, statements: &oxc_allocator::ArenaVec<'a, Statement<'a>>) {
        self.beside_function_declarations(statements);
        self.scope_starts.push(self.closures);
        self.within(lexical_names(statements), false, |this| {
            oxc_ast_visit::walk::walk_statements(this, statements);
        });
        self.scope_starts.pop();
    }

    fn visit_catch_clause(&mut self, clause: &oxc_ast::ast::CatchClause<'a>) {
        let mut found = Vec::new();
        if let Some(param) = &clause.param {
            crate::lower::collect_binding_names(&param.pattern, &mut found);
        }
        self.within(found.into_iter().collect(), false, |this| {
            oxc_ast_visit::walk::walk_catch_clause(this, clause);
        });
    }

    /// **A class's own name is a binding its methods refer to**, bound only once the class value
    /// exists — the same forward reference a function's name is, for the same reason. `class C {
    /// m() { return C; } }` captures the name before the constructor is built, so counting the
    /// class as an assignment to its name gives that name a cell and the capture sees the finished
    /// class rather than the empty slot before it.
    fn visit_class(&mut self, class: &oxc_ast::ast::Class<'a>) {
        if let Some(id) = &class.id {
            self.assigned.insert(id.name.to_string());
        }
        // A class's own name is bound inside it, for its heritage and members.
        let names = class
            .id
            .iter()
            .map(|id| id.name.to_string())
            .collect::<HashSet<_>>();
        self.within(names, false, |this| {
            oxc_ast_visit::walk::walk_class(this, class);
        });
    }

    /// **A `switch`'s cases share one lexical scope**, so a closure in an earlier case — or in a
    /// case's selector — can capture a `let` a later case declares (`switch/scope-lex-open-*`).
    fn visit_switch_statement(&mut self, switch: &oxc_ast::ast::SwitchStatement<'a>) {
        self.visit_expression(&switch.discriminant);
        self.scope_starts.push(self.closures);
        for case in &switch.cases {
            self.beside_function_declarations(&case.consequent);
        }
        let mut names = HashSet::new();
        for case in &switch.cases {
            names.extend(lexical_names(&case.consequent));
        }
        self.within(names, false, |this| {
            for case in &switch.cases {
                if let Some(test) = &case.test {
                    this.visit_expression(test);
                }
                for statement in &case.consequent {
                    this.visit_statement(statement);
                }
            }
        });
        self.scope_starts.pop();
    }

    fn visit_for_in_statement(&mut self, statement: &oxc_ast::ast::ForInStatement<'a>) {
        self.note_loop_head(&statement.left);
        let names = loop_head_names(&statement.left);
        self.within(names, false, |this| {
            oxc_ast_visit::walk::walk_for_in_statement(this, statement);
        });
    }

    fn visit_for_of_statement(&mut self, statement: &oxc_ast::ast::ForOfStatement<'a>) {
        self.note_loop_head(&statement.left);
        let names = loop_head_names(&statement.left);
        self.within(names, false, |this| {
            oxc_ast_visit::walk::walk_for_of_statement(this, statement);
        });
    }

    /// A `for (let …;;)` head is a scope of its own, entered before its initialiser runs.
    fn visit_for_statement(&mut self, statement: &oxc_ast::ast::ForStatement<'a>) {
        self.scope_starts.push(self.closures);
        let mut names = HashSet::new();
        if let Some(oxc_ast::ast::ForStatementInit::VariableDeclaration(declaration)) =
            &statement.init
            && !declaration.kind.is_var()
        {
            for declarator in &declaration.declarations {
                let mut found = Vec::new();
                crate::lower::collect_binding_names(&declarator.id, &mut found);
                names.extend(found);
            }
        }
        self.within(names, false, |this| {
            oxc_ast_visit::walk::walk_for_statement(this, statement);
        });
        self.scope_starts.pop();
    }

    /// **A direct `eval` of a literal is lowered inline** (D-387), so its source is part of the
    /// program as far as captures go: it is parsed here and walked at the depth of the call.
    fn visit_call_expression(&mut self, call: &oxc_ast::ast::CallExpression<'a>) {
        if let oxc_ast::ast::Expression::Identifier(callee) = call.callee.without_parentheses()
            && callee.name == "eval"
            && let Some(source) = call
                .arguments
                .first()
                .and_then(oxc_ast::ast::Argument::as_expression)
                .and_then(crate::lower::literal_text)
        {
            let allocator = oxc_allocator::Allocator::default();
            let parsed =
                oxc_parser::Parser::new(&allocator, &source, oxc_span::SourceType::script())
                    .parse();
            if parsed.diagnostics.is_empty() {
                Visit::visit_program(self, &parsed.program);
            }
        } else if let oxc_ast::ast::Expression::Identifier(callee) =
            call.callee.without_parentheses()
            && callee.name == "eval"
            && !call.arguments.is_empty()
        {
            // **A direct eval of computed text** (D-437) reaches the caller's bindings through
            // accessors the lowering makes at the call, closures over every visible name, so every
            // binding the program declares is shared.
            self.computed_eval = true;
        }
        oxc_ast_visit::walk::walk_call_expression(self, call);
    }

    fn visit_binding_identifier(&mut self, identifier: &oxc_ast::ast::BindingIdentifier<'a>) {
        self.declared.insert(identifier.name.to_string());
    }

    fn visit_assignment_expression(&mut self, assignment: &oxc_ast::ast::AssignmentExpression<'a>) {
        self.note_assignment(&assignment.left);
        oxc_ast_visit::walk::walk_assignment_expression(self, assignment);
    }

    /// **A `var` with an initialiser is an assignment**, because the binding already exists —
    /// hoisting created it, and the declaration only writes to it.
    ///
    /// Without this a function declared above a `var` captured the slot's value at the moment
    /// the closure was made, which is the `undefined` the hoist put there. The function was
    /// then permanently blind to the value the declaration assigned a line later, which is the
    /// shape of `function read() { return x; } var x = 7;`.
    ///
    /// `let` and `const` mostly do not need it — their binding *is* the declaration — except
    /// beside a hoisted function declaration, which [`Visit::visit_statements`] handles.
    fn visit_variable_declaration(&mut self, declaration: &oxc_ast::ast::VariableDeclaration<'a>) {
        if declaration.kind.is_var() {
            for declarator in &declaration.declarations {
                // Every name a pattern binds, too (D-448): `var { revoke } = Proxy.revocable(t,
                // { get() { revoke(); } })` makes the closure before the pattern writes `revoke`.
                if declarator.init.is_some() {
                    let mut names = Vec::new();
                    crate::lower::collect_binding_names(&declarator.id, &mut names);
                    self.assigned.extend(names);
                }
            }
            oxc_ast_visit::walk::walk_variable_declaration(self, declaration);
            return;
        }
        oxc_ast_visit::walk::walk_variable_declaration(self, declaration);
        // **A closure made before a `let`/`const` is initialised captures it in its dead zone.**
        // `let o = { m() { return o; } }` builds the method while `o` is still uninitialised, and
        // so does any closure earlier in the same scope; a copied capture would keep the empty
        // slot for ever ("Cannot access 'o' before initialization" on a later call). Counting the
        // binding as assigned gives it a cell when a function mentions it. A declaration with no
        // closure before its end in its scope — the common case — is still copied.
        if self.closures > self.scope_starts.last().copied().unwrap_or(0) {
            for declarator in &declaration.declarations {
                let mut names = Vec::new();
                crate::lower::collect_binding_names(&declarator.id, &mut names);
                self.assigned.extend(names);
            }
        }
    }

    fn visit_function(
        &mut self,
        function: &oxc_ast::ast::Function<'a>,
        flags: oxc_syntax::scope::ScopeFlags,
    ) {
        // **A function's own name is a binding something writes to.** It is bound after the
        // closure is built, so a closure that refers to itself — `function f() { … f() … }` —
        // captures whatever the slot held at creation, which is nothing. Counting the
        // declaration as an assignment is what gives the name a cell, and a cell is shared.
        if let Some(id) = &function.id {
            self.assigned.insert(id.name.to_string());
        }
        self.closures += 1;
        // The function's own scope: its parameters, and a function expression's own name (a
        // declaration's name is bound outside it). The body's locals are a scope inside this
        // one, so a parameter default never resolves to a body `var`, which it cannot see.
        let mut names = parameter_names(&function.params);
        if function.r#type == oxc_ast::ast::FunctionType::FunctionExpression
            && let Some(id) = &function.id
        {
            names.insert(id.name.to_string());
        }
        self.within(names, true, |this| {
            oxc_ast_visit::walk::walk_function(this, function, flags);
        });
    }

    /// **A parameter bound by a default or a pattern starts in its dead zone** (D-423), and a
    /// closure in an earlier default — `(f = () => y, y = 2)` — captures it before its value is
    /// written, so it is counted as assigned: when a function mentions it, it gets a cell. A
    /// default runs inside the function, so the names it mentions are walked one level deep.
    fn visit_formal_parameters(&mut self, params: &oxc_ast::ast::FormalParameters<'a>) {
        if params.items.iter().any(|param| param.initializer.is_some()) {
            for param in &params.items {
                if param.initializer.is_some()
                    || !matches!(
                        param.pattern,
                        oxc_ast::ast::BindingPattern::BindingIdentifier(_)
                    )
                {
                    let mut names = Vec::new();
                    crate::lower::collect_binding_names(&param.pattern, &mut names);
                    self.assigned.extend(names);
                }
            }
            if let Some(rest) = &params.rest {
                let mut names = Vec::new();
                crate::lower::collect_binding_names(&rest.rest.argument, &mut names);
                self.assigned.extend(names);
            }
        }
        // Defaults run in the function, so what they mention is captured there.
        self.depth += 1;
        oxc_ast_visit::walk::walk_formal_parameters(self, params);
        self.depth -= 1;
    }

    fn visit_update_expression(&mut self, update: &UpdateExpression<'a>) {
        // `n++` is an assignment, and forgetting it would leave the most common mutation of a
        // captured variable — a loop counter — silently copied.
        if let SimpleAssignmentTarget::AssignmentTargetIdentifier(identifier) = &update.argument {
            self.assigned.insert(identifier.name.to_string());
        }
        oxc_ast_visit::walk::walk_update_expression(self, update);
    }

    fn visit_property_definition(&mut self, property: &oxc_ast::ast::PropertyDefinition<'a>) {
        // **An instance field initialiser runs in the constructor**, a function, so a name it
        // mentions is captured there — even though the initialiser is not written inside a
        // function body and so would otherwise be counted at the enclosing depth. `class C { x =
        // n }` captures `n`, and `class C { x = C.id }` captures the class's own name. A *static*
        // field runs in the class's static initialiser, a function too (D-417). The computed key
        // runs at definition; walking it one level too deep only costs a spare cell, which the
        // pass already trades for simplicity everywhere else.
        self.closures += 1;
        self.depth += 1;
        self.within(HashSet::new(), true, |this| {
            oxc_ast_visit::walk::walk_property_definition(this, property);
        });
        self.depth -= 1;
    }

    /// An `accessor x = …` initialiser runs in the constructor or the static initialiser exactly
    /// as a field's does, so it gets the same closure boundary (D-479).
    fn visit_accessor_property(&mut self, property: &oxc_ast::ast::AccessorProperty<'a>) {
        self.closures += 1;
        self.depth += 1;
        self.within(HashSet::new(), true, |this| {
            oxc_ast_visit::walk::walk_accessor_property(this, property);
        });
        self.depth -= 1;
    }

    /// A `static {}` block runs in the class's static initialiser, a function (D-417).
    fn visit_static_block(&mut self, block: &oxc_ast::ast::StaticBlock<'a>) {
        self.closures += 1;
        self.depth += 1;
        let mut names = HashSet::new();
        var_names(&block.body, &mut names);
        self.within(names, true, |this| {
            oxc_ast_visit::walk::walk_static_block(this, block);
        });
        self.depth -= 1;
    }

    fn visit_function_body(&mut self, body: &oxc_ast::ast::FunctionBody<'a>) {
        // The *body*, not the whole function, because `ScopeFlags` is not reachable from this
        // crate's dependencies and the body is where "inside a function" begins anyway.
        //
        // A default parameter value — `function f(a = n) {}` — runs in the function too, which
        // `visit_formal_parameters` counts.
        self.depth += 1;
        let mut names = HashSet::new();
        var_names(&body.statements, &mut names);
        self.within(names, false, |this| {
            oxc_ast_visit::walk::walk_function_body(this, body);
        });
        self.depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'a>) {
        self.closures += 1;
        self.depth += 1;
        self.within(parameter_names(&arrow.params), true, |this| {
            oxc_ast_visit::walk::walk_arrow_function_expression(this, arrow);
        });
        self.depth -= 1;
    }
}

/// Whether `declaration` makes a closure — a function, arrow, or class — anywhere inside it.
///
/// `for (let i = 0, f = () => i; …)` captures the head's own `i` before the first iteration's copy
/// of it exists, so only such a head needs the copy made before the first test as well
/// (`CreatePerIterationEnvironment`'s first call); any other head skips it.
#[must_use]
pub fn makes_closure(declaration: &oxc_ast::ast::VariableDeclaration<'_>) -> bool {
    let mut finder = ClosureFinder::default();
    finder.visit_variable_declaration(declaration);
    finder.found
}

#[derive(Default)]
struct ClosureFinder {
    found: bool,
}

impl<'a> Visit<'a> for ClosureFinder {
    fn visit_function(
        &mut self,
        _function: &oxc_ast::ast::Function<'a>,
        _flags: oxc_syntax::scope::ScopeFlags,
    ) {
        self.found = true;
    }

    fn visit_arrow_function_expression(&mut self, _arrow: &ArrowFunctionExpression<'a>) {
        self.found = true;
    }

    fn visit_class(&mut self, _class: &oxc_ast::ast::Class<'a>) {
        self.found = true;
    }
}

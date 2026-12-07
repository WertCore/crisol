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
//! The test is by **name**, not by binding: a name assigned anywhere and mentioned inside any
//! function anywhere is boxed. Shadowing makes that too eager — `let n = 1; function f() { let
//! n = 2; n = 3; }` boxes both `n`s although neither is shared.
//!
//! Being too eager costs a heap cell and an indirection. Being too clever costs correctness,
//! and the failure is a program that silently reads a stale value. Real scope resolution is
//! worth having later; guessing at it is not.

use std::collections::HashSet;

use oxc_ast::ast::{
    ArrowFunctionExpression, AssignmentTarget, IdentifierReference, Program,
    SimpleAssignmentTarget, Statement, UpdateExpression,
};
use oxc_ast_visit::Visit;

/// Names that must be shared through a cell rather than copied.
#[must_use]
pub fn shared_variables(program: &Program<'_>) -> HashSet<String> {
    let mut pass = Escape::default();
    pass.visit_program(program);
    pass.assigned
        .intersection(&pass.mentioned_inside_a_function)
        .cloned()
        .collect()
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
    /// Names mentioned anywhere inside a function body.
    mentioned_inside_a_function: HashSet<String>,
    /// How many function bodies deep the walk currently is.
    depth: u32,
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
        }
    }
}

impl<'a> Visit<'a> for Escape {
    fn visit_identifier_reference(&mut self, identifier: &IdentifierReference<'a>) {
        if self.depth > 0 {
            self.mentioned_inside_a_function
                .insert(identifier.name.to_string());
        }
    }

    /// **A `let`/`const` beside a function declaration is written after that function captured
    /// it.** The declaration is hoisted and its closure built at the top of the scope, before the
    /// `let`/`const` statement runs — so a copied capture saw the empty slot and
    /// `const t = 1; function f() { return t; }` read nothing. Counting such a binding as assigned
    /// gives it a cell whenever a function mentions it; a `let`/`const` with no sibling function
    /// declaration is still copied, as before.
    fn visit_statements(&mut self, statements: &oxc_allocator::ArenaVec<'a, Statement<'a>>) {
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
        oxc_ast_visit::walk::walk_statements(self, statements);
    }

    /// **A direct `eval` of a literal is lowered inline** (D-387), so its source is part of the
    /// program as far as captures go: it is parsed here and walked at the depth of the call.
    fn visit_call_expression(&mut self, call: &oxc_ast::ast::CallExpression<'a>) {
        if let oxc_ast::ast::Expression::Identifier(callee) = &call.callee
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
        }
        oxc_ast_visit::walk::walk_call_expression(self, call);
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
                if declarator.init.is_some()
                    && let Some(name) = declarator.id.get_identifier_name()
                {
                    self.assigned.insert(name.to_string());
                }
            }
        }
        oxc_ast_visit::walk::walk_variable_declaration(self, declaration);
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
        oxc_ast_visit::walk::walk_function(self, function, flags);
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
        oxc_ast_visit::walk::walk_class(self, class);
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
        self.depth += 1;
        oxc_ast_visit::walk::walk_property_definition(self, property);
        self.depth -= 1;
    }

    /// A `static {}` block runs in the class's static initialiser, a function (D-417).
    fn visit_static_block(&mut self, block: &oxc_ast::ast::StaticBlock<'a>) {
        self.depth += 1;
        oxc_ast_visit::walk::walk_static_block(self, block);
        self.depth -= 1;
    }

    fn visit_function_body(&mut self, body: &oxc_ast::ast::FunctionBody<'a>) {
        // The *body*, not the whole function, because `ScopeFlags` is not reachable from this
        // crate's dependencies and the body is where "inside a function" begins anyway.
        //
        // A default parameter value — `function f(a = n) {}` — runs in the function too, which
        // `visit_formal_parameters` counts.
        self.depth += 1;
        oxc_ast_visit::walk::walk_function_body(self, body);
        self.depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'a>) {
        self.depth += 1;
        oxc_ast_visit::walk::walk_arrow_function_expression(self, arrow);
        self.depth -= 1;
    }
}

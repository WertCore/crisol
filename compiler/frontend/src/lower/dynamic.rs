//! Dynamic `import()`, module top-level `await` and `import.meta` (D-411).
//!
//! Everything is compiled ahead of time, so `import()` can only ever reach a module the build saw.
//! The graph discovery below follows, besides every static `import`/`export … from`, each
//! string-literal `import()` specifier (and, in a unit whose `import()` is computed, the
//! `import('…')` hints its comments spell). Modules reached only that way are compiled but **lazy**:
//! the startup driver does not run them. A module that cannot be loaded lazily — it does not parse,
//! or names a file that is not there — still compiles, to an init that throws the error the
//! specification would reject the `import()` promise with.
//!
//! A program none of whose units uses `import()` or top-level `await` never reaches this file's
//! driver: it lowers exactly as before (D-294).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crisol_ir::{CompareOp, Constant, FunctionId, Op, Terminator, Type, ValueId};
use crisol_value::PropertyKey;
use oxc_allocator::Allocator;
use oxc_ast::ast::{Expression, Program};
use oxc_parser::{ParseOptions, Parser};
use oxc_span::SourceType;

use super::{Lowered, Lowering, MODULE_REGISTRY, ModuleError, ParseFailed};

/// The hidden slot a module that reads `import.meta` keeps its object in.
pub(super) const IMPORT_META: &str = " import.meta";

/// The binding name `ResolveExport` answers for an export that is a module's deferred namespace — a
/// string no source binding is called.
const DEFERRED_NAMESPACE: &str = "\u{0}defer";

/// What one export on a namespace reads (D-420).
pub(super) enum TableBinding {
    /// The owning module's binding of this name.
    Name(String),
    /// The owning module's namespace (`export * as ns`, `export { ns }` of an `import * as ns`).
    Namespace,
    /// The owning module's deferred namespace (`export { ns }` of an `import defer * as ns`).
    Deferred,
}

/// What one unit (module or script) asks of the module system, read off its AST.
#[derive(Default)]
pub(super) struct Scan {
    /// The specifiers its `import`/`export … from` declarations name, in source order.
    pub statics: Vec<String>,
    /// Those of [`Scan::statics`] only `import defer` names (D-420): linked, not evaluated with it.
    pub deferred: Vec<String>,
    /// String-literal `import()` specifiers, then — when some `import()` is computed — the hints
    /// spelled `import('…')` in its comments.
    pub dynamics: Vec<String>,
    /// Whether it contains an `import()` at all.
    pub imports: bool,
    /// Whether its top level awaits (`await` or `for await` outside any function).
    pub tla: bool,
    /// Whether it reads `import.meta`.
    pub meta: bool,
}

/// Reads [`Scan`] off a parsed unit.
pub(super) fn scan_program(program: &Program<'_>, source: &str) -> Scan {
    use oxc_ast_visit::{Visit, walk};

    #[derive(Default)]
    struct Visitor {
        depth: usize,
        literal: Vec<String>,
        computed: bool,
        imports: bool,
        tla: bool,
        meta: bool,
    }
    impl<'a> Visit<'a> for Visitor {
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
        fn visit_await_expression(&mut self, expression: &oxc_ast::ast::AwaitExpression<'a>) {
            if self.depth == 0 {
                self.tla = true;
            }
            walk::walk_await_expression(self, expression);
        }
        fn visit_for_of_statement(&mut self, statement: &oxc_ast::ast::ForOfStatement<'a>) {
            if self.depth == 0 && statement.r#await {
                self.tla = true;
            }
            walk::walk_for_of_statement(self, statement);
        }
        // An `await using` awaits its disposal (D-419).
        fn visit_variable_declaration(
            &mut self,
            declaration: &oxc_ast::ast::VariableDeclaration<'a>,
        ) {
            if self.depth == 0 && declaration.kind.is_await() {
                self.tla = true;
            }
            walk::walk_variable_declaration(self, declaration);
        }
        fn visit_import_meta(&mut self, _meta: &oxc_ast::ast::ImportMeta) {
            self.meta = true;
        }
        fn visit_import_expression(&mut self, import: &oxc_ast::ast::ImportExpression<'a>) {
            self.imports = true;
            match literal_specifier(&import.source) {
                Some(specifier) => self.literal.push(specifier),
                None => self.computed = true,
            }
            walk::walk_import_expression(self, import);
        }
    }

    let mut visitor = Visitor::default();
    visitor.visit_program(program);
    let mut dynamics = visitor.literal;
    if visitor.computed {
        for comment in &program.comments {
            let start = comment.span.start as usize;
            let end = (comment.span.end as usize).min(source.len());
            if let Some(text) = source.get(start..end) {
                comment_hints(text, &mut dynamics);
            }
        }
    }
    Scan {
        statics: Vec::new(),
        dynamics,
        imports: visitor.imports,
        tla: visitor.tla,
        meta: visitor.meta,
    }
}

/// A specifier spelled as a string literal or a template literal with no substitutions.
fn literal_specifier(expression: &Expression<'_>) -> Option<String> {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => Some(literal.value.to_string()),
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => template
            .quasis
            .first()
            .and_then(|quasi| quasi.value.cooked.as_ref())
            .map(ToString::to_string),
        _ => None,
    }
}

/// Every `import('x')` / `import("x")` written in a comment — the hint a unit whose `import()`
/// specifier is computed gives for which module it means.
fn comment_hints(text: &str, into: &mut Vec<String>) {
    let mut rest = text;
    while let Some(at) = rest.find("import") {
        rest = &rest[at + "import".len()..];
        for phase in [".source", ".defer"] {
            if let Some(after) = rest.strip_prefix(phase) {
                rest = after;
            }
        }
        let Some(after) = rest.strip_prefix('(') else {
            continue;
        };
        rest = after;
        let Some(quote) = rest.chars().next().filter(|ch| matches!(ch, '\'' | '"')) else {
            continue;
        };
        let body = &rest[1..];
        if let Some(close) = body.find(quote) {
            into.push(body[..close].to_owned());
        }
    }
}

/// What a module's `import`/`export` declarations ask of other modules — enough to run the
/// specification's `ResolveExport` over the graph at build time (D-411).
#[derive(Default)]
pub(super) struct Links {
    /// Export names the module binds itself (a declaration, `export { a as b }` of a local, `default`).
    locals: Vec<String>,
    /// `export * as ns from 'm'` and `export { ns }` of an `import * as ns`: export name, specifier.
    namespaces: Vec<(String, String)>,
    /// `export { ns }` of an `import defer * as ns`: export name, specifier (D-420).
    deferred_namespaces: Vec<(String, String)>,
    /// `export { x as y } from 'm'` and `export { y }` of an imported `x`: export name, specifier,
    /// imported name.
    indirect: Vec<(String, String, String)>,
    /// `export * from 'm'`.
    stars: Vec<String>,
    /// `import { x } from 'm'` / `import x from 'm'`: specifier, imported name.
    imports: Vec<(String, String)>,
}

/// Reads [`Links`] off a module's top level.
fn scan_links(program: &Program<'_>) -> Links {
    use oxc_ast::ast::{ImportDeclarationSpecifier as S, Statement};
    let mut links = Links::default();
    // Local name → where an import binds it from: (specifier, Some(imported name) | None for `* as`).
    let mut imported: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut deferred = std::collections::HashSet::new();
    for statement in &program.body {
        if let Statement::ImportDeclaration(import) = statement {
            let from = import.source.value.to_string();
            for specifier in import.specifiers.iter().flatten() {
                let (local, name) = match specifier {
                    S::ImportSpecifier(specifier) => (
                        specifier.local.name.to_string(),
                        Some(super::module_export_name(&specifier.imported)),
                    ),
                    S::ImportDefaultSpecifier(specifier) => {
                        (specifier.local.name.to_string(), Some("default".to_owned()))
                    }
                    S::ImportNamespaceSpecifier(specifier) => {
                        (specifier.local.name.to_string(), None)
                    }
                };
                if let Some(name) = &name {
                    links.imports.push((from.clone(), name.clone()));
                }
                if import.phase == Some(oxc_ast::ast::ImportPhase::Defer) {
                    deferred.insert(local.clone());
                }
                imported.insert(local, (from.clone(), name));
            }
        }
    }
    for statement in &program.body {
        match statement {
            Statement::ExportDeclaration(export) => {
                links
                    .locals
                    .extend(super::declaration_names(&export.declaration));
            }
            Statement::ExportDefaultDeclaration(_) => links.locals.push("default".to_owned()),
            Statement::ExportNamedDeclaration(export) => {
                for specifier in &export.specifiers {
                    let exported = super::module_export_name(&specifier.exported);
                    let local = super::module_export_name(&specifier.local);
                    match imported.get(&local) {
                        Some((from, Some(name))) => {
                            links.indirect.push((exported, from.clone(), name.clone()));
                        }
                        Some((from, None)) if deferred.contains(&local) => {
                            links.deferred_namespaces.push((exported, from.clone()));
                        }
                        Some((from, None)) => links.namespaces.push((exported, from.clone())),
                        None => links.locals.push(exported),
                    }
                }
            }
            Statement::ExportFromDeclaration(export) => {
                let from = export.source.value.to_string();
                for specifier in &export.specifiers {
                    links.indirect.push((
                        super::module_export_name(&specifier.exported),
                        from.clone(),
                        super::module_export_name(&specifier.local),
                    ));
                }
            }
            Statement::ExportAllDeclaration(export) => {
                let from = export.source.value.to_string();
                match &export.exported {
                    Some(name) => links
                        .namespaces
                        .push((super::module_export_name(name), from)),
                    None => links.stars.push(from),
                }
            }
            _ => {}
        }
    }
    links
}

/// What `ResolveExport` found.
#[derive(Clone, PartialEq, Eq)]
enum Resolution {
    /// A binding: the module that owns it and its name there (`*` for a namespace).
    Binding(u32, String),
    /// Nothing exports the name, or the lookup went round a cycle.
    Unresolvable,
    /// Two `export *`s supply different bindings.
    Ambiguous,
}

/// Parses a module and scans it. The static specifiers come from oxc's module record, exactly as
/// the static-only discovery always read them.
fn scan_module(source: &str) -> Result<(Scan, Links), Vec<String>> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::mjs()).parse();
    if !parsed.diagnostics.is_empty() {
        return Err(parsed.diagnostics.iter().map(ToString::to_string).collect());
    }
    let mut scan = scan_program(&parsed.program, source);
    // In source order — the order the specification evaluates a module's dependencies in. The
    // record is a hash map, so each specifier is placed by its first request (D-420).
    let mut requested: Vec<(u32, String)> = parsed
        .module_record
        .requested_modules
        .iter()
        .map(|(specifier, requests)| {
            let first = requests
                .iter()
                .map(|request| request.statement_span.start)
                .min()
                .unwrap_or(u32::MAX);
            (first, specifier.to_string())
        })
        .collect();
    requested.sort();
    scan.statics = requested
        .into_iter()
        .map(|(_, specifier)| specifier)
        .collect();
    // A specifier every request of which is `import defer` is a deferred dependency.
    let mut eager = std::collections::HashSet::new();
    let mut deferred = Vec::new();
    for statement in &parsed.program.body {
        use oxc_ast::ast::Statement;
        let (specifier, defer) = match statement {
            Statement::ImportDeclaration(import) => (
                import.source.value.as_str(),
                import.phase == Some(oxc_ast::ast::ImportPhase::Defer),
            ),
            Statement::ExportFromDeclaration(export) => (export.source.value.as_str(), false),
            Statement::ExportAllDeclaration(export) => (export.source.value.as_str(), false),
            _ => continue,
        };
        if defer {
            deferred.push(specifier.to_owned());
        } else {
            eager.insert(specifier.to_owned());
        }
    }
    deferred.retain(|specifier| !eager.contains(specifier));
    deferred.dedup();
    scan.deferred = deferred;
    let links = scan_links(&parsed.program);
    Ok((scan, links))
}

/// Whether a script's source contains an `import()` — which makes it build through the module
/// machinery. A cheap substring test first, so a script that never says `import` is not re-parsed.
#[must_use]
pub fn uses_dynamic_import(source: &str) -> bool {
    if !source.contains("import") {
        return false;
    }
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::cjs())
        .with_options(ParseOptions {
            allow_return_outside_function: true,
            ..ParseOptions::default()
        })
        .parse();
    parsed.diagnostics.is_empty() && scan_program(&parsed.program, source).imports
}

/// Why a module cannot be loaded, kept until it is known whether the module is needed at startup
/// (then the build fails, as it always did) or only through `import()` (then it rejects).
pub(super) struct Problem {
    pub error: ModuleError,
    /// The error class a lazy load throws.
    pub class: &'static str,
}

/// The module graph: every module the program can reach, statically or through `import()`.
pub(super) struct Graph {
    pub paths: Vec<PathBuf>,
    pub sources: Vec<String>,
    /// Each module's static specifiers, resolved.
    pub statics: Vec<HashMap<String, u32>>,
    /// Each module's static dependencies, deduplicated, in specifier order.
    pub edges: Vec<Vec<u32>>,
    /// Those of [`Graph::edges`] only `import defer` names (D-420): not evaluated before the module.
    pub deferred: Vec<Vec<u32>>,
    /// For a unit that calls `import()`: every specifier string it can resolve, and to what.
    pub known: Vec<Vec<(String, u32)>>,
    pub imports: Vec<bool>,
    pub tla: Vec<bool>,
    pub meta: Vec<bool>,
    pub problems: Vec<Option<Problem>>,
    /// Each module's `import`/`export` requests, for the link check.
    links: Vec<Links>,
    /// Whether the startup driver runs the module (reachable from the entry by static edges).
    pub eager: Vec<bool>,
    index_of: HashMap<PathBuf, u32>,
}

impl Graph {
    fn new() -> Self {
        Self {
            paths: Vec::new(),
            sources: Vec::new(),
            statics: Vec::new(),
            edges: Vec::new(),
            deferred: Vec::new(),
            known: Vec::new(),
            imports: Vec::new(),
            tla: Vec::new(),
            meta: Vec::new(),
            problems: Vec::new(),
            links: Vec::new(),
            eager: Vec::new(),
            index_of: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    fn add(&mut self, path: PathBuf) -> u32 {
        if let Some(&index) = self.index_of.get(&path) {
            return index;
        }
        let index = u32::try_from(self.paths.len()).unwrap_or(u32::MAX);
        self.index_of.insert(path.clone(), index);
        self.paths.push(path);
        self.sources.push(String::new());
        self.statics.push(HashMap::new());
        self.edges.push(Vec::new());
        self.deferred.push(Vec::new());
        self.known.push(Vec::new());
        self.imports.push(false);
        self.tla.push(false);
        self.meta.push(false);
        self.problems.push(None);
        self.links.push(Links::default());
        self.eager.push(false);
        index
    }

    /// Resolves an `import()` specifier from `directory`: only an existing file counts, and one
    /// that does not resolve is simply not known (the `import()` rejects at run time).
    fn resolve_dynamic(&mut self, directory: &Path, specifier: &str) -> Option<u32> {
        if specifier.is_empty() {
            return None;
        }
        let resolved = directory.join(specifier).canonicalize().ok()?;
        resolved.is_file().then(|| self.add(resolved))
    }

    /// Adds `specifiers` as `import()` targets of a unit in `directory`, on top of the ones
    /// `known` already holds; returns the lookup table.
    fn known_table(
        &mut self,
        directory: &Path,
        mut known: Vec<(String, u32)>,
        specifiers: &[String],
    ) -> Vec<(String, u32)> {
        for specifier in specifiers {
            if known.iter().any(|(name, _)| name == specifier) {
                continue;
            }
            if let Some(index) = self.resolve_dynamic(directory, specifier) {
                known.push((specifier.clone(), index));
            }
        }
        known
    }

    /// Processes every module added so far and every module they reach, breadth-first.
    fn discover(&mut self) {
        let mut head = 0;
        while head < self.paths.len() {
            self.process(head);
            head += 1;
        }
    }

    fn process(&mut self, index: usize) {
        let path = self.paths[index].clone();
        let source = match std::fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) => {
                self.problems[index] = Some(Problem {
                    error: ModuleError::Io(path.display().to_string(), error.to_string()),
                    class: "TypeError",
                });
                return;
            }
        };
        let directory = path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        let (scan, links) = match scan_module(&source) {
            Ok(scanned) => scanned,
            Err(errors) => {
                self.problems[index] = Some(Problem {
                    error: ModuleError::Parse {
                        path: path.display().to_string(),
                        errors,
                    },
                    class: "SyntaxError",
                });
                self.sources[index] = source;
                return;
            }
        };
        let mut map = HashMap::new();
        let mut deps = Vec::new();
        for specifier in &scan.statics {
            match directory.join(specifier).canonicalize() {
                Ok(resolved) => {
                    let target = self.add(resolved);
                    map.insert(specifier.clone(), target);
                    if !deps.contains(&target) {
                        deps.push(target);
                    }
                }
                Err(error) => {
                    if self.problems[index].is_none() {
                        self.problems[index] = Some(Problem {
                            error: ModuleError::Unresolved {
                                importer: path.display().to_string(),
                                specifier: specifier.clone(),
                                reason: error.to_string(),
                            },
                            class: "TypeError",
                        });
                    }
                }
            }
        }
        if scan.imports {
            let statics: Vec<(String, u32)> = map
                .iter()
                .map(|(name, target)| (name.clone(), *target))
                .collect();
            self.known[index] = self.known_table(&directory, statics, &scan.dynamics);
        }
        // A module some other specifier imports eagerly is not deferred.
        let mut deferred: Vec<u32> = scan
            .deferred
            .iter()
            .filter_map(|specifier| map.get(specifier).copied())
            .collect();
        deferred.retain(|target| {
            !map.iter()
                .any(|(specifier, other)| other == target && !scan.deferred.contains(specifier))
        });
        deferred.dedup();
        self.deferred[index] = deferred;
        self.sources[index] = source;
        self.statics[index] = map;
        self.edges[index] = deps;
        self.imports[index] = scan.imports;
        self.tla[index] = scan.tla;
        self.meta[index] = scan.meta;
        self.links[index] = links;
    }

    /// The specification's `ResolveExport(module, name)` over the graph (§16.2.1.6.3).
    fn resolve_export(
        &self,
        module: u32,
        name: &str,
        visited: &mut Vec<(u32, String)>,
    ) -> Resolution {
        if visited
            .iter()
            .any(|(seen, seen_name)| *seen == module && seen_name == name)
        {
            return Resolution::Unresolvable;
        }
        visited.push((module, name.to_owned()));
        let index = module as usize;
        // A module that cannot load fails on its own; it is not what makes another one fail.
        if self.problems[index].is_some() {
            return Resolution::Binding(module, name.to_owned());
        }
        let links = &self.links[index];
        let statics = &self.statics[index];
        if links.locals.iter().any(|local| local == name) {
            return Resolution::Binding(module, name.to_owned());
        }
        if let Some((_, from)) = links
            .namespaces
            .iter()
            .find(|(exported, _)| exported == name)
        {
            return match statics.get(from) {
                Some(&target) => Resolution::Binding(target, "*".to_owned()),
                None => Resolution::Binding(module, name.to_owned()),
            };
        }
        if let Some((_, from)) = links
            .deferred_namespaces
            .iter()
            .find(|(exported, _)| exported == name)
        {
            return match statics.get(from) {
                Some(&target) => Resolution::Binding(target, DEFERRED_NAMESPACE.to_owned()),
                None => Resolution::Binding(module, name.to_owned()),
            };
        }
        if let Some((_, from, imported)) = links
            .indirect
            .iter()
            .find(|(exported, _, _)| exported == name)
        {
            return match statics.get(from) {
                Some(&target) => self.resolve_export(target, imported, visited),
                None => Resolution::Binding(module, name.to_owned()),
            };
        }
        if name == "default" {
            return Resolution::Unresolvable;
        }
        let mut found: Option<Resolution> = None;
        for from in &links.stars {
            let Some(&target) = statics.get(from) else {
                continue;
            };
            match self.resolve_export(target, name, visited) {
                Resolution::Ambiguous => return Resolution::Ambiguous,
                Resolution::Unresolvable => {}
                binding => match &found {
                    None => found = Some(binding),
                    Some(previous) if *previous != binding => return Resolution::Ambiguous,
                    Some(_) => {}
                },
            }
        }
        found.unwrap_or(Resolution::Unresolvable)
    }

    /// Links every module (§16.2.1.6.4 `InitializeEnvironment`): each named import and each
    /// indirect export must resolve to exactly one binding. One that does not is a `SyntaxError` —
    /// recorded as the module's problem, so a module the entry needs fails the build and one only
    /// `import()` reaches rejects (D-411).
    fn link(&mut self) {
        for index in 0..self.len() {
            if self.problems[index].is_some() {
                continue;
            }
            let links = &self.links[index];
            let requests = links
                .imports
                .iter()
                .map(|(from, name)| (from, name))
                .chain(links.indirect.iter().map(|(_, from, name)| (from, name)));
            let mut failure = None;
            for (from, name) in requests {
                let Some(&target) = self.statics[index].get(from) else {
                    continue;
                };
                let resolution = self.resolve_export(target, name, &mut Vec::new());
                let reason = match resolution {
                    Resolution::Binding(..) => continue,
                    Resolution::Unresolvable => "does not provide an export named",
                    Resolution::Ambiguous => "provides an ambiguous export named",
                };
                failure = Some(format!("the module {from:?} {reason} {name:?}"));
                break;
            }
            if let Some(message) = failure {
                self.problems[index] = Some(Problem {
                    error: ModuleError::Parse {
                        path: self.paths[index].display().to_string(),
                        errors: vec![message],
                    },
                    class: "SyntaxError",
                });
            }
        }
    }

    /// The specification's `GetExportedNames(module)` (§16.2.1.6.2): local and indirect export
    /// names, then each `export *` target's except `default`, guarding cycles with `stack`.
    fn exported_names(&self, module: u32, stack: &mut Vec<u32>) -> Vec<String> {
        if stack.contains(&module) {
            return Vec::new();
        }
        stack.push(module);
        let links = &self.links[module as usize];
        let mut names: Vec<String> = links
            .locals
            .iter()
            .chain(links.indirect.iter().map(|(exported, _, _)| exported))
            .chain(links.namespaces.iter().map(|(exported, _)| exported))
            .chain(links.deferred_namespaces.iter().map(|(exported, _)| exported))
            .cloned()
            .collect();
        for from in &links.stars {
            let Some(&target) = self.statics[module as usize].get(from) else {
                continue;
            };
            for name in self.exported_names(target, stack) {
                if name != "default" && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        names
    }

    /// Each module's namespace (D-420): its export names sorted by UTF-16 code units, each with the
    /// module that owns the binding and the binding's export name there — `None` when the export is
    /// that module's namespace (`export * as ns`). A name `ResolveExport` finds ambiguous or
    /// unresolvable is not on the namespace, as the specification leaves it off.
    pub fn namespace_tables(&self) -> Vec<Vec<(String, u32, TableBinding)>> {
        (0..self.len())
            .map(|index| {
                let module = u32::try_from(index).unwrap_or(u32::MAX);
                let mut names = self.exported_names(module, &mut Vec::new());
                names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
                names.dedup();
                names
                    .into_iter()
                    .filter_map(|name| match self.resolve_export(module, &name, &mut Vec::new()) {
                        Resolution::Binding(owner, binding) => {
                            let local = self.links[owner as usize]
                                .locals
                                .iter()
                                .any(|local| *local == binding);
                            let binding = match binding.as_str() {
                                "*" if !local => TableBinding::Namespace,
                                DEFERRED_NAMESPACE if !local => TableBinding::Deferred,
                                _ => TableBinding::Name(binding),
                            };
                            Some((name, owner, binding))
                        }
                        Resolution::Unresolvable | Resolution::Ambiguous => None,
                    })
                    .collect()
            })
            .collect()
    }

    /// Which modules evaluate asynchronously (D-420): one that awaits at top level, and one with a
    /// static dependency that does, since its body runs only once that dependency has settled.
    fn asynchronous(&self) -> Vec<bool> {
        let mut flags = self.tla.clone();
        let mut changed = true;
        while changed {
            changed = false;
            for (index, edges) in self.edges.iter().enumerate() {
                if !flags[index] && edges.iter().any(|&dep| flags[dep as usize]) {
                    flags[index] = true;
                    changed = true;
                }
            }
        }
        flags
    }

    /// Marks every module the entry (module 0) reaches by static edges.
    fn mark_eager(&mut self) {
        if self.paths.is_empty() {
            return;
        }
        let mut stack = vec![0_u32];
        self.eager[0] = true;
        while let Some(module) = stack.pop() {
            for &child in &self.edges[module as usize] {
                if !self.eager[child as usize] {
                    self.eager[child as usize] = true;
                    stack.push(child);
                }
            }
        }
    }
}

/// Discovers the graph from a module entry. Fails as static discovery always did when a module the
/// entry statically needs cannot be loaded; a module only `import()` reaches records its problem.
pub(super) fn module_graph(entry: &Path) -> Result<Graph, ModuleError> {
    let entry = entry
        .canonicalize()
        .map_err(|error| ModuleError::Io(entry.display().to_string(), error.to_string()))?;
    let mut graph = Graph::new();
    graph.add(entry);
    graph.discover();
    graph.link();
    graph.mark_eager();
    for index in 0..graph.len() {
        if graph.eager[index]
            && let Some(problem) = graph.problems[index].take()
        {
            return Err(problem.error);
        }
    }
    Ok(graph)
}

/// The source a module that cannot load is compiled from: an init that throws why.
fn throwing_source(class: &str, message: &str) -> String {
    let quoted: String = message
        .chars()
        .flat_map(|ch| match ch {
            '"' | '\\' => vec!['\\', ch],
            '\n' => vec!['\\', 'n'],
            '\r' => vec!['\\', 'r'],
            ch => vec![ch],
        })
        .collect();
    format!("throw new {class}(\"{quoted}\");")
}

/// The run-time half of `import()` and of asynchronous module evaluation, in JavaScript and lowered
/// with the program (D-411). The factory takes the registry and installs `run` (evaluate a module
/// and its static dependencies once, answering `undefined` when that finished synchronously or a
/// promise when something awaited) and `import` (what an `import()` call site calls). Every global
/// it uses is read once, when the driver runs it — before any user code — so a later
/// reassignment of `TypeError` or `Object.entries` does not reach it.
///
/// Module state lives in `R.st`: absent (not started), 1 evaluating, 2 evaluated, 3 errored (the
/// error in `R.e`, rethrown every time), 4 evaluating asynchronously (its promise in `R.p`).
const RUNTIME: &str = r#"(function (R) {
  "use strict";
  var TypeErrorConstructor = TypeError;
  var SyntaxErrorConstructor = SyntaxError;
  var entriesOf = Object.entries;
  var st = R.st;
  var errors = R.e;
  var promises = R.p;
  var deps = R.d;
  var inits = R.f;
  var defineProperty = Object.defineProperty;
  var getOwn = Object.getOwnPropertyDescriptor;
  var create = Object.create;
  var preventExtensions = Object.preventExtensions;
  var sameValue = Object.is;
  var reflectDefine = Reflect.defineProperty;
  var reflectDelete = Reflect.deleteProperty;
  var ReferenceErrorConstructor = ReferenceError;
  var ProxyConstructor = Proxy;
  var toStringTag = Symbol.toStringTag;
  var names = R.n;
  var owners = R.o;
  var bindings = R.b;
  var getters = R.g;
  var raws = R.r;
  var eager = R.d;
  var deferredDeps = R.dd;
  var awaitsAtTop = R.t;
  var asyncs = R.y;
  var deferred = [];
  function value(m, k) {
    var g = getters[m];
    if (g !== undefined && getOwn(g, k) !== undefined) {
      var read = g[k];
      return read();
    }
    var raw = raws[m];
    if (getOwn(raw, k) !== undefined) {
      return raw[k];
    }
    throw new ReferenceErrorConstructor("the binding '" + k + "' is not initialized");
  }
  function ready(i, seen) {
    var s = st[i];
    if (s === 2 || s === 3) {
      return true;
    }
    if (s === 1 || s === 4 || asyncs[i]) {
      return false;
    }
    for (var k = 0; k < seen.length; k++) {
      if (seen[k] === i) {
        return true;
      }
    }
    seen[seen.length] = i;
    var list = eager[i];
    for (var j = 0; j < list.length; j++) {
      if (!ready(list[j], seen)) {
        return false;
      }
    }
    return true;
  }
  function evaluateSync(i) {
    var s = st[i];
    if (s === 2) {
      return;
    }
    if (s === 3) {
      throw errors[i];
    }
    if (!ready(i, [])) {
      throw new TypeErrorConstructor("a deferred module cannot be evaluated synchronously now");
    }
    run(i);
  }
  function namespace(i, lazy) {
    var target = create(null);
    var map = create(null);
    var list = names[i];
    var keys = [];
    var n = 0;
    for (var j = 0; j < list.length; j++) {
      if (lazy && list[j] === "then") {
        continue;
      }
      map[list[j]] = j;
      keys[n] = list[j];
      n = n + 1;
      defineProperty(target, list[j], { value: undefined, writable: true, enumerable: true, configurable: false });
    }
    keys[n] = toStringTag;
    defineProperty(target, toStringTag, { value: lazy ? "Deferred Module" : "Module" });
    preventExtensions(target);
    function symbolLike(k) {
      if (typeof k !== "string") {
        return true;
      }
      return lazy && k === "then";
    }
    function exported(k) {
      if (lazy) {
        evaluateSync(i);
      }
      return getOwn(map, k) !== undefined;
    }
    function lookup(k) {
      var j = map[k];
      var b = bindings[i][j];
      var o = owners[i][j];
      if (b === null) {
        return R[o];
      }
      if (b === true) {
        return deferredNamespace(o);
      }
      return value(o, b);
    }
    return new ProxyConstructor(target, {
      get: function (t, k) {
        if (symbolLike(k)) {
          return t[k];
        }
        return exported(k) ? lookup(k) : undefined;
      },
      set: function () {
        return false;
      },
      has: function (t, k) {
        if (symbolLike(k)) {
          return k in t;
        }
        return exported(k);
      },
      getOwnPropertyDescriptor: function (t, k) {
        if (symbolLike(k)) {
          return getOwn(t, k);
        }
        if (!exported(k)) {
          return undefined;
        }
        return { value: lookup(k), writable: true, enumerable: true, configurable: false };
      },
      defineProperty: function (t, k, d) {
        if (symbolLike(k)) {
          return reflectDefine(t, k, d);
        }
        if (!exported(k)) {
          return false;
        }
        var current = lookup(k);
        if (getOwn(d, "configurable") !== undefined && d.configurable) {
          return false;
        }
        if (getOwn(d, "enumerable") !== undefined && !d.enumerable) {
          return false;
        }
        if (getOwn(d, "get") !== undefined || getOwn(d, "set") !== undefined) {
          return false;
        }
        if (getOwn(d, "writable") !== undefined && !d.writable) {
          return false;
        }
        if (getOwn(d, "value") !== undefined) {
          return sameValue(d.value, current);
        }
        return true;
      },
      deleteProperty: function (t, k) {
        if (symbolLike(k)) {
          return reflectDelete(t, k);
        }
        return !exported(k);
      },
      ownKeys: function () {
        if (lazy) {
          evaluateSync(i);
        }
        var copy = [];
        for (var j = 0; j < keys.length; j++) {
          copy[j] = keys[j];
        }
        return copy;
      }
    });
  }
  function deferredNamespace(i) {
    var ns = deferred[i];
    if (ns === undefined) {
      ns = namespace(i, true);
      deferred[i] = ns;
    }
    return ns;
  }
  R.dn = deferredNamespace;
  for (var m = 0; m < inits.length; m++) {
    raws[m] = R[m];
    R[m] = namespace(m, false);
  }
  function fail(i, e) {
    st[i] = 3;
    errors[i] = e;
  }
  async function all(pending, n) {
    for (var k = 0; k < n; k++) {
      await pending[k];
    }
  }
  async function finish(i, p) {
    try {
      await p;
    } catch (e) {
      fail(i, e);
      throw e;
    }
    st[i] = 2;
  }
  function run(i) {
    var s = st[i];
    if (s === 1 || s === 2) {
      return undefined;
    }
    if (s === 3) {
      throw errors[i];
    }
    if (s === 4) {
      return promises[i];
    }
    st[i] = 1;
    var r;
    try {
      var init = inits[i];
      r = init(R);
    } catch (e) {
      fail(i, e);
      throw e;
    }
    if (r === undefined) {
      st[i] = 2;
      return undefined;
    }
    var p = finish(i, r);
    if (st[i] === 1) {
      st[i] = 4;
      promises[i] = p;
    }
    return p;
  }
  R.run = run;
  function gather(m, out, seen) {
    for (var k = 0; k < seen.length; k++) {
      if (seen[k] === m) {
        return;
      }
    }
    seen[seen.length] = m;
    if (st[m] !== undefined && st[m] !== 4) {
      return;
    }
    if (awaitsAtTop[m] || st[m] === 4) {
      out[out.length] = m;
      return;
    }
    var list = eager[m];
    for (var j = 0; j < list.length; j++) {
      gather(list[j], out, seen);
    }
  }
  function evaluate(list, pending) {
    for (var k = 0; k < list.length; k++) {
      var q = run(list[k]);
      if (q !== undefined) {
        pending[pending.length] = q;
      }
    }
  }
  function deferredAsync(list, pending) {
    var out = [];
    var seen = [];
    for (var k = 0; k < list.length; k++) {
      gather(list[k], out, seen);
    }
    evaluate(out, pending);
  }
  R.deps = function (i) {
    var pending = [];
    var list = deps[i];
    for (var k = 0; k < list.length; k++) {
      var d = list[k];
      if (deferredDeps[i].indexOf(d) >= 0) {
        deferredAsync([d], pending);
      } else {
        evaluate([d], pending);
      }
    }
    return pending.length === 0 ? undefined : all(pending, pending.length);
  };
  R.import = async function (from, specifier, options, phase) {
    var name = `${specifier}`;
    if (options !== undefined) {
      if (options === null || (typeof options !== "object" && typeof options !== "function")) {
        throw new TypeErrorConstructor("the second argument of import() must be an object");
      }
      var attributes = options.with;
      if (attributes !== undefined) {
        if (attributes === null || (typeof attributes !== "object" && typeof attributes !== "function")) {
          throw new TypeErrorConstructor("the 'with' option of import() must be an object");
        }
        var entries = entriesOf(attributes);
        for (var a = 0; a < entries.length; a++) {
          var entry = entries[a];
          if (typeof entry[1] !== "string") {
            throw new TypeErrorConstructor("an import attribute's value must be a string");
          }
        }
        for (var b = 0; b < entries.length; b++) {
          var key = entries[b][0];
          if (key !== "type") {
            throw new SyntaxErrorConstructor("unsupported import attribute: " + key);
          }
        }
      }
    }
    var names = R.k[from];
    var targets = R.x[from];
    var index = -1;
    for (var k = 0; k < names.length; k++) {
      if (names[k] === name) {
        index = targets[k];
        break;
      }
    }
    await undefined;
    if (index < 0) {
      throw new TypeErrorConstructor("cannot find module '" + name + "'");
    }
    if (phase === 1) {
      throw new SyntaxErrorConstructor("a source text module has no source phase");
    }
    if (phase === 2) {
      var waiting = [];
      deferredAsync([index], waiting);
      for (var w = 0; w < waiting.length; w++) {
        await waiting[w];
      }
      return deferredNamespace(index);
    }
    var p = run(index);
    if (p !== undefined) {
      await p;
    }
    return R[index];
  };
})"#;

impl Lowering {
    /// Lowers every module of `graph` into its init (D-294), returning their ids. A lazy module that
    /// cannot load — or whose source fails a check the parser leaves to later — is compiled from a
    /// source that throws the error instead. An eager one fails the build, as it always did.
    pub(super) fn lower_graph_modules(
        &mut self,
        graph: &mut Graph,
    ) -> Result<Vec<FunctionId>, ModuleError> {
        let mut init_ids = Vec::with_capacity(graph.len());
        // A module whose dependency awaits lowers as an async body too (D-420): it evaluates its
        // dependencies from inside its init, and awaits them there.
        let asynchronous = graph.asynchronous();
        for index in 0..graph.len() {
            let path = graph.paths[index].display().to_string();
            let thrown = graph.problems[index].take().map(|problem| {
                let message = match &problem.error {
                    ModuleError::Parse { errors, .. } => {
                        errors.first().cloned().unwrap_or_default()
                    }
                    other => other.to_string(),
                };
                throwing_source(problem.class, &message)
            });
            let source = thrown.as_deref().unwrap_or(&graph.sources[index]);
            let allocator = Allocator::default();
            let parsed = Parser::new(&allocator, source, SourceType::mjs()).parse();
            let mut errors: Vec<String> =
                parsed.diagnostics.iter().map(ToString::to_string).collect();
            if errors.is_empty() {
                errors = super::regex_diagnostics(&parsed.program);
            }
            if errors.is_empty() {
                errors = crate::early::early_errors(&parsed.program, crate::early::Unit::Module);
            }
            let name = format!("crisol_module_{index}");
            let index_u32 = u32::try_from(index).unwrap_or(u32::MAX);
            if !errors.is_empty() {
                if graph.eager[index] || thrown.is_some() {
                    return Err(ModuleError::Parse { path, errors });
                }
                // A lazily loaded module that does not pass its early errors rejects its `import()`.
                let source = throwing_source("SyntaxError", &errors[0]);
                graph.edges[index].clear();
                graph.tla[index] = false;
                let allocator = Allocator::default();
                let parsed = Parser::new(&allocator, &source, SourceType::mjs()).parse();
                self.shared = crate::escape::shared_variables(&parsed.program);
                let id = self.lower_module(
                    &name,
                    &parsed.program,
                    index_u32,
                    &HashMap::new(),
                    false,
                    false,
                );
                init_ids.push(id);
                continue;
            }
            self.shared = crate::escape::shared_variables(&parsed.program);
            // Cloned, not taken: the namespace tables built after every module resolve `export *`
            // through these maps.
            let statics = if thrown.is_some() {
                HashMap::new()
            } else {
                graph.statics[index].clone()
            };
            let (tla, meta) = if thrown.is_some() {
                (false, false)
            } else {
                (asynchronous[index], graph.meta[index])
            };
            if thrown.is_some() {
                graph.edges[index].clear();
                graph.tla[index] = false;
            }
            let id = self.lower_module(&name, &parsed.program, index_u32, &statics, tla, meta);
            init_ids.push(id);
        }
        Ok(init_ids)
    }

    fn number(&mut self, value: f64) -> ValueId {
        self.emit(Type::Number, Op::Const(Constant::Number(value)))
    }

    fn store_named(&mut self, object: ValueId, key: &str, value: ValueId) {
        self.emit_effect(Op::PropertyStore {
            object,
            key: PropertyKey::new(key),
            value,
            strict: false,
        });
    }

    fn store_indexed(&mut self, object: ValueId, index: usize, value: ValueId) {
        #[expect(clippy::cast_precision_loss, reason = "a module count is tiny")]
        let key = self.number(index as f64);
        self.emit_effect(Op::ComputedStore {
            object,
            key,
            value,
            strict: false,
        });
    }

    /// The registry, read from the current function's binding of it.
    fn registry(&mut self) -> ValueId {
        let slot = self.slot(MODULE_REGISTRY);
        self.read(slot)
    }

    /// The driver of a program that uses `import()` or top-level `await` (D-411), emitted into the
    /// current function: the registry and one exports object per module (null-prototype, as a
    /// namespace is), the inits, dependency lists and lookup tables the run-time half reads, and
    /// that half itself. `script` is the entry script's own `import()` table, when the entry is a
    /// script; otherwise the entry module 0 is evaluated, and the driver returns what that answers
    /// (a promise when it awaited).
    pub(super) fn build_dynamic_driver(
        &mut self,
        graph: &Graph,
        init_ids: &[FunctionId],
        script: Option<&[(String, u32)]>,
    ) {
        let shape = crisol_value::Shapes::new().root();
        let registry = self.emit(Type::Object(None), Op::CreateObject { shape });
        let registry_slot = self.declare(MODULE_REGISTRY);
        self.write(registry_slot, registry);
        for index in 0..graph.len() {
            let exports = self.emit(Type::Object(None), Op::CreateObject { shape });
            let null = self.emit(Type::Null, Op::Const(Constant::Null));
            self.emit_effect(Op::SetPrototype {
                object: exports,
                prototype: null,
            });
            let registry = self.registry();
            self.store_indexed(registry, index, exports);
        }
        // The inits, each module's static dependencies, and which modules await.
        let inits: Vec<ValueId> = init_ids
            .iter()
            .map(|&id| self.close_over(id, &[]))
            .collect();
        let inits = self.emit(Type::Object(None), Op::CreateArray { elements: inits });
        let registry = self.registry();
        self.store_named(registry, "f", inits);
        // Each module's eager dependencies (`d`) and deferred ones (`dd`), and which modules await at
        // top level (`t`) or evaluate asynchronously at all (`y`) — what `import defer` reads (D-420).
        let asynchronous = graph.asynchronous();
        for (key, deferred) in [("d", false), ("dd", true)] {
            let mut lists = Vec::with_capacity(graph.len());
            for (index, deps) in graph.edges.iter().enumerate() {
                let elements: Vec<ValueId> = deps
                    .iter()
                    .filter(|dep| graph.deferred[index].contains(dep) == deferred)
                    .map(|&dep| self.number(f64::from(dep)))
                    .collect();
                lists.push(self.emit(Type::Object(None), Op::CreateArray { elements }));
            }
            let lists = self.emit(Type::Object(None), Op::CreateArray { elements: lists });
            let registry = self.registry();
            self.store_named(registry, key, lists);
        }
        for (key, flags) in [("t", &graph.tla), ("y", &asynchronous)] {
            let elements: Vec<ValueId> = flags
                .iter()
                .map(|&flag| self.emit(Type::Bool, Op::Const(Constant::Bool(flag))))
                .collect();
            let flags = self.emit(Type::Object(None), Op::CreateArray { elements });
            let registry = self.registry();
            self.store_named(registry, key, flags);
        }
        // Each namespace's export names, the module owning each binding, and its name there (`null`
        // for a nested namespace) — what the run-time half builds the namespace proxies from (D-420).
        let tables = graph.namespace_tables();
        let mut names = Vec::with_capacity(tables.len());
        let mut owners = Vec::with_capacity(tables.len());
        let mut bindings = Vec::with_capacity(tables.len());
        for table in &tables {
            let mut row_names = Vec::with_capacity(table.len());
            let mut row_owners = Vec::with_capacity(table.len());
            let mut row_bindings = Vec::with_capacity(table.len());
            for (name, owner, binding) in table {
                row_names.push(self.emit(Type::String, Op::Const(super::string_constant(name, false))));
                row_owners.push(self.number(f64::from(*owner)));
                row_bindings.push(match binding {
                    TableBinding::Name(binding) => {
                        self.emit(Type::String, Op::Const(super::string_constant(binding, false)))
                    }
                    TableBinding::Namespace => self.emit(Type::Null, Op::Const(Constant::Null)),
                    TableBinding::Deferred => {
                        self.emit(Type::Bool, Op::Const(Constant::Bool(true)))
                    }
                });
            }
            names.push(self.emit(Type::Object(None), Op::CreateArray { elements: row_names }));
            owners.push(self.emit(Type::Object(None), Op::CreateArray { elements: row_owners }));
            bindings.push(self.emit(
                Type::Object(None),
                Op::CreateArray {
                    elements: row_bindings,
                },
            ));
        }
        for (key, rows) in [("n", names), ("o", owners), ("b", bindings)] {
            let rows = self.emit(Type::Object(None), Op::CreateArray { elements: rows });
            let registry = self.registry();
            self.store_named(registry, key, rows);
        }
        for key in ["st", "e", "p", "k", "x", "g", "r"] {
            let empty = self.emit(
                Type::Object(None),
                Op::CreateArray {
                    elements: Vec::new(),
                },
            );
            let registry = self.registry();
            self.store_named(registry, key, empty);
        }
        // Each importer's `import()` table: the specifier strings it can resolve and their modules.
        let tables = graph
            .known
            .iter()
            .enumerate()
            .filter(|(index, _)| graph.imports[*index])
            .map(|(index, known)| (index, known.as_slice()))
            .chain(script.map(|known| (graph.len(), known)));
        for (importer, known) in tables {
            let names: Vec<ValueId> = known
                .iter()
                .map(|(name, _)| {
                    self.emit(Type::String, Op::Const(super::string_constant(name, false)))
                })
                .collect();
            let names = self.emit(Type::Object(None), Op::CreateArray { elements: names });
            let registry = self.registry();
            let table = self.emit(
                Type::Object(None),
                Op::PropertyLoad {
                    object: registry,
                    key: PropertyKey::new("k"),
                },
            );
            self.store_indexed(table, importer, names);
            let targets: Vec<ValueId> = known
                .iter()
                .map(|(_, target)| self.number(f64::from(*target)))
                .collect();
            let targets = self.emit(Type::Object(None), Op::CreateArray { elements: targets });
            let registry = self.registry();
            let table = self.emit(
                Type::Object(None),
                Op::PropertyLoad {
                    object: registry,
                    key: PropertyKey::new("x"),
                },
            );
            self.store_indexed(table, importer, targets);
        }
        self.install_runtime();
        if script.is_none() {
            let registry = self.registry();
            let run = self.emit(
                Type::Unknown,
                Op::PropertyLoad {
                    object: registry,
                    key: PropertyKey::new("run"),
                },
            );
            let entry = self.number(0.0);
            let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
            let result = self.emit(
                Type::Unknown,
                Op::Call {
                    callee: run,
                    this_value: undefined,
                    args: vec![entry],
                },
            );
            let result = self.propagate(result);
            // Only a program whose startup graph awaits can answer a promise; the entry point then
            // reports its rejection as an uncaught error.
            self.async_entry = graph
                .tla
                .iter()
                .zip(&graph.eager)
                .any(|(tla, eager)| *tla && *eager);
            if self.async_entry {
                self.terminate(Terminator::Return(Some(result)));
            } else {
                self.terminate(Terminator::Return(None));
            }
        }
    }

    /// Lowers [`RUNTIME`] here and calls it with the registry.
    fn install_runtime(&mut self) {
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, RUNTIME, SourceType::script()).parse();
        debug_assert!(parsed.diagnostics.is_empty(), "the module runtime parses");
        let [oxc_ast::ast::Statement::ExpressionStatement(statement)] =
            parsed.program.body.as_slice()
        else {
            self.note("module runtime", 0);
            return;
        };
        let was_shared = std::mem::replace(
            &mut self.shared,
            crate::escape::shared_variables(&parsed.program),
        );
        let was_strict = std::mem::replace(&mut self.strict, true);
        let factory = self.expression(&statement.expression);
        self.strict = was_strict;
        self.shared = was_shared;
        let registry = self.registry();
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let result = self.emit(
            Type::Unknown,
            Op::Call {
                callee: factory,
                this_value: undefined,
                args: vec![registry],
            },
        );
        self.propagate(result);
    }

    /// `import(specifier [, options])` (D-411): the arguments are evaluated here — an abrupt one
    /// throws, as the specification orders it — and handed to the registry's `import`, which coerces
    /// the specifier (a throw there rejects), resolves it against this unit's table, and answers a
    /// new promise of the namespace.
    pub(super) fn dynamic_import(
        &mut self,
        import: &oxc_ast::ast::ImportExpression<'_>,
    ) -> ValueId {
        let Some(from) = self.module_index.or(self.script_importer) else {
            self.note("dynamic import", import.span.start);
            return self.placeholder();
        };
        let (specifier, options) = match &import.options {
            Some(options) => self.binary_operands(&import.source, options),
            None => {
                let specifier = self.value_expression(&import.source);
                let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
                (specifier, undefined)
            }
        };
        let phase = match import.phase {
            None => 0.0,
            Some(oxc_ast::ast::ImportPhase::Source) => 1.0,
            Some(oxc_ast::ast::ImportPhase::Defer) => 2.0,
        };
        let registry = self.registry();
        let callee = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: registry,
                key: PropertyKey::new("import"),
            },
        );
        let from = self.number(f64::from(from));
        let phase = self.number(phase);
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let result = self.emit(
            Type::Object(None),
            Op::Call {
                callee,
                this_value: undefined,
                args: vec![from, specifier, options, phase],
            },
        );
        self.propagate(result)
    }

    /// `R.deps(index)` (D-420): evaluates the module's static dependencies, from inside its init once
    /// its functions exist and its exports are readable — so a dependency that imports this module
    /// back sees them, as the specification's instantiation before evaluation allows. An async body
    /// awaits what that answers (its dependencies' promise, or `undefined`).
    pub(super) fn evaluate_dependencies(&mut self, index: u32, awaits: bool) {
        let registry = self.registry();
        let callee = self.emit(
            Type::Unknown,
            Op::PropertyLoad {
                object: registry,
                key: PropertyKey::new("deps"),
            },
        );
        let index = self.number(f64::from(index));
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let result = self.emit(
            Type::Unknown,
            Op::Call {
                callee,
                this_value: undefined,
                args: vec![index],
            },
        );
        let result = self.propagate(result);
        if !awaits {
            return;
        }
        // Only a pending dependency is awaited: a body whose dependencies all finished runs on
        // without giving up its turn, so it evaluates before a sibling that comes after it.
        let undefined = self.emit(Type::Undefined, Op::Const(Constant::Undefined));
        let settled = self.emit(
            Type::Bool,
            Op::Compare {
                op: CompareOp::StrictEqual,
                left: result,
                right: undefined,
            },
        );
        let wait = self.new_block();
        let after = self.new_block();
        self.terminate(Terminator::Branch {
            condition: settled,
            then_block: after,
            then_args: Vec::new(),
            else_block: wait,
            else_args: Vec::new(),
        });
        self.switch_to(wait);
        self.yield_value(result, true);
        self.terminate(Terminator::Jump {
            target: after,
            args: Vec::new(),
        });
        self.switch_to(after);
    }

    /// The hidden raw object a module's by-value exports are written into, `R.r[index]` (D-420) — the
    /// registry slot itself holds the namespace proxy.
    pub(super) fn export_target(&mut self, index: u32) -> ValueId {
        let registry = self.registry();
        let raws = self.emit(
            Type::Object(None),
            Op::PropertyLoad {
                object: registry,
                key: PropertyKey::new("r"),
            },
        );
        let key = self.number(f64::from(index));
        self.emit(
            Type::Object(None),
            Op::ComputedLoad { object: raws, key },
        )
    }

    /// One getter per local export (D-420) — `() => local`, closed over the binding's cell — registered
    /// as `R.g[index]`, so the namespace reads the binding's current value every time, and a binding
    /// still in its dead zone throws. Re-exports need nothing here: the namespace table already names
    /// the module that owns each binding.
    pub(super) fn register_live_getters(&mut self, exports: &[super::LocalExport], index: u32) {
        let shape = crisol_value::Shapes::new().root();
        let getters = self.emit(Type::Object(None), Op::CreateObject { shape });
        let null = self.emit(Type::Null, Op::Const(Constant::Null));
        self.emit_effect(Op::SetPrototype {
            object: getters,
            prototype: null,
        });
        for super::LocalExport { exported, local } in exports {
            if self.module_imports.contains_key(local) {
                continue;
            }
            let source = format!("() => {local}");
            let allocator = Allocator::default();
            let parsed = Parser::new(&allocator, &source, SourceType::mjs()).parse();
            let [oxc_ast::ast::Statement::ExpressionStatement(statement)] =
                parsed.program.body.as_slice()
            else {
                continue;
            };
            if !parsed.diagnostics.is_empty() {
                continue;
            }
            let getter = self.expression(&statement.expression);
            self.store_named(getters, exported, getter);
        }
        let registry = self.registry();
        let table = self.emit(
            Type::Object(None),
            Op::PropertyLoad {
                object: registry,
                key: PropertyKey::new("g"),
            },
        );
        self.store_indexed(table, index as usize, getters);
    }

    /// `import.meta`: the module's own null-prototype object, made when its init starts.
    pub(super) fn import_meta(&mut self, at: u32) -> ValueId {
        if self.module_index.is_none() {
            self.note("import.meta outside a module", at);
            return self.placeholder();
        }
        let slot = self.slot(IMPORT_META);
        self.read(slot)
    }

    /// Makes the module's `import.meta` object, in the init's prologue.
    pub(super) fn make_import_meta(&mut self) {
        let shape = crisol_value::Shapes::new().root();
        let meta = self.emit(Type::Object(None), Op::CreateObject { shape });
        let null = self.emit(Type::Null, Op::Const(Constant::Null));
        self.emit_effect(Op::SetPrototype {
            object: meta,
            prototype: null,
        });
        let slot = self.declare(IMPORT_META);
        self.write(slot, meta);
    }
}

/// Lowers a **script** that calls `import()` (D-411): function 0 is the script, exactly as
/// [`super::lower`] makes it — sloppy unless it says otherwise, `this` the global object, its
/// top-level `var`s and functions global bindings — preceded by the dynamic driver, and every module
/// its `import()` can reach is compiled as a lazy module.
///
/// # Errors
///
/// [`ParseFailed`] when the script does not parse or fails an early error. A module it imports that
/// cannot load does not fail the build: its `import()` rejects.
pub fn lower_script_graph(path: &Path, source: &str) -> Result<Lowered, ParseFailed> {
    let allocator = Allocator::default();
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
    let regex_errors = super::regex_diagnostics(&parsed.program);
    if !regex_errors.is_empty() {
        return Err(ParseFailed {
            errors: regex_errors,
        });
    }
    let early = crate::early::early_errors(&parsed.program, crate::early::Unit::Script);
    if !early.is_empty() {
        return Err(ParseFailed { errors: early });
    }
    let scan = scan_program(&parsed.program, source);
    let directory = path
        .canonicalize()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let mut graph = Graph::new();
    let known = graph.known_table(&directory, Vec::new(), &scan.dynamics);
    graph.discover();
    graph.link();

    let mut lowering = Lowering::new("crisol_program");
    lowering.strict = true;
    let init_ids = lowering
        .lower_graph_modules(&mut graph)
        .map_err(|error| ParseFailed {
            errors: vec![error.to_string()],
        })?;
    lowering.build_dynamic_driver(&graph, &init_ids, Some(&known));
    lowering.script_importer = u32::try_from(graph.len()).ok();
    lowering.strict = super::has_use_strict(&parsed.program.directives);
    lowering.shared = crate::escape::shared_variables(&parsed.program);
    lowering.script_globals = crate::escape::observes_global_object(&parsed.program);
    lowering.program(&parsed.program);
    lowering.finish_checked()
}

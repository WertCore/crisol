//! oxc wrapper, module resolution, module graph.
//!
//! Scheduled for **M10**. See `ROADMAP.md` and `STATE.md` for the current position.

#![doc(html_root_url = "https://docs.rs/crisol-frontend/0.0.0")]

mod early;
mod escape;
mod graph;
mod loader;
mod lower;

pub use graph::{ModuleGraph, ModuleId};
pub use loader::{Loader, Request, Unresolved};
pub use lower::{
    DirectEval, DynamicFunctionKind, Lowered, ModuleError, ParseFailed, Unsupported,
    begin_run_time_compilation, directive_prologue_end, lower, lower_dynamic_function,
    lower_dynamic_function_with, lower_eval, lower_eval_direct, lower_eval_escaped,
    lower_indirect_eval, lower_module_namespace, lower_modules, lower_program, lower_script,
    lower_script_graph, refuse_top_level_return, uses_dynamic_import,
};

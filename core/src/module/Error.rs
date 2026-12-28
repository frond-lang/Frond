//! Cache entries and error types for module loading.

use bumpalo::Bump;
use rustc_hash::FxHashSet;

use crate::ast::Ast::Module;

/// A loaded module entry.
///
/// Owns the bump arena and source string backing the AST. The AST uses an
/// internal `'static` lifetime, but `module_ref` shortens it to the borrow of
/// this owner so callers cannot retain AST strings after the module is dropped.
pub struct LoadedModule {
    /// Kept first so the AST is dropped before the storage it borrows.
    module: Module<'static>,
    /// Owning arena for parser-created strings referenced by `module`.
    _arena: Box<Bump>,
    /// Owning source string — the original source code. Token lexemes in `module`
    /// point into this string.
    _source: Box<str>,
    /// Public symbols exported by the module (names of `pub fun` / `pub type` / `pub val`).
    pub exports: FxHashSet<String>,
}

impl LoadedModule {
    /// Creates an owner for an AST whose string references point into `arena`
    /// or `source`.
    ///
    /// # Safety
    /// Every borrowed string stored anywhere in `module` must point into these
    /// allocations, which must stay alive until after `module` is dropped.
    pub(crate) unsafe fn from_parts(
        module: Module<'static>,
        arena: Box<Bump>,
        source: Box<str>,
        exports: FxHashSet<String>,
    ) -> Self {
        Self {
            module,
            _arena: arena,
            _source: source,
            exports,
        }
    }

    /// Borrows the AST for no longer than the owner borrow.
    pub(crate) fn module_ref<'a>(&'a self) -> &'a Module<'a> {
        // SAFETY: `module` was built from `_arena` and `_source`, both of which
        // remain allocated for the entire borrow of `self`. Their Box pointees
        // do not move when LoadedModule moves. The returned inner lifetime is
        // shortened to that same borrow, preventing references from escaping.
        unsafe { std::mem::transmute::<&Module<'static>, &'a Module<'a>>(&self.module) }
    }
}

/// Reasons for module loading failures.
///
/// All loading failures (module not found / parse failed) are recorded structurally
/// in `ModuleLoader::load_errors` and reported by the caller, preventing silent error
/// swallowing that would trigger cascading sema false positives.
#[derive(Debug, Clone)]
pub enum LoadError {
    /// Module path not found (neither the stdlib embed table nor filesystem search paths matched).
    ModuleNotFound { path: String },
    /// Module source parsing failed (fatal parse error, AST unavailable).
    ParseFailed {
        path: String,
        line: u32,
        column: u32,
        message: String,
    },
    /// Circular import detected (A imports B, B imports A).
    CircularImport { path: String },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ModuleNotFound { path } => write!(f, "module not found: {path}"),
            Self::ParseFailed {
                path,
                line,
                column,
                message,
            } => write!(f, "parse failed in {path} at {line}:{column}: {message}"),
            Self::CircularImport { path } => write!(f, "circular import detected: {path}"),
        }
    }
}

#![allow(non_snake_case)]
//! ModuleLoader — the unified module loader.
//!
//! Merges loading logic for stdlib and user modules:
//! - builtin raw modules and default-visible standard modules are preloaded at initialization
//! - other std/user modules are loaded on demand via `resolve_and_load` when an `ImportDecl` is encountered
//! - a module cache avoids redundant parse/check work
//!
//! ## Lifetime strategy
//!
//! `LoadedModule` owns the bump arena and source string backing each AST. It exposes the AST
//! only with a borrow tied to the owner, so source slices and arena strings cannot outlive it.
//!
//! ## Module path conventions
//!
//! `import std.io.File` → module_path = ["std", "io", "File"]
//! → resolves to the file path "std/io/File.frond"
//! → first checks the stdlib embed table, then the filesystem search paths
//!
//! ## File organization
//!
//! - [`StdlibEmbed`]: stdlib source embed table (BUILTIN_FILES / STD_FILES) and lookups
//! - [`LoadError`]: the module cache entry `LoadedModule` and the load error types
//! - [`Loader`]: the `ModuleLoader` itself (cache, search paths, transitive dependency loading)

pub mod Error;
pub mod Loader;
pub mod StdlibEmbed;

pub use Loader::{collect_imports, ModuleLoader};
pub use StdlibEmbed::{find, BUILTIN_FILES, STD_FILES, StdlibFile};

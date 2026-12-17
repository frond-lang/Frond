#![allow(non_snake_case)]
//! ffi — Foreign Function Interface modules.
//!
//! The host build pairs declaration-only Raw functions with implementations
//! in core/src/ffi/host. Symbols resolves the resulting registry at runtime.
//! The native backend binds its own primitives independently.
//!
//! Aggregates:
//! - [`Abi`]: C ABI dynamic invoker (trampoline table, architecture-independent)
//! - [`ExternC`]: `@extern("C")` AST extractor + C source generation
//! - [`Gen`]: shared type mapping + C code generation (shared by build.rs and ExternC.rs)
//! - [`Marshal`]: Value ↔ C ABI bidirectional conversion
//! - [`Symbols`]: stdlib C symbol address cache (dlsym self-lookup)

pub mod Abi;
pub mod ExternC;
pub mod Gen;
pub mod Marshal;
pub mod Symbols;

/// Attribute name constants (single source of truth).
pub const ATTR_EXTERN: &str = "extern";
pub const ATTR_C_INCLUDE: &str = "c_include";
/// `@internal` is a reserved attribute marking "language-implementation internal
/// modules". Writing it in user code raises an error; stdlib modules under the
/// `builtin/` path are authorized by path and need no explicit annotation.
pub const ATTR_INTERNAL: &str = "internal";

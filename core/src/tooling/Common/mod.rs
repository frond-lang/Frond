#![allow(non_snake_case)]
//! Common — shared types and pipeline for tooling subcommands.
//!
//! Aggregates two submodules:
//! - [`Diagnostic`]: diagnostic types (Severity / Category / Range / Diagnostic / Suggestion)
//! - [`Pipeline`]: shared compile pipeline (parse / sema / incremental) used by LSP, lint, and CLI

pub mod Diagnostic;
pub mod Pipeline;

pub use Diagnostic::{expr_range, stmt_range, Category, Pos, Range, Severity, Suggestion};
pub use Pipeline::{ParseResult, SemaIncrementalOutcome, SemaOutcome};

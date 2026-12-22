#![allow(non_snake_case)]
//! Lint — rule-based static analysis with configurable severity.
//!
//! Aggregates three submodules:
//! - [`Registry`]: rule registry + lint config (RuleRegistry / LintConfig)
//! - [`Rules`]: lint rule implementations by category (Correctness / Style / Perf / Idioms)
//! - [`Report`]: report formatting (text / JSON)

pub mod Registry;
pub mod Rules;
pub mod Report;

pub use Registry::{RuleRegistry, LintConfig};

use std::fs;
use bumpalo::Bump;
use crate::tooling::Common::Pipeline;
use crate::tooling::Common::Diagnostic::{Diagnostic, Severity, Category, Range};
use crate::pass::Analyzer;

/// Lint a single file: parse → sema → analyze → run rules.
/// Never exits; returns all diagnostics collected.
pub fn lint_file(path: &str, config: &LintConfig) -> Vec<Diagnostic> {
    let source = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            return vec![Diagnostic {
                severity: Severity::Error,
                code: "IO",
                category: Category::Correctness,
                message: format!("cannot read file: {}", e),
                range: Range::default(),
                source_file: path.to_string(),
                suggestion: None,
            }];
        }
    };

    lint_source(path, &source, config)
}

pub fn lint_source(path: &str, source: &str, config: &LintConfig) -> Vec<Diagnostic> {
    let arena = Bump::new();
    let parse_result = Pipeline::parse_entry_module_lsp(&arena, source, path);
    let mut all_diag = parse_result.diagnostics;

    let (loader, std_keys, dep_keys) = Pipeline::load_all_modules(&parse_result.module, path, None);
    if loader.has_load_errors() {
        all_diag.extend(Pipeline::load_diagnostics(&loader, path));
        return all_diag;
    }

    let module = &parse_result.module;
    let (_, sema, diagnostics) = Pipeline::check_modules(&loader, &std_keys, &dep_keys, module, path);
    all_diag.extend(diagnostics);
    let analysis = Analyzer::analyze(module, &module.arena, &sema);
    all_diag.extend(RuleRegistry::new().run_all(module, &module.arena, &sema, Some(&analysis), config));
    all_diag
}

//! Pipeline: shared parse/load/sema entry points for CLI and tooling.
//!
//! The CLI wrappers report diagnostics and exit on error. Tooling uses the
//! same loading and semantic passes with structured diagnostics.

use std::process;

use bumpalo::Bump;
use rustc_hash::FxHashSet;

use crate::ast::Ast::Module;
use crate::ast::Parser::{ErrorCollector, Lexer, Parser, Token, TokenCollector};
use crate::module::{Error::LoadError, ModuleLoader};
use crate::sema::Inference::InferContext;
use crate::sema::Sema::{populate_module, SemaResult, TypeArena};

// A relative user entry can spell a logical std key. Require the embedded
// source as well, as the debug entry path does for absolute paths.
fn entry_identity<'a>(arena: &'a Bump, filename: &'a str, source: &str) -> &'a str {
    if (filename.starts_with("builtin/") || filename.starts_with("std/"))
        && crate::module::StdlibEmbed::find(filename) != Some(source)
    {
        return arena.alloc_str(&format!("./{filename}"));
    }
    filename
}

/// Parses the entry module. The arena must remain valid for the lifetime of the returned `Module`.
pub fn parse_entry_module_or_exit<'a>(
    arena: &'a Bump,
    source: &'a str,
    filename: &'a str,
) -> Module<'a> {
    let mut lexer = Lexer::new(source);
    let mut sink = TokenCollector::new();
    lexer.tokenize_into(&mut sink);
    let tokens: Vec<Token<'_>> = sink.into_tokens();
    let mut parser = Parser::new(tokens, arena, ErrorCollector::new());

    let module = match parser.parse_module(entry_identity(arena, filename, source)) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("{}:{}:{}: parse error: {}", filename, err.line, err.column, err.message);
            process::exit(1);
        }
    };
    for err in parser.errors() {
        eprintln!("Warning: {}:{}:{}: {}", filename, err.line, err.column, err.message);
    }
    module
}

/// Loads all modules (builtin + std + user dependencies), returning (loader, std_keys, dep_keys).
/// The directory containing the entry file is added as a search path to resolve user modules (e.g. Math/Geometry.frond).
pub fn load_all_modules_or_exit(
    entry_module: &Module,
    entry_path: &str,
) -> (ModuleLoader, Vec<String>, Vec<String>) {
    let loaded = load_all_modules(entry_module, entry_path, None);
    if loaded.0.has_load_errors() {
        for err in loaded.0.load_errors() {
            eprintln!("error: {err}");
        }
        process::exit(1);
    }
    loaded
}

pub(crate) fn load_all_modules(
    entry_module: &Module,
    entry_path: &str,
    workspace: Option<&std::path::Path>,
) -> (ModuleLoader, Vec<String>, Vec<String>) {
    let mut loader = ModuleLoader::new();
    if let Some(src_dir) = std::path::Path::new(entry_path).parent() {
        loader.add_search_path(src_dir);
    }
    if let Some(root) = workspace {
        loader.add_search_path(root);
    }
    // The standard manifests are checked exactly once. Imports add names
    // to the caller, including when a directory also lists a prelude module.
    let mut dep_keys = loader.load_transitive_imports(entry_module);
    dep_keys.retain(|key| !key.starts_with("std/") && !key.starts_with("builtin/"));

    let std_keys: Vec<String> = crate::module::STD_FILES
        .iter()
        .map(|(p, _)| p.to_string())
        .collect();
    for key in &std_keys {
        let parts: Vec<&str> = key.strip_suffix(".frond").unwrap().split('/').collect();
        let _ = loader.resolve_and_load(&parts);
    }

    (loader, std_keys, dep_keys)
}

/// Build the same declarations and environment layers for batch and incremental checking.
fn sema_prepipeline<'m>(
    ctx: &mut InferContext,
    loader: &'m ModuleLoader,
    std_keys: &[String],
    dep_keys: &[String],
    entry_module: Option<&'m Module<'m>>,
) -> (crate::sema::Sema::EnvId, crate::sema::Sema::EnvId, Vec<&'m Module<'m>>) {
    ctx.reset_state();
    let root_env = ctx.sema_result.env.root();
    ctx.register_builtins(root_env);

    // Bug #103 layering: std declarations live on a dedicated layer whose
    // parent is root_env (see run_sema_pipeline_or_exit's check loop for the
    // full rationale; the LSP copy had regressed to flat root_env).
    let std_env = ctx.sema_result.module_envs.get("std.layer").copied()
        .unwrap_or_else(|| ctx.sema_result.env.child(root_env));
    ctx.sema_result
        .module_envs
        .insert("std.layer".to_string(), std_env);

    let module_logical_paths: Vec<String> = loader
        .loaded_keys()
        .iter()
        .filter_map(|k| k.strip_suffix(".frond").map(|s| s.replace('/', ".")))
        .collect();
    ctx.register_module_aliases(root_env, std_env, &module_logical_paths);
    ctx.sema_result.user_module_paths = module_logical_paths
        .iter()
        .filter(|p| !(p.as_str() == "std" || p.starts_with("std.") || p.starts_with("builtin.")))
        .cloned()
        .collect();

    // Builtin modules keep the original order (predeclare BEFORE populate):
    // builtin method-signature registration hangs off the predeclare pass.
    for (_, m) in loader.builtin_modules() {
        ctx.predeclare_declarations(m, root_env);
    }

    // all_modules (builtin + std + dep + ENTRY — the LSP copy used to
    // populate the entry against a list that did not contain it).
    let mut all_modules: Vec<&Module> = Vec::new();
    for (_, m) in loader.builtin_modules() {
        all_modules.push(m);
    }
    for key in std_keys {
        if let Some(m) = loader.get_module_by_key(key) {
            all_modules.push(m);
        }
    }
    for k in dep_keys {
        if let Some(m) = loader.get_module_by_key(k) {
            all_modules.push(m);
        }
    }
    all_modules.extend(entry_module);

    // POPULATE FIRST (std/dep/entry): fill every module's definition tables
    // BEFORE the predeclare rounds — predeclared ctor VALUE bindings built
    // against an empty type table minted BARE placeholder field types that
    // first-wins env defines kept alive through check ("cannot pass 'A.TK'
    // where 'TK' is expected"). populate_module sets its own module context
    // and is idempotent.
    for m in all_modules.iter() {
        populate_module(ctx.arena, ctx.sema_result, m, &all_modules);
    }

    // predeclare (std + dep): AFTER populate so ctor VALUE bindings resolve
    // field types against the full type table. Idempotent with the
    // check-time predeclare inside check_module_with_env.
    for key in std_keys {
        if let Some(m) = loader.get_module_by_key(key) {
            let logical = key
                .strip_suffix(".frond")
                .map(|s| s.replace('/', "."))
                .unwrap_or_default();
            ctx.predeclare_declarations_with_origin(m, std_env, Some(&logical));
        }
    }
    for k in dep_keys {
        if let Some(m) = loader.get_module_by_key(k) {
            ctx.predeclare_declarations(m, root_env);
        }
    }

    (root_env, std_env, all_modules)
}

pub fn run_sema_pipeline_or_exit(
    loader: &ModuleLoader,
    std_keys: &[String],
    dep_keys: &[String],
    entry_module: &Module,
    entry_filename: &str,
) -> (TypeArena, SemaResult) {
    let (type_arena, sema_result, diagnostics) =
        check_modules(loader, std_keys, dep_keys, entry_module, entry_filename);
    for diag in diagnostics {
        let prefix = if diag.severity == Severity::Warning { "warning: " } else { "" };
        eprintln!("{}:{}:{}: {prefix}{}", diag.source_file, diag.range.start.line,
            diag.range.start.col, diag.message);
    }
    if !sema_result.errors.is_empty() { process::exit(1); }
    (type_arena, sema_result)
}

// ==================== LSP/lint variant (return error, never exit) ====================

use crate::ast::Ast::Span;
use crate::ast::Parser::ParseError;
use crate::tooling::Common::Diagnostic::{Diagnostic, Range, Severity, Category};

/// LSP parse result: always returns module (error-recovered) + diagnostics.
pub struct ParseResult<'a> {
    pub module: Module<'a>,
    pub diagnostics: Vec<Diagnostic>,
}

fn parse_error_to_diagnostic(err: &ParseError, filename: &str, severity: Severity) -> Diagnostic {
    Diagnostic {
        severity,
        code: "PARSE",
        category: Category::Correctness,
        message: err.message.clone(),
        range: Range::from_span(Span::new(err.line, err.column)),
        source_file: filename.to_string(),
        suggestion: None,
    }
}

/// LSP-safe parse: never exits, returns module + diagnostics.
/// On hard parse error, returns a minimal empty module + error diagnostic.
pub fn parse_entry_module_lsp<'a>(
    arena: &'a Bump,
    source: &'a str,
    filename: &'a str,
) -> ParseResult<'a> {
    let mut lexer = Lexer::new(source);
    let mut sink = TokenCollector::new();
    lexer.tokenize_into(&mut sink);
    let tokens: Vec<Token<'_>> = sink.into_tokens();
    let mut parser = Parser::new(tokens, arena, ErrorCollector::new());

    let mut diagnostics = Vec::new();

    let module = match parser.parse_module(entry_identity(arena, filename, source)) {
        Ok(m) => m,
        Err(err) => {
            diagnostics.push(parse_error_to_diagnostic(&err, filename, Severity::Error));
            // Return an empty module so callers can still proceed.
            Module {
                name: filename,
                source_path: Some(filename),
                arena: crate::ast::Ast::AstArena::new(),
                declarations: Vec::new(),
            }
        }
    };

    // Collect parser warnings as Warning diagnostics
    for err in parser.errors() {
        diagnostics.push(parse_error_to_diagnostic(err, filename, Severity::Warning));
    }

    ParseResult { module, diagnostics }
}

/// LSP sema result.
pub enum SemaOutcome {
    Ok {
        type_arena: TypeArena,
        sema_result: SemaResult,
        diagnostics: Vec<Diagnostic>,
    },
    Err(Vec<Diagnostic>),
}

fn sema_errors_to_diagnostics(
    errors: &[crate::sema::Sema::SemaError],
    filename: &str,
    severity: Severity,
) -> Vec<Diagnostic> {
    errors
        .iter()
        .map(|err| Diagnostic {
            severity,
            code: "SEMA",
            category: Category::Correctness,
            message: err.message.to_string(),
            range: Range::from_span(Span::new(err.line, err.column)),
            source_file: err.file_path.as_deref().unwrap_or(filename).to_string(),
            suggestion: None,
        })
        .collect()
}

/// Check the modules in declaration order and retain a snapshot even with diagnostics.
pub fn run_sema_pipeline_lsp(
    loader: &ModuleLoader,
    std_keys: &[String],
    dep_keys: &[String],
    entry_module: &Module,
    entry_filename: &str,
) -> SemaOutcome {
    let (type_arena, sema_result, diagnostics) =
        check_modules(loader, std_keys, dep_keys, entry_module, entry_filename);
    SemaOutcome::Ok { type_arena, sema_result, diagnostics }
}

pub(crate) fn check_modules(
    loader: &ModuleLoader,
    std_keys: &[String],
    dep_keys: &[String],
    entry_module: &Module,
    entry_filename: &str,
) -> (TypeArena, SemaResult, Vec<Diagnostic>) {
    let mut type_arena = TypeArena::new();
    let mut sema_result = SemaResult::new();
    let mut ctx = InferContext::new(&mut type_arena, &mut sema_result);
    let (root_env, std_env, all_modules) =
        sema_prepipeline(&mut ctx, loader, std_keys, dep_keys, Some(entry_module));
    let checks = loader.builtin_modules().map(|(p, m)| (p, m, root_env))
        .chain(std_keys.iter().filter_map(|k| Some((k.as_str(), loader.get_module_by_key(k)?, std_env))))
        .chain(dep_keys.iter().filter_map(|k| Some((k.as_str(), loader.get_module_by_key(k)?, root_env))))
        .chain(std::iter::once((entry_filename, entry_module, root_env)));
    let mut diagnostics = Vec::new();
    let (mut errors, mut warnings) = (0, 0);
    for (path, module, env) in checks {
        ctx.check_module_with_env(module, env, &all_modules);
        diagnostics.extend(sema_errors_to_diagnostics(&ctx.sema_result.errors[errors..], path, Severity::Error));
        diagnostics.extend(sema_errors_to_diagnostics(&ctx.sema_result.warnings[warnings..], path, Severity::Warning));
        errors = ctx.sema_result.errors.len();
        warnings = ctx.sema_result.warnings.len();
    }
    (type_arena, sema_result, diagnostics)
}

pub(crate) fn load_diagnostics(loader: &ModuleLoader, filename: &str) -> Vec<Diagnostic> {
    loader.load_errors().iter().map(|err| {
        let (line, col) = match err {
            LoadError::ParseFailed { line, column, .. } => (*line, *column),
            _ => (1, 1),
        };
        Diagnostic {
            severity: Severity::Error, code: "LOAD", category: Category::Correctness,
            message: err.to_string(), source_file: filename.to_string(),
            range: Range::from_span(Span::new(line, col)), suggestion: None,
        }
    }).collect()
}

// ==================== Incremental sema variant ====================

/// Result of incremental sema recheck.
pub enum SemaIncrementalOutcome {
    /// Incremental recheck succeeded.
    Ok {
        type_arena: TypeArena,
        sema_result: SemaResult,
        diagnostics: Vec<Diagnostic>,
        /// Modules that were rechecked.
        rechecked: FxHashSet<String>,
    },
    /// Cannot increment — caller should fall back to full sema.
    NeedsFull,
    /// Sema errors (non-recoverable).
    Err(Vec<Diagnostic>),
}

/// Check if a module key refers to a builtin module.
fn is_builtin_module(key: &str) -> bool {
    crate::module::StdlibEmbed::is_default(key)
}

/// Check if incremental sema is possible for the given dirty closure.
fn can_increment(loader: &ModuleLoader, dirty: &FxHashSet<String>) -> bool {
    // 1. dirty includes builtin module — cannot increment
    if dirty.iter().any(|m| is_builtin_module(m)) {
        return false;
    }
    // 2. dirty closure exceeds 50% of workspace — not worth incremental
    let total = loader.loaded_keys().len();
    if total > 0 && dirty.len() > total / 2 {
        return false;
    }
    true
}

/// Topological sort of dirty modules by import dependency (deps first).
fn topological_sort(
    dirty: &FxHashSet<String>,
    loader: &ModuleLoader,
) -> Vec<String> {
    let mut result = Vec::new();
    let mut visited = FxHashSet::default();
    let mut temp = FxHashSet::default();

    fn visit(
        key: &str,
        dirty: &FxHashSet<String>,
        loader: &ModuleLoader,
        visited: &mut FxHashSet<String>,
        temp: &mut FxHashSet<String>,
        result: &mut Vec<String>,
    ) {
        if !dirty.contains(key) {
            return;
        }
        if visited.contains(key) {
            return;
        }
        if !temp.insert(key.to_string()) {
            return; // cycle — bail
        }

        if let Some(deps) = loader.get_forward_deps(key) {
            for dep in deps {
                visit(dep, dirty, loader, visited, temp, result);
            }
        }
        temp.remove(key);
        visited.insert(key.to_string());
        result.push(key.to_string());
    }

    for key in dirty {
        visit(key, dirty, loader, &mut visited, &mut temp, &mut result);
    }
    result
}

/// Incremental sema recheck: only recheck modules in the dirty closure.
///
/// Reuses sema products from clean modules (via `prev_sema_result`).
/// Falls back to full sema (`NeedsFull`) if increment is not possible.
///
/// Strategy (mirrors `run_sema_pipeline_lsp` but only checks dirty modules):
/// 1. Purge dirty modules' old sema products.
/// 2. Construct `InferContext` from existing arena/sema_result (preserves clean modules' products).
/// 3. Restore env: register builtins, module aliases, predeclare + populate ALL modules.
/// 4. Check only dirty modules in topological order (deps first).
pub fn run_sema_incremental(
    loader: &ModuleLoader,
    dirty_closure: &FxHashSet<String>,
    prev_type_arena: &mut TypeArena,
    prev_sema_result: &mut SemaResult,
) -> SemaIncrementalOutcome {
    // 1. Check incrementability
    if !can_increment(loader, dirty_closure) {
        return SemaIncrementalOutcome::NeedsFull;
    }

    // 2. Purge dirty modules' old sema products
    for m in dirty_closure {
        prev_sema_result.purge_module(m);
    }

    // 3. Construct InferContext from existing state (preserves clean modules' sema products)
    let mut prev_err = prev_sema_result.errors.len();
    let mut prev_warn = prev_sema_result.warnings.len();
    let mut ctx = InferContext::from_existing(prev_type_arena, prev_sema_result);
    let std_keys: Vec<_> = crate::module::STD_FILES.iter().map(|(p, _)| p.to_string()).collect();
    let mut dep_keys: Vec<_> = loader.loaded_keys().into_iter()
        .filter(|k| !is_builtin_module(k) && !std_keys.contains(k)).collect();
    dep_keys.sort();
    let (root_env, std_env, all_modules) =
        sema_prepipeline(&mut ctx, loader, &std_keys, &dep_keys, None);

    // 7. Check dirty modules in topological order (deps first).
    let ordered = topological_sort(dirty_closure, loader);
    let mut diagnostics = Vec::new();
    for key in &ordered {
        if let Some(m) = loader.get_module_by_key(key) {
            let env = if std_keys.contains(key) { std_env } else { root_env };
            ctx.check_module_with_env(m, env, &all_modules);
            diagnostics.extend(sema_errors_to_diagnostics(
                &ctx.sema_result.errors[prev_err..],
                key,
                Severity::Error,
            ));
            diagnostics.extend(sema_errors_to_diagnostics(
                &ctx.sema_result.warnings[prev_warn..],
                key,
                Severity::Warning,
            ));
            prev_err = ctx.sema_result.errors.len();
            prev_warn = ctx.sema_result.warnings.len();
        }
    }

    // 8. Release borrows and return ownership to caller.
    drop(ctx);
    SemaIncrementalOutcome::Ok {
        type_arena: std::mem::take(prev_type_arena),
        sema_result: std::mem::take(prev_sema_result),
        diagnostics,
        rechecked: dirty_closure.clone(),
    }
}

#[cfg(test)]
mod pair_diagnostics {
    use super::*;

    fn check(source: &str, dependency: &str) -> Vec<(String, u32, u32, String)> {
        let arena = Bump::new();
        let entry = "Main.frond";
        let parsed = parse_entry_module_lsp(&arena, source, entry);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (mut loader, std, mut deps) = load_all_modules(&parsed.module, entry, None);
        assert!(loader.replace_module("Other.frond", dependency));
        deps.push("Other.frond".into());
        let (_, _, diagnostics) = check_modules(&loader, &std, &deps, &parsed.module, entry);
        let mut errors: Vec<_> = diagnostics.into_iter()
            .filter(|d| d.severity == Severity::Error)
            .map(|d| (d.source_file, d.range.start.line, d.range.start.col, d.message))
            .collect();
        errors.sort();
        errors
    }

    fn mismatch(file: &str, line: u32, col: u32, kind: &str) -> (String, u32, u32, String) {
        (file.into(), line, col, format!(
            "sync and async overloads of {kind} 'f' must have matching parameter and generic signatures"
        ))
    }

    #[test]
    fn reports_each_pair_once_at_its_second_declaration() {
        let errors = check(
            "type A = A() {
    fun f(x: i32): i32 { x }
    async fun f(x: str): Async<i32> { 1 }
}
type Child(A) = Child()
type Leaf(Child) = Leaf()
trait B {
    async fun f(x: i32): Async<i32>
    fun f(x: str): i32
}
fun main(): void {}",
            "fun f(x: i32): i32 { x }
async fun f(x: str): Async<i32> { 1 }
type C = C() {
    async fun f<T>(x: i32): Async<i32> { x }
    fun f(x: i32): i32 { x }
}",
        );
        assert_eq!(errors, [
            mismatch("Main.frond", 3, 15, "method"),
            mismatch("Main.frond", 9, 9, "trait method"),
            mismatch("Other.frond", 2, 7, "function"),
            mismatch("Other.frond", 5, 9, "method"),
        ]);
    }

    #[test]
    fn checks_new_inherited_pairs_after_substitution() {
        let errors = check(
            "type Base<T> = Base() {
    fun f(x: T): i32 { 1 }
}
type Good(Base<i32>) = Good() {
    async fun f(x: i32): Async<i32> { x }
}
type Bad(Base<i32>) = Bad() {
    async fun f(x: str): Async<i32> { 1 }
}
type Leaf(Bad) = Leaf()
type OtherBase = OtherBase() {
    async fun f(x: str): Async<i32> { 1 }
}
type Both(Base<i32>, OtherBase) = Both()
fun main(): void {}",
            "trait Matching {
    async fun f<T>(x: T): Async<T>
    fun f<T>(value: T): T
}",
        );
        assert_eq!(errors, [
            mismatch("Main.frond", 8, 15, "method"),
            mismatch("Main.frond", 14, 1, "method"),
        ]);
    }
}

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
    if (filename.starts_with("builtin/")
        || filename.starts_with("std/")
        || filename.starts_with("runtime/abi/"))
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
            eprintln!(
                "{}:{}:{}: parse error: {}",
                filename, err.line, err.column, err.message
            );
            process::exit(1);
        }
    };
    for err in parser.errors() {
        eprintln!(
            "Warning: {}:{}:{}: {}",
            filename, err.line, err.column, err.message
        );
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
    dep_keys.retain(|key| {
        !key.starts_with("std/") && !key.starts_with("builtin/") && !key.starts_with("runtime/abi/")
    });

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
) -> (
    crate::sema::Sema::EnvId,
    crate::sema::Sema::EnvId,
    Vec<&'m Module<'m>>,
) {
    ctx.reset_state();
    let root_env = ctx.sema_result.env.root();
    ctx.register_builtins(root_env);

    // Bug #103 layering: std declarations live on a dedicated layer whose
    // parent is root_env (see run_sema_pipeline_or_exit's check loop for the
    // full rationale; the LSP copy had regressed to flat root_env).
    let std_env = ctx
        .sema_result
        .module_envs
        .get("std.layer")
        .copied()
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
        .filter(|p| {
            !(p.as_str() == "std"
                || p.starts_with("std.")
                || p.starts_with("builtin.")
                || p.as_str() == "runtime.abi"
                || p.starts_with("runtime.abi."))
        })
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
        let prefix = if diag.severity == Severity::Warning {
            "warning: "
        } else {
            ""
        };
        eprintln!(
            "{}:{}:{}: {prefix}{}",
            diag.source_file, diag.range.start.line, diag.range.start.col, diag.message
        );
    }
    if !sema_result.errors.is_empty() {
        process::exit(1);
    }
    (type_arena, sema_result)
}

// ==================== LSP/lint variant (return error, never exit) ====================

use crate::ast::Ast::Span;
use crate::ast::Parser::ParseError;
use crate::tooling::Common::Diagnostic::{Category, Diagnostic, Range, Severity};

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

    ParseResult {
        module,
        diagnostics,
    }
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
    SemaOutcome::Ok {
        type_arena,
        sema_result,
        diagnostics,
    }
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
    let checks = loader
        .builtin_modules()
        .map(|(p, m)| (p, m, root_env))
        .chain(
            std_keys
                .iter()
                .filter_map(|k| Some((k.as_str(), loader.get_module_by_key(k)?, std_env))),
        )
        .chain(
            dep_keys
                .iter()
                .filter_map(|k| Some((k.as_str(), loader.get_module_by_key(k)?, root_env))),
        )
        .chain(std::iter::once((entry_filename, entry_module, root_env)));
    let mut diagnostics = Vec::new();
    let (mut errors, mut warnings) = (0, 0);
    for (path, module, env) in checks {
        ctx.check_module_with_env(module, env, &all_modules);
        diagnostics.extend(sema_errors_to_diagnostics(
            &ctx.sema_result.errors[errors..],
            path,
            Severity::Error,
        ));
        diagnostics.extend(sema_errors_to_diagnostics(
            &ctx.sema_result.warnings[warnings..],
            path,
            Severity::Warning,
        ));
        errors = ctx.sema_result.errors.len();
        warnings = ctx.sema_result.warnings.len();
    }
    (type_arena, sema_result, diagnostics)
}

pub(crate) fn load_diagnostics(loader: &ModuleLoader, filename: &str) -> Vec<Diagnostic> {
    loader
        .load_errors()
        .iter()
        .map(|err| {
            let (line, col) = match err {
                LoadError::ParseFailed { line, column, .. } => (*line, *column),
                _ => (1, 1),
            };
            Diagnostic {
                severity: Severity::Error,
                code: "LOAD",
                category: Category::Correctness,
                message: err.to_string(),
                source_file: filename.to_string(),
                range: Range::from_span(Span::new(line, col)),
                suggestion: None,
            }
        })
        .collect()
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
fn topological_sort(dirty: &FxHashSet<String>, loader: &ModuleLoader) -> Vec<String> {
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
    let std_keys: Vec<_> = crate::module::STD_FILES
        .iter()
        .map(|(p, _)| p.to_string())
        .collect();
    let mut dep_keys: Vec<_> = loader
        .loaded_keys()
        .into_iter()
        .filter(|k| !is_builtin_module(k) && !std_keys.contains(k))
        .collect();
    dep_keys.sort();
    let (root_env, std_env, all_modules) =
        sema_prepipeline(&mut ctx, loader, &std_keys, &dep_keys, None);

    // 7. Check dirty modules in topological order (deps first).
    let ordered = topological_sort(dirty_closure, loader);
    let mut diagnostics = Vec::new();
    for key in &ordered {
        if let Some(m) = loader.get_module_by_key(key) {
            let env = if std_keys.contains(key) {
                std_env
            } else {
                root_env
            };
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

    fn check_entry(source: &str) -> Vec<Diagnostic> {
        let arena = Bump::new();
        let entry = "Main.frond";
        let parsed = parse_entry_module_lsp(&arena, source, entry);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (loader, std, deps) = load_all_modules(&parsed.module, entry, None);
        assert!(!loader.has_load_errors(), "{:?}", loader.load_errors());
        let (_, _, diagnostics) = check_modules(&loader, &std, &deps, &parsed.module, entry);
        diagnostics
            .into_iter()
            .filter(|d| d.source_file == entry)
            .collect()
    }

    fn check(source: &str, dependency: &str) -> Vec<(String, u32, u32, String)> {
        let arena = Bump::new();
        let entry = "Main.frond";
        let parsed = parse_entry_module_lsp(&arena, source, entry);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (mut loader, std, mut deps) = load_all_modules(&parsed.module, entry, None);
        assert!(loader.replace_module("Other.frond", dependency));
        deps.push("Other.frond".into());
        let (_, _, diagnostics) = check_modules(&loader, &std, &deps, &parsed.module, entry);
        let mut errors: Vec<_> = diagnostics
            .into_iter()
            .filter(|d| d.severity == Severity::Error)
            .map(|d| {
                (
                    d.source_file,
                    d.range.start.line,
                    d.range.start.col,
                    d.message,
                )
            })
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
        assert_eq!(
            errors,
            [
                mismatch("Main.frond", 3, 15, "method"),
                mismatch("Main.frond", 9, 9, "trait method"),
                mismatch("Other.frond", 2, 7, "function"),
                mismatch("Other.frond", 5, 9, "method"),
            ]
        );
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
        assert_eq!(
            errors,
            [
                mismatch("Main.frond", 8, 15, "method"),
                mismatch("Main.frond", 14, 1, "method"),
            ]
        );
    }

    #[test]
    fn namespace_import_supports_alias_and_type_context() {
        let diagnostics = check_entry(
            "import std.io\n\
             import std.io as filesystem\n\
             import std.io.Path as path_mod\n\
             import std.io.Console.{println}\n\
             fun main(): void {\n\
                 val p: io.Path = io.Path.from(\"x\")\n\
                 val q: io.Path = path_mod.from(\"y\")\n\
                 val r = filesystem.Path.from(\"z\")\n\
                 println(p.to_str() + q.to_str() + r.to_str())\n\
             }",
        );
        let errors: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .map(|d| d.message.as_str())
            .collect();
        assert!(errors.is_empty(), "{errors:#?}");

        let same_name = check_entry(
            "import std.io.Path\n\
             fun main(): void {\n\
                 val p: Path = Path.from(\"same name\")\n\
             }",
        );
        let same_name_errors: Vec<_> = same_name
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .map(|d| d.message.as_str())
            .collect();
        assert!(same_name_errors.is_empty(), "{same_name_errors:#?}");
    }

    #[test]
    fn selective_aliases_are_scoped_to_the_importing_module() {
        let arena = Bump::new();
        let entry = "Main.frond";
        let parsed = parse_entry_module_lsp(
            &arena,
            "import One\n\
             import Two\n\
             fun main(): void { One.run(); Two.run() }",
            entry,
        );
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (mut loader, std, mut deps) = load_all_modules(&parsed.module, entry, None);
        assert!(loader.replace_module(
            "One.frond",
            "import std.io.Console.{println as out}\n\
             pub fun run(): void { out(\"one\") }",
        ));
        assert!(loader.replace_module(
            "Two.frond",
            "import std.io.Console.{println as out}\n\
             pub fun run(): void { out(\"two\") }",
        ));
        deps.clear();
        deps.extend(["One.frond".into(), "Two.frond".into()]);
        let (_, _, diagnostics) = check_modules(&loader, &std, &deps, &parsed.module, entry);
        let errors: Vec<_> = diagnostics
            .into_iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn selective_member_alias_supports_value_and_type_positions() {
        let diagnostics = check_entry(
            "import std.io.Console.{println as out}\n\
             import std.io.{Path as P}\n\
             fun main(): void {\n\
                 val p: P = P.from(\"alias\")\n\
                 out(p.to_str())\n\
             }",
        );
        assert!(
            !diagnostics.iter().any(|d| d.severity == Severity::Error),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn collections_module_and_public_type_share_a_name_by_context() {
        let diagnostics = check_entry(
            "import std.collections.List\n\
             import std.collections.Map\n\
             import std.io.Console.{println}\n\
             fun main(): void {\n\
                 val values: List<i32> = List.from([1, 2])\n\
                 val index: Map<str, i32> = Map.empty()\n\
                 println(values.len() + index.len())\n\
             }",
        );
        assert!(
            !diagnostics.iter().any(|d| d.severity == Severity::Error),
            "{diagnostics:#?}"
        );

        let private_type = check_entry(
            "import std.collections.LinkedList as linked\n\
             import std.io.Console.{println}\n\
             fun main(): void {\n\
                 val values: linked.LinkedList<i32> = linked.empty()\n\
                 println(values.len())\n\
             }",
        );
        assert!(
            private_type.iter().any(|d| {
                d.severity == Severity::Error && d.message.contains("private or not exported")
            }),
            "{private_type:#?}"
        );
    }

    #[test]
    fn importing_std_root_exposes_only_the_std_namespace() {
        let diagnostics = check_entry(
            "import std\n\
             fun main(): void {\n\
                 val p: std.io.Path = std.io.Path.from(\"x\")\n\
             }",
        );
        let errors: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .map(|d| d.message.as_str())
            .collect();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn ordinary_import_does_not_import_members_as_bare_names() {
        let diagnostics = check_entry(
            "import std.io.Console\n\
             fun main(): void { println(\"not imported\") }",
        );
        assert!(
            diagnostics.iter().any(|d| {
                d.severity == Severity::Error
                    && d.message
                        .contains("function 'println' exists in module(s) [std.io.Console]")
            }),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn private_std_member_is_rejected_through_namespace_access() {
        let diagnostics = check_entry(
            "import std.io.Dir\n\
             fun main(): void { Dir.__dir_create(\"x\", false) }",
        );
        assert!(
            diagnostics.iter().any(|d| {
                d.severity == Severity::Error && d.message.contains("private or not exported")
            }),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn duplicate_namespace_import_warns_and_conflicts_error() {
        let duplicate = check_entry(
            "import std.io as io\n\
             import std.io as io\n\
             fun main(): void { val p: io.Path = io.Path.from(\"x\") }",
        );
        assert!(
            duplicate.iter().any(|d| {
                d.severity == Severity::Warning && d.message.contains("imported more than once")
            }),
            "{duplicate:#?}"
        );
        assert!(
            !duplicate.iter().any(|d| d.severity == Severity::Error),
            "{duplicate:#?}"
        );

        let conflict = check_entry(
            "import std.io as same\n\
             import std.net as same\n\
             fun main(): void {}",
        );
        assert!(
            conflict.iter().any(|d| {
                d.severity == Severity::Error && d.message.contains("already refers to")
            }),
            "{conflict:#?}"
        );

        for imports in [
            "import std.io.Path as P\nimport std.io.{Path as P}",
            "import std.io.{Path as P}\nimport std.io.Path as P",
        ] {
            let ds = check_entry(&format!("{imports}\nfun main(): void {{ val p: P = P.from(\"x\") }}"));
            assert_eq!(ds.len(), 1, "{ds:#?}");
            assert_eq!(ds[0].severity, Severity::Warning);
            assert!(ds[0].message.contains("imported more than once"));
        }
        let duplicate_member = check_entry(
            "import std.io.Console.{println as out, println as out}\nfun main(): void {}",
        );
        assert!(duplicate_member.iter().any(|d| d.severity == Severity::Error
            && d.message.contains("imported more than once")), "{duplicate_member:#?}");
    }

    #[test]
    fn selective_aliases_do_not_open_a_namespace_or_leak_private_constructors() {
        let dependency = "pub type Other = Other(pub n: i32)
                          pub type Choice = | Empty | SomeValue(i32)
                          type Private = | Secret
                          fun hidden(): i32 { 13 }
                          pub val number = 7";
        let valid = check(
            "import Other.{SomeValue as Full, Empty as Nil, number as n}
             fun main(): i32 {
                 val choice = Full(n)
                 match choice { Full(value) => value, Nil => 0 }
             }",
            dependency,
        );
        assert!(valid.is_empty(), "{valid:?}");
        for source in [
            "import Other.{Other as Make}\nfun main(): i32 { Make.hidden() }",
            "import Other\nfun main(): void { val value = Secret() }",
            "import Other\nfun main(): void { val value: Other.Choice = Empty }",
            "import Other as pkg\nfun main(): void { val x: Other.Choice = pkg.Empty }",
            "import Other as pkg\nfun main(): void { match pkg.Empty { pkg.Secret => {}, _ => {} } }",
        ] {
            assert!(!check(source, dependency).is_empty(), "accepted {source}");
        }
    }

    #[test]
    fn entry_filename_does_not_reserve_an_import_name() {
        let arena = Bump::new();
        for entry in ["sort.frond", "sort/src/Main.frond"] {
            let parsed = parse_entry_module_lsp(
                &arena,
                "import std.core.sort.Sort.{sort}\nfun main(): void { val a = [2, 1] a.sort() }",
                entry,
            );
            let (loader, std, deps) = load_all_modules(&parsed.module, entry, None);
            let (_, _, diagnostics) = check_modules(&loader, &std, &deps, &parsed.module, entry);
            assert!(!diagnostics.iter().any(|d| d.severity == Severity::Error), "{diagnostics:#?}");
        }
    }

    #[test]
    fn function_overloads_cannot_export_a_private_variant() {
        let errors = check(
            "import Other as o\nfun main(): i32 { o.read().await() }",
            "pub fun read(): i32 { 1 }\nasync fun read(): Async<i32> { 91 }",
        );
        assert!(errors.iter().any(|(file, line, _, message)| {
            file == "Other.frond" && *line == 2 && message.contains("matching visibility")
        }), "{errors:?}");
    }

    #[test]
    fn private_value_cannot_take_over_a_public_constructor() {
        for private in ["fun Coin(n: i32): i32 { 91 }", "val Coin = 91", "var Coin = 91"] {
            for dependency in [
                format!("pub type Coin = Coin(pub n: i32)\n{private}"),
                format!("{private}\npub type Coin = Coin(pub n: i32)"),
            ] {
                let diagnostics = check(
                    "import Other as m\nimport Other.{Coin as Make}\nfun main(): void {}",
                    &dependency,
                );
                assert!(diagnostics.iter().any(|(module, line, _, text)| {
                    module == "Other.frond" && *line == 2 && text.contains("'Coin' conflicts")
                }), "{dependency}: {diagnostics:?}");
            }
        }
    }

    #[test]
    fn explicit_pattern_owner_cannot_be_replaced_by_the_scrutinee() {
        let dependency = "pub type TheirType = | Same(i32) | OtherCase";
        for pattern in ["o.Same(_)", "Selected(_)"] {
            let source = format!(
                "import Other as o
                 import Other.{{Same as Selected}}
                 type Local = | Same(i32) | LocalCase
                 fun f(x: Local): void {{ match x {{ {pattern} => {{}}, _ => {{}} }} }}
                 fun main(): void {{}}"
            );
            let errors = check(&source, dependency);
            assert!(errors.iter().any(|(_, _, _, message)| message.contains("does not belong")),
                "{pattern}: {errors:?}");
        }
    }

    #[test]
    fn module_alias_resolves_user_type_and_module_by_context() {
        let errors = check(
            "import Other as Boxed
             fun main(): i32 { val box: Boxed = Boxed.make() box.n }",
            "pub type Other = Other(pub n: i32)
             pub fun make(): Other { Other(7) }",
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn public_names_cannot_expose_nonpublic_declarations_in_another_context() {
        let dependency = "type Hidden = i32
                          trait Closed {}
                          pub type Choice = | Hidden | Closed
                          pub type Exposed = i32
                          fun Exposed(): i32 { 3 }";
        let valid = check(
            "import Other as o
             import Other.{Exposed as Number}
             fun main(): Number { val item: o.Choice = o.Hidden 1 }",
            dependency,
        );
        assert!(valid.is_empty(), "{valid:?}");
        for (imports, declaration) in [
            ("import Other as o", "fun f(x: o.Hidden): void {}"),
            ("import Other.{Hidden as H}", "fun f(x: H): void {}"),
            ("import Other as o", "trait Child(o.Closed) {}"),
            ("import Other as o", "fun f<T: o.Closed>(x: T): T { x }"),
            ("import Other as o", "fun f(): i32 { o.Exposed() }"),
            ("import Other.{Exposed as E}", "fun f(): i32 { E() }"),
        ] {
            let source = format!("{imports}\n{declaration}\nfun main(): void {{}}");
            let errors = check(&source, dependency);
            assert!(errors.iter().any(|(file, ..)| file == "Main.frond"),
                "accepted {source}: {errors:?}");
        }
    }

    #[test]
    fn constructor_function_values_and_patterns_respect_field_visibility() {
        let dependency = "pub type State = | Ready | Details(id: i32)
                          pub fun state(): State { Details(3) }";
        for body in [
            "val make = o.Details",
            "val make = Create",
            "match o.state() { o.Details(x) => {}, _ => {} }",
            "match o.state() { Create(x) => {}, _ => {} }",
        ] {
            let source = format!(
                "import Other as o\nimport Other.{{Details as Create}}\nfun main(): void {{ {body} }}"
            );
            let errors = check(&source, dependency);
            assert!(errors.iter().any(|(_, _, _, message)| message.contains("private")),
                "accepted {body}: {errors:?}");
        }
    }

    #[test]
    fn type_only_aliases_participate_in_conflict_detection() {
        let dependency = "pub type A = i32\npub type B = str";
        for imports in [
            "import Other.{A as T, B as T}",
            "import Other as T\nimport Other.{A as T}",
            "import Other.{A as T}\nimport Other as T",
            "import Other.{A as T}\ntype T = bool",
            "import Other.{A as Ok}",
        ] {
            let errors = check(&format!("{imports}\nfun main(): void {{}}"), dependency);
            assert!(errors.iter().any(|(_, _, _, message)| {
                message.contains("conflicts") || message.contains("already refers")
            }), "{imports}: {errors:?}");
        }
    }

    #[test]
    fn namespace_types_require_the_imported_prefix_and_the_right_owner() {
        for ty in ["Path", "io.Path", "std.io.Path", "files.Map<str, i32>"] {
            let source = format!(
                "import std.io as files\nfun consume(p: {ty}): void {{}}\nfun main(): void {{}}"
            );
            assert!(check_entry(&source).iter().any(|d| d.severity == Severity::Error),
                "accepted {ty}");
        }
    }

    #[test]
    fn imports_never_resolve_a_module_by_a_sibling_export() {
        let arena = Bump::new();
        let parsed = parse_entry_module_lsp(
            &arena,
            "import std.time.TimeComponents\nfun main(): void {}",
            "Main.frond",
        );
        assert!(parsed.diagnostics.is_empty());
        let (loader, _, _) = load_all_modules(&parsed.module, "Main.frond", None);
        assert!(loader.has_load_errors());
    }

    #[test]
    fn field_types_keep_their_declaration_site_aliases() {
        let arena = Bump::new();
        let entry = "Main.frond";
        let parsed = parse_entry_module_lsp(
            &arena,
            "import Container\nfun main(): i32 { Container.make().item.n }",
            entry,
        );
        let (mut loader, std, mut deps) = load_all_modules(&parsed.module, entry, None);
        assert!(loader.replace_module("Values.frond", "pub type Value = Value(pub n: i32)"));
        assert!(loader.replace_module(
            "Container.frond",
            "import Values.{Value as Element}\n\
             pub type Container = Container(pub item: Element)\n\
             pub fun make(): Container { Container(Element(7)) }",
        ));
        // The loader initially saw a missing Container. Replace its provisional
        // postorder with the complete in-memory dependency order.
        deps.clear();
        deps.extend(["Values.frond".into(), "Container.frond".into()]);
        let (_, _, diagnostics) = check_modules(&loader, &std, &deps, &parsed.module, entry);
        assert!(!diagnostics.iter().any(|d| d.severity == Severity::Error), "{diagnostics:?}");
    }

    #[test]
    fn user_pack_namespace_enforces_public_module_and_member_edges() {
        let root =
            std::env::temp_dir().join(format!("frond-import-boundary-{}", std::process::id()));
        let src = root.join("src");
        let package = src.join("Store");
        std::fs::create_dir_all(&package).expect("create temporary package");
        std::fs::write(package.join("pack.frond"), "pub pack Helper\npub pack Public\n")
            .expect("write package manifest");
        std::fs::write(
            package.join("Helper.frond"),
            "pub type Visible = i32\ntype Hidden = i32\npub fun visible(): i32 { 1 }\nfun hidden(): i32 { 2 }\n",
        )
        .expect("write package module");
        let public_package = package.join("Public");
        std::fs::create_dir_all(&public_package).expect("create nested public package");
        std::fs::write(public_package.join("pack.frond"), "pub pack Leaf\n")
            .expect("write nested public package manifest");
        std::fs::write(
            public_package.join("Leaf.frond"),
            "pub type Visible = i32\npub fun visible(): i32 { 4 }\n",
        )
        .expect("write deeply nested public module");
        let source = "import Store as store\n\
                      fun main(): i32 { store.Helper.visible() }";
        let entry = src.join("Main.frond");
        let entry_name = entry.to_string_lossy().to_string();
        let arena = Bump::new();
        for imports in [
            "import Store.Helper as h\nimport Store as store",
            "import Store as store\nimport Store.Helper as h",
        ] {
            // Loading a child first reads the parent manifest. That must
            // not prevent a later package import from loading its siblings.
            let program = format!(
                "{imports}\nfun main(): i32 {{ h.visible() + store.Public.Leaf.visible() }}"
            );
            let parsed = parse_entry_module_lsp(&arena, &program, &entry_name);
            assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
            let (loader, std, deps) = load_all_modules(&parsed.module, &entry_name, None);
            assert!(!loader.has_load_errors(), "{:?}", loader.load_errors());
            let (_, _, diagnostics) = check_modules(&loader, &std, &deps, &parsed.module, &entry_name);
            assert!(!diagnostics.iter().any(|d| d.severity == Severity::Error),
                "{imports}: {diagnostics:#?}");
        }
        let parsed = parse_entry_module_lsp(&arena, source, &entry_name);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (loader, std, deps) = load_all_modules(&parsed.module, &entry_name, None);
        assert!(!loader.has_load_errors(), "{:?}", loader.load_errors());
        let (_, _, allowed) = check_modules(&loader, &std, &deps, &parsed.module, &entry_name);
        assert!(
            !allowed.iter().any(|d| d.severity == Severity::Error),
            "{allowed:#?}"
        );

        let source = "import Store.Public.Leaf as leaf\n\
                      fun main(): leaf.Visible { leaf.visible() }";
        let parsed = parse_entry_module_lsp(&arena, source, &entry_name);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (loader, std, deps) = load_all_modules(&parsed.module, &entry_name, None);
        assert!(!loader.has_load_errors(), "{:?}", loader.load_errors());
        let (_, _, allowed_nested) =
            check_modules(&loader, &std, &deps, &parsed.module, &entry_name);
        assert!(
            !allowed_nested.iter().any(|d| d.severity == Severity::Error),
            "{allowed_nested:#?}"
        );

        let source = "import Store.Public.Leaf.{Visible as V, visible as show}\n\
                      fun main(): V { show() }";
        let parsed = parse_entry_module_lsp(&arena, source, &entry_name);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (loader, std, deps) = load_all_modules(&parsed.module, &entry_name, None);
        assert!(!loader.has_load_errors(), "{:?}", loader.load_errors());
        let (_, _, allowed_selected) =
            check_modules(&loader, &std, &deps, &parsed.module, &entry_name);
        assert!(
            !allowed_selected.iter().any(|d| d.severity == Severity::Error),
            "{allowed_selected:#?}"
        );

        let source = "import Store as store\n\
                      fun main(): i32 { store.Helper.hidden() }";
        let parsed = parse_entry_module_lsp(&arena, source, &entry_name);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (loader, std, deps) = load_all_modules(&parsed.module, &entry_name, None);
        assert!(!loader.has_load_errors(), "{:?}", loader.load_errors());
        let (_, _, denied) = check_modules(&loader, &std, &deps, &parsed.module, &entry_name);
        assert!(
            denied.iter().any(|d| {
                d.source_file == entry_name
                    && d.severity == Severity::Error
                    && d.message.contains("private or not exported")
            }),
            "{denied:#?}"
        );

        let source = "import Store as store\n\
                      fun main(): store.Helper.Hidden { 2 }";
        let parsed = parse_entry_module_lsp(&arena, source, &entry_name);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (loader, std, deps) = load_all_modules(&parsed.module, &entry_name, None);
        assert!(!loader.has_load_errors(), "{:?}", loader.load_errors());
        let (_, _, denied_type) = check_modules(&loader, &std, &deps, &parsed.module, &entry_name);
        assert!(
            denied_type.iter().any(|d| {
                d.source_file == entry_name
                    && d.severity == Severity::Error
                    && d.message.contains("private or not exported")
            }),
            "{denied_type:#?}"
        );

        let hidden_package = package.join("Hidden");
        std::fs::create_dir_all(&hidden_package).expect("create private intermediate package");
        std::fs::write(hidden_package.join("pack.frond"), "pub pack Leaf\n")
            .expect("write private intermediate package manifest");
        std::fs::write(
            hidden_package.join("Leaf.frond"),
            "pub type Visible = i32\npub fun visible(): i32 { 3 }\n",
        )
        .expect("write nested public module");
        let source = "import Store.Hidden.Leaf as leaf\n\
                      fun main(): i32 { leaf.visible() }";
        let parsed = parse_entry_module_lsp(&arena, source, &entry_name);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (loader, std, deps) = load_all_modules(&parsed.module, &entry_name, None);
        assert!(!loader.has_load_errors(), "{:?}", loader.load_errors());
        let (_, _, denied_nested) = check_modules(&loader, &std, &deps, &parsed.module, &entry_name);
        assert!(
            denied_nested.iter().any(|d| {
                d.source_file == entry_name
                    && d.severity == Severity::Error
                    && (d.message.contains("not publicly exported")
                        || d.message.contains("private or not exported"))
            }),
            "{denied_nested:#?}"
        );
        let source = "import Store.Hidden as hidden\n\
                      fun main(): i32 { hidden.Leaf.visible() }";
        let parsed = parse_entry_module_lsp(&arena, source, &entry_name);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (loader, std, deps) = load_all_modules(&parsed.module, &entry_name, None);
        assert!(!loader.has_load_errors(), "{:?}", loader.load_errors());
        let (_, _, denied_package) = check_modules(&loader, &std, &deps, &parsed.module, &entry_name);
        assert!(
            denied_package.iter().any(|d| {
                d.source_file == entry_name
                    && d.severity == Severity::Error
                    && (d.message.contains("not publicly exported")
                        || d.message.contains("private or not exported"))
            }),
            "{denied_package:#?}"
        );
        let source = "import Store as store\n\
                      fun main(): i32 { store.Hidden.Leaf.visible() }";
        let parsed = parse_entry_module_lsp(&arena, source, &entry_name);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (loader, std, deps) = load_all_modules(&parsed.module, &entry_name, None);
        assert!(!loader.has_load_errors(), "{:?}", loader.load_errors());
        let (_, _, denied_traversal) = check_modules(&loader, &std, &deps, &parsed.module, &entry_name);
        assert!(
            denied_traversal.iter().any(|d| {
                d.source_file == entry_name
                    && d.severity == Severity::Error
                    && d.message.contains("private or not exported")
            }),
            "{denied_traversal:#?}"
        );
        let source = "import Store.Hidden.Leaf as leaf\n\
                      fun main(): leaf.Visible { leaf.visible() }";
        let parsed = parse_entry_module_lsp(&arena, source, &entry_name);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let (loader, std, deps) = load_all_modules(&parsed.module, &entry_name, None);
        assert!(!loader.has_load_errors(), "{:?}", loader.load_errors());
        let (_, _, denied_nested_type) = check_modules(&loader, &std, &deps, &parsed.module, &entry_name);
        assert!(
            denied_nested_type.iter().any(|d| {
                d.source_file == entry_name
                    && d.severity == Severity::Error
                    && d.message.contains("private or not exported")
            }),
            "{denied_nested_type:#?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn constructor_imports_use_only_public_owners_regardless_of_order() {
        let hidden = "type Shield = Shield(pub n: i32)";
        let visible = "pub type Marker = | Shield | Empty";
        let imports = "import Other as o\nimport Other.{Shield as Tag}";
        for dependency in [
            format!("{hidden}\n{visible}"),
            format!("{visible}\n{hidden}"),
        ] {
            let valid = format!(
                "{imports}\nfun main(): i32 {{
                    val a: o.Marker = Tag()
                    val b: o.Marker = o.Shield()
                    match o.Shield {{ Tag => 1, o.Empty => 2 }}
                }}"
            );
            let errors = check(&valid, &dependency);
            assert!(errors.is_empty(), "{errors:?}");
            for invalid in [
                "o.Shield(1)",
                "Tag(1)",
                "match o.Shield { o.Shield(n) => n, o.Empty => 0 }",
                "match o.Shield { Tag(n) => n, o.Empty => 0 }",
            ] {
                let source = format!("{imports}\nfun main(): void {{ val x = {invalid} }}");
                assert!(!check(&source, &dependency).is_empty(), "accepted {source}");
            }
        }
    }

    #[test]
    fn constructor_calls_disambiguate_by_owner_then_arity_through_imports() {
        let dependency = "pub type Empty = | Item | Stop
                          pub type Pair = Item(pub a: i32, pub b: i32)
                          pub type Left = | Both(i32)
                          pub type Right = | Both(i32)";
        let imports = "import Other as o\nimport Other.{Item as Make, Both as Shared}";
        let valid = format!(
            "{imports}\nfun main(): i32 {{
                val pair = o.Item(1, 2)
                val alias = Make(3, 4)
                val tag = Make()
                val left: o.Left = o.Both(5)
                val right: o.Right = Shared(6)
                match pair {{ Make(x, y) => x + y + alias.a }}
            }}"
        );
        let errors = check(&valid, dependency);
        assert!(errors.is_empty(), "{errors:?}");
        for ambiguous in ["o.Both(1)", "Shared(1)"] {
            let source = format!("{imports}\nfun main(): void {{ val x = {ambiguous} }}");
            let errors = check(&source, dependency);
            assert!(
                errors.iter().any(|(_, _, _, message)| message.contains("ambiguous constructor")),
                "{source}: {errors:?}"
            );
        }
    }

    #[test]
    fn record_constructors_and_patterns_obey_field_visibility_across_imports() {
        let dependency = "pub type Open = (pub x: i32, pub y: i32)
                          pub type Locked = (secret: i32, pub visible: i32)
                          pub fun make(): Locked { Locked(1, 2) }";
        let imports = "import Other as rec\nimport Other.{Open as Pair, Locked as Build}";
        let source = format!(
            "{imports}\nfun main(): i32 {{
                val a: rec.Open = rec.Open(1, 2)
                val b: Pair = Pair(3, 4)
                match rec.make() {{ (_, visible) => visible + a.x + b.y }}
            }}"
        );
        let errors = check(&source, dependency);
        assert!(errors.is_empty(), "{errors:?}");
        for invalid in [
            "rec.Locked(1, 2)",
            "Build(1, 2)",
            "rec.make().secret",
            "match rec.make() { (x, _) => x }",
        ] {
            let source = format!("{imports}\nfun main(): void {{ val x = {invalid} }}");
            let errors = check(&source, dependency);
            assert!(
                errors.iter().any(|(_, _, _, message)| message.contains("private")),
                "{source}: {errors:?}"
            );
        }
    }

    #[test]
    fn constructor_import_suggestions_use_the_public_constructor_name() {
        let errors = check(
            "import Other\nfun main(): void { val a = Ready; val b = Hidden }",
            "pub type State = | Ready | Waiting\ntype Secret = | Hidden",
        );
        assert!(
            errors.iter().any(|(_, _, _, msg)| msg.contains("import Other.{Ready}")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|(_, _, _, msg)| {
                msg.contains("constructor 'Hidden' is private") && !msg.contains("import Other")
            }),
            "{errors:?}"
        );
    }

    #[test]
    fn module_alias_call_checks_the_actual_constructor_owner() {
        let source = "import Other as Make\nfun main(): i32 { Make(7).n }";
        let valid = check(source, "pub type Wrapped = Other(pub n: i32)");
        assert!(valid.is_empty(), "{valid:?}");
        let private = check(
            "import Other as Make\nfun main(): void { val x = Make(7) }",
            "pub type Wrapped = Other(n: i32)",
        );
        assert!(
            private.iter().any(|(_, _, _, message)| message.contains("has private fields")),
            "{private:?}"
        );
    }
}

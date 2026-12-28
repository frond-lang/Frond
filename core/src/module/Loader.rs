//! Module loader core: module cache, search paths, and transitive dependency loading.
//!
//! Merges the stdlib embed table and the filesystem as two backends, transparently to the caller.
//! Compiler Raw and prelude modules are preloaded in `new()`.

use bumpalo::Bump;
use rustc_hash::{FxHashMap, FxHashSet};
use std::path::PathBuf;

use crate::ast::Ast::{Decl, ImportItem, Module, Visibility};
use crate::ast::Parser::{ErrorCollector, Lexer, ParseError, Parser, Token, TokenCollector};

use super::Error::{LoadError, LoadedModule};
use super::StdlibEmbed::{defaults, find};

/// The unified module loader.
///
/// Merges the stdlib embed table and the filesystem as two backends, transparently to the caller.
/// Raw and prelude modules are preloaded in `new()`.
pub struct ModuleLoader {
    /// Module cache: relative path (e.g. `"std/io/File.frond"`) → `LoadedModule`.
    modules: FxHashMap<String, LoadedModule>,
    /// Filesystem search paths for user modules.
    search_paths: Vec<PathBuf>,
    /// Load failure records (module not found / parse failed), in occurrence order.
    load_errors: Vec<LoadError>,
    /// Set of paths already attempted but failed, to avoid recording duplicate errors for the same path.
    failed_paths: FxHashSet<String>,
    /// Forward import graph: module_key -> directly imported module_keys
    forward_deps: FxHashMap<String, FxHashSet<String>>,
    /// Reverse import graph: module_key -> modules that directly import it
    reverse_deps: FxHashMap<String, FxHashSet<String>>,
}

impl ModuleLoader {
    /// Creates a new loader and preloads the default modules.
    pub fn new() -> Self {
        let mut loader = Self {
            modules: FxHashMap::default(),
            search_paths: Vec::new(),
            load_errors: Vec::new(),
            failed_paths: FxHashSet::default(),
            forward_deps: FxHashMap::default(),
            reverse_deps: FxHashMap::default(),
        };
        loader.preload_builtins();
        loader
    }

    /// Adds a filesystem search path for user modules.
    pub fn add_search_path(&mut self, path: impl Into<PathBuf>) {
        self.search_paths.push(path.into());
    }

    /// Parse compiler Raw declarations, then the shared prelude in dependency order.
    fn preload_builtins(&mut self) {
        for (path, source) in defaults() {
            match parse_source(path, source) {
                Ok(loaded) => {
                    self.modules.insert(path.to_string(), loaded);
                }
                Err(err) => {
                    self.failed_paths.insert(path.to_string());
                    self.load_errors.push(LoadError::ParseFailed {
                        path: path.to_string(),
                        line: err.line,
                        column: err.column,
                        message: err.message,
                    });
                }
            }
        }
    }

    /// Resolves and loads a module by its path segments.
    ///
    /// `path = ["std", "io", "File"]` → looks up `"std/io/File.frond"`
    /// Lookup order: cache → stdlib embed table → filesystem search paths
    ///
    /// Returns a reference to the loaded `Module`. On load failure (module not found /
    /// parse failed) returns `None`; the failure reason is recorded structurally in
    /// `load_errors` for the caller to report via `load_errors()`.
    pub fn resolve_and_load<'a>(&'a mut self, path: &[&str]) -> Option<&'a Module<'a>> {
        self.resolve_and_load_inner(path, false)
    }

    fn resolve_and_load_inner<'a>(
        &'a mut self,
        path: &[&str],
        allow_compiler_private: bool,
    ) -> Option<&'a Module<'a>> {
        let path_str = module_path_to_file(path);

        if restricted_path(&path_str)
            && !(allow_compiler_private && compiler_private_path(&path_str))
        {
            if self.failed_paths.insert(path_str.clone()) {
                self.load_errors
                    .push(LoadError::ModuleNotFound { path: path_str });
            }
            return None;
        }
        // 1. Check the cache (already successfully loaded)
        if self.modules.contains_key(&path_str) {
            return self.modules.get(&path_str).map(LoadedModule::module_ref);
        }

        // 2. Known-failed path: do not record a duplicate error, just return None
        if self.failed_paths.contains(&path_str) {
            return None;
        }

        // 3. Look up the stdlib embed table
        if let Some(source) = find(&path_str) {
            match parse_source(&path_str, source) {
                Ok(loaded) => {
                    self.modules.insert(path_str.clone(), loaded);
                    return self.modules.get(&path_str).map(LoadedModule::module_ref);
                }
                Err(err) => {
                    self.failed_paths.insert(path_str.clone());
                    self.load_errors.push(LoadError::ParseFailed {
                        path: path_str,
                        line: err.line,
                        column: err.column,
                        message: err.message,
                    });
                    return None;
                }
            }
        }

        // 4. Look up the filesystem (user modules)
        for base in self
            .search_paths
            .iter()
            .filter(|_| !path_str.starts_with("std/"))
        {
            let full = base.join(&path_str);
            if full.exists() {
                match std::fs::read_to_string(&full) {
                    Ok(source) => match parse_source(&path_str, &source) {
                        Ok(loaded) => {
                            self.modules.insert(path_str.clone(), loaded);
                            return self.modules.get(&path_str).map(LoadedModule::module_ref);
                        }
                        Err(err) => {
                            self.failed_paths.insert(path_str.clone());
                            self.load_errors.push(LoadError::ParseFailed {
                                path: path_str,
                                line: err.line,
                                column: err.column,
                                message: err.message,
                            });
                            return None;
                        }
                    },
                    Err(_) => continue,
                }
            }
        }

        let dir_name = path_str.strip_suffix(".frond").unwrap_or(&path_str);

        // 4a-embed. Directory module over the EMBEDDED stdlib table: same shape
        // as the filesystem branch (4b) below, but pack.frond and the submodule
        // files come from StdlibEmbed. Without this, `import std.math` /
        // `import std.core` — a directory holding only pack.frond + submodule
        // files, no DirectoryName.frond — failed with "module not found".
        {
            let pack_path_key = format!("{}/pack.frond", dir_name);
            if let Some(pack_source) = find(&pack_path_key) {
                let pack_loaded = match parse_source(&pack_path_key, pack_source) {
                    Ok(result) => result,
                    Err(err) => {
                        self.failed_paths.insert(path_str.clone());
                        self.load_errors.push(LoadError::ParseFailed {
                            path: path_str,
                            line: err.line,
                            column: err.column,
                            message: err.message,
                        });
                        return None;
                    }
                };
                // Each declared submodule may be a FILE (dir/name.frond) or a
                // NESTED DIRECTORY module (dir/name/pack.frond — std.core's
                // `pub pack types`). Recursing through resolve_and_load covers
                // both with one path: it finds the file directly or re-enters
                // the directory-module branch, and its cache keys line up.
                for sub_name in collect_pack_submodules(pack_loaded.module_ref()) {
                    let sub_cache_key = format!("{}/{}.frond", dir_name, sub_name);
                    if self.modules.contains_key(&sub_cache_key) {
                        continue;
                    }
                    let sub_path = format!("{}/{}", dir_name, sub_name);
                    let segs: Vec<&str> = sub_path.split('/').collect();
                    let _ = self.resolve_and_load_inner(&segs, allow_compiler_private);
                }
                self.modules.insert(path_str.clone(), pack_loaded);
                return self.modules.get(&path_str).map(LoadedModule::module_ref);
            }
        }

        // 4b. Directory module detection: `path` refers not to a file but to a directory (containing pack.frond).
        // e.g. `import Store` → Store.frond does not exist, but Store/pack.frond does.
        // Load pack.frond to obtain submodule declarations, then load each submodule file.
        for base in self
            .search_paths
            .iter()
            .filter(|_| !path_str.starts_with("std/"))
        {
            let pack_file = base.join(dir_name).join("pack.frond");
            if !pack_file.exists() {
                continue;
            }
            let pack_source = match std::fs::read_to_string(&pack_file) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let pack_path_key = format!("{}/pack.frond", dir_name);
            let pack_loaded = match parse_source(&pack_path_key, &pack_source) {
                Ok(result) => result,
                Err(err) => {
                    self.failed_paths.insert(path_str.clone());
                    self.load_errors.push(LoadError::ParseFailed {
                        path: path_str,
                        line: err.line,
                        column: err.column,
                        message: err.message,
                    });
                    return None;
                }
            };
            // Load each submodule declared by the pack. Like the embed branch
            // (4a) above, recursion through resolve_and_load lets a declared
            // submodule be a file OR a nested directory with its own pack.frond.
            for sub_name in collect_pack_submodules(pack_loaded.module_ref()) {
                let sub_cache_key = format!("{}/{}.frond", dir_name, sub_name);
                if self.modules.contains_key(&sub_cache_key) {
                    continue;
                }
                let sub_path = format!("{}/{}", dir_name, sub_name);
                let segs: Vec<&str> = sub_path.split('/').collect();
                let _ = self.resolve_and_load_inner(&segs, allow_compiler_private);
            }
            // Register the pack module as the directory module representative (key is the original path_str, e.g. "Store.frond")
            self.modules.insert(path_str.clone(), pack_loaded);
            return self.modules.get(&path_str).map(LoadedModule::module_ref);
        }

        // A dotted module path never falls back to a sibling declaration.
        self.failed_paths.insert(path_str.clone());
        self.load_errors
            .push(LoadError::ModuleNotFound { path: path_str });
        None
    }

    /// Returns preloaded compiler declarations and prelude in manifest order.
    pub fn builtin_modules<'a>(
        &'a self,
    ) -> impl Iterator<Item = (&'static str, &'a Module<'a>)> + 'a {
        defaults().filter_map(|(path, _)| self.modules.get(*path).map(|m| (*path, m.module_ref())))
    }

    /// Returns all load failure records (module not found / parse failed), in occurrence order.
    ///
    /// The caller should inspect and report these errors before running sema checks, to avoid
    /// a flood of cascading type false positives caused by missing modules that would mask the
    /// real root cause.
    pub fn load_errors(&self) -> &[LoadError] {
        &self.load_errors
    }

    /// Returns whether any load failure has occurred.
    pub fn has_load_errors(&self) -> bool {
        !self.load_errors.is_empty()
    }

    /// Recursively loads all transitive dependencies (imported modules) of `module`.
    ///
    /// Post-order traversal: depended-on modules appear earlier in the return value, so that
    /// when the caller checks modules in the returned order, the definitions of depended-on
    /// modules have already been populated into the `SemaResult`.
    /// compiler-owned modules are preloaded in `new()` and are not included in the return value.
    ///
    /// Returns the module cache keys (in file-path form, e.g. `"std/io/File.frond"`) ordered for checking.
    pub fn load_transitive_imports(&mut self, module: &Module<'_>) -> Vec<String> {
        let mut order: Vec<String> = Vec::new();
        // visited: finalized modules (already registered in `order`)
        let mut visited: FxHashSet<String> = FxHashSet::default();
        // Seeing a manifest for a direct submodule import does not expand
        // its siblings. A later import of the package must still do that.
        let mut manifests = FxHashSet::default();
        // visiting: modules currently on the stack being expanded but not yet finalized; used for cycle detection.
        // Under a circular dependency (A↔B), the second time (A, false) is encountered, visiting.contains(A) hits
        // and we skip it, avoiding infinite expansion. Post-order traversal remains correct for the acyclic parts.
        let mut visiting: FxHashSet<String> = FxHashSet::default();
        // Stack element: (module path segments, whether child dependencies have been collected)
        let mut stack: Vec<(Vec<String>, bool, String)> = collect_imports(module)
            .into_iter()
            .map(|(p, _)| {
                (
                    p.iter().map(|s| s.to_string()).collect::<Vec<String>>(),
                    false,
                    module.name.to_string(),
                )
            })
            .collect();

        while let Some((path_segments, expanded, importer)) = stack.pop() {
            // `std` is a compiler-provided namespace root, not a source file.
            // Its children are already supplied by the embedded std manifest,
            // so importing the root must participate in dependency traversal
            // without trying to resolve a nonexistent `std.frond`.
            if path_segments.len() == 1 && path_segments[0] == "std" {
                continue;
            }
            let path_refs: Vec<&str> = path_segments.iter().map(|s| s.as_str()).collect();
            let key = module_path_to_file(&path_refs);
            let allow_compiler_private = compiler_private_import_allowed(&importer);
            if restricted_path(&key) && !(allow_compiler_private && compiler_private_path(&key)) {
                self.record_restricted_import(&key);
                continue;
            }
            if visited.contains(&key) {
                continue;
            }
            if !expanded {
                // Cycle detection: if `key` is already on the current expansion path, record an error and skip to avoid infinite loops
                if visiting.contains(&key) {
                    self.load_errors
                        .push(LoadError::CircularImport { path: key.clone() });
                    continue;
                }
                visiting.insert(key.clone());
                // First visit: collect child dependency paths (owned), then push self back onto the stack
                let mut child_segs_list: Vec<Vec<String>> = Vec::new();
                let mut child_importer = key.clone();
                if let Some(dep) = self.resolve_and_load_inner(&path_refs, allow_compiler_private) {
                    child_importer = dep.name.to_string();
                    for (child_path, _) in collect_imports(dep) {
                        child_segs_list.push(
                            child_path
                                .iter()
                                .map(|s| s.to_string())
                                .collect::<Vec<String>>(),
                        );
                    }
                    // Directory module: submodules declared in pack.frond must also be added to the check order
                    // e.g. `import Store` → pack.frond declares `pub pack Memory` → submodule path ["Store", "Memory"]
                    for sub_name in collect_pack_submodules(dep) {
                        let mut child_segs: Vec<String> = path_segments.clone();
                        child_segs.push(sub_name.to_string());
                        child_segs_list.push(child_segs);
                    }
                }
                // A direct deep import must still load every enclosing
                // directory package manifest. Those pack files carry the
                // public edges used later by sema, including private parents
                // whose own child declarations must not create a shortcut.
                if path_segments.len() > 1
                    && path_segments[0] != "std"
                    && !restricted_path(&key)
                {
                    for prefix_len in 1..path_segments.len() {
                        let prefix = path_segments[..prefix_len].to_vec();
                        let pack_key = format!("{}.frond", prefix.join("/"));
                        if manifests.contains(&pack_key) || visited.contains(&pack_key)
                            || !self.has_user_pack_manifest(&prefix)
                        {
                            continue;
                        }
                        let prefix_refs: Vec<&str> = prefix.iter().map(String::as_str).collect();
                        if let Some(pack) =
                            self.resolve_and_load_inner(&prefix_refs, allow_compiler_private)
                        {
                            for (child_path, _) in collect_imports(pack) {
                                child_segs_list.push(
                                    child_path.iter().map(|s| s.to_string()).collect(),
                                );
                            }
                            manifests.insert(pack_key.clone());
                            order.push(pack_key);
                        }
                    }
                }
                // Push self back onto the stack (marked expanded); register it into `order` after its children are processed
                stack.push((path_segments, true, importer));
                // Push children onto the stack (LIFO ensures post-order: children are registered into `order` before self)
                for child_segs in child_segs_list {
                    stack.push((child_segs, false, child_importer.clone()));
                }
            } else {
                visiting.remove(&key);
                visited.insert(key.clone());
                if !manifests.contains(&key) {
                    order.push(key);
                }
            }
        }
        // Phase 2: build forward/reverse dependency graphs
        let all_keys: Vec<String> = self.modules.keys().cloned().collect();
        for key in &all_keys {
            if let Some(loaded) = self.modules.get(key) {
                let imports = collect_imports(loaded.module_ref());
                let mut new_deps: FxHashSet<String> = FxHashSet::default();
                for (path, _) in imports {
                    new_deps.insert(module_path_to_file(&path));
                }
                // Remove old reverse_deps edges that are no longer present
                let old_deps = self.forward_deps.get(key).cloned().unwrap_or_default();
                for old in &old_deps {
                    if !new_deps.contains(old) {
                        if let Some(rev) = self.reverse_deps.get_mut(old) {
                            rev.remove(key);
                        }
                    }
                }
                // Add new reverse_deps edges
                for new in &new_deps {
                    if !old_deps.contains(new) {
                        self.reverse_deps
                            .entry(new.clone())
                            .or_default()
                            .insert(key.clone());
                    }
                }
                self.forward_deps.insert(key.clone(), new_deps);
            }
        }
        order
    }

    fn has_user_pack_manifest(&self, path_segments: &[String]) -> bool {
        let dir = path_segments.join("/");
        self.search_paths
            .iter()
            .any(|base| base.join(&dir).join("pack.frond").is_file())
    }

    /// Returns the loaded module by cache key (key is the return value of `module_path_to_file`, e.g. `"std/io/File.frond"`).
    pub fn get_module_by_key<'a>(&'a self, key: &str) -> Option<&'a Module<'a>> {
        self.modules.get(key).map(LoadedModule::module_ref)
    }

    /// Returns the cache keys of all loaded modules (in file-path form, e.g. `"std/io/File.frond"`).
    pub fn loaded_keys(&self) -> Vec<String> {
        self.modules.keys().map(|s| s.to_string()).collect()
    }

    /// Get forward deps for a module (for LSP/testing)
    pub fn get_forward_deps(&self, module_key: &str) -> Option<&FxHashSet<String>> {
        self.forward_deps.get(module_key)
    }

    /// Get reverse deps for a module (for LSP/testing)
    pub fn get_reverse_deps(&self, module_key: &str) -> Option<&FxHashSet<String>> {
        self.reverse_deps.get(module_key)
    }

    /// Compute dirty closure after module M changes (transitive reverse deps).
    /// Returns the set of modules that need sema recheck: M plus all modules
    /// that transitively import M.
    pub fn dirty_closure(&self, changed: &str) -> FxHashSet<String> {
        let mut dirty = FxHashSet::default();
        dirty.insert(changed.to_string());
        let mut frontier = vec![changed.to_string()];
        while let Some(m) = frontier.pop() {
            if let Some(importers) = self.reverse_deps.get(&m) {
                for imp in importers {
                    if dirty.insert(imp.clone()) {
                        frontier.push(imp.clone());
                    }
                }
            }
        }
        dirty
    }

    /// Replace a module's source code and re-parse it.
    /// Used by LSP didChange to update a single module without reloading everything.
    /// Returns true if the module was successfully parsed and cached.
    pub fn replace_module(&mut self, key: &str, source: &str) -> bool {
        if key.starts_with("std/") || key.starts_with("builtin/") || restricted_path(key) {
            return false;
        }
        match parse_source(key, source) {
            Ok(loaded) => {
                let imports = collect_imports(loaded.module_ref());
                // Update dep graph
                let mut new_deps: FxHashSet<String> = FxHashSet::default();
                for (path, _) in imports {
                    new_deps.insert(module_path_to_file(&path));
                }

                // Remove old reverse_deps edges that are no longer present
                let old_deps = self.forward_deps.get(key).cloned().unwrap_or_default();
                for old in &old_deps {
                    if !new_deps.contains(old) {
                        if let Some(rev) = self.reverse_deps.get_mut(old) {
                            rev.remove(key);
                        }
                    }
                }
                // Add new reverse_deps edges
                for new in &new_deps {
                    if !old_deps.contains(new) {
                        self.reverse_deps
                            .entry(new.clone())
                            .or_default()
                            .insert(key.to_string());
                    }
                }
                self.forward_deps.insert(key.to_string(), new_deps);

                // Compute exports and replace in cache.
                // The old LoadedModule (if any) is dropped here, reclaiming its arena and source.
                self.modules.insert(key.to_string(), loaded);
                true
            }
            Err(_) => false,
        }
    }
}

impl Default for ModuleLoader {
    fn default() -> Self {
        Self::new()
    }
}

// ─── Helper functions ──────────────────────────────────────────────

/// Converts module path segments to a file path.
/// `["std", "io", "File"]` → `"std/io/File.frond"`
fn module_path_to_file(path: &[&str]) -> String {
    let joined = path.join("/");
    if joined.ends_with(".frond") {
        joined
    } else {
        format!("{}.frond", joined)
    }
}

/// Parses source code into an owned module entry. The AST lifetime is erased only
/// while its source and bump arena are transferred into the same `LoadedModule`.
///
/// On a fatal parse error, a `ParseError` is returned and all allocations are freed.
/// Non-fatal parse errors (already recovered by the parser) are emitted to stderr as warnings
/// and do not block loading.
fn parse_source(path: &str, source: &str) -> Result<LoadedModule, ParseError> {
    let arena: Box<Bump> = Box::new(Bump::new());
    let source_owned: Box<str> = source.into();

    let module: Module<'static> = {
        // Borrow arena for the parsing scope; path is copied in so Module.name outlives the call.
        let arena_ref: &Bump = &*arena;
        let path_ref: &str = arena_ref.alloc_str(path);

        let mut lexer = Lexer::new(&source_owned);
        let mut sink = TokenCollector::new();
        lexer.tokenize_into(&mut sink);
        let tokens: Vec<Token> = sink.into_tokens();
        let mut parser = Parser::new(tokens, arena_ref, ErrorCollector::new());

        match parser.parse_module(path_ref) {
            Ok(module) => {
                // Non-fatal parse errors (already recovered by the parser): emit warnings; the module is still usable
                for err in parser.errors() {
                    eprintln!(
                        "Warning: parse error in {} at {}:{}: {}",
                        path, err.line, err.column, err.message
                    );
                }
                // Safety: `module` contains `&'a str` references that point into `arena`
                // (dynamically built strings, copied path) and `source_owned` (token lexemes).
                // Both are returned alongside `module` and stored in the same `LoadedModule`,
                // which drops fields in declaration order — `module` is dropped before
                // `_arena` and `_source`. `Module` has no custom `Drop`; dropping it only
                // frees `Vec` buffers (on the regular heap, not the arena) and drops `&str`
                // references (no-ops), never dereferencing arena-allocated data.
                unsafe { std::mem::transmute::<_, Module<'static>>(module) }
            }
            Err(err) => return Err(err),
        }
    };

    let exports = collect_exports(&module);
    // SAFETY: the AST was parsed from arena and source_owned above, and both
    // allocations are moved into the same owner that stores the erased AST.
    Ok(unsafe { LoadedModule::from_parts(module, arena, source_owned, exports) })
}

/// Collects the public export symbols of a module.
///
/// Iterates over `Module.declarations`, collecting the names of all `pub`-visibility
/// functions/types. Used later for import alias registration.
fn collect_exports(module: &Module<'_>) -> FxHashSet<String> {
    let mut exports = FxHashSet::default();
    for decl in &module.declarations {
        match &decl.node {
            Decl::FunDecl {
                name,
                visibility: Visibility::Public,
                ..
            } => {
                exports.insert((*name).to_string());
            }
            Decl::TypeDecl {
                name,
                visibility: Visibility::Public,
                ..
            } => {
                exports.insert((*name).to_string());
            }
            Decl::PackDecl {
                name,
                visibility: Visibility::Public,
            } => {
                exports.insert((*name).to_string());
            }
            _ => {}
        }
    }
    exports
}

/// Extracts the list of submodule names from a module's `pub pack <Name>` declarations.
///
/// A directory module's `pack.frond` declares its contained submodules via `PackDecl`.
/// For example, `pub pack Memory` in `Store/pack.frond` → returns `["Memory"]`.
/// `load_transitive_imports` uses this result to construct submodule paths (e.g. `["Store", "Memory"]`),
/// ensuring submodules are added to the check order.
fn collect_pack_submodules<'a>(module: &'a Module<'a>) -> Vec<&'a str> {
    let mut subs = Vec::new();
    for decl in &module.declarations {
        if let Decl::PackDecl {
            name,
            visibility: Visibility::Public,
        } = &decl.node
        {
            subs.push(*name);
        }
    }
    subs
}

// ─── ImportDecl traversal helpers ──────────────────────────────────

/// Traverses the `ImportDecl`s in a module, returning a list of `(module_path, items)`.
///
/// Used by the compilation entry point to batch-process imports before `check_module`.
pub fn collect_imports<'a>(
    module: &'a Module<'a>,
) -> Vec<(Vec<&'a str>, Option<&'a [ImportItem<'a>]>)> {
    let mut imports = Vec::new();
    for decl in &module.declarations {
        if let Decl::ImportDecl {
            module_path, items, ..
        } = &decl.node
        {
            let items_ref = items.as_deref();
            imports.push((module_path.to_vec(), items_ref));
        }
    }
    imports
}

fn restricted_path(path: &str) -> bool {
    let key = path.to_ascii_lowercase();
    let module = key.strip_suffix(".frond").unwrap_or(&key);
    module == "builtin"
        || module.starts_with("builtin/")
        || module == "runtime/abi"
        || module.starts_with("runtime/abi/")
        || module == "memory/target"
        || module.starts_with("memory/target/")
        || module == "std/prelude"
        || module.starts_with("std/prelude/")
        || module == "std/builtin"
        || module.starts_with("std/builtin/")
        || (module.starts_with("std/")
            && (!path.starts_with("std/") || module.split('/').any(|part| part == "internal")))
}

fn runtime_abi_path(path: &str) -> bool {
    let key = path.to_ascii_lowercase();
    let module = key.strip_suffix(".frond").unwrap_or(&key);
    module == "runtime/abi" || module.starts_with("runtime/abi/")
}

fn compiler_private_path(path: &str) -> bool {
    if runtime_abi_path(path) {
        return true;
    }
    let key = path.to_ascii_lowercase();
    let module = key.strip_suffix(".frond").unwrap_or(&key);
    module.starts_with("std/") && module.split('/').any(|part| part == "internal")
}

fn compiler_private_import_allowed(importer: &str) -> bool {
    // Compiler-owned modules are embedded. User entries whose names happen to
    // resemble a std/runtime path are canonicalized to a local path earlier.
    crate::module::StdlibEmbed::find(importer).is_some()
}

impl ModuleLoader {
    fn record_restricted_import(&mut self, path: &str) {
        if self.failed_paths.insert(path.to_string()) {
            self.load_errors.push(LoadError::ModuleNotFound {
                path: path.to_string(),
            });
        }
    }
}

#[cfg(test)]
mod restricted_runtime_abi_tests {
    use super::*;

    #[test]
    fn runtime_abi_raw_and_directory_imports_are_rejected() {
        let mut loader = ModuleLoader::new();
        assert!(loader
            .resolve_and_load(&["runtime", "abi", "host", "Platform", "Raw"])
            .is_none());
        assert!(loader
            .resolve_and_load(&["runtime", "abi", "host", "Platform"])
            .is_none());
        assert!(loader.has_load_errors());
    }

    #[test]
    fn runtime_abi_imports_are_rejected_transitively() {
        let source = parse_source(
            "Main.frond",
            "import runtime.abi.host.Platform.Raw.{__file_open_raw}\nfun main(): void {}\n",
        )
        .expect("test entry should parse");
        let mut loader = ModuleLoader::new();
        let _ = loader.load_transitive_imports(source.module_ref());
        assert!(loader.has_load_errors());
        assert!(loader
            .load_errors()
            .iter()
            .any(|error| matches!(error, LoadError::ModuleNotFound { path } if path == "runtime/abi/host/Platform/Raw.frond")));
    }
}

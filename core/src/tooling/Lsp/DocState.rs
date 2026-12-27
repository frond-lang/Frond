//! Per-document state: text, parse cache, sema snapshot.

use bumpalo::Bump;
use std::path::Path;

use super::Index::WorkspaceIndex;
use crate::module::ModuleLoader;
use crate::sema::Sema::{SemaResult, TypeArena};

use crate::pass::Analyzer;
use crate::tooling::Common::Diagnostic::Diagnostic;
use crate::tooling::Common::Pipeline;
use crate::tooling::Lint::{LintConfig, RuleRegistry};

pub(super) type CheckCache = (ModuleLoader, TypeArena, SemaResult);

/// Per-document state.
pub struct DocState {
    pub version: i32,
    pub text: String,
    pub content_hash: u64,
    pub diagnostics: Vec<Diagnostic>,
    pub symbols: Vec<SymbolInfo>,
    /// Previous declaration signatures — for is_api_change detection on next didChange.
    pub prev_decls: Option<Vec<DeclSignature>>,
    /// Cached module key (e.g. "src/Foo.frond") for incremental sema loader lookup.
    pub module_key: Option<String>,
    previous_types: Vec<String>,
}

/// Symbol info for documentSymbol and completion.
#[derive(Debug, Clone)]
pub struct SymbolInfo {
    pub name: String,
    pub kind: SymbolKind,
    pub line: u32,
    pub col: u32,
}

#[derive(Debug, Clone, Copy)]
pub enum SymbolKind {
    Function,
    Type,
    Constant,
    Variable,
}

/// Declaration signature (no function body) — for is_api_change comparison.
#[derive(Debug, Clone, PartialEq)]
pub enum DeclSignature {
    Fun {
        name: String,
        params: Vec<String>,
        return_type: Option<String>,
        type_params: Vec<String>,
    },
    Type {
        name: String,
        type_params: Vec<String>,
        /// Constructor/field names (order-sensitive)
        members: Vec<String>,
    },
    Trait {
        name: String,
        type_params: Vec<String>,
        /// Method names
        methods: Vec<String>,
    },
    Import {
        module_path: Vec<String>,
        items: Option<Vec<String>>,
        alias: Option<String>,
    },
    Other,
}

impl DocState {
    pub fn new(text: String, version: i32) -> Self {
        let content_hash = hash_string(&text);
        Self {
            version,
            text,
            content_hash,
            diagnostics: Vec::new(),
            symbols: Vec::new(),
            prev_decls: None,
            module_key: None,
            previous_types: Vec::new(),
        }
    }

    pub fn update(&mut self, text: String, version: i32) {
        let new_hash = hash_string(&text);
        self.text = text;
        self.version = version;
        self.content_hash = new_hash;
    }

    /// Check an in-memory document with workspace-relative imports.
    pub fn recheck(&mut self, state: &super::Server::ServerState) -> Vec<Diagnostic> {
        let key = self
            .module_key
            .clone()
            .unwrap_or_else(|| "lsp_buffer.frond".to_string());
        self.check_buffer(
            &key,
            &key,
            state.root.as_deref(),
            &state.lint_config,
            None,
            None,
        );
        self.diagnostics.clone()
    }

    pub(super) fn check_buffer(
        &mut self,
        key: &str,
        path: &str,
        root: Option<&Path>,
        lint: &LintConfig,
        index: Option<&mut WorkspaceIndex>,
        cache: Option<CheckCache>,
    ) -> Option<CheckCache> {
        let bump = Bump::new();
        let parsed = Pipeline::parse_entry_module_lsp(&bump, &self.text, key);
        let module = &parsed.module;
        self.diagnostics = parsed.diagnostics;
        self.symbols = extract_symbols(module);
        if let Some(index) = index {
            index.update_module(key, module);
        }

        let signatures = extract_decl_signatures(module);
        // Declaration signatures refer to types by arena index. The same
        // index can describe a different annotation after an edit.
        let types: Vec<_> = module
            .arena
            .types
            .iter()
            .map(|ty| format!("{:?}", ty.node))
            .collect();
        let body_edit = self
            .prev_decls
            .as_ref()
            .is_some_and(|old| !is_api_change(old, &signatures) && types == self.previous_types);
        self.previous_types = types;
        self.prev_decls = Some(signatures);
        self.module_key = Some(key.to_owned());

        // Cache a single entry with its dependencies. Rebuild on declaration
        // changes so imports, removed bindings and their diagnostics stay current.
        let incremental =
            cache
                .filter(|_| body_edit)
                .and_then(|(mut loader, mut arena, mut sema)| {
                    if !loader.replace_module(key, &self.text) {
                        return None;
                    }
                    let dirty = [key.to_owned()].into_iter().collect();
                    match Pipeline::run_sema_incremental(&loader, &dirty, &mut arena, &mut sema) {
                        Pipeline::SemaIncrementalOutcome::Ok {
                            type_arena,
                            sema_result,
                            diagnostics,
                            ..
                        } => Some((loader, type_arena, sema_result, diagnostics)),
                        _ => None,
                    }
                });
        let (loader, arena, sema, diagnostics) = match incremental {
            Some(checked) => checked,
            None => {
                let (loader, std_keys, dep_keys) = Pipeline::load_all_modules(module, path, root);
                if loader.has_load_errors() {
                    self.diagnostics
                        .extend(Pipeline::load_diagnostics(&loader, key));
                    return None;
                }
                let (arena, sema, diagnostics) =
                    Pipeline::check_modules(&loader, &std_keys, &dep_keys, module, key);
                (loader, arena, sema, diagnostics)
            }
        };

        self.diagnostics.extend(diagnostics);
        let analysis = Analyzer::analyze(module, &module.arena, &sema);
        self.diagnostics.extend(RuleRegistry::new().run_all(
            module,
            &module.arena,
            &sema,
            Some(&analysis),
            lint,
        ));

        // A failed snapshot can contain partial definitions or old diagnostics.
        (!sema.has_error).then_some((loader, arena, sema))
    }
}

/// Simple string hash (FNV-1a).
fn hash_string(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Extract top-level symbols from a module.
pub fn extract_symbols(module: &crate::ast::Ast::Module) -> Vec<SymbolInfo> {
    use crate::ast::Ast::Decl;

    module
        .declarations
        .iter()
        .filter_map(|decl| match &decl.node {
            Decl::FunDecl { name, .. } => Some(SymbolInfo {
                name: name.to_string(),
                kind: SymbolKind::Function,
                line: decl.span.line,
                col: decl.span.column,
            }),
            Decl::TypeDecl { name, .. } | Decl::TraitDecl { name, .. } => Some(SymbolInfo {
                name: name.to_string(),
                kind: SymbolKind::Type,
                line: decl.span.line,
                col: decl.span.column,
            }),
            _ => None,
        })
        .collect()
}

/// Extract declaration signatures from a module (ignores function bodies).
/// Used for is_api_change comparison.
pub fn extract_decl_signatures(module: &crate::ast::Ast::Module) -> Vec<DeclSignature> {
    use crate::ast::Ast::{Decl, TypeDef};

    module
        .declarations
        .iter()
        .map(|decl| match &decl.node {
            Decl::FunDecl {
                name,
                params,
                return_type,
                type_params,
                ..
            } => DeclSignature::Fun {
                name: name.to_string(),
                params: params.iter().map(|p| format!("{:?}", p)).collect(),
                return_type: return_type.map(|t| format!("{:?}", t)),
                type_params: type_params.iter().map(|t| t.name.to_string()).collect(),
            },
            Decl::TypeDecl {
                name,
                type_params,
                def,
                ..
            } => {
                let members = match def {
                    TypeDef::Record { fields, .. } => {
                        fields.iter().map(|f| f.name.to_string()).collect()
                    }
                    TypeDef::Adt { constructors } => {
                        constructors.iter().map(|c| c.name.to_string()).collect()
                    }
                    TypeDef::Alias { .. } => vec![],
                    TypeDef::Newtype { .. } => vec![],
                };
                DeclSignature::Type {
                    name: name.to_string(),
                    type_params: type_params.iter().map(|t| t.name.to_string()).collect(),
                    members,
                }
            }
            Decl::TraitDecl {
                name,
                type_params,
                methods,
                ..
            } => DeclSignature::Trait {
                name: name.to_string(),
                type_params: type_params.iter().map(|t| t.name.to_string()).collect(),
                methods: methods.iter().map(|m| m.name.to_string()).collect(),
            },
            Decl::ImportDecl {
                module_path,
                items,
                alias,
                ..
            } => DeclSignature::Import {
                module_path: module_path.iter().map(|s| s.to_string()).collect(),
                items: items
                    .as_ref()
                    .map(|is| is.iter().map(|i| format!("{i:?}")).collect()),
                alias: alias.map(str::to_string),
            },
            _ => DeclSignature::Other,
        })
        .collect()
}

/// Check if two sets of declarations differ in API (affects other modules).
pub fn is_api_change(old: &[DeclSignature], new: &[DeclSignature]) -> bool {
    old != new
}

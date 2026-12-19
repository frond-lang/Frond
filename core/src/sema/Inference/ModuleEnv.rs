//! ModuleEnv — Module-level checking: builtins, imports, predeclare, check_decl. Mechanically split from Inference.rs (no logic changes).

/// 方案 B 环境面(用户裁决 2026-09-05):root 层(全模块裸可见)的
/// 函数 = 声明位打 `@export` 的函数(显式意图,环境面 = grep @export)。
/// print 族/跨家族内部内核(@export 或 __ 前缀约定)由此声明;其余
/// 一律模块内可见或显式选择性导入(S2c 优先级格)。
pub fn is_ambient_exported(attributes: &[crate::ast::Ast::Attribute<'_>]) -> bool {
    attributes.iter().any(|a| a.name == "export")
}

fn function_pair_signature_matches<'a>(
    left_type_params: &[crate::ast::Ast::TypeParam<'a>],
    left_params: &[crate::ast::Ast::Param<'a>],
    right_type_params: &[crate::ast::Ast::TypeParam<'a>],
    right_params: &[crate::ast::Ast::Param<'a>],
    ast: &crate::ast::Ast::AstArena<'a>,
) -> bool {
    if left_type_params.len() != right_type_params.len() || left_params.len() != right_params.len() {
        return false;
    }
    for (left, right) in left_type_params.iter().zip(right_type_params) {
        if left.name != right.name
            || left.kind != right.kind
            || left.bounds.len() != right.bounds.len()
        {
            return false;
        }
        for (lb, rb) in left.bounds.iter().zip(&right.bounds) {
            if lb.trait_name != rb.trait_name || lb.type_args.len() != rb.type_args.len() {
                return false;
            }
            for (&la, &ra) in lb.type_args.iter().zip(&rb.type_args) {
                let lrepr = crate::sema::Sema::type_node_to_repr(&ast.ty(la).node, ast);
                let rrepr = crate::sema::Sema::type_node_to_repr(&ast.ty(ra).node, ast);
                if lrepr != rrepr {
                    return false;
                }
            }
        }
    }
    left_params.iter().zip(right_params).all(|(left, right)| {
        match (left.type_annotation, right.type_annotation) {
            (None, None) => true,
            (Some(lt), Some(rt)) => {
                crate::sema::Sema::type_node_to_repr(&ast.ty(lt).node, ast)
                    == crate::sema::Sema::type_node_to_repr(&ast.ty(rt).node, ast)
            }
            _ => false,
        }
    })
}

use super::*;

impl<'a> InferContext<'a> {
    /// Registers builtin functions into the environment.
    pub fn register_builtins(&mut self, env: EnvId) {
        // Panic: (str) -> void
        let str_ty = self.make_builtin(Type::Str);
        let void_ty = self.make_builtin(Type::Void);
        let panic_fn = self.arena.make_fn(
            vec![str_ty].into_boxed_slice(),
            void_ty,
        );
        self.sema_result.env.define(env, "Panic", panic_fn);

        // type/type_name has been converted to a frond wrapper (see Reflect.frond::type_name).
        // Sema no longer registers the `type` builtin.

        // Ok: ∀T,E. (T) -> Throw<T, E>
        // Registered with rigid vars (generic parameters); at call sites instantiate_fn_type
        // instantiates them to fresh non-rigid vars.
        let val_ty = self.arena.fresh_rigid_var();
        let err_ty = self.arena.fresh_rigid_var();
        let throw_ty = self.arena.make_throw(val_ty, err_ty);
        let ok_fn = self.arena.make_fn(
            vec![val_ty].into_boxed_slice(),
            throw_ty,
        );
        self.sema_result.env.define(env, "Ok", ok_fn);

        // Numeric type constructors: i8/i16/.../f64 etc. as ∀T. (T) -> Self.
        // Registered with rigid vars; instantiated by instantiate_fn_type at call sites.
        for (name, ct) in numeric_builtin_names() {
            let param = self.arena.fresh_rigid_var();
            let ret_ty = self.make_builtin(ct);
            let fn_ty = self.arena.make_fn(
                vec![param].into_boxed_slice(),
                ret_ty,
            );
            self.sema_result.env.define(env, name, fn_ty);
        }

        // channel<T>(capacity: usize) -> Channel<T>
        // Builtin channel constructor: creates a Channel<T> with the given capacity.
        let usize_ty = self.make_builtin(Type::Usize);
        let t_var3 = self.arena.fresh_rigid_var();
        let chan_ret = self.arena.make_channel(t_var3);
        let chan_fn = self.arena.make_fn(
            vec![usize_ty].into_boxed_slice(),
            chan_ret,
        );
        self.sema_result.env.define(env, "channel", chan_fn);
    }

    // ── check_module ──

    /// Gets or creates the EnvId dedicated to a module path.
    ///
    /// Creates envs level-by-level along path segments, forming a hierarchy:
    ///   "std.io.File" → create env_std (parent=root_env)
    ///                 → env_std_io (parent=env_std)
    ///                 → env_std_io_file (parent=env_std_io)
    ///
    /// Each env level registers the child module's short name → ModuleRef so that
    /// path-based field access can be resolved structurally through the env chain.
    /// Existing path envs are reused (idempotent).
    ///
    /// Returns the EnvId corresponding to the given path.
    pub(super) fn ensure_module_env(&mut self, full_path: &str, root_env: EnvId) -> EnvId {
        // Cached: return directly.
        if let Some(&eid) = self.sema_result.module_envs.get(full_path) {
            return eid;
        }
        let segments: Vec<&str> = full_path.split('.').collect();
        let mut current_path = String::new();
        let mut parent_env = root_env;
        for (i, seg) in segments.iter().enumerate() {
            if i > 0 {
                current_path.push('.');
            }
            current_path.push_str(seg);
            // Env for the current path segment: reuse if present, otherwise create.
            let env_id = if let Some(&eid) = self.sema_result.module_envs.get(&current_path) {
                eid
            } else {
                let eid = self.sema_result.env.child(parent_env);
                self.sema_result.module_envs.insert(current_path.clone(), eid);
                eid
            };
            // Register the current segment's short name → ModuleRef in the parent env so that
            // level-by-level field access can resolve it.
            // First segment is registered in root_env; subsequent segments in their parent path env.
            let mod_ref_ty = self.arena.make_module_ref(
                current_path.clone().into_boxed_str(),
                env_id,
            );
            // Do not overwrite existing bindings (user's explicit import / constructor takes priority).
            self.sema_result.env.define(parent_env, seg, mod_ref_ty);
            parent_env = env_id;
        }
        parent_env
    }

    pub(super) fn private_std_function(&self, scope: EnvId, name: &str) -> bool {
        !self.current_module_name.starts_with("std/")
            && !self.current_module_name.starts_with("builtin/")
            && self.sema_result.private_std_functions.get(&scope)
                .is_some_and(|names| names.contains(name))
    }

    pub(super) fn private_function_error(&mut self, name: &str, line: u32, column: u32) {
        self.add_error_at(
            &format!("'{name}' is @internal (a stdlib implementation primitive)"),
            line,
            column,
        );
    }

    /// Directory module semantics: look up a function in sibling modules' envs.
    ///
    /// When `sqrt` in `Math.sqrt` is defined in `Power.frond` (rather than `Math.frond`),
    /// derives the directory prefix (e.g. "std.math") from `mod_path` (e.g. "std.math.Math"),
    /// then iterates over the envs of all sibling modules in the same directory
    /// ("std.math.Power", "std.math.Trig", ...) looking up the function by its bare `method` name.
    /// Skips its own env (already checked by the caller via lookup_local).
    pub(super) fn lookup_sibling_module_fn(
        &self,
        mod_path: &str,
        self_env: EnvId,
        method: &str,
    ) -> Option<TypeHandle> {
        // Derive the directory prefix: the part of mod_path before the last '.'.
        let dot_pos = mod_path.rfind('.')?;
        let dir_prefix = &mod_path[..dot_pos]; // e.g. "std.math"
        let sibling_prefix = format!("{}.", dir_prefix); // "std.math."

        // Iterate over sibling modules in module_envs that start with "std.math.".
        for (path, &env_id) in self.sema_result.module_envs.iter() {
            if !path.starts_with(&sibling_prefix) {
                continue;
            }
            if path == mod_path {
                continue; // Skip self.
            }
            if env_id == self_env || self.private_std_function(env_id, method) {
                continue;
            }
            if let Some(ty) = self.sema_result.env.lookup_local(env_id, method) {
                return Some(ty);
            }
        }
        None
    }

    /// Registers module path aliases into the environment (for same-package module symbol visibility).
    ///
    /// Creates a hierarchical env for each module path and registers the trailing short name
    /// → ModuleRef in root_env, so that same-package modules can be accessed directly via their
    /// short name (e.g. `Calendar` → `ModuleRef("std.time.Calendar", env)`).
    /// Existing bindings are not overwritten (user's explicit import takes priority).
    /// Registers trailing short-name ModuleRefs for module paths. Local
    /// (non-std) modules go to `root_env` — same-package short-name access is
    /// a user-domain feature. Std modules go to `std_env`: user code only sees
    /// std short names via the import re-export in process_import_decls
    /// (Bug #103: root-level registration made un-imported `Fmt.dec(..)`
    /// resolve).
    pub fn register_module_aliases(
        &mut self,
        root_env: EnvId,
        std_env: EnvId,
        module_paths: &[String],
    ) {
        for path in module_paths {
            if path.is_empty() {
                continue;
            }
            let is_std = path == "std" || path.starts_with("std.") || path.starts_with("builtin.");
            // The hierarchy is anchored on the std layer for std paths (its
            // intermediate ModuleRefs live there too) and on root for locals.
            let anchor = if is_std { std_env } else { root_env };
            // Ensure the module hierarchy env exists (including intermediate path prefixes).
            let module_env = self.ensure_module_env(path, anchor);
            // Register the trailing short name (for same-package short-name access).
            if let Some(last_seg) = path.rsplit('.').next() {
                if !last_seg.is_empty() && path.contains('.') {
                    // Do not overwrite existing bindings.
                    if self.sema_result.env.lookup(anchor, last_seg).is_none() {
                        let mod_ref_ty = self.arena.make_module_ref(
                            path.clone().into_boxed_str(),
                            module_env,
                        );
                        self.sema_result.env.define(anchor, last_seg, mod_ref_ty);
                    }
                }
            }
        }
    }

    /// Processes ImportDecls in the module:
    /// - Full-path import `import std.io.File` → ensure the module hierarchy env exists; the
    ///   first segment is registered as a ModuleRef (field access builds the path level by level:
    ///   std → std.io → std.io.File, resolved via the env chain).
    /// - Selective import `import std.io.File { open }` → look up the symbol in the target
    ///   module's env and register it as an alias.
    pub(super) fn process_import_decls(&mut self, module: &Module<'_>, env: EnvId) {
        // Register the current module's own path prefix (e.g. std/io/Path.frond → std.io.Path)
        // so in-module self-references (e.g. std.io.Path.last_index_of) can resolve.
        if let Some(logical_path) = module_logical_path(module.name) {
            // ensure_module_env creates the hierarchy env and registers the first-segment
            // ModuleRef in the parent env.
            self.ensure_module_env(&logical_path, env);
        }

        for decl in module.declarations.iter() {
            if let Decl::ImportDecl { module_path, items, .. } = &decl.node {
                if module_path.is_empty() {
                    continue;
                }
                let full_path = module_path.join(".");
                // Import bookkeeping for module-scoped TYPE resolution: map
                // the import spelling to the logical paths of the user
                // modules it names (exact or tail-segment match — `import
                // Counter` → `src.Counter`). std imports are skipped: std
                // types live on the bare-key fallback.
                crate::sema::Sema::record_module_import(
                    &mut self.sema_result,
                    module.name,
                    &full_path,
                );
                // Ensure the imported module's hierarchy env exists (including intermediate path
                // prefixes and first-segment ModuleRef registration).
                let module_env = self.ensure_module_env(&full_path, env);
                // 方案 B(2026-09-05):用户模块导入获得与 std 层同款的
                // "显式可见性授予"——历史路径是整模块导入的成员裸调经
                // ROOT 预declare glob 解析(`import Helper; helper_value()`),
                // 环境面收缩到 @export 后,导入语句成为唯一通道:把被导入
                // 模块 env 的全部绑定再输出进导入方 env(导入即真理的
                // 裸名臂;selective 条目随后的 redefine 保持 S2c 优先级)。
                if let Some(&target_env) = self.sema_result.module_envs.get(&full_path) {
                    if target_env != env {
                        let names: Vec<String> = self
                            .sema_result
                            .env
                            .snapshot_names(target_env)
                            .into_iter()
                            .collect();
                        for name in names {
                            if self.private_std_function(target_env, &name) {
                                continue;
                            }
                            if let Some(sym_ty) =
                                self.sema_result.env.lookup_local(target_env, &name)
                            {
                                self.sema_result.env.define(env, &name, sym_ty);
                            }
                        }
                    }
                }
                // Bug #103 layering: the std layer is invisible to user code,
                // so the import statement is the channel that re-exports it.
                // Re-export every std-layer binding whose origin module lies
                // under the imported path (packs, type constructors, module
                // functions), plus the first path segment (`std.` qualified
                // chains keep working).
                {
                    // Directory-package semantics (Go-style): an import grants
                    // the module's own subtree AND its sibling file modules in
                    // the same directory — `import std.io.File` also exposes
                    // Path/Dir/Fs (established user-facing form); a directory
                    // import (`import std.core`) covers its whole subtree.
                    // Sibling directories are NOT granted (import std.io does
                    // not pull std.net).
                    let import_parent = match full_path.rfind('.') {
                        Some(i) => full_path[..i].to_string(),
                        None => String::new(),
                    };
                    let same_dir = |origin: &str| {
                        !import_parent.is_empty()
                            && match origin.rfind('.') {
                                Some(i) => &origin[..i] == import_parent,
                                None => false,
                            }
                    };
                    let prefix = full_path.clone();
                    let mut origins: Vec<String> = self
                        .sema_result
                        .std_binding_origins
                        .values()
                        .flatten()
                        .filter(|origin| {
                            origin.as_str() == prefix.as_str()
                                || origin.starts_with(&(prefix.clone() + "."))
                                || same_dir(origin)
                        })
                        .cloned()
                        .collect();
                    origins.sort();
                    origins.dedup();
                    // First path segment ModuleRef (`std.` qualified chains):
                    // the hierarchy anchor lives on the std layer, invisible
                    // to user code — re-register it into the importing env.
                    if let Some(first) = full_path.split('.').next() {
                        if let Some(&first_env) = self.sema_result.module_envs.get(first) {
                            if self.sema_result.env.lookup(env, first).is_none() {
                                let mod_ref = self.arena.make_module_ref(
                                    first.to_string().into_boxed_str(),
                                    first_env,
                                );
                                self.sema_result.env.define(env, first, mod_ref);
                            }
                        }
                    }
                    for origin in origins {
                        if let Some(&origin_env) = self.sema_result.module_envs.get(&origin) {
                            // Re-export every binding of the origin module env
                            // (functions, type constructors): importing a module
                            // is an explicit visibility grant.
                            let names: Vec<String> =
                                self.sema_result.env.snapshot_names(origin_env).into_iter().collect();
                            for name in names {
                                if self.private_std_function(origin_env, &name) {
                                    continue;
                                }
                                if let Some(sym_ty) =
                                    self.sema_result.env.lookup_local(origin_env, &name)
                                {
                                    if !self.sema_result.env.define(env, &name, sym_ty) {
                                        if let Some(old_ty) = self.sema_result.env.lookup_local(env, &name) {
                                            if matches!(self.arena.get(old_ty), Type::ModuleRef(_)) {
                                                self.sema_result.env.redefine(env, &name, sym_ty);
                                            }
                                        }
                                    }
                                }
                            }
                            // Trailing short-name ModuleRef (e.g. `Hash` for
                            // std.core.hash.Hash) — qualified short form.
                            if let Some(short) = origin.rsplit('.').next() {
                                if self.sema_result.env.lookup(env, short).is_none() {
                                    let mod_ref_ty = self.arena.make_module_ref(
                                        origin.clone().into_boxed_str(),
                                        origin_env,
                                    );
                                    self.sema_result.env.define(env, short, mod_ref_ty);
                                }
                            }
                        }
                    }
                }


                // Selective import: look up symbols in the target module env and register them
                // into the current env.
                if let Some(items) = items {
                    for item in items.iter() {
                        if self.private_std_function(module_env, item.name) {
                            self.private_function_error(item.name, decl.span.line, decl.span.column);
                            continue;
                        }
                        // Look up the symbol by bare name in the module env (does not traverse
                        // the parent env, to avoid importing global symbols).
                        if let Some(sym_ty) = self.sema_result.env.lookup_local(module_env, item.name) {
                            // S2c precedence at the env layer: a selective
                            // import item is an EXPLICIT binding — when the
                            // target env already holds the name (std
                            // predeclares at a shared root), first-wins
                            // `define` would silently drop the item and bare
                            // calls resolve to the ambient binding instead.
                            // Redefine: explicit beats ambient.
                            let local_name = item.alias.unwrap_or(item.name);
                            if !self.sema_result.env.define(env, local_name, sym_ty) {
                                self.sema_result.env.redefine(env, local_name, sym_ty);
                            }
                            // Register the alias for the IR binding layer
                            // (sema.import_aliases → IrBuilder's func_subgraphs /
                            // global_var_slots alias keys). Without this the
                            // symbol type-checks but the IR call cannot bind
                            // (the "selective imports never worked at the IR
                            // level" gap — previously masked by the bare-key
                            // last-writer-wins slot). A duplicate alias bound
                            // to a DIFFERENT target is a hard error: writer-wins
                            // here would silently rebind every bare call.
                            let local = item.alias.unwrap_or(item.name);
                            let target_mangled = format!("{}.{}", full_path, item.name);
                            let existing = self.sema_result.get_import_alias(local).cloned();
                            match existing {
                                Some(prev) => {
                                    let prev_desc = match &prev {
                                        crate::sema::Sema::AliasTarget::Symbol(m) => {
                                            if m.as_ref() == target_mangled {
                                                // Same target re-imported: idempotent for
                                                // the GLOBAL alias map, but ownership must
                                                // still be recorded for THIS module (the
                                                // bare-call zero-silence exemption consults
                                                // per-module alias_keys).
                                                self.sema_result.module_ownership.alias_keys
                                                    .entry(module.name.to_string())
                                                    .or_default()
                                                    .insert(local.to_string());
                                                continue;
                                            }
                                            format!("'{}'", m)
                                        }
                                        crate::sema::Sema::AliasTarget::Module(m) => {
                                            format!("module '{}'", m)
                                        }
                                    };
                                    self.sema_result.add_error(
                                        crate::sema::Sema::SemaError::new(
                                            &format!(
                                                "import alias '{}' is already bound to {} — \
                                                 aliasing two different symbols under one name \
                                                 is ambiguous; import one and qualify the other",
                                                local, prev_desc
                                            ),
                                            0,
                                            0,
                                        ),
                                    );
                                }
                                None => {
                                    self.sema_result.put_import_alias(
                                        local,
                                        crate::sema::Sema::AliasTarget::Symbol(
                                            target_mangled.into_boxed_str(),
                                        ),
                                        module.name,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Populates the witness table: iterates trait impls in the module and registers them.
    ///
    /// For each `impl Trait for Type`, extracts trait_name and type_name, looks up type_def to
    /// obtain the type_id, and registers the methods into the witness table.
    pub(super) fn populate_witness_table(&mut self, module: &Module<'_>) {
        type TraitImplInfo = (String, String, Vec<(String, u16)>);
        // Collect trait impl info up front to avoid borrowing module while iterating and holding
        // &mut self simultaneously.
        let mut impls: Vec<TraitImplInfo> = Vec::new();

        for decl in module.declarations.iter() {
            if let Decl::TypeDecl { name, implemented_traits, methods, .. } = &decl.node {
                // Look up type_id (using type_def_index + FIRST_DYNAMIC_TYPE_ID offset).
                // The AST name resolves to its module-scoped canonical key.
                let canonical = self.sema_result.resolve_type_key(name);
                let type_id = self.sema_result.type_def_idx(canonical.as_str())
                    .map(|idx| dynamic_type_id(idx));

                if let Some(tid) = type_id {
                    // Register a witness entry for each implemented trait
                    // (module-scoped canonical trait key).
                    for impl_trait in implemented_traits.iter() {
                        let trait_name = self.sema_result.resolve_trait_key(impl_trait.trait_name);
                        // Unknown trait names must fail here — a silent miss
                        // registers no witness and every method call on the
                        // trait's surface would fail cryptically at dispatch.
                        if self.sema_result.get_trait_def(&trait_name).is_none() {
                            let sp = decl.span;
                            self.add_error_at(
                                &format!(
                                    "type '{}' implements unknown trait '{}' (declared before use? traits must exist)",
                                    *name, trait_name
                                ),
                                sp.line,
                                sp.column,
                            );
                            continue;
                        }
                        // Collect method slots: method_name → method_idx (position in TypeDefInfo.methods).
                        let method_slots: Vec<(String, u16)> = methods
                            .iter()
                            .enumerate()
                            .map(|(i, m)| {
                                let mode = if m.is_async { "async" } else { "sync" };
                                (format!("{}\0{}", m.name, mode), i as u16)
                            })
                            .collect();
                        impls.push((trait_name.clone(), name.to_string(), method_slots.clone()));
                        // Witness transitivity (trait inheritance): implementing
                        // a child trait is also a witness for every transitive
                        // PARENT trait — parent defaults specialize for this
                        // type and parent-typed params accept it.
                        for pt in self.sema_result.trait_parent_closure(&trait_name) {
                            impls.push((pt.to_string(), name.to_string(), method_slots.clone()));
                        }
                        let _ = tid; // tid is used in the loop below.
                    }
                }
            }
        }

        // Register into the witness table.
        for (trait_name, type_name, method_slots_vec) in impls {
            // Re-query type_id (the previous borrow has been released);
            // module-scoped canonical key.
            let canonical = self.sema_result.resolve_type_key(&type_name);
            let type_id = self.sema_result.type_def_idx(canonical.as_str())
                .map(|idx| dynamic_type_id(idx));
            if let Some(tid) = type_id {
                let mut slots = FxHashMap::default();
                for (method_name, method_idx) in method_slots_vec {
                    slots.insert(method_name.into_boxed_str(), method_idx);
                }
                self.sema_result.witness_table
                    .register(&trait_name, tid, &canonical, slots);
                // Record module ownership for incremental purge (witness key).
                let mod_name = self.current_module_name.clone();
                self.sema_result.module_ownership.witness_keys
                    .entry(mod_name)
                    .or_default()
                    .insert((trait_name.clone().into_boxed_str(), tid));
            }
        }
    }

    /// Wraps the return type into `Async<T>` as needed.
    ///
    /// The return type `X` declared by an async function/method actually denotes `Async<X>`
    /// (aligned with the Lambda/Zig implementation).
    /// If the user already wrote `Async<X>` explicitly, do not double-wrap; otherwise wrap as
    /// `Async<ret_ty>`.
    /// Used uniformly by predeclare_declarations, check_decl(FunDecl), type-block methods, and
    /// trait-block methods, to avoid omissions caused by repeated inlining (root cause D:
    /// type/trait-block methods previously missed the wrap).
    pub(super) fn wrap_async_return(&mut self, ret_ty: TypeHandle, is_async: bool) -> TypeHandle {
        if !is_async {
            return ret_ty;
        }
        let resolved = self.arena.resolve(ret_ty);
        let already_async = matches!(self.arena.get(resolved), Type::Async(_));
        if already_async {
            ret_ty
        } else {
            self.arena.make_async(ret_ty)
        }
    }

    /// Predeclares the module's functions and type constructors into the environment.
    ///
    /// Functions and type constructors are registered into the module-dedicated env
    /// (module_env) rather than root_env.
    /// The module env's parent points to root_env (or the parent path env), so the module can
    /// still access global builtins.
    /// Callers resolve symbols directly by bare name in the module env via the env reference
    /// carried by ModuleRef, without needing mangled names.
    /// When `origin_prefix` is Some, every name newly defined by this
    /// predeclare pass is recorded into `std_binding_origins` — the manifest
    /// the import re-export uses to decide which std-layer bindings belong to
    /// a given `import std.x.y` (Bug #103 layering).
    pub fn predeclare_declarations_with_origin(
        &mut self,
        module: &Module<'_>,
        root_env: EnvId,
        origin_prefix: Option<&str>,
    ) {
        // predeclare defines into the module's OWN env (ensure_module_env), not
        // the passed anchor — snapshot that env to capture what this pass added.
        let module_env = match origin_prefix {
            Some(lp) => Some(self.ensure_module_env(lp, root_env)),
            None => None,
        };
        let before: std::collections::HashSet<String> = match module_env {
            Some(e) => self.sema_result.env.snapshot_names(e),
            None => Default::default(),
        };
        self.predeclare_declarations(module, root_env);
        if let (Some(prefix), Some(e)) = (origin_prefix, module_env) {
            let after = self.sema_result.env.snapshot_names(e);
            for name in after {
                if !before.contains(&name) {
                    let entry = self
                        .sema_result
                        .std_binding_origins
                        .entry(name)
                        .or_default();
                    if !entry.iter().any(|o| o == prefix) {
                        entry.push(prefix.to_string());
                    }
                }
            }
        }
    }

    pub fn predeclare_declarations(&mut self, module: &Module<'_>, root_env: EnvId) {
        self.predeclare_module(module, root_env, false);
    }

    // Preparation populates bindings for all modules. Only the per-module
    // check has the right diagnostic context and runs once per declaration.
    pub(super) fn predeclare_module(&mut self, module: &Module<'_>, root_env: EnvId, checking: bool) {
        // Module context for name canonicalization (mirrors populate_module).
        // The pipeline-level predeclare rounds run BEFORE any populate, so
        // without this the type-ctor pre-binding resolves against a stale/
        // empty current module: user dep modules mint BARE Adt names ('Ctx')
        // that never match the canonical registration keys ('Mut.Ctx'), and
        // the first-wins define keeps that stale binding even after the
        // check-time re-predeclare — field access and self-type unification
        // inside sibling modules then fail. Entry modules were immune (their
        // first predeclare happens inside check, context already set) and so
        // were std/builtin modules (they keep bare names by design).
        self.sema_result.current_module_name = module.name.to_string();
        self.sema_result.pending_own_types = collect_module_type_names(module);
        self.sema_result.pending_own_traits = collect_module_trait_names(module);
        for decl in &module.declarations {
            if let crate::ast::Ast::Decl::ImportDecl { module_path, .. } = &decl.node {
                if !module_path.is_empty() {
                    record_module_import(self.sema_result, module.name, &module_path.join("."));
                }
            }
        }
        let module_path = module_logical_path(module.name);
        // Get or create the module-dedicated env (idempotent: ensure_module_env reuses existing envs).
        let module_env = match &module_path {
            Some(mp) => self.ensure_module_env(mp, root_env),
            None => root_env,
        };
        // Record the current module env for use by check_decl (e.g. let-bindings).
        self.current_module_env = Some(module_env);
        // Top-level functions may pair one sync and one async declaration.
        // Same-mode duplicates remain errors, and paired declarations must
        // agree on every parameter and generic constraint.
        let mut seen_fns: FxHashMap<&str, (Option<usize>, Option<usize>)> = FxHashMap::default();
        for (decl_idx, decl) in module.declarations.iter().enumerate() {
            if let Decl::FunDecl { name, type_params, params, is_async, .. } = &decl.node {
                let modes = seen_fns.entry(name).or_insert((None, None));
                let already_defined = if *is_async { modes.1.is_some() } else { modes.0.is_some() };
                if already_defined {
                    if checking {
                        self.add_error_at(
                            &format!("duplicate definition of function '{}' in this module", name),
                            decl.span.line,
                            decl.span.column,
                        );
                    }
                } else {
                    let other_idx = if *is_async { modes.0 } else { modes.1 };
                    if let Some(other_idx) = other_idx.filter(|_| checking) {
                        let other_decl = &module.declarations[other_idx].node;
                        if let Decl::FunDecl { type_params: other_tps, params: other_params, .. } = other_decl {
                            if !function_pair_signature_matches(
                                type_params, params, other_tps, other_params, &module.arena,
                            ) {
                                self.add_error_at(
                                    &format!("sync and async overloads of function '{name}' must have matching parameter and generic signatures"),
                                    decl.span.line,
                                    decl.span.column,
                                );
                            }
                        }
                        if *name == "main" {
                            self.add_error_at(
                                "entry function 'main' cannot have sync and async overloads",
                                decl.span.line,
                                decl.span.column,
                            );
                        }
                    }
                    if *is_async {
                        modes.1 = Some(decl_idx);
                    } else {
                        modes.0 = Some(decl_idx);
                    }
                }
            }
        }
        let mut async_members: Vec<(&str, TypeHandle)> = Vec::new();
        for decl in module.declarations.iter() {
            match &decl.node {
                Decl::FunDecl { name, type_params, params, return_type, is_async, attributes, visibility, .. } => {
                    if (module.name.starts_with("std/") && !matches!(visibility, crate::ast::Ast::Visibility::Public))
                        || crate::module::StdlibEmbed::is_primitive(module.name)
                    {
                        self.sema_result.private_std_functions.entry(module_env)
                            .or_default().insert(name.to_string());
                    }
                    // Top-level functions disallow a self parameter (detected via the ThisType
                    // type node, not by parameter name).
                    if !params.is_empty() && self.is_this_param(params[0].type_annotation, &module.arena) {
                        self.add_error_at(
                            "this parameter is not allowed in top-level function",
                            decl.span.line,
                            decl.span.column,
                        );
                    }
                    // Generic function: push type_bindings so type_from_ast resolves type
                    // parameters as rigid vars; the predeclared type matches check_decl
                    // (avoids generic params being mis-resolved as Adt).
                    if !type_params.is_empty() {
                        self.push_type_bindings(
                            &type_params.iter().map(|tp| {
                                (tp.name, tp.kind.as_ref().map(|k| SemKind::from_ast(k)))
                            }).collect::<Vec<_>>(),
                        );
                    }
                    // All functions are predeclared (including generics): generic functions use
                    // rigid vars as type parameters, solving forward-reference issues (function
                    // bodies can reference later-defined same-module functions).
                    let param_types: Vec<TypeHandle> = params
                        .iter()
                        .map(|p| match p.type_annotation {
                            Some(ta) => self.type_from_ast(ta, &module.arena),
                            None => self.arena.fresh_type_var(),
                        })
                        .collect();
                    // async function: the user-declared return type X actually denotes
                    // Async<X> (aligned with check_decl/Lambda).
                    // - If the user already wrote Async<X> explicitly, do not double-wrap.
                    // - Otherwise wrap as Async<ret_ty_raw>.
                    let ret_ty_raw = match return_type {
                        Some(rt) => self.type_from_ast(*rt, &module.arena),
                        None => self.arena.fresh_type_var(),
                    };
                    let ret_ty = self.wrap_async_return(ret_ty_raw, *is_async);
                    let fn_ty = self.arena.make_fn(
                        param_types.into_boxed_slice(),
                        ret_ty,
                    );
                    let paired = seen_fns.get(name)
                        .is_some_and(|(sync, asynchronous)| sync.is_some() && asynchronous.is_some());
                    if paired && *is_async {
                        async_members.push((name, fn_ty));
                    } else {
                        // A pair's visible bare binding always uses its sync member,
                        // independent of declaration order. Async-only functions keep
                        // their existing cold-handle binding.
                        self.sema_result.env.define(module_env, name, fn_ty);
                    }
                    // Raw declarations stay on the std layer. Applications
                    // receive only the exported prelude bindings at the root.
                    if is_ambient_exported(attributes) && crate::module::StdlibEmbed::is_default(module.name) {
                        let target = if crate::module::StdlibEmbed::is_primitive(module.name) {
                            self.sema_result.module_envs.get("std.layer").copied().unwrap_or(root_env)
                        } else {
                            root_env
                        };
                        if !(paired && *is_async) {
                            self.sema_result.env.define(target, name, fn_ty);
                        }
                    }
                    // Generic function: pop type_bindings (symmetric with check_decl).
                    if !type_params.is_empty() {
                        self.pop_type_bindings();
                    }
                }
                Decl::TypeDecl { name, type_params, base_types, def, .. } => {
                    // Predeclare the type constructor. The self type uses the
                    // module-scoped CANONICAL name (user modules are
                    // module-qualified) so Adt identity matches registration.
                    // Generic types bind their type params here (mirroring
                    // check_decl): ctor field types then resolve `T` to the
                    // rigid param instead of a junk named Adt, and the return
                    // carries the parameterized shape — the predeclare binding
                    // is now signature-identical to check_decl's, so the
                    // first-wins define order is benign.
                    let canonical: Box<str> = self.sema_result.resolve_type_key(name).into();
                    if !type_params.is_empty() {
                        self.push_type_bindings(
                            &type_params.iter().map(|tp| {
                                (tp.name, tp.kind.as_ref().map(|k| SemKind::from_ast(k)))
                            }).collect::<Vec<_>>(),
                        );
                    }
                    let self_ty = if type_params.is_empty() {
                        self.arena.make_adt(canonical.clone(), Box::new([]))
                    } else {
                        let type_args: Vec<TypeHandle> = type_params.iter()
                            .map(|tp| self.lookup_type_binding(tp.name)
                                .unwrap_or_else(|| self.arena.fresh_rigid_var()))
                            .collect();
                        self.arena.make_adt(canonical.clone(), type_args.into_boxed_slice())
                    };
                    // Inheritance: the child's registered CtorDefInfo carries
                    // the MERGED field list (base fields + own) while the AST
                    // ctor shows only the own fields (`= Child()` has none) —
                    // build the ctor fn type from sema's merged view so the
                    // env binding is callable with the full signature.
                    let merged_ctor_reprs: Option<Vec<TypeRepr>> = if base_types.is_empty() {
                        None
                    } else {
                        self.sema_result
                            .get_type_def(*name)
                            .and_then(|d| d.constructors.first())
                            .map(|c| c.field_type_reprs.to_vec())
                    };
                    // Constructors: std/builtin modules keep the historical
                    // root_env `redefine` (they own the bare-name layer and
                    // must override module aliases like `DateTime`). USER
                    // modules bind into their own module_env — env-chain
                    // lookup then shadows the root/std binding, so a local
                    // `type List` with constructor `List` wins inside the
                    // module without clobbering the std ctor for everyone —
                    // plus a first-wins root_env define for the legacy
                    // cross-module bare-call compatibility.
                    let is_stdlib_mod = module
                        .name
                        .starts_with("std/")
                        || module.name.starts_with("builtin/");
                    match def {
                        crate::ast::Ast::TypeDef::Adt { constructors } => {
                            for ctor in constructors.iter() {
                                let ctor_fn_ty = match &merged_ctor_reprs {
                                    Some(reprs) => {
                                        // Merged view: (inherited + own fields) -> Child.
                                        // Return is always a plain Adt. A rigid-var self_ty here
                                        // defeats Path 0b's ctor-receiver module-fn
                                        // fallback for generic children).
                                        let child_adt = self.arena.make_adt(canonical.clone(), Box::new([]));
                                        let param_types: Vec<TypeHandle> = reprs
                                            .iter()
                                            .map(|r| self.type_repr_to_handle(r))
                                            .collect();
                                        if param_types.is_empty() {
                                            child_adt
                                        } else {
                                            self.arena.make_fn(param_types.into_boxed_slice(), child_adt)
                                        }
                                    }
                                    None => {
                                        // Mirror check_decl's binding: params
                                        // from the AST (type params bound
                                        // above), return = self_ty (the
                                        // parameterized shape for generics);
                                        // nullary ctors bind as the value.
                                        let param_types: Vec<TypeHandle> = ctor
                                            .fields
                                            .iter()
                                            .map(|f| self.type_from_ast(f.ty, &module.arena))
                                            .collect();
                                        if param_types.is_empty() {
                                            self_ty
                                        } else {
                                            self.arena.make_fn(
                                                param_types.into_boxed_slice(),
                                                self_ty,
                                            )
                                        }
                                    }
                                };
                                if is_stdlib_mod {
                                    self.sema_result.env.redefine(module_env, ctor.name, ctor_fn_ty);
                                    self.sema_result.env.redefine(root_env, ctor.name, ctor_fn_ty);
                                } else {
                                    self.sema_result.env.define(module_env, ctor.name, ctor_fn_ty);
                                    self.sema_result.env.define(root_env, ctor.name, ctor_fn_ty);
                                }
                                // Record constructor short name → module env (Zig @This semantics),
                                // so `TypeName.free_func(args)` can fall back to lookup a
                                // in-module free function.
                                self.ctor_module_envs.insert(ctor.name.to_string(), module_env);
                            }
                        }
                        crate::ast::Ast::TypeDef::Newtype { name: ctor_name, inner } => {
                            // newtype constructor: (inner) -> Self.
                            let inner_ty = self.type_from_ast(*inner, &module.arena);
                            let ctor_fn_ty = self.arena.make_fn(
                                vec![inner_ty].into_boxed_slice(),
                                self_ty,
                            );
                            if is_stdlib_mod {
                                self.sema_result.env.redefine(module_env, ctor_name, ctor_fn_ty);
                                self.sema_result.env.redefine(root_env, ctor_name, ctor_fn_ty);
                            } else {
                                self.sema_result.env.define(module_env, ctor_name, ctor_fn_ty);
                                self.sema_result.env.define(root_env, ctor_name, ctor_fn_ty);
                            }
                            // Record constructor short name → module env (Zig @This semantics),
                            // so `TypeName.free_func(args)` can fall back to lookup a
                            // in-module free function.
                            self.ctor_module_envs.insert(ctor_name.to_string(), module_env);
                        }
                        _ => {}
                    }
                    if !type_params.is_empty() {
                        self.pop_type_bindings();
                    }
                    let _ = self_ty;
                }
                _ => {}
            }
        }
        let async_prefix = module_path.as_deref().map(|path| format!("{}.", path));
        if let Some(prefix) = async_prefix.as_deref() {
            self.sema_result.function_pairs.retain(|_, (_, target)| !target.starts_with(prefix));
        }
        for (name, async_ty) in async_members {
            if let Some(sync_ty) = self.sema_result.env.lookup_local(module_env, name) {
                let target = module_path.as_deref()
                    .map(|path| format!("{}.{}$async", path, name))
                    .unwrap_or_else(|| format!("{}$async", name));
                self.sema_result.function_pairs.insert(
                    sync_ty,
                    (async_ty, target.into_boxed_str()),
                );
            }
        }
    }

    /// Check for cyclic type aliases (Bug #80).
    ///
    /// For each alias defined in this module, follows the canonical `target_type_name`
    /// chain to detect cycles. The existing `visiting`-based cycle detection in
    /// `resolve_name_to_type` / `resolve_named_type_resolved` is ineffective because the
    /// `target_type` short-circuit (returning the pre-resolved TypeHandle directly) bypasses
    /// the recursive `target_type_name` path where cycle detection lives.
    ///
    /// This function reports a `cyclic type alias` error for each cycle found, e.g.:
    /// `type A = B` + `type B = A` → `cyclic type alias: A -> B -> A`.
    pub(super) fn check_alias_cycles(&mut self, module: &str) {
        use crate::sema::Sema::TypeDefKind;
        let Some(owned) = self.sema_result.module_ownership.type_def_indices.get(module) else {
            return;
        };
        let mut checked = FxHashSet::default();
        let mut cycles = Vec::new();
        for &root in owned {
            let mut idx = root;
            let mut chain = Vec::new();
            let mut positions = FxHashMap::default();
            while let Some(def) = self.sema_result.type_defs.get(&idx) {
                if def.kind != TypeDefKind::Alias || checked.contains(&idx) {
                    break;
                }
                if let Some(&start) = positions.get(&idx) {
                    let cycle: &mut [&str] = &mut chain[start..];
                    // Use the same path in diagnostics for every entry into a cycle.
                    let first = cycle.iter().enumerate().min_by_key(|(_, name)| *name).unwrap().0;
                    cycle.rotate_left(first);
                    cycles.push(format!("cyclic type alias: {} -> {}", cycle.join(" -> "), cycle[0]));
                    break;
                }
                positions.insert(idx, chain.len());
                chain.push(def.name.as_ref());
                // Alias targets were resolved in the defining module during populate.
                let Some(target) = def.target_type_name.as_deref().and_then(|n| self.sema_result.type_def_idx(n)) else {
                    break;
                };
                idx = target;
            }
            checked.extend(positions.into_keys());
        }
        for message in cycles {
            if !self.sema_result.errors.iter().any(|err| err.message.as_ref() == message) {
                self.sema_result.add_error(crate::sema::Sema::SemaError::new_with_path(
                    &message, module, 0, 0,
                ));
            }
        }
    }

    // Type and trait registration can run several times, including before
    // module diagnostics are collected. Validate each pair here in source order.
    fn check_method_pairs(
        &mut self,
        kind: &str,
        methods: &[crate::ast::Ast::MethodDecl<'_>],
        ast: &AstArena<'_>,
    ) {
        for (i, method) in methods.iter().enumerate() {
            let Some(other) = methods[..i].iter().find(|m| {
                m.name == method.name && m.is_async != method.is_async
            }) else { continue };
            if !function_pair_signature_matches(
                &method.type_params, &method.params, &other.type_params, &other.params, ast,
            ) {
                self.add_error_at(
                    &format!("sync and async overloads of {kind} '{}' must have matching parameter and generic signatures", method.name),
                    method.span.line,
                    method.span.column,
                );
            }
        }
    }

    /// Checks a single declaration (infers function body / expression).
    ///
    /// Takes `&Decl` and `decl_span` as separate parameters: top-level declarations get
    /// span+node from `Spanned<Decl>`, while nested `LocalDecl`'s `Box<Decl>` has no span and
    /// the caller supplies it from the enclosing Stmt.
    pub(super) fn check_decl(&mut self, decl: &Decl<'_>, decl_span: crate::ast::Ast::Span, ast: &AstArena<'_>, env: EnvId) {
        match decl {
            Decl::FunDecl { name, type_params, params, return_type, body, extern_c_body, is_async, attributes, .. } => {
                // Prelude visibility does not grant privileges. Only Raw
                // declarations on the embedded manifest may use host attributes.
                let is_builtin = crate::module::StdlibEmbed::is_primitive(&self.current_module_name);
                if !is_builtin {
                    for attr in attributes {
                        match attr.name {
                            // Phase 2c(2026-09-05):tag 收紧 builtin-only —— std 本体
                            // 的 @internal 已清标(私有函数由 IR 规则统一守卫:
                            // std 非 pub 一律用户禁调),打标即错。
                            crate::ffi::ATTR_INTERNAL if !is_builtin => self.add_error_at(
                                "attribute '@internal' is reserved for builtin modules",
                                decl_span.line,
                                decl_span.column,
                            ),
                            crate::ffi::ATTR_EXTERN | crate::ffi::ATTR_C_INCLUDE => self.add_error_at(
                                &format!("attribute '@{}' is only allowed in builtin (stdlib) modules", attr.name),
                                decl_span.line,
                                decl_span.column,
                            ),
                            _ => {}
                        }
                    }
                    if extern_c_body.is_some_and(|body| !body.is_empty()) {
                        self.add_error_at(
                            "inline C body (#{ }#) is only allowed in builtin (stdlib) modules",
                            decl_span.line,
                            decl_span.column,
                        );
                    }
                }
                // Top-level functions disallow a self parameter (detected via the ThisType type
                // node, not by parameter name; self is only allowed inside type/trait block methods).
                if !params.is_empty() && self.is_this_param(params[0].type_annotation, ast) {
                    self.add_error_at(
                        "this parameter is not allowed in top-level function",
                        decl_span.line,
                        decl_span.column,
                    );
                }
                // Create a child environment for the function.
                let fn_env = self.sema_result.env.child(env);
                // Type parameter bindings.
                if !type_params.is_empty() {
                    self.push_type_bindings(
                        &type_params.iter().map(|tp| {
                            (tp.name, tp.kind.as_ref().map(|k| SemKind::from_ast(k)))
                        }).collect::<Vec<_>>(),
                    );
                }
                self.check_async_return_annotation(
                    &format!("function '{}'", name),
                    *is_async,
                    *return_type,
                    ast,
                    decl_span.line,
                    decl_span.column,
                );
                // @extern("C") function: register the signature but skip body type checking
                // (the body is C code, not a Frond expression).
                if extern_c_body.is_some_and(|body| !body.is_empty()) {
                    if !type_params.is_empty() {
                        self.pop_type_bindings();
                    }
                    let _ = name;
                    return;
                }
                // Parameter bindings (also collect parameter types to build the function type).
                let param_types: Vec<TypeHandle> = params.iter().map(|p| {
                    let param_ty = match p.type_annotation {
                        Some(ta) => self.type_from_ast(ta, ast),
                        None => self.arena.fresh_type_var(),
                    };
                    self.sema_result.env.define(fn_env, p.name, param_ty);
                    param_ty
                }).collect();
                // Return type (use fresh_type_var when unannotated; later unified with the body type).
                // async function: the user-declared return type X actually denotes Async<X>
                // (aligned with the Lambda/Zig implementation).
                // - If the user already wrote Async<X> explicitly, do not double-wrap.
                // - Otherwise wrap as Async<ret_ty_raw>.
                let ret_ty_raw = match return_type {
                    Some(rt) => self.type_from_ast(*rt, ast),
                    None => self.arena.fresh_type_var(),
                };
                let ret_ty = self.wrap_async_return(ret_ty_raw, *is_async);
                // Build the function type and register it into fn_env (supports recursive
                // self-reference) and env (supports subsequent references).
                // Top-level functions were already predeclared by predeclare_declarations; define
                // returns false and does not overwrite.
                let fn_ty = self.arena.make_fn(
                    param_types.into_boxed_slice(),
                    ret_ty,
                );
                let recursive_binding = self.sema_result.env.lookup_local(env, name)
                    .filter(|ty| self.sema_result.function_pairs.contains_key(ty))
                    .unwrap_or(fn_ty);
                self.sema_result.env.define(fn_env, *name, recursive_binding);
                self.sema_result.env.define(env, *name, fn_ty);
                // Set the expected return type.
                let prev_return = self.expected_return;
                // The callable's signature stores Async<T>, while expressions
                // inside its body produce T. Keep a nested Async<T> intact.
                let body_return_ty = self.return_body_type(ret_ty, *is_async);
                self.expected_return = Some(body_return_ty);
                // Infer the function body.
                let body_ty = self.infer_expr(*body, ast, fn_env, self.expected_return);
                self.check_async_body_task_result(
                    &format!("function '{}'", name), ret_ty, body_ty, *is_async,
                    decl_span.line, decl_span.column,
                );
                // Restore.
                self.expected_return = prev_return;
                // Unify the return type with the body type:
                // - Unannotated return type: ret_ty is a fresh TypeVar; bind via unify_or_constrain.
                // - Annotated return type: unify via unify_return_type. A deferred
                //   constraint retries against the async body result, not its signature wrapper.
                //   On failure, register an Equality constraint for the solver to retry later.
                if return_type.is_none() {
                    self.unify_or_constrain(ret_ty, body_ty);
                } else if self.unify_return_type(ret_ty, body_ty, decl_span.line, decl_span.column).is_err() {
                    let body_result_ty = self.return_body_type(ret_ty, *is_async);
                    self.solver.add_equality(body_result_ty, body_ty);
                }
                // Non-void declared return type with no trailing expression and no
                // return/throw would silently return garbage at runtime — reject it.
                if return_type.is_some() {
                    self.check_missing_return_value(
                        &format!("function '{}'", name),
                        ret_ty,
                        *body,
                        body_ty,
                        ast,
                        decl_span.line,
                        decl_span.column,
                    );
                    // Sync Throw-returning function with a bare non-Throw tail:
                    // the from_datetime_utc/scanln leak class. ret_ty arrives
                    // Async-wrapped for async funs, which the helper filters out.
                    self.check_throw_tail_wrapped(
                        &format!("function '{}'", name),
                        ret_ty,
                        *body,
                        body_ty,
                        ast,
                        decl_span.line,
                        decl_span.column,
                    );
                }
                if !is_async {
                    self.check_sync_fun_async_return(
                        &format!("function '{}'", name),
                        ret_ty,
                        body_ty,
                        *body,
                        ast,
                        decl_span.line,
                        decl_span.column,
                    );
                }
                if !type_params.is_empty() {
                    self.pop_type_bindings();
                }
                let _ = name;
            }
            Decl::ExprDecl { expr, stmt, .. } => {
                if let Some(s) = stmt {
                    let _ = self.infer_stmt(*s, ast, env);
                } else {
                    let _ = self.infer_expr(*expr, ast, env, None);
                }
            }
            Decl::TypeDecl { name, type_params, base_types, def, implemented_traits, methods, .. } => {
                // Register the nested type definition into sema_result (so constructor calls are
                // recognized during type checking).
                ast_type_decl_to_type_def(self.arena, self.sema_result, *name, type_params, base_types, def, ast, decl_span, &self.current_module_name);
                // Register methods into TypeDefInfo.methods (indexed by method_idx).
                // This mirrors what `populate_module` does for top-level TypeDecls. Without this,
                // `lookup_method_idx` cannot find local-type methods and IR dispatch returns void.
                self.check_method_pairs("method", methods, ast);
                for method in methods.iter() {
                    crate::sema::Sema::ast_method_to_func_sig_pub(self.arena, self.sema_result, *name, method, ast);
                }
                // Type parameter bindings (including kind registration): so references to the
                // generic parameter T inside the type block can be resolved from
                // type_binding_stack.
                if !type_params.is_empty() {
                    self.push_type_bindings(
                        &type_params.iter().map(|tp| {
                            (tp.name, tp.kind.as_ref().map(|k| SemKind::from_ast(k)))
                        }).collect::<Vec<_>>(),
                    );
                }
                // Build the ADT type handle (canonical name — module-qualified
                // for user modules, matching registration).
                let canonical: Box<str> = self.sema_result.resolve_type_key(name).into();
                let self_ty = if type_params.is_empty() {
                    self.arena.make_adt(canonical.clone(), Box::new([]))
                } else {
                    // Generic type: build Adt { name, type_args: [rigid_T, ...] }.
                    // Use the rigid var from type_binding_stack as type_args, to avoid producing
                    // unresolved TypeVars when fresh_type_var is used as self_ty.
                    let type_args: Vec<TypeHandle> = type_params.iter()
                        .map(|tp| self.lookup_type_binding(tp.name)
                            .unwrap_or_else(|| self.arena.fresh_type_var()))
                        .collect();
                    self.arena.make_adt(canonical.clone(), type_args.into_boxed_slice())
                };
                // Register constructor function types into the current env (so Call expressions
                // can find the constructors).
                match def {
                    crate::ast::Ast::TypeDef::Record { fields } => {
                        let param_types: Vec<TypeHandle> = fields.iter().map(|f| {
                            self.type_from_ast(f.ty, ast)
                        }).collect();
                        let fn_ty = self.arena.make_fn(
                            param_types.into_boxed_slice(),
                            self_ty,
                        );
                        self.sema_result.env.define(env, *name, fn_ty);
                    }
                    crate::ast::Ast::TypeDef::Adt { constructors } => {
                        // Inheritance: children with bases bind the ctor fn type
                        // from sema's MERGED ctor (base fields + own) — the AST
                        // ctor only shows own fields (`= Child()` has none), so
                        // the AST-derived binding would shadow predeclare's
                        // merged Fn with a bare Adt value type.
                        let merged_reprs: Option<Vec<TypeRepr>> = if base_types.is_empty() {
                            None
                        } else {
                            self.sema_result
                                .get_type_def(*name)
                                .and_then(|d| d.constructors.first())
                                .map(|c| c.field_type_reprs.to_vec())
                        };
                        for ctor in constructors {
                            let fn_ty = match &merged_reprs {
                                Some(reprs) => {
                                    let child_adt = self.arena.make_adt(canonical.clone(), Box::new([]));
                                    let param_types: Vec<TypeHandle> = reprs
                                        .iter()
                                        .map(|r| self.type_repr_to_handle(r))
                                        .collect();
                                    if param_types.is_empty() {
                                        child_adt
                                    } else {
                                        self.arena.make_fn(param_types.into_boxed_slice(), child_adt)
                                    }
                                }
                                None => {
                                    let param_types: Vec<TypeHandle> = ctor.fields.iter().map(|f| {
                                        self.type_from_ast(f.ty, ast)
                                    }).collect();
                                    if param_types.is_empty() {
                                        // Zero-argument variants are values, not functions.
                                        self_ty
                                    } else {
                                        self.arena.make_fn(
                                            param_types.into_boxed_slice(),
                                            self_ty,
                                        )
                                    }
                                }
                            };
                            self.sema_result.env.define(env, ctor.name, fn_ty);
                        }
                    }
                    crate::ast::Ast::TypeDef::Alias { .. } | crate::ast::Ast::TypeDef::Newtype { .. } => {}
                }
                // Type method checking.
                self.push_this_type(self_ty);
                // Expose the implemented trait names to method-body inference:
                // `super.method(...)` resolves against the trait-default layer of
                // these traits (see infer_super_method_call).
                self.current_type_decl_traits = Some({
                    // Canonical keys — matches registration and the witness
                    // table (module-scoped resolution).
                    let mut ts: Vec<Box<str>> = implemented_traits
                        .iter()
                        .map(|t| self.sema_result.resolve_trait_key(t.trait_name).into_boxed_str())
                        .collect();
                    for t in ts.clone() {
                        for pt in self.sema_result.trait_parent_closure(t.as_ref()) {
                            if !ts.iter().any(|x| x.as_ref() == pt.as_ref()) {
                                ts.push(pt);
                            }
                        }
                    }
                    ts
                });
                // First register all methods as functions into env (supports bare-name method
                // call syntax `method(recv, args)`), then check method bodies (avoids
                // forward-reference issues).
                for method in methods.iter() {
                    self.check_async_return_annotation(
                        &format!("method '{}'", method.name),
                        method.is_async,
                        method.return_type,
                        ast,
                        decl_span.line,
                        decl_span.column,
                    );
                    let m_param_types: Vec<TypeHandle> = method.params.iter().map(|p| {
                        if self.is_this_param(p.type_annotation, ast) {
                            self_ty
                        } else {
                            match p.type_annotation {
                                Some(ta) => self.type_from_ast(ta, ast),
                                None => self.arena.fresh_type_var(),
                            }
                        }
                    }).collect();
                    let m_ret_ty_raw = match method.return_type {
                        Some(rt) => self.type_from_ast(rt, ast),
                        None => self.arena.fresh_type_var(),
                    };
                    // async method: wrap the return type as Async<T> (aligned with top-level
                    // FunDecl/predeclare; root cause D).
                    let m_ret_ty = self.wrap_async_return(m_ret_ty_raw, method.is_async);
                    let m_fn_ty = self.arena.make_fn(
                        m_param_types.into_boxed_slice(),
                        m_ret_ty,
                    );
                    self.sema_result.env.define(env, method.name, m_fn_ty);
                }
                for method in methods.iter() {
                    if let Some(body) = method.body {
                        let method_env = self.sema_result.env.child(env);
                        for param in method.params.iter() {
                            let param_ty = if self.is_this_param(param.type_annotation, ast) {
                                self.infer_this_param(param.type_annotation, ast)
                            } else {
                                match param.type_annotation {
                                    Some(ta) => self.type_from_ast(ta, ast),
                                    None => self.arena.fresh_type_var(),
                                }
                            };
                            self.sema_result.env.define(method_env, param.name, param_ty);
                        }
                        let prev_return = self.expected_return;
                        let ret_ty_raw = method.return_type.map(|rt| self.type_from_ast(rt, ast));
                        // async method: wrap the return type as Async<T> (aligned with FunDecl;
                        // root cause D); unify_return_type unfolds the Async layer to unify the
                        // inner type with the body type.
                        let ret_ty = ret_ty_raw.map(|t| self.wrap_async_return(t, method.is_async));
                        let body_return_ty = ret_ty.map(|t| self.return_body_type(t, method.is_async));
                        self.expected_return = body_return_ty;
                        let body_ty = self.infer_expr(body, ast, method_env, body_return_ty);
                        if let Some(ret) = ret_ty {
                            self.check_async_body_task_result(
                                &format!("method '{}'", method.name), ret, body_ty,
                                method.is_async, decl_span.line, decl_span.column,
                            );
                        }
                        self.expected_return = prev_return;
                        // Non-void declared return type with no trailing expression and no
                        // return/throw would silently return garbage at runtime — reject it.
                        if let Some(r) = ret_ty {
                            self.check_missing_return_value(
                                &format!("method '{}'", method.name),
                                r,
                                body,
                                body_ty,
                                ast,
                                decl_span.line,
                                decl_span.column,
                            );
                        }
                        // Unify the method body type with the declared return type (aligned with
                        // FunDecl):
                        // - Unannotated return type: ret_ty is None → fresh_type_var; bind via
                        //   unify_or_constrain.
                        // - Annotated return type: unify via unify_return_type (handles async
                        //   unfolding); on failure, register an Equality constraint for the
                        //   solver to retry later.
                        // This lets fresh vars produced by expressions that don't depend on
                        // `expected` (e.g. FieldAccess) be solved via ret_ty, avoiding orphan
                        // TypeVars.
                        let ret = ret_ty.unwrap_or_else(|| self.arena.fresh_type_var());
                        if method.return_type.is_none() {
                            self.unify_or_constrain(ret, body_ty);
                        } else if self.unify_return_type(ret, body_ty, decl_span.line, decl_span.column).is_err() {
                            let body_result_ty = self.return_body_type(ret, method.is_async);
                            self.solver.add_equality(body_result_ty, body_ty);
                        }
                        // Sync Throw-returning method with a bare non-Throw tail
                        // (the from_datetime_utc/scanln leak class). ret_ty arrives
                        // Async-wrapped for async methods, which the helper filters.
                        if let Some(r) = ret_ty {
                            self.check_throw_tail_wrapped(
                                &format!("method '{}'", method.name),
                                r,
                                body,
                                body_ty,
                                ast,
                                decl_span.line,
                                decl_span.column,
                            );
                        }
                        if !method.is_async {
                            self.check_sync_fun_async_return(
                                &format!("method '{}'", method.name),
                                ret,
                                body_ty,
                                body,
                                ast,
                                decl_span.line,
                                decl_span.column,
                            );
                        }
                    }
                }
                self.current_type_decl_traits = None;
                self.pop_this_type();
                if !type_params.is_empty() {
                    self.pop_type_bindings();
                }
            }
            Decl::TraitDecl { name, type_params, parents, methods, .. } => {
                // Register the nested trait definition into sema_result (so trait type
                // annotations are recognized).
                self.check_method_pairs("trait method", methods, ast);
                ast_trait_decl_to_trait_def(self.arena, self.sema_result, name, parents, methods, ast, &self.current_module_name);
                // Type parameter bindings (including kind registration): so references to
                // generic parameters inside the trait block can be resolved from
                // type_binding_stack.
                if !type_params.is_empty() {
                    self.push_type_bindings(
                        &type_params.iter().map(|tp| {
                            (tp.name, tp.kind.as_ref().map(|k| SemKind::from_ast(k)))
                        }).collect::<Vec<_>>(),
                    );
                }
                let self_var = self.push_this_type_var();
                // Canonical trait key — matches registration (user-module
                // traits are module-qualified).
                self.current_trait_name = Some(
                    self.sema_result.resolve_trait_key(name).into_boxed_str(),
                );
                for method in methods.iter() {
                    self.check_async_return_annotation(
                        &format!("trait method '{}'", method.name),
                        method.is_async,
                        method.return_type,
                        ast,
                        decl_span.line,
                        decl_span.column,
                    );
                    if let Some(body) = method.body {
                        let method_env = self.sema_result.env.child(env);
                        for param in method.params.iter() {
                            let param_ty = if self.is_this_param(param.type_annotation, ast) {
                                self.infer_this_param(param.type_annotation, ast)
                            } else {
                                match param.type_annotation {
                                    Some(ta) => self.type_from_ast(ta, ast),
                                    None => self.arena.fresh_type_var(),
                                }
                            };
                            self.sema_result.env.define(method_env, param.name, param_ty);
                        }
                        let prev_return = self.expected_return;
                        let ret_ty_raw = method.return_type.map(|rt| self.type_from_ast(rt, ast));
                        // async default method: wrap the return type as Async<T> (aligned with
                        // FunDecl; root cause D); unify_return_type unfolds the Async layer to
                        // unify the inner type with the body type.
                        let ret_ty = ret_ty_raw.map(|t| self.wrap_async_return(t, method.is_async));
                        let body_return_ty = ret_ty.map(|t| self.return_body_type(t, method.is_async));
                        self.expected_return = body_return_ty;
                        let body_ty = self.infer_expr(body, ast, method_env, body_return_ty);
                        if let Some(ret) = ret_ty {
                            self.check_async_body_task_result(
                                &format!("trait method '{}'", method.name), ret, body_ty,
                                method.is_async, decl_span.line, decl_span.column,
                            );
                        }
                        self.expected_return = prev_return;
                        // Non-void declared return type with no trailing expression and no
                        // return/throw would silently return garbage at runtime — reject it.
                        if let Some(r) = ret_ty {
                            self.check_missing_return_value(
                                &format!("method '{}'", method.name),
                                r,
                                body,
                                body_ty,
                                ast,
                                decl_span.line,
                                decl_span.column,
                            );
                        }
                        // Unify the method body type with the declared return type (aligned with
                        // FunDecl):
                        // - Unannotated return type: ret_ty is None → fresh_type_var; bind via
                        //   unify_or_constrain.
                        // - Annotated return type: unify via unify_return_type (handles async
                        //   unfolding); on failure, register an Equality constraint for the
                        //   solver to retry later.
                        // This lets fresh vars produced by expressions that don't depend on
                        // `expected` (e.g. FieldAccess) be solved via ret_ty, avoiding orphan
                        // TypeVars.
                        let ret = ret_ty.unwrap_or_else(|| self.arena.fresh_type_var());
                        if method.return_type.is_none() {
                            self.unify_or_constrain(ret, body_ty);
                        } else if self.unify_return_type(ret, body_ty, decl_span.line, decl_span.column).is_err() {
                            let body_result_ty = self.return_body_type(ret, method.is_async);
                            self.solver.add_equality(body_result_ty, body_ty);
                        }
                        // Sync Throw-returning method with a bare non-Throw tail
                        // (the from_datetime_utc/scanln leak class). ret_ty arrives
                        // Async-wrapped for async methods, which the helper filters.
                        if let Some(r) = ret_ty {
                            self.check_throw_tail_wrapped(
                                &format!("method '{}'", method.name),
                                r,
                                body,
                                body_ty,
                                ast,
                                decl_span.line,
                                decl_span.column,
                            );
                        }
                        if !method.is_async {
                            self.check_sync_fun_async_return(
                                &format!("method '{}'", method.name),
                                ret,
                                body_ty,
                                body,
                                ast,
                                decl_span.line,
                                decl_span.column,
                            );
                        }
                    }
                }
                self.pop_this_type();
                self.current_trait_name = None;
                if !type_params.is_empty() {
                    self.pop_type_bindings();
                }
                let _ = (name, self_var);
            }
            _ => {}
        }
    }

    /// Runs kind_check on all type annotations in the module.
    pub(super) fn run_kind_checks(&mut self, module: &Module<'_>) {
        let mut errors = Vec::new();
        for decl in module.declarations.iter() {
            match &decl.node {
                Decl::FunDecl { params, return_type, .. } => {
                    for p in params.iter() {
                        if let Some(ta) = p.type_annotation {
                            check_type_node(self.sema_result, &module.arena, ta, &[], &mut errors);
                        }
                    }
                    if let Some(rt) = return_type {
                        check_type_node(self.sema_result, &module.arena, *rt, &[], &mut errors);
                    }
                }
                Decl::TypeDecl { def: crate::ast::Ast::TypeDef::Adt { constructors }, .. } => {
                    for ctor in constructors.iter() {
                        for f in ctor.fields.iter() {
                            check_type_node(
                                self.sema_result,
                                &module.arena,
                                f.ty,
                                &[],
                                &mut errors,
                            );
                        }
                        if let Some(rt) = ctor.return_type {
                            check_type_node(
                                self.sema_result,
                                &module.arena,
                                rt,
                                &[],
                                &mut errors,
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        for e in errors {
            self.sema_result.add_error(e);
        }
    }

}

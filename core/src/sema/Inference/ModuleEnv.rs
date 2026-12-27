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
    if left_type_params.len() != right_type_params.len() || left_params.len() != right_params.len()
    {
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
    pub(super) fn is_compiler_module(&self) -> bool {
        self.current_module_name.starts_with("std/")
            || self.current_module_name.starts_with("builtin/")
            || self.current_module_name.starts_with("runtime/abi/")
    }

    /// The namespace itself may be public while a child or a same-named
    /// constructor is private. Check the concrete target on every access.
    pub(super) fn can_access_module_member(&self, path: &str, name: &str) -> bool {
        if self.is_compiler_module() || module_logical_path(&self.current_module_name).as_deref() == Some(path) {
            return true;
        }
        let sema = &*self.sema_result;
        crate::sema::Sema::module_path_is_public(sema, path)
            && (sema.public_module_members.get(path).is_some_and(|names| names.contains(name))
                || crate::sema::Sema::module_path_is_public(sema, &format!("{path}.{name}")))
    }

    pub(super) fn visible_value_constructors(&self, name: &str) -> Vec<&CtorDefInfo> {
        let caller = &self.current_module_name;
        if let Some(ctors) = self.sema_result.selected_constructors(caller, name) {
            return ctors;
        }
        self.sema_result.get_ctor_defs(name).into_iter().filter(|ctor| {
            self.is_compiler_module() || ctor.def_module.as_ref() == caller
                || crate::module::StdlibEmbed::PRELUDE_FILES.iter().any(|(path, _)| *path == ctor.def_module.as_ref())
        }).collect()
    }

    /// Registers builtin functions into the environment.
    pub fn register_builtins(&mut self, env: EnvId) {
        // Panic: (str) -> void
        let str_ty = self.make_builtin(Type::Str);
        let void_ty = self.make_builtin(Type::Void);
        let panic_fn = self.arena.make_fn(vec![str_ty].into_boxed_slice(), void_ty);
        self.sema_result.env.define(env, "Panic", panic_fn);

        // type/type_name has been converted to a frond wrapper (see Reflect.frond::type_name).
        // Sema no longer registers the `type` builtin.

        // Ok: ∀T,E. (T) -> Throw<T, E>
        // Registered with rigid vars (generic parameters); at call sites instantiate_fn_type
        // instantiates them to fresh non-rigid vars.
        let val_ty = self.arena.fresh_rigid_var();
        let err_ty = self.arena.fresh_rigid_var();
        let throw_ty = self.arena.make_throw(val_ty, err_ty);
        let ok_fn = self
            .arena
            .make_fn(vec![val_ty].into_boxed_slice(), throw_ty);
        self.sema_result.env.define(env, "Ok", ok_fn);

        // Numeric type constructors: i8/i16/.../f64 etc. as ∀T. (T) -> Self.
        // Registered with rigid vars; instantiated by instantiate_fn_type at call sites.
        for (name, ct) in numeric_builtin_names() {
            let param = self.arena.fresh_rigid_var();
            let ret_ty = self.make_builtin(ct);
            let fn_ty = self.arena.make_fn(vec![param].into_boxed_slice(), ret_ty);
            self.sema_result.env.define(env, name, fn_ty);
        }

        // channel<T>(capacity: usize) -> Channel<T>
        // Builtin channel constructor: creates a Channel<T> with the given capacity.
        let usize_ty = self.make_builtin(Type::Usize);
        let t_var3 = self.arena.fresh_rigid_var();
        let chan_ret = self.arena.make_channel(t_var3);
        let chan_fn = self
            .arena
            .make_fn(vec![usize_ty].into_boxed_slice(), chan_ret);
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
        // Package membership is not lexical scope. A user module must not
        // inherit its siblings, ancestors or other modules' import aliases.
        // Entry points can be created lazily, outside register_module_aliases.
        // Their filenames and directory names must not appear in root scope.
        let compiler_module = full_path == "std"
            || full_path.starts_with("std.")
            || full_path == "builtin"
            || full_path.starts_with("builtin.")
            || full_path == "runtime.abi"
            || full_path.starts_with("runtime.abi.");
        let user_root = (!compiler_module).then(|| self.sema_result.env.root());
        let mut current_path = String::new();
        let mut parent_env = if compiler_module {
            root_env
        } else {
            self.sema_result.module_envs.get("__user.layer").copied().unwrap_or(root_env)
        };
        for (i, seg) in segments.iter().enumerate() {
            if i > 0 {
                current_path.push('.');
            }
            current_path.push_str(seg);
            // Env for the current path segment: reuse if present, otherwise create.
            let env_id = if let Some(&eid) = self.sema_result.module_envs.get(&current_path) {
                eid
            } else {
                let eid = self.sema_result.env.child(user_root.unwrap_or(parent_env));
                self.sema_result
                    .module_envs
                    .insert(current_path.clone(), eid);
                eid
            };
            // Register the current segment's short name → ModuleRef in the parent env so that
            // level-by-level field access can resolve it.
            // First segment is registered in root_env; subsequent segments in their parent path env.
            let mod_ref_ty = self
                .arena
                .make_module_ref(current_path.clone().into_boxed_str(), env_id);
            // Do not overwrite existing bindings (user's explicit import / constructor takes priority).
            self.sema_result.env.define(parent_env, seg, mod_ref_ty);
            parent_env = env_id;
        }
        parent_env
    }

    pub(super) fn private_std_function(&self, scope: EnvId, name: &str) -> bool {
        !self.current_module_name.starts_with("std/")
            && !self.current_module_name.starts_with("builtin/")
            && !self.current_module_name.starts_with("runtime/abi/")
            && self
                .sema_result
                .private_std_functions
                .get(&scope)
                .is_some_and(|names| names.contains(name))
    }

    pub(super) fn private_function_error(&mut self, name: &str, line: u32, column: u32) {
        self.add_error_at(
            &format!("'{name}' is @internal (a stdlib implementation primitive)"),
            line,
            column,
        );
    }

    /// Registers module path environments without exposing unimported modules.
    /// User modules live under a private layer and become visible only through
    /// an explicit import alias. Standard modules live under the std layer.
    pub fn register_module_aliases(
        &mut self,
        root_env: EnvId,
        std_env: EnvId,
        module_paths: &[String],
    ) {
        let user_env = *self
            .sema_result
            .module_envs
            .entry("__user.layer".to_string())
            .or_insert_with(|| self.sema_result.env.child(root_env));
        for path in module_paths {
            if path.is_empty() {
                continue;
            }
            let is_std = path == "std"
                || path.starts_with("std.")
                || path.starts_with("builtin.")
                || path == "runtime.abi"
                || path.starts_with("runtime.abi.");
            // The hierarchy is anchored on a hidden layer so only explicit
            // import aliases expose its ModuleRefs to application code.
            let anchor = if is_std { std_env } else { user_env };
            // Ensure the module hierarchy env exists (including intermediate path prefixes).
            let module_env = self.ensure_module_env(path, anchor);
            if !is_std {
                continue;
            }
            // Only compiler-owned modules share short names in the std layer.
            if let Some(last_seg) = path.rsplit('.').next() {
                if !last_seg.is_empty() && path.contains('.') {
                    // Do not overwrite existing bindings.
                    if self.sema_result.env.lookup(anchor, last_seg).is_none() {
                        let mod_ref_ty = self
                            .arena
                            .make_module_ref(path.clone().into_boxed_str(), module_env);
                        self.sema_result.env.define(anchor, last_seg, mod_ref_ty);
                    }
                }
            }
        }
    }

    /// Processes namespace imports and explicitly selected members.
    pub(super) fn process_import_decls(&mut self, module: &Module<'_>, env: EnvId) {
        let module_scope = module_logical_path(module.name)
            .map(|path| self.ensure_module_env(&path, env))
            .unwrap_or(env);
        let application = !module.name.starts_with("std/")
            && !module.name.starts_with("builtin/")
            && !module.name.starts_with("runtime/abi/");
        // The same child module can be named by a direct import or by
        // selecting it from its parent. Compare canonical targets in both cases.
        let mut seen: FxHashMap<String, String> = FxHashMap::default();
        let root = self.sema_result.env.root();
        let mut declared_names = FxHashSet::default();
        let mut values = FxHashMap::default();
        for decl in &module.declarations {
            // Only constructors of different types and sync/async pairs
            // have a separate overload resolution step. Other collisions
            // could dispatch a public binding to a private declaration.
            let mut value = |name: &str, kind: &str| {
                if let Some(previous) = values.insert(name.to_string(), kind.to_string()) {
                    if previous != kind || kind == "global" {
                        self.add_error_at(
                            &format!("{kind} '{name}' conflicts with a {previous} in this module"),
                            decl.span.line, decl.span.column,
                        );
                    }
                }
            };
            match &decl.node {
                Decl::FunDecl { name, .. } => {
                    value(name, "function");
                    declared_names.insert((*name).to_string());
                }
                Decl::TraitDecl { name, .. } => {
                    declared_names.insert((*name).to_string());
                }
                Decl::ExprDecl { stmt: Some(stmt), .. } => {
                    if let Stmt::ValDecl { name, .. } | Stmt::VarDecl { name, .. } =
                        &module.arena.stmt(*stmt).node
                    {
                        value(name, "global");
                        declared_names.insert((*name).to_string());
                    }
                }
                Decl::TypeDecl { name, def, .. } => {
                    declared_names.insert((*name).to_string());
                    match def {
                        crate::ast::Ast::TypeDef::Adt { constructors } => {
                            for ctor in constructors {
                                value(ctor.name, "constructor");
                                declared_names.insert(ctor.name.to_string());
                            }
                        }
                        crate::ast::Ast::TypeDef::Newtype { name, .. } => {
                            value(name, "constructor");
                            declared_names.insert((*name).to_string());
                        }
                        crate::ast::Ast::TypeDef::Record { .. } => value(name, "constructor"),
                        crate::ast::Ast::TypeDef::Alias { .. } => {}
                    }
                }
                _ => {}
            }
        }

        for decl in &module.declarations {
            let Decl::ImportDecl {
                module_path,
                items,
                alias,
                ..
            } = &decl.node
            else {
                continue;
            };
            if module_path.is_empty() {
                continue;
            }
            let source_path = module_path.join(".");
            crate::sema::Sema::record_module_import(self.sema_result, module.name, &source_path);
            let full_path =
                crate::sema::Sema::canonical_import_path(self.sema_result, &source_path);
            let module_env = self.ensure_module_env(&full_path, env);
            let is_std_path = full_path == "std" || full_path.starts_with("std.");
            let known_module_path = is_std_path
                || self
                    .sema_result
                    .user_module_paths
                    .iter()
                    .any(|path| path == &full_path)
                || self.sema_result.public_package_paths.contains(&full_path)
                || self.sema_result.public_module_paths.contains(&full_path);
            if application
                && full_path != "std"
                && known_module_path
                && !crate::sema::Sema::module_path_is_public(self.sema_result, &full_path)
            {
                self.add_error_at(
                    &format!("module '{}' is not publicly exported", full_path),
                    decl.span.line,
                    decl.span.column,
                );
                continue;
            }

            match items {
                None => {
                    let local = alias.unwrap_or_else(|| *module_path.last().unwrap());
                    if let Some(previous) = seen.get(local) {
                        if previous == &full_path {
                            self.add_warning_at(
                                &format!(
                                    "module '{}' imported more than once as '{}'",
                                    full_path, local
                                ),
                                decl.span.line,
                                decl.span.column,
                            );
                        } else {
                            self.add_error_at(
                                &format!("module alias '{}' already refers to '{}', cannot also refer to '{}'", local, previous, full_path),
                                decl.span.line,
                                decl.span.column,
                            );
                        }
                        continue;
                    }
                    if declared_names.contains(local) {
                        self.add_error_at(
                            &format!(
                                "module alias '{}' conflicts with a declaration in this module",
                                local
                            ),
                            decl.span.line,
                            decl.span.column,
                        );
                        continue;
                    }

                    seen.insert(local.to_string(), full_path.clone());
                    if let Some(existing) = self.sema_result.env.lookup(module_scope, local) {
                        match self.arena.get(self.arena.resolve(existing)) {
                            Type::ModuleRef(_) => {
                                let (existing_path, _) =
                                    self.arena.module_ref_parts(self.arena.resolve(existing));
                                if existing_path.as_ref() != full_path {
                                    self.add_error_at(
                                        &format!(
                                            "module alias '{}' is already bound to '{}'",
                                            local, existing_path
                                        ),
                                        decl.span.line,
                                        decl.span.column,
                                    );
                                    continue;
                                }
                            }
                            _ => {
                                self.add_error_at(
                                    &format!(
                                        "module alias '{}' conflicts with an existing binding",
                                        local
                                    ),
                                    decl.span.line,
                                    decl.span.column,
                                );
                                continue;
                            }
                        }
                    }
                    let module_ref = self
                        .arena
                        .make_module_ref(full_path.clone().into_boxed_str(), module_env);
                    if !self.sema_result.env.define(module_scope, local, module_ref) {
                        if let Some(existing) =
                            self.sema_result.env.lookup_local(module_scope, local)
                        {
                            let same = matches!(
                                self.arena.get(self.arena.resolve(existing)),
                                Type::ModuleRef(_)
                            ) && self
                                .arena
                                .module_ref_parts(self.arena.resolve(existing))
                                .0
                                .as_ref()
                                == full_path;
                            if !same {
                                self.add_error_at(
                                    &format!(
                                        "module alias '{}' conflicts with an existing binding",
                                        local
                                    ),
                                    decl.span.line,
                                    decl.span.column,
                                );
                            }
                        }
                    }
                }
                Some(items) => {
                    for item in items {
                        let local = item.alias.unwrap_or(item.name);
                        let public_member = self
                            .sema_result
                            .public_module_members
                            .get(&full_path)
                            .is_some_and(|members| members.contains(item.name));
                        let public_type_or_trait = [
                            &self.sema_result.public_module_types,
                            &self.sema_result.public_module_traits,
                        ].iter().any(|index| index.get(&full_path)
                            .is_some_and(|names| names.contains(item.name)));
                        let target_mangled = format!("{}.{}", full_path, item.name);
                        let public_child = crate::sema::Sema::module_path_is_public(
                            self.sema_result, &target_mangled,
                        );
                        if application
                            && (!crate::sema::Sema::module_path_is_public(
                                self.sema_result,
                                &full_path,
                            )
                                || self.private_std_function(module_env, item.name)
                                || (!public_member && !public_child && !public_type_or_trait))
                        {
                            self.add_error_at(
                                &format!(
                                    "'{}.{}' is private or not exported",
                                    full_path, item.name
                                ),
                                decl.span.line,
                                decl.span.column,
                            );
                            continue;
                        }
                        // Type-only bindings do not enter the value environment.
                        // Check their local names before skipping value lookup.
                        if declared_names.contains(local)
                            || (application && self.sema_result.env.lookup_local(root, local).is_some())
                        {
                            self.add_error_at(
                                &format!("imported name '{}' conflicts with an existing binding", local),
                                decl.span.line, decl.span.column,
                            );
                            continue;
                        }
                        if let Some(previous) = seen.get(local) {
                            if previous == &target_mangled && public_child {
                                self.add_warning_at(
                                    &format!("module '{}' imported more than once as '{}'", target_mangled, local),
                                    decl.span.line, decl.span.column,
                                );
                            } else if previous == &target_mangled {
                                self.add_error_at(
                                    &format!("member '{}' imported more than once as '{}'", target_mangled, local),
                                    decl.span.line, decl.span.column,
                                );
                            } else {
                                self.add_error_at(
                                    &format!("import alias '{}' already refers to '{}', cannot also refer to '{}'", local, previous, target_mangled),
                                    decl.span.line, decl.span.column,
                                );
                            }
                            continue;
                        }
                        seen.insert(local.to_string(), target_mangled.clone());
                        // A type-only import cannot copy an unrelated private
                        // value from the module's lexical environment.
                        if application && !public_member && !public_child {
                            continue;
                        }
                        if public_child {
                            crate::sema::Sema::record_module_alias(
                                self.sema_result, module.name, &target_mangled, local,
                            );
                        }
                        // Type aliases, traits, and record/type declarations
                        // without a value constructor are valid selective
                        // imports in type position. They are recorded during
                        // the predeclare pass in the explicit type/trait alias
                        // tables, so there is no value binding to copy here.
                        let has_type_target = self
                            .sema_result
                            .explicit_type_aliases
                            .get(module.name)
                            .and_then(|aliases| aliases.get(local))
                            .is_some_and(|target| self.sema_result.type_def_has(target));
                        let has_trait_target = self
                            .sema_result
                            .explicit_trait_aliases
                            .get(module.name)
                            .and_then(|aliases| aliases.get(local))
                            .is_some_and(|target| self.sema_result.trait_def_has(target));
                        if (has_type_target || has_trait_target)
                            && self
                                .sema_result
                                .env
                                .lookup_local(module_env, item.name)
                                .is_none()
                        {
                            continue;
                        }
                        let Some(sym_ty) = self.sema_result.env.lookup_local(module_env, item.name)
                        else {
                            self.add_error_at(
                                &format!(
                                    "module '{}' has no public member '{}'",
                                    full_path, item.name
                                ),
                                decl.span.line,
                                decl.span.column,
                            );
                            continue;
                        };
                        if let Some(existing) = self.sema_result.env.lookup(module_scope, local) {
                            if existing != sym_ty {
                                self.add_error_at(
                                    &format!(
                                        "imported name '{}' conflicts with an existing binding",
                                        local
                                    ),
                                    decl.span.line,
                                    decl.span.column,
                                );
                                continue;
                            }
                        }
                        if !self.sema_result.env.define(module_scope, local, sym_ty) {
                            if self.sema_result.env.lookup_local(module_scope, local)
                                != Some(sym_ty)
                            {
                                self.add_error_at(
                                    &format!(
                                        "imported name '{}' conflicts with an existing binding",
                                        local
                                    ),
                                    decl.span.line,
                                    decl.span.column,
                                );
                                continue;
                            }
                        }
                        match self
                            .sema_result
                            .get_import_alias(module.name, local)
                            .cloned()
                        {
                            Some(crate::sema::Sema::AliasTarget::Symbol(previous))
                                if previous.as_ref() == target_mangled =>
                            {
                                self.add_warning_at(
                                    &format!(
                                        "member '{}.{}' imported more than once as '{}'",
                                        full_path, item.name, local
                                    ),
                                    decl.span.line,
                                    decl.span.column,
                                );
                                self.sema_result
                                    .module_ownership
                                    .alias_keys
                                    .entry(module.name.to_string())
                                    .or_default()
                                    .insert(local.to_string());
                            }
                            Some(_) => {
                                self.add_error_at(
                                    &format!(
                                        "import alias '{}' is already bound to a different member",
                                        local
                                    ),
                                    decl.span.line,
                                    decl.span.column,
                                );
                            }
                            None => {
                                self.sema_result.put_import_alias(
                                    module.name,
                                    local,
                                    crate::sema::Sema::AliasTarget::Symbol(
                                        target_mangled.into_boxed_str(),
                                    ),
                                );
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
            if let Decl::TypeDecl {
                name,
                implemented_traits,
                methods,
                ..
            } = &decl.node
            {
                // Look up type_id (using type_def_index + FIRST_DYNAMIC_TYPE_ID offset).
                // The AST name resolves to its module-scoped canonical key.
                let canonical = self.sema_result.resolve_type_key(name);
                let type_id = self
                    .sema_result
                    .type_def_idx(canonical.as_str())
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
            let type_id = self
                .sema_result
                .type_def_idx(canonical.as_str())
                .map(|idx| dynamic_type_id(idx));
            if let Some(tid) = type_id {
                let mut slots = FxHashMap::default();
                for (method_name, method_idx) in method_slots_vec {
                    slots.insert(method_name.into_boxed_str(), method_idx);
                }
                self.sema_result
                    .witness_table
                    .register(&trait_name, tid, &canonical, slots);
                // Record module ownership for incremental purge (witness key).
                let mod_name = self.current_module_name.clone();
                self.sema_result
                    .module_ownership
                    .witness_keys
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

    fn refresh_module_visibility(&mut self, module: &Module<'_>) {
        let logical = match crate::sema::Sema::module_logical_path(module.name) {
            Some(path) => crate::sema::Sema::canonical_import_path(self.sema_result, &path),
            None => return,
        };
        let mut public_names = FxHashSet::default();
        let mut public_types = FxHashSet::default();
        let mut public_traits = FxHashSet::default();
        let mut pack_children = FxHashSet::default();
        let package_path = logical.strip_suffix(".pack");
        for decl in &module.declarations {
            match &decl.node {
                Decl::ExprDecl { stmt: Some(stmt), .. } => {
                    if let Stmt::ValDecl { name, visibility, .. }
                        | Stmt::VarDecl { name, visibility, .. } = &module.arena.stmt(*stmt).node
                    {
                        if matches!(visibility, crate::ast::Ast::Visibility::Public) {
                            public_names.insert((*name).to_string());
                        }
                    }
                }
                crate::ast::Ast::Decl::FunDecl {
                    name,
                    attributes,
                    visibility,
                    ..
                } if matches!(visibility, crate::ast::Ast::Visibility::Public)
                    && !attributes.iter().any(|a| a.name == "internal") =>
                {
                    public_names.insert((*name).to_string());
                }
                crate::ast::Ast::Decl::TypeDecl {
                    name,
                    def,
                    visibility,
                    ..
                } if matches!(visibility, crate::ast::Ast::Visibility::Public) => {
                    public_types.insert((*name).to_string());
                    match def {
                        crate::ast::Ast::TypeDef::Adt { constructors } => {
                            public_names.extend(constructors.iter().map(|c| c.name.to_string()));
                        }
                        crate::ast::Ast::TypeDef::Newtype { name, .. } => {
                            public_names.insert((*name).to_string());
                        }
                        crate::ast::Ast::TypeDef::Record { .. } => {
                            public_names.insert((*name).to_string());
                        }
                        crate::ast::Ast::TypeDef::Alias { .. } => {}
                    }
                }
                crate::ast::Ast::Decl::TraitDecl {
                    name, visibility, ..
                } if matches!(visibility, crate::ast::Ast::Visibility::Public) => {
                    public_traits.insert((*name).to_string());
                }
                crate::ast::Ast::Decl::PackDecl {
                    name,
                    visibility: crate::ast::Ast::Visibility::Public,
                } => {
                    if let Some(parent) = package_path {
                        pack_children.insert(format!("{parent}.{name}"));
                    }
                }
                _ => {}
            }
        }
        self.sema_result
            .public_module_members
            .insert(logical.clone(), public_names);
        self.sema_result.public_module_types.insert(logical.clone(), public_types);
        let is_package = package_path.is_some();
        self.sema_result.public_module_traits.insert(logical, public_traits);
        // Only a manifest can authorize child modules. Replacing its set
        // also revokes old exports after an incremental edit.
        if is_package {
            self.sema_result
                .public_pack_members
                .insert(module.name.to_string(), pack_children);
            self.sema_result.public_package_paths.clear();
            self.sema_result.public_module_paths.clear();
            for (pack_module, children) in &self.sema_result.public_pack_members {
                if let Some(pack_path) = crate::sema::Sema::module_logical_path(pack_module) {
                    let package_path = pack_path.strip_suffix(".pack").unwrap_or(&pack_path);
                    self.sema_result
                        .public_package_paths
                        .insert(crate::sema::Sema::canonical_import_path(
                            self.sema_result,
                            package_path,
                        ));
                }
                self.sema_result
                    .public_module_paths
                    .extend(children.iter().cloned());
            }
        }
    }

    fn bind_module_constructor(
        &mut self,
        module: &Module<'_>,
        module_env: EnvId,
        name: &str,
        binding: TypeHandle,
        public: bool,
    ) {
        // Imported values copy one environment binding. A private namesake
        // must never win that binding by declaration order. Calls with
        // multiple visible owners resolve them separately.
        if public {
            self.sema_result.env.redefine(module_env, name, binding);
            if crate::module::StdlibEmbed::PRELUDE_FILES
                .iter()
                .any(|(key, _)| *key == module.name)
            {
                let root = self.sema_result.env.root();
                self.sema_result.env.define(root, name, binding);
            }
        } else {
            self.sema_result.env.define(module_env, name, binding);
        }
        self.ctor_module_envs.insert(name.to_string(), module_env);
    }

    // Preparation populates bindings for all modules. Only the per-module
    // check has the right diagnostic context and runs once per declaration.
    pub(super) fn predeclare_module(
        &mut self,
        module: &Module<'_>,
        root_env: EnvId,
        checking: bool,
    ) {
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
        self.refresh_module_visibility(module);
        self.sema_result.pending_own_types = collect_module_type_names(module);
        self.sema_result.pending_own_traits = collect_module_trait_names(module);
        for decl in &module.declarations {
            if let crate::ast::Ast::Decl::ImportDecl {
                module_path,
                items,
                alias,
                ..
            } = &decl.node
            {
                if !module_path.is_empty() {
                    let full_path = module_path.join(".");
                    record_module_import(self.sema_result, module.name, &full_path);
                    let local = (*alias).unwrap_or_else(|| *module_path.last().unwrap());
                    if items.is_none() {
                        crate::sema::Sema::record_module_alias(
                            self.sema_result,
                            module.name,
                            &full_path,
                            local,
                        );
                    } else if let Some(items) = items {
                        for item in items {
                            crate::sema::Sema::record_selective_type_alias(
                                self.sema_result,
                                module.name,
                                &full_path,
                                item.name,
                                item.alias.unwrap_or(item.name),
                            );
                        }
                    }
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
            if let Decl::FunDecl {
                name,
                type_params,
                params,
                is_async,
                visibility,
                ..
            } = &decl.node
            {
                let modes = seen_fns.entry(name).or_insert((None, None));
                let already_defined = if *is_async {
                    modes.1.is_some()
                } else {
                    modes.0.is_some()
                };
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
                        if let Decl::FunDecl {
                            type_params: other_tps,
                            params: other_params,
                            visibility: other_visibility,
                            ..
                        } = other_decl
                        {
                            if visibility != other_visibility {
                                self.add_error_at(
                                    &format!("sync and async overloads of function '{name}' must have matching visibility"),
                                    decl.span.line, decl.span.column,
                                );
                            }
                            if !function_pair_signature_matches(
                                type_params,
                                params,
                                other_tps,
                                other_params,
                                &module.arena,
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
                Decl::FunDecl {
                    name,
                    type_params,
                    params,
                    return_type,
                    is_async,
                    attributes,
                    visibility,
                    ..
                } => {
                    if (module.name.starts_with("std/")
                        && !matches!(visibility, crate::ast::Ast::Visibility::Public))
                        || crate::module::StdlibEmbed::is_abi_module(module.name)
                    {
                        self.sema_result
                            .private_std_functions
                            .entry(module_env)
                            .or_default()
                            .insert(name.to_string());
                    }
                    // Top-level functions disallow a self parameter (detected via the ThisType
                    // type node, not by parameter name).
                    if !params.is_empty()
                        && self.is_this_param(params[0].type_annotation, &module.arena)
                    {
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
                            &type_params
                                .iter()
                                .map(|tp| (tp.name, tp.kind.as_ref().map(|k| SemKind::from_ast(k))))
                                .collect::<Vec<_>>(),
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
                    let fn_ty = self.arena.make_fn(param_types.into_boxed_slice(), ret_ty);
                    let paired = seen_fns.get(name).is_some_and(|(sync, asynchronous)| {
                        sync.is_some() && asynchronous.is_some()
                    });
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
                    if is_ambient_exported(attributes)
                        && crate::module::StdlibEmbed::is_default(module.name)
                    {
                        let target = if crate::module::StdlibEmbed::is_abi_module(module.name) {
                            self.sema_result
                                .module_envs
                                .get("std.layer")
                                .copied()
                                .unwrap_or(root_env)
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
                Decl::TypeDecl {
                    name,
                    type_params,
                    base_types,
                    def,
                    visibility,
                    ..
                } => {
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
                            &type_params
                                .iter()
                                .map(|tp| (tp.name, tp.kind.as_ref().map(|k| SemKind::from_ast(k))))
                                .collect::<Vec<_>>(),
                        );
                    }
                    let self_ty = if type_params.is_empty() {
                        self.arena.make_adt(canonical.clone(), Box::new([]))
                    } else {
                        let type_args: Vec<TypeHandle> = type_params
                            .iter()
                            .map(|tp| {
                                self.lookup_type_binding(tp.name)
                                    .unwrap_or_else(|| self.arena.fresh_rigid_var())
                            })
                            .collect();
                        self.arena
                            .make_adt(canonical.clone(), type_args.into_boxed_slice())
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
                    let public_ctor = matches!(visibility, crate::ast::Ast::Visibility::Public);
                    match def {
                        crate::ast::Ast::TypeDef::Adt { constructors } => {
                            for ctor in constructors.iter() {
                                let ctor_fn_ty = match &merged_ctor_reprs {
                                    Some(reprs) => {
                                        // Merged view: (inherited + own fields) -> Child.
                                        // Return is always a plain Adt. A rigid-var self_ty here
                                        // defeats Path 0b's ctor-receiver module-fn
                                        // fallback for generic children).
                                        let child_adt =
                                            self.arena.make_adt(canonical.clone(), Box::new([]));
                                        let param_types: Vec<TypeHandle> = reprs
                                            .iter()
                                            .map(|r| self.type_repr_to_handle(r))
                                            .collect();
                                        if param_types.is_empty() {
                                            child_adt
                                        } else {
                                            self.arena
                                                .make_fn(param_types.into_boxed_slice(), child_adt)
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
                                            self.arena
                                                .make_fn(param_types.into_boxed_slice(), self_ty)
                                        }
                                    }
                                };
                                self.bind_module_constructor(
                                    module, module_env, ctor.name, ctor_fn_ty, public_ctor,
                                );
                            }
                        }
                        crate::ast::Ast::TypeDef::Record { fields } => {
                            let params: Vec<_> = match &merged_ctor_reprs {
                                Some(reprs) => reprs
                                    .iter()
                                    .map(|r| self.type_repr_to_handle(r))
                                    .collect(),
                                None => fields
                                    .iter()
                                    .map(|f| self.type_from_ast(f.ty, &module.arena))
                                    .collect(),
                            };
                            let signature = self.arena.make_fn(params.into_boxed_slice(), self_ty);
                            self.bind_module_constructor(
                                module, module_env, name, signature, public_ctor,
                            );
                        }
                        crate::ast::Ast::TypeDef::Newtype {
                            name: ctor_name,
                            inner,
                        } => {
                            // newtype constructor: (inner) -> Self.
                            let inner_ty = self.type_from_ast(*inner, &module.arena);
                            let ctor_fn_ty = self
                                .arena
                                .make_fn(vec![inner_ty].into_boxed_slice(), self_ty);
                            self.bind_module_constructor(
                                module, module_env, ctor_name, ctor_fn_ty, public_ctor,
                            );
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
            self.sema_result
                .function_pairs
                .retain(|_, (_, target)| !target.starts_with(prefix));
        }
        for (name, async_ty) in async_members {
            if let Some(sync_ty) = self.sema_result.env.lookup_local(module_env, name) {
                let target = module_path
                    .as_deref()
                    .map(|path| format!("{}.{}$async", path, name))
                    .unwrap_or_else(|| format!("{}$async", name));
                self.sema_result
                    .function_pairs
                    .insert(sync_ty, (async_ty, target.into_boxed_str()));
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
        let Some(owned) = self
            .sema_result
            .module_ownership
            .type_def_indices
            .get(module)
        else {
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
                    let first = cycle
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, name)| *name)
                        .unwrap()
                        .0;
                    cycle.rotate_left(first);
                    cycles.push(format!(
                        "cyclic type alias: {} -> {}",
                        cycle.join(" -> "),
                        cycle[0]
                    ));
                    break;
                }
                positions.insert(idx, chain.len());
                chain.push(def.name.as_ref());
                // Alias targets were resolved in the defining module during populate.
                let Some(target) = def
                    .target_type_name
                    .as_deref()
                    .and_then(|n| self.sema_result.type_def_idx(n))
                else {
                    break;
                };
                idx = target;
            }
            checked.extend(positions.into_keys());
        }
        for message in cycles {
            if !self
                .sema_result
                .errors
                .iter()
                .any(|err| err.message.as_ref() == message)
            {
                self.sema_result
                    .add_error(crate::sema::Sema::SemaError::new_with_path(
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
            let Some(other) = methods[..i]
                .iter()
                .find(|m| m.name == method.name && m.is_async != method.is_async)
            else {
                continue;
            };
            if !function_pair_signature_matches(
                &method.type_params,
                &method.params,
                &other.type_params,
                &other.params,
                ast,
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
    pub(super) fn check_decl(
        &mut self,
        decl: &Decl<'_>,
        decl_span: crate::ast::Ast::Span,
        ast: &AstArena<'_>,
        env: EnvId,
    ) {
        if let Decl::TypeDecl { type_params, .. } | Decl::TraitDecl { type_params, .. }
            | Decl::FunDecl { type_params, .. } = decl
        {
            for bound in type_params.iter().flat_map(|param| &param.bounds) {
                self.check_bound_visibility(bound, ast, decl_span);
            }
        }
        if let Decl::TypeDecl { methods, .. } | Decl::TraitDecl { methods, .. } = decl {
            for method in methods {
                for bound in method.type_params.iter().flat_map(|param| &param.bounds) {
                    self.check_bound_visibility(bound, ast, method.span);
                }
            }
        }
        match decl {
            Decl::FunDecl {
                name,
                type_params,
                params,
                return_type,
                body,
                extern_c_body,
                is_async,
                attributes,
                ..
            } => {
                // Prelude visibility does not grant privileges. Only Raw
                // declarations on the embedded manifest may use host attributes.
                let is_abi_module =
                    crate::module::StdlibEmbed::is_abi_module(&self.current_module_name);
                if !is_abi_module {
                    for attr in attributes {
                        match attr.name {
                            // Phase 2c(2026-09-05):tag 收紧 builtin-only —— std 本体
                            // 的 @internal 已清标(私有函数由 IR 规则统一守卫:
                            // std 非 pub 一律用户禁调),打标即错。
                            crate::ffi::ATTR_INTERNAL if !is_abi_module => self.add_error_at(
                                "attribute '@internal' is reserved for compiler-owned ABI modules",
                                decl_span.line,
                                decl_span.column,
                            ),
                            crate::ffi::ATTR_EXTERN | crate::ffi::ATTR_C_INCLUDE => self
                                .add_error_at(
                                    &format!(
                                    "attribute '@{}' is only allowed in compiler-owned ABI modules",
                                    attr.name
                                ),
                                    decl_span.line,
                                    decl_span.column,
                                ),
                            _ => {}
                        }
                    }
                    if extern_c_body.is_some_and(|body| !body.is_empty()) {
                        self.add_error_at(
                            "inline C body (#{ }#) is only allowed in compiler-owned ABI modules",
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
                        &type_params
                            .iter()
                            .map(|tp| (tp.name, tp.kind.as_ref().map(|k| SemKind::from_ast(k))))
                            .collect::<Vec<_>>(),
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
                // Both external declarations and inline C bodies have a synthetic
                // VoidLit in the AST. Only the declared signature has a Frond type.
                if extern_c_body.is_some() {
                    if !type_params.is_empty() {
                        self.pop_type_bindings();
                    }
                    let _ = name;
                    return;
                }
                // Parameter bindings (also collect parameter types to build the function type).
                let param_types: Vec<TypeHandle> = params
                    .iter()
                    .map(|p| {
                        let param_ty = match p.type_annotation {
                            Some(ta) => self.type_from_ast(ta, ast),
                            None => self.arena.fresh_type_var(),
                        };
                        self.sema_result.env.define(fn_env, p.name, param_ty);
                        param_ty
                    })
                    .collect();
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
                let fn_ty = self.arena.make_fn(param_types.into_boxed_slice(), ret_ty);
                let recursive_binding = self
                    .sema_result
                    .env
                    .lookup_local(env, name)
                    .filter(|ty| self.sema_result.function_pairs.contains_key(ty))
                    .unwrap_or(fn_ty);
                self.sema_result
                    .env
                    .define(fn_env, *name, recursive_binding);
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
                    &format!("function '{}'", name),
                    ret_ty,
                    body_ty,
                    *is_async,
                    decl_span.line,
                    decl_span.column,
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
                } else if self
                    .unify_return_type(ret_ty, body_ty, decl_span.line, decl_span.column)
                    .is_err()
                {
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
            Decl::TypeDecl {
                name,
                type_params,
                base_types,
                def,
                implemented_traits,
                methods,
                ..
            } => {
                for bound in base_types.iter().chain(implemented_traits) {
                    self.check_bound_visibility(bound, ast, decl_span);
                }
                // Register the nested type definition into sema_result (so constructor calls are
                // recognized during type checking).
                ast_type_decl_to_type_def(
                    self.arena,
                    self.sema_result,
                    *name,
                    type_params,
                    base_types,
                    def,
                    ast,
                    decl_span,
                    &self.current_module_name,
                );
                // Register methods into TypeDefInfo.methods (indexed by method_idx).
                // This mirrors what `populate_module` does for top-level TypeDecls. Without this,
                // `lookup_method_idx` cannot find local-type methods and IR dispatch returns void.
                self.check_method_pairs("method", methods, ast);
                for method in methods.iter() {
                    crate::sema::Sema::ast_method_to_func_sig_pub(
                        self.arena,
                        self.sema_result,
                        *name,
                        method,
                        ast,
                    );
                }
                // Type parameter bindings (including kind registration): so references to the
                // generic parameter T inside the type block can be resolved from
                // type_binding_stack.
                if !type_params.is_empty() {
                    self.push_type_bindings(
                        &type_params
                            .iter()
                            .map(|tp| (tp.name, tp.kind.as_ref().map(|k| SemKind::from_ast(k))))
                            .collect::<Vec<_>>(),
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
                    let type_args: Vec<TypeHandle> = type_params
                        .iter()
                        .map(|tp| {
                            self.lookup_type_binding(tp.name)
                                .unwrap_or_else(|| self.arena.fresh_type_var())
                        })
                        .collect();
                    self.arena
                        .make_adt(canonical.clone(), type_args.into_boxed_slice())
                };
                // Register constructor function types into the current env (so Call expressions
                // can find the constructors).
                match def {
                    crate::ast::Ast::TypeDef::Record { fields } => {
                        let param_types: Vec<TypeHandle> = fields
                            .iter()
                            .map(|f| self.type_from_ast(f.ty, ast))
                            .collect();
                        let fn_ty = self.arena.make_fn(param_types.into_boxed_slice(), self_ty);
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
                                    let child_adt =
                                        self.arena.make_adt(canonical.clone(), Box::new([]));
                                    let param_types: Vec<TypeHandle> =
                                        reprs.iter().map(|r| self.type_repr_to_handle(r)).collect();
                                    if param_types.is_empty() {
                                        child_adt
                                    } else {
                                        self.arena
                                            .make_fn(param_types.into_boxed_slice(), child_adt)
                                    }
                                }
                                None => {
                                    let param_types: Vec<TypeHandle> = ctor
                                        .fields
                                        .iter()
                                        .map(|f| self.type_from_ast(f.ty, ast))
                                        .collect();
                                    if param_types.is_empty() {
                                        // Zero-argument variants are values, not functions.
                                        self_ty
                                    } else {
                                        self.arena.make_fn(param_types.into_boxed_slice(), self_ty)
                                    }
                                }
                            };
                            self.sema_result.env.define(env, ctor.name, fn_ty);
                        }
                    }
                    crate::ast::Ast::TypeDef::Alias { target } => {
                        self.type_from_ast(*target, ast);
                    }
                    crate::ast::Ast::TypeDef::Newtype { .. } => {}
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
                        .map(|t| {
                            self.sema_result
                                .resolve_trait_key(t.trait_name)
                                .into_boxed_str()
                        })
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
                    let m_param_types: Vec<TypeHandle> = method
                        .params
                        .iter()
                        .map(|p| {
                            if self.is_this_param(p.type_annotation, ast) {
                                self_ty
                            } else {
                                match p.type_annotation {
                                    Some(ta) => self.type_from_ast(ta, ast),
                                    None => self.arena.fresh_type_var(),
                                }
                            }
                        })
                        .collect();
                    let m_ret_ty_raw = match method.return_type {
                        Some(rt) => self.type_from_ast(rt, ast),
                        None => self.arena.fresh_type_var(),
                    };
                    // async method: wrap the return type as Async<T> (aligned with top-level
                    // FunDecl/predeclare; root cause D).
                    let m_ret_ty = self.wrap_async_return(m_ret_ty_raw, method.is_async);
                    let m_fn_ty = self
                        .arena
                        .make_fn(m_param_types.into_boxed_slice(), m_ret_ty);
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
                            self.sema_result
                                .env
                                .define(method_env, param.name, param_ty);
                        }
                        let prev_return = self.expected_return;
                        let ret_ty_raw = method.return_type.map(|rt| self.type_from_ast(rt, ast));
                        // async method: wrap the return type as Async<T> (aligned with FunDecl;
                        // root cause D); unify_return_type unfolds the Async layer to unify the
                        // inner type with the body type.
                        let ret_ty = ret_ty_raw.map(|t| self.wrap_async_return(t, method.is_async));
                        let body_return_ty =
                            ret_ty.map(|t| self.return_body_type(t, method.is_async));
                        self.expected_return = body_return_ty;
                        let body_ty = self.infer_expr(body, ast, method_env, body_return_ty);
                        if let Some(ret) = ret_ty {
                            self.check_async_body_task_result(
                                &format!("method '{}'", method.name),
                                ret,
                                body_ty,
                                method.is_async,
                                decl_span.line,
                                decl_span.column,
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
                        } else if self
                            .unify_return_type(ret, body_ty, decl_span.line, decl_span.column)
                            .is_err()
                        {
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
            Decl::TraitDecl {
                name,
                type_params,
                parents,
                methods,
                ..
            } => {
                // Register the nested trait definition into sema_result (so trait type
                // annotations are recognized).
                for parent in parents {
                    self.check_bound_visibility(parent, ast, decl_span);
                }
                self.check_method_pairs("trait method", methods, ast);
                ast_trait_decl_to_trait_def(
                    self.arena,
                    self.sema_result,
                    name,
                    parents,
                    methods,
                    ast,
                    &self.current_module_name,
                );
                // Type parameter bindings (including kind registration): so references to
                // generic parameters inside the trait block can be resolved from
                // type_binding_stack.
                if !type_params.is_empty() {
                    self.push_type_bindings(
                        &type_params
                            .iter()
                            .map(|tp| (tp.name, tp.kind.as_ref().map(|k| SemKind::from_ast(k))))
                            .collect::<Vec<_>>(),
                    );
                }
                let self_var = self.push_this_type_var();
                // Canonical trait key — matches registration (user-module
                // traits are module-qualified).
                self.current_trait_name =
                    Some(self.sema_result.resolve_trait_key(name).into_boxed_str());
                for method in methods.iter() {
                    if method.body.is_none() {
                        for ty in method.params.iter().filter_map(|p| p.type_annotation).chain(method.return_type) {
                            self.type_from_ast(ty, ast);
                        }
                    }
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
                            self.sema_result
                                .env
                                .define(method_env, param.name, param_ty);
                        }
                        let prev_return = self.expected_return;
                        let ret_ty_raw = method.return_type.map(|rt| self.type_from_ast(rt, ast));
                        // async default method: wrap the return type as Async<T> (aligned with
                        // FunDecl; root cause D); unify_return_type unfolds the Async layer to
                        // unify the inner type with the body type.
                        let ret_ty = ret_ty_raw.map(|t| self.wrap_async_return(t, method.is_async));
                        let body_return_ty =
                            ret_ty.map(|t| self.return_body_type(t, method.is_async));
                        self.expected_return = body_return_ty;
                        let body_ty = self.infer_expr(body, ast, method_env, body_return_ty);
                        if let Some(ret) = ret_ty {
                            self.check_async_body_task_result(
                                &format!("trait method '{}'", method.name),
                                ret,
                                body_ty,
                                method.is_async,
                                decl_span.line,
                                decl_span.column,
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
                        } else if self
                            .unify_return_type(ret, body_ty, decl_span.line, decl_span.column)
                            .is_err()
                        {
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
                Decl::FunDecl {
                    params,
                    return_type,
                    ..
                } => {
                    for p in params.iter() {
                        if let Some(ta) = p.type_annotation {
                            check_type_node(self.sema_result, &module.arena, ta, &[], &mut errors);
                        }
                    }
                    if let Some(rt) = return_type {
                        check_type_node(self.sema_result, &module.arena, *rt, &[], &mut errors);
                    }
                }
                Decl::TypeDecl {
                    def: crate::ast::Ast::TypeDef::Adt { constructors },
                    ..
                } => {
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
                            check_type_node(self.sema_result, &module.arena, rt, &[], &mut errors);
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

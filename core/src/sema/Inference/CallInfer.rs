//! CallInfer — Call / method-call inference and member type lookup. Mechanically split from Inference.rs (no logic changes).

use super::*;

fn select_trait_method<'a>(
    methods: impl Iterator<Item = &'a crate::types::TraitMethodSig>,
    method: &str,
    prefer_async: bool,
) -> Option<&'a crate::types::TraitMethodSig> {
    let candidates: Vec<_> = methods.filter(|sig| sig.name.as_ref() == method).collect();
    if candidates.len() <= 1 {
        candidates.first().copied()
    } else {
        candidates
            .into_iter()
            .find(|sig| sig.is_async == prefer_async)
    }
}

impl<'a> InferContext<'a> {
    fn select_function_pair(&mut self, expr: ExprId, scheme: TypeHandle) -> TypeHandle {
        let Some((async_ty, target)) = self.sema_result.function_pairs.get(&scheme).cloned() else {
            return scheme;
        };
        let key = module_expr_key(&self.current_module_name, expr.0 as u64);
        if self.async_call_target == Some(expr) {
            self.sema_result.paired_call_targets.insert(key, target);
            async_ty
        } else {
            let sync_target = target
                .strip_suffix("$async")
                .unwrap_or(&target)
                .to_owned()
                .into_boxed_str();
            self.sema_result
                .paired_call_targets
                .insert(key, sync_target);
            scheme
        }
    }

    /// Arity-mismatch diagnostic (Bug #160): call sites used to silently skip
    /// (`==` guards) or min()-truncate their argument unification, so
    /// wrong-arity calls compiled and the runtime garbage-filled the missing
    /// parameter slots (the "async bare-call null" family). `desc` is a
    /// preformatted callee description, e.g. "function 'two'".
    fn arity_error(&mut self, desc: &str, expected: usize, got: usize, line: u32, column: u32) {
        self.add_error_at(
            &format!("{desc} expects {expected} argument(s) but got {got}"),
            line,
            column,
        );
    }

    /// Diagnostic description for a call callee: bare identifiers name the
    /// function; anything else stays anonymous.
    fn call_callee_desc(&self, callee: ExprId, ast: &AstArena<'_>) -> String {
        match &ast.expr(callee).node {
            Expr::Ident(name) => format!("function '{name}'"),
            _ => "function".to_string(),
        }
    }

    /// An import fixes the module, but need not identify a unique constructor
    /// in it. Prefer an expected owner type, then an exact argument count.
    fn infer_overloaded_constructor_call(
        &mut self,
        ctors: &[CtorDefInfo],
        expr: ExprId,
        args: &[ExprId],
        ast: &AstArena<'_>,
        env: EnvId,
        expected: Option<TypeHandle>,
    ) -> TypeHandle {
        let span = ast.expr(expr).span;
        let expected_name = expected.and_then(|ty| {
            let ty = self.arena.resolve(ty);
            match self.arena.get(ty) {
                Type::Adt(_) => Some(self.arena.adt_parts(ty).0),
                Type::Generic(_) => Some(self.arena.generic_parts(ty).0),
                _ => None,
            }
        });
        let by_type = expected_name.and_then(|name| {
            ctors.iter().find(|ctor| ctor.type_name.as_ref() == name)
        });
        let selected = by_type.or_else(|| {
            let mut matches = ctors.iter().filter(|c| c.field_type_reprs.len() == args.len());
            let first = matches.next()?;
            matches.next().is_none().then_some(first)
        });
        let Some(ctor) = selected else {
            let name = &ctors[0].name;
            let owners: Vec<_> = ctors.iter().map(|c| c.type_name.as_ref()).collect();
            self.add_error_at(
                &format!(
                    "ambiguous constructor '{name}': defined by types [{}]; use Type.{name} to disambiguate or provide a type context",
                    owners.join(", "),
                ),
                span.line,
                span.column,
            );
            return self.arena.fresh_type_var();
        };
        if let Some(msg) = self.ctor_privacy_error(&ctor.type_name, &ctor.name) {
            self.add_error_at(&msg, span.line, span.column);
            return self.arena.fresh_type_var();
        }
        if args.len() > ctor.field_type_reprs.len() {
            self.arity_error(
                &format!("constructor '{}' of type '{}'", ctor.name, ctor.type_name),
                ctor.field_type_reprs.len(),
                args.len(),
                span.line,
                span.column,
            );
        }
        let module = self.instantiation_ctx.as_ref()
            .map(|ctx| &ctx.module_name)
            .unwrap_or(&self.current_module_name);
        self.sema_result.record_ctor_resolution(module, expr.0 as u64, &ctor.type_name);
        for (repr, &arg) in ctor.field_type_reprs.iter().zip(args) {
            let param_ty = self.type_repr_to_handle(repr);
            let arg_ty = self.infer_expr(arg, ast, env, Some(param_ty));
            let sp = ast.expr(arg).span;
            self.unify_call_arg(
                param_ty,
                arg_ty,
                sp.line,
                sp.column,
                matches!(&ast.expr(arg).node, crate::ast::Ast::Expr::NullLit),
            );
        }
        let ret = self.arena.make_adt(ctor.type_name.clone(), Box::new([]));
        if let Some(exp) = expected {
            self.unify_or_constrain(ret, exp);
        }
        ret
    }

    /// Infer an `Expr::Call` expression (extracted from `infer_expr_inner`).
    pub(super) fn infer_call_expr(
        &mut self,
        expr: ExprId,
        ast: &AstArena<'_>,
        env: EnvId,
        expected: Option<TypeHandle>,
    ) -> TypeHandle {
        match &ast.expr(expr).node {
            Expr::Call {
                callee,
                args,
                type_args,
            } => {
                // Scalar type name used as a constructor call (e.g. `u64(x)`): scalar types
                // have no constructors — the correct spelling is a cast. This must run
                // FIRST: a scalar type name otherwise infers as a builtin conversion
                // function type (Fn(scalar) -> scalar), which silently compiles to a
                // target-less Call node evaluating to void (the `__read_u64_le` bug class).
                if let Expr::Ident(name) = &ast.expr(*callee).node {
                    if let Some(tag) = crate::value::ValueTag::from_name(name) {
                        if tag.is_int()
                            || tag.is_float()
                            || matches!(
                                tag,
                                crate::value::ValueTag::Bool | crate::value::ValueTag::Char
                            )
                        {
                            let span = ast.expr(expr).span;
                            self.add_error_at(
                                &format!(
                                    "'{}' is a scalar type and has no constructor; use 'x as {}' for conversion",
                                    name, name
                                ),
                                span.line,
                                span.column,
                            );
                            for &a in args.iter() {
                                let _ = self.infer_expr(a, ast, env, None);
                            }
                            return self.arena.make(Type::Unknown);
                        }
                    }
                }
                // ── S2b+ 调用位专属诊断:callee 裸名在环境/函数表/构造器
                // 表/模块尾段全 miss 时,报 undefined function(值引用位仍
                // undefined variable);命中任一注册表则放行,归属导引文案
                // 由 infer_ident 的升级诊断负责 ──
                if let Expr::Ident(name) = &ast.expr(*callee).node {
                    let in_env = self.sema_result.env.lookup(env, name).is_some();
                    let in_fns = self
                        .sema_result
                        .func_sig_owners
                        .get(&**name)
                        .is_some_and(|o| !o.is_empty());
                    let in_ctors = !self.sema_result.get_ctor_defs(&**name).is_empty();
                    let in_mods = self
                        .sema_result
                        .module_envs
                        .keys()
                        .any(|k| k.rsplit('.').next() == Some(name.as_ref()));
                    // 方法体内放行:裸调可能是隐式 this 方法(方法糖的自由
                    // 函数回落形态,/),由后续分派路径
                    // 处理;真未知名由 Ident 位诊断兜底(traits 家族实证)。
                    let in_method = self.current_this_type().is_some();
                    if !in_env && !in_fns && !in_ctors && !in_mods && !in_method {
                        let span = ast.expr(expr).span;
                        self.add_error_at(
                            &format!("undefined function '{}'", name),
                            span.line,
                            span.column,
                        );
                        for &a in args.iter() {
                            let _ = self.infer_expr(a, ast, env, None);
                        }
                        return self.arena.make(Type::Unknown);
                    }
                }
                // ── Constructor multi-mapping disambiguation ──
                // When callee is an Ident that maps to multiple same-named constructors, disambiguate by priority:
                //   1. Type-oriented: when expected_ty is an Adt, select by type_name
                //   2. Arity: when type-oriented disambiguation fails (expected is a TypeVar or not provided),
                //      select the unique constructor matching by arity
                let callee_ty = if let Expr::Ident(name) = &ast.expr(*callee).node {
                    // owned 克隆:S2 的 Some 臂需要 &mut sema_result 记录裁决,
                    // 借用必须在本语句后终止(引用版本活到整条 if-let 链尾)。
                    let ctors: Vec<_> = self.visible_value_constructors(name).into_iter().cloned().collect();
                    // Privacy gate for BARE constructor calls (same-module calls
                    // pass naturally inside ctor_privacy_error): cross-module
                    // construction through a constructor with any private field
                    // is rejected. Single mapping is decided here; ambiguous
                    // mappings are gated after disambiguation below.
                    if ctors.len() == 1 {
                        let c = &ctors[0];
                        // A public nullary variant cannot authorize an invocation
                        // of a private namesake with a different arity.
                        if !self.is_compiler_module()
                            && self.sema_result.get_import_alias(&self.current_module_name, name).is_some()
                            && args.len() != c.field_type_reprs.len()
                        {
                            let span = ast.expr(expr).span;
                            self.arity_error(
                                &format!("constructor '{name}' of type '{}'", c.type_name),
                                c.field_type_reprs.len(),
                                args.len(),
                                span.line,
                                span.column,
                            );
                            return self.arena.fresh_type_var();
                        }
                        let gate = self.ctor_privacy_error(&c.type_name, &c.name);
                        if let Some(msg) = gate {
                            let span = ast.expr(expr).span;
                            self.add_error_at(&msg, span.line, span.column);
                            return self.arena.fresh_type_var();
                        }
                    }
                    if ctors.len() > 1 {
                        return self.infer_overloaded_constructor_call(
                            &ctors, expr, args, ast, env, expected,
                        );
                    } else if ctors.len() == 1
                        && args.is_empty()
                        && ctors[0].field_type_reprs.is_empty()
                    {
                        // Bug #69: Zero-arg constructor called with `()` syntax.
                        // Zero-arg constructors are registered as values (ADT type), not
                        // function types, so `Unit()` is equivalent to the bare value `Unit`.
                        let rec_mod = self
                            .instantiation_ctx
                            .as_ref()
                            .map(|i| i.module_name.clone())
                            .unwrap_or_else(|| self.current_module_name.clone());
                        self.sema_result.record_ctor_resolution(
                            &rec_mod,
                            expr.0 as u64,
                            ctors[0].type_name.as_ref(),
                        );
                        let ret_ty = self
                            .arena
                            .make_adt(ctors[0].type_name.clone(), Box::new([]));
                        if let Some(exp) = expected {
                            self.unify_or_constrain(ret_ty, exp);
                        }
                        ret_ty
                    } else {
                        // [Implicit this] Try resolving as this.method(args) before
                        // falling through to infer_expr (which would report undefined).
                        if let Some(this_ty) = self.current_this_type() {
                            let call_span = ast.expr(expr).span;
                            let old_prefer_async = self.prefer_async_method;
                            self.prefer_async_method = self.async_call_target == Some(expr);
                            if let Some(fn_ty) = self.lookup_method_type(
                                this_ty,
                                name,
                                call_span.line,
                                call_span.column,
                            ) {
                                self.prefer_async_method = old_prefer_async;
                                let inst_fn = self.instantiate_fn_type(fn_ty);
                                if let Type::Fn(_) = self.arena.get(inst_fn) {
                                    let (params, return_type) = self.arena.fn_parts(inst_fn);
                                    let params: Vec<TypeHandle> = params.to_vec();
                                    // Skip params[0] (this), match args with params[1..].
                                    let n = params.len().min(args.len() + 1);
                                    for i in 1..n {
                                        let arg_ty =
                                            self.infer_expr(args[i - 1], ast, env, Some(params[i]));
                                        let sp = ast.expr(args[i - 1]).span;
                                        self.unify_call_arg(
                                            params[i],
                                            arg_ty,
                                            sp.line,
                                            sp.column,
                                            matches!(
                                                &ast.expr(args[i - 1]).node,
                                                crate::ast::Ast::Expr::NullLit
                                            ),
                                        );
                                    }
                                    // Store callee's ExprInfo so that pending_implicit_this
                                    // (flushed in infer_expr) can attach the implicit_this marker.
                                    // Without this, the marker is lost because we bypass
                                    // infer_expr(callee) on this fast path.
                                    self.store_expr_info(*callee, fn_ty);
                                    let selected_async = matches!(
                                        self.arena.get(self.arena.resolve(return_type)),
                                        Type::Async(_)
                                    );
                                    let method_key = crate::sema::Sema::module_expr_key(
                                        &self.current_module_name,
                                        expr.0 as u64,
                                    );
                                    self.sema_result
                                        .method_async_calls
                                        .insert(method_key, selected_async);
                                    self.pending_implicit_this = Some((
                                        *callee,
                                        crate::sema::Sema::ImplicitThisAccess::Method(
                                            (*name).to_string().into_boxed_str(),
                                        ),
                                    ));
                                    // S2: implicit-this 捕获分支也会吃掉"构造器名"的
                                    // 裸调用(lookup_method_type 对 ctor 的 predeclared
                                    // 绑定回退命中)——同名构造在此提前 return,后面
                                    // 的记录点走不到。返回类型落在用户 Adt 时同样记录。
                                    if self.sema_result.ctor_def_has(name) {
                                        let rr = self.arena.resolve(return_type);
                                        if let Type::Adt(_) = self.arena.get(rr) {
                                            let adt_name = self.arena.adt_parts(rr).0;
                                            let rec_mod = self
                                                .instantiation_ctx
                                                .as_ref()
                                                .map(|i| i.module_name.clone())
                                                .unwrap_or_else(|| {
                                                    self.current_module_name.clone()
                                                });
                                            self.sema_result.record_ctor_resolution(
                                                &rec_mod,
                                                expr.0 as u64,
                                                adt_name,
                                            );
                                        }
                                    }
                                    // S4: 隐式 this 兄弟方法调用——this_ty 的
                                    // (type_def_idx, method_idx) 即分派裁决。
                                    if let Type::Adt(_) =
                                        self.arena.get(self.arena.resolve(this_ty))
                                    {
                                        let (tn, _) =
                                            self.arena.adt_parts(self.arena.resolve(this_ty));
                                        if let Some(tidx) = self.sema_result.type_def_idx(tn) {
                                            if let Some(def) = self.sema_result.type_defs.get(&tidx)
                                            {
                                                let candidates: Vec<_> = def
                                                    .methods
                                                    .iter()
                                                    .enumerate()
                                                    .filter(|(_, m)| m.name.as_ref() == *name)
                                                    .collect();
                                                let selected = if candidates.len() <= 1 {
                                                    candidates.first().map(|(i, _)| *i)
                                                } else {
                                                    candidates
                                                        .iter()
                                                        .find(|(_, m)| {
                                                            m.is_async == self.prefer_async_method
                                                        })
                                                        .map(|(i, _)| *i)
                                                };
                                                if let Some(midx) = selected {
                                                    let rec_mod = self
                                                        .instantiation_ctx
                                                        .as_ref()
                                                        .map(|i| i.module_name.clone())
                                                        .unwrap_or_else(|| {
                                                            self.current_module_name.clone()
                                                        });
                                                    self.sema_result.record_dispatch_target(
                                                        &rec_mod,
                                                        expr.0 as u64,
                                                        tidx,
                                                        midx as u16,
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    return return_type;
                                }
                            }
                            self.prefer_async_method = old_prefer_async;
                        }
                        // ── S2c: bare free-function call precedence ──
                        // (a) selective-import item (explicit binding) is
                        //     authoritative over the std predeclare level:
                        //     record the ruling for the IR binding layer —
                        //     bare keys are globally contested by std names
                        //     (`get` ×3) and the collision tripwire would
                        //     veto the call even though sema adjudicated it
                        //     through the import binding.
                        // (b) zero-silence: a bare name resolved from the
                        //     ROOT (std predeclare) level with multiple
                        //     global owners has no single correct answer —
                        //     error at the call site (previously silent env
                        //     last-writer-wins, starving downstream inference
                        //     and surfacing as a pattern-position ambiguity
                        //     far from the cause).
                        {
                            let cur_mod: &str = self
                                .instantiation_ctx
                                .as_ref()
                                .map(|i| i.module_name.as_ref())
                                .unwrap_or(&self.current_module_name);
                            let alias_owned_here = self
                                .sema_result
                                .module_ownership
                                .alias_keys
                                .get(cur_mod)
                                .is_some_and(|s| s.contains(&**name));
                            if alias_owned_here {
                                if let Some(crate::sema::Sema::AliasTarget::Symbol(mangled)) =
                                    self.sema_result.get_import_alias(cur_mod, name)
                                {
                                    if let Some((mp, _)) = mangled.rsplit_once('.') {
                                        let key = crate::sema::Sema::module_expr_key(
                                            cur_mod,
                                            expr.0 as u64,
                                        );
                                        self.sema_result
                                            .bare_call_targets
                                            .insert(key, mp.to_string().into_boxed_str());
                                    }
                                }
                            } else if self.sema_result.env.lookup_at_root(env, name).is_some() {
                                if let Some(owners) = self.sema_result.func_sig_owners.get(&**name)
                                {
                                    if owners.len() >= 2 {
                                        let span = ast.expr(expr).span;
                                        self.add_error_at(
                                            &format!(
                                                "ambiguous call '{}': [{}] — qualify the call or bind it with a selective import",
                                                name,
                                                owners.join(", ")
                                            ),
                                            span.line,
                                            span.column,
                                        );
                                    }
                                }
                            }
                        }
                        let t = if let Expr::Ident(name) = &ast.expr(*callee).node {
                            match self
                                .sema_result
                                .env
                                .lookup(env, name)
                                .filter(|ty| self.sema_result.function_pairs.contains_key(ty))
                            {
                                Some(scheme) => self.select_function_pair(expr, scheme),
                                None => self.infer_expr(*callee, ast, env, None),
                            }
                        } else {
                            self.infer_expr(*callee, ast, env, None)
                        };
                        self.store_expr_info(*callee, t);
                        // S2: 单构造器带参调用经 predeclared 绑定推理——callee 类型
                        // 是 Fn(参)->Adt(或零字段值绑定直接是 Adt);名字确是
                        // 构造器时,取其 Adt 目标记录规范类型名(唯一裁决点)。
                        if self.sema_result.ctor_def_has(name) {
                            let resolved_callee = self.arena.resolve(t);
                            let adt_name: Option<String> = match self.arena.get(resolved_callee) {
                                Type::Adt(_) => {
                                    Some(self.arena.adt_parts(resolved_callee).0.to_string())
                                }
                                Type::Fn(_) => {
                                    let (_, ret) = self.arena.fn_parts(resolved_callee);
                                    let ret_resolved = self.arena.resolve(ret);
                                    if let Type::Adt(_) = self.arena.get(ret_resolved) {
                                        Some(self.arena.adt_parts(ret_resolved).0.to_string())
                                    } else {
                                        None
                                    }
                                }
                                // Module calls are adjudicated by the original
                                // module path below, never by the local alias.
                                _ => None,
                            };
                            if let Some(adt_name) = adt_name.as_deref() {
                                let rec_mod = self
                                    .instantiation_ctx
                                    .as_ref()
                                    .map(|i| i.module_name.clone())
                                    .unwrap_or_else(|| self.current_module_name.clone());
                                self.sema_result.record_ctor_resolution(
                                    &rec_mod,
                                    expr.0 as u64,
                                    adt_name,
                                );
                            }
                        }
                        t
                    }
                } else {
                    self.infer_expr(*callee, ast, env, None)
                };
                let resolved_callee = self.arena.resolve(callee_ty);

                if let Type::ModuleRef(_) = self.arena.get(resolved_callee) {
                    let (path, module_env) = self.arena.module_ref_parts(resolved_callee);
                    let member = path.rsplit('.').next().unwrap_or(path);
                    if !self.can_access_module_member(path, member) {
                        let sp = ast.expr(expr).span;
                        self.add_error_at(
                            &format!("'{path}.{member}' is private or not exported"),
                            sp.line, sp.column,
                        );
                        return self.arena.make(Type::Unknown);
                    }
                    // Calling the namespace alias directly means the member
                    // named after that module. Its owning type may have a
                    // different name, so use the actual constructor declaration.
                    if let Some(ctors) = self.sema_result.module_constructors(
                        &self.current_module_name, path, member,
                    ) {
                        let sp = ast.expr(expr).span;
                        let Some(ctor) = ctors.first() else {
                            self.add_error_at(
                                &format!("'{path}.{member}' is private or not exported"),
                                sp.line,
                                sp.column,
                            );
                            return self.arena.make(Type::Unknown);
                        };
                        if ctors.len() > 1 {
                            let ctors: Vec<_> = ctors.into_iter().cloned().collect();
                            return self.infer_overloaded_constructor_call(
                                &ctors, expr, args, ast, env, expected,
                            );
                        }
                        if let Some(msg) = self.ctor_privacy_error(&ctor.type_name, &ctor.name) {
                            self.add_error_at(&msg, sp.line, sp.column);
                            return self.arena.make(Type::Unknown);
                        }
                        let owner = ctor.type_name.clone();
                        let nullary = ctor.field_type_reprs.is_empty();
                        let rec_mod = self.instantiation_ctx.as_ref()
                            .map(|ctx| &ctx.module_name)
                            .unwrap_or(&self.current_module_name);
                        self.sema_result.record_ctor_resolution(rec_mod, expr.0 as u64, &owner);
                        if nullary {
                            if !args.is_empty() {
                                self.arity_error(
                                    &format!("constructor '{member}' of type '{owner}'"),
                                    0,
                                    args.len(),
                                    sp.line,
                                    sp.column,
                                );
                            }
                            let ret = self.arena.make_adt(owner, Box::new([]));
                            if let Some(exp) = expected {
                                self.unify_or_constrain(ret, exp);
                            }
                            return ret;
                        }
                    } else if self
                        .sema_result
                        .env
                        .lookup_local(module_env, member)
                        .is_some_and(|ty| {
                            matches!(self.arena.get(self.arena.resolve(ty)), Type::Fn(_))
                        })
                    {
                        if self.private_std_function(module_env, member) {
                            let sp = ast.expr(expr).span;
                            let member = member.to_owned();
                            self.private_function_error(&member, sp.line, sp.column);
                            return self.arena.make(Type::Unknown);
                        }
                        // The module is the receiver in both `M.M(...)` and
                        // `import M as Alias; Alias(...)`. Resolve the latter
                        // once so IR never searches for a function named Alias.
                        let module = self
                            .instantiation_ctx
                            .as_ref()
                            .map(|ctx| &ctx.module_name)
                            .unwrap_or(&self.current_module_name);
                        let key = module_expr_key(module, callee.0 as u64);
                        self.sema_result
                            .module_func_call_targets
                            .insert(key, path.into());
                    }
                }

                // Instantiation mode: skip HM unify (types were already checked in the sema HM stage);
                // only infer argument types and return the return type. Monomorphization triggers are orchestrated externally.
                if self.instantiation_ctx.is_some() {
                    // ModuleRef call: look up the function signature from the module env.
                    if let Type::ModuleRef(_) = self.arena.get(resolved_callee) {
                        let (path, module_env) = self.arena.module_ref_parts(resolved_callee);
                        // Own the diagnostic name up front (see the normal-stage site).
                        let fn_desc = format!("function '{path}'");
                        if let Some(func_name) = path.rsplit('.').next() {
                            if let Some(fn_ty) =
                                self.sema_result.env.lookup_local(module_env, func_name)
                            {
                                let inst_fn = self.instantiate_fn_type(fn_ty);
                                if let Type::Fn(_) = self.arena.get(inst_fn) {
                                    let (params, return_type) = self.arena.fn_parts(inst_fn);
                                    let params: Vec<TypeHandle> = params.to_vec();
                                    if params.len() != args.len() {
                                        // Mirror of the normal-stage guard (Bug #160):
                                        // module-qualified calls never partially apply.
                                        let sp = ast.expr(expr).span;
                                        self.arity_error(
                                            &fn_desc,
                                            params.len(),
                                            args.len(),
                                            sp.line,
                                            sp.column,
                                        );
                                    }
                                    for (&param_ty, &arg) in params.iter().zip(args.iter()) {
                                        let _ = self.infer_expr(arg, ast, env, Some(param_ty));
                                    }
                                    return return_type;
                                }
                            }
                        }
                    }
                    // Ordinary function call: infer argument types and return the return type.
                    let inst_callee = self.instantiate_fn_type(resolved_callee);
                    if let Type::Fn(_) = self.arena.get(inst_callee) {
                        let (params, return_type) = self.arena.fn_parts(inst_callee);
                        let params: Vec<TypeHandle> = params.to_vec();
                        // Constructor callee: under-arity is legacy default
                        // construction (see the normal-stage site) — never a
                        // partial application.
                        let callee_is_ctor = match &ast.expr(*callee).node {
                            Expr::Ident(name) => {
                                self.sema_result.ctor_def_has(name)
                                    && matches!(
                                        self.arena.get(self.arena.resolve(return_type)),
                                        Type::Adt(_)
                                    )
                            }
                            _ => false,
                        };
                        if params.len() != args.len() && !callee_is_ctor {
                            // Arity mismatch, both directions (Bug #160 rev.2):
                            // under-arity used to take a "default currying"
                            // partial-application typing here, but no layer ever
                            // implemented partials — cross-module bare calls
                            // produced a Partial value in expression position
                            // and locals eager-called with garbage-filled slots
                            // (the "async bare-call null" family). Hard error,
                            // matching module-qualified semantics; constructors
                            // keep the legacy zero-fill default construction.
                            let sp = ast.expr(expr).span;
                            let desc = self.call_callee_desc(*callee, ast);
                            self.arity_error(&desc, params.len(), args.len(), sp.line, sp.column);
                        }
                        for (&param_ty, &arg) in params.iter().zip(args.iter()) {
                            let _ = self.infer_expr(arg, ast, env, Some(param_ty));
                        }
                        return return_type;
                    }
                    // Non-Fn callee: report an error and return Unknown.
                    let span = ast.expr(expr).span;
                    let callee_name = self.arena.display(resolved_callee);
                    self.add_error_at(
                        &format!("cannot call non-function value of type '{callee_name}'"),
                        span.line,
                        span.column,
                    );
                    for &a in args.iter() {
                        let _ = self.infer_expr(a, ast, env, None);
                    }
                    return self.arena.make(Type::Unknown);
                }

                // ModuleRef call: callee is a module path reference (e.g. "std.reflect.Reflect.format");
                // look up the function signature by its trailing bare name directly in the module env carried by the ModuleRef (no parent-env traversal).
                if let Type::ModuleRef(_) = self.arena.get(resolved_callee) {
                    let (path, module_env) = self.arena.module_ref_parts(resolved_callee);
                    // Own the diagnostic name up front (see the instantiation-mode site).
                    let fn_desc = format!("function '{path}'");
                    // The trailing segment is the function name (e.g. "std.reflect.Reflect.format" → "format").
                    if let Some(func_name) = path.rsplit('.').next() {
                        if let Some(fn_ty) =
                            self.sema_result.env.lookup_local(module_env, func_name)
                        {
                            // Instantiate the polymorphic function type to avoid type-constraint clashes across calls.
                            let inst_fn = self.instantiate_fn_type(fn_ty);
                            if let Type::Fn(_) = self.arena.get(inst_fn) {
                                let (params, return_type) = self.arena.fn_parts(inst_fn);
                                let params: Vec<TypeHandle> = params.to_vec();
                                if params.len() != args.len() {
                                    // Module-qualified calls have no partial-application
                                    // semantics (Bug #160): wrong arity is a hard error, never
                                    // a silent fallthrough that garbage-fills the missing
                                    // parameter slots at runtime.
                                    let sp = ast.expr(expr).span;
                                    self.arity_error(
                                        &fn_desc,
                                        params.len(),
                                        args.len(),
                                        sp.line,
                                        sp.column,
                                    );
                                    for (&param_ty, &arg) in params.iter().zip(args.iter()) {
                                        let _ = self.infer_expr(arg, ast, env, Some(param_ty));
                                    }
                                    return return_type;
                                }
                                for (&param_ty, &arg) in params.iter().zip(args.iter()) {
                                    let arg_ty = self.infer_expr(arg, ast, env, Some(param_ty));
                                    if let Some(kind) =
                                        self.unwrap_leak_kind(param_ty, arg_ty).filter(|_| {
                                            !matches!(
                                                &ast.expr(arg).node,
                                                crate::ast::Ast::Expr::NullLit
                                            )
                                        })
                                    {
                                        self.add_error(&format!(
                                            "argument type incompatible with parameter type: cannot pass a {} value where '{}' is expected — unwrap explicitly ('?? default', '!', '?', or an '!= null' narrowed branch)",
                                            kind,
                                            self.arena.display(self.arena.resolve(param_ty))
                                        ));
                                    } else if let Err(e) = self.try_widen_unify(param_ty, arg_ty) {
                                        self.add_error(&format!(
                                            "argument type incompatible with parameter type: {}",
                                            e
                                        ));
                                    }
                                }
                                return return_type;
                            }
                        }
                    }
                }

                // Instantiate the polymorphic function type (replace rigid vars / unbound TypeVars with fresh non-rigid vars)
                // so each call has its own type variables, avoiding type-constraint clashes across calls.
                // Turbofish: explicit type args bind the first unbound vars
                // positionally (silent-void locals case — see
                // instantiate_fn_type_with_hints).
                let call_hints: &[AstTypeRef] = type_args.as_deref().unwrap_or(&[]);
                let inst_callee = if call_hints.is_empty() {
                    self.instantiate_fn_type(resolved_callee)
                } else {
                    self.instantiate_fn_type_with_hints(resolved_callee, call_hints, ast)
                };
                if let Type::Fn(_) = self.arena.get(inst_callee) {
                    let (params, return_type) = self.arena.fn_parts(inst_callee);
                    let params: Vec<TypeHandle> = params.to_vec();
                    // Constructor callee (bare `Ctor(..)` form): under-arity is
                    // legacy default construction — IR zero-fills the missing
                    // fields (edge_traits: `MutCheck()` for MutCheck(dummy: i32)).
                    // Constructors never partially apply; Bug #160 currying is
                    // for plain functions only.
                    let callee_is_ctor = match &ast.expr(*callee).node {
                        Expr::Ident(name) => {
                            self.sema_result.ctor_def_has(name)
                                && matches!(
                                    self.arena.get(self.arena.resolve(return_type)),
                                    Type::Adt(_)
                                )
                        }
                        _ => false,
                    };
                    if params.len() != args.len() && !callee_is_ctor {
                        // Arity mismatch, both directions (Bug #160 rev.2):
                        // under-arity used to be typed as a "default currying"
                        // partial application Fn(remaining) -> ret — a promise no
                        // layer kept: IR eager-calls locals with garbage-filled
                        // slots and hands cross-module bare calls a Partial value
                        // that dies in match scrutinees (the "async bare-call
                        // null" family). Hard error now, same as module-qualified
                        // and over-arity; constructors keep zero-fill defaults.
                        let sp = ast.expr(expr).span;
                        let desc = self.call_callee_desc(*callee, ast);
                        self.arity_error(&desc, params.len(), args.len(), sp.line, sp.column);
                        for (i, &arg) in args.iter().enumerate() {
                            let hint = params.get(i).copied();
                            let _ = self.infer_expr(arg, ast, env, hint);
                        }
                        if let Some(exp) = expected {
                            self.unify_or_constrain(return_type, exp);
                        }
                        return return_type;
                    }
                    for (&param_ty, &arg) in params.iter().zip(args.iter()) {
                        let arg_ty = self.infer_expr(arg, ast, env, Some(param_ty));
                        // Hard-concrete mismatch fails now; TypeVars keep the
                        // constraint path (see unify_call_arg).
                        let sp = ast.expr(arg).span;
                        self.unify_call_arg(
                            param_ty,
                            arg_ty,
                            sp.line,
                            sp.column,
                            matches!(&ast.expr(arg).node, crate::ast::Ast::Expr::NullLit),
                        );
                    }
                    // Always return the declared return type, to avoid cascading type loss from argument mismatches.
                    // If there is an expected type, unify the return type with it to solve pending TypeVars in the return type
                    // (e.g. Ok(void) returns Throw<void, '_E>; expected=Throw<void, IOError> solves E=IOError).
                    if let Some(exp) = expected {
                        self.unify_or_constrain(return_type, exp);
                    }
                    return return_type;
                }
                // Concrete non-Fn callee (array/record/str/… value in call
                // position): the generic fallback below only *constrains*
                // callee_ty toward a fresh Fn and stays silent on concrete
                // mismatches, so calling a value used to compile and panic at
                // runtime ("input is not callable"). Mirror the
                // instantiation-mode site: hard error. Exemptions: unresolved
                // var / Never keep the constraint fallback (generic
                // higher-order calls, dead-code paths); ModuleRef keeps it too
                // — the module-qualified branch above owns that case, and a
                // bare tail-matched ctor callee resolves here (Sdump's
                // `Mono(...)` shape) with IR-side ctor tables doing the real
                // dispatch. Adt-typed Ident callees are the Bug #69 family:
                // zero-field ctors are registered as VALUES (Adt-typed, not
                // Fn), and function-local types never reach the global ctor
                // table — `Marker()`/`Leaf()` must stay equivalent to the
                // bare value.
                let callee_is_adt_ident = match &ast.expr(*callee).node {
                    Expr::Ident(_) => {
                        matches!(self.arena.get(resolved_callee), Type::Adt(_))
                    }
                    _ => false,
                };
                if !callee_is_adt_ident
                    && !matches!(
                        self.arena.get(resolved_callee),
                        Type::TypeVar(_) | Type::Unknown | Type::Never | Type::ModuleRef(_)
                    )
                {
                    let span = ast.expr(expr).span;
                    let callee_name = self.arena.display(resolved_callee);
                    self.add_error_at(
                        &format!("cannot call non-function value of type '{callee_name}'"),
                        span.line,
                        span.column,
                    );
                    for &a in args.iter() {
                        let _ = self.infer_expr(a, ast, env, None);
                    }
                    return self.arena.make(Type::Unknown);
                }
                // Fallback: infer all arguments and unify the callee with (args -> ret).
                // (Scalar-name constructors are rejected at the top of this arm.)
                let ret_ty = self.arena.fresh_type_var();
                let arg_types: Vec<TypeHandle> = args
                    .iter()
                    .map(|&a| self.infer_expr(a, ast, env, None))
                    .collect();
                let expected_fn = self.arena.make_fn(arg_types.into_boxed_slice(), ret_ty);
                self.unify_or_constrain(callee_ty, expected_fn);
                ret_ty
            }
            _ => unreachable!("infer_call_expr called on non-Call expression"),
        }
    }

    /// Infer an `Expr::MethodCall` / `Expr::SafeMethodCall` expression (extracted from `infer_expr_inner`).
    pub(super) fn infer_method_call_expr(
        &mut self,
        expr: ExprId,
        ast: &AstArena<'_>,
        env: EnvId,
        expected: Option<TypeHandle>,
        pending: &mut bool,
    ) -> TypeHandle {
        match &ast.expr(expr).node {
            Expr::MethodCall {
                recv,
                method,
                args,
                type_args,
            }
            | Expr::SafeMethodCall {
                recv,
                method,
                args,
                type_args,
            } => {
                // super.method(args): static dispatch to the bound trait-default
                // layer of the enclosing type. Must be handled before anything
                // that infers the receiver (`super` is not a value and resolves
                // in no environment).
                if let Expr::Ident("super") = &ast.expr(*recv).node {
                    return self.infer_super_method_call(expr, ast, env, expected, method, args);
                }
                // Lib.open(path) / Lib.embed(path): builtin native-library constructors.
                // The receiver `Lib` is a type name, not a value, so this must run
                // BEFORE receiver inference. A local binding named `Lib` shadows it.
                if let Expr::Ident("Lib") = &ast.expr(*recv).node {
                    let shadowed = self
                        .sema_result
                        .env
                        .lookup_with_pred(env, "Lib", |_| true)
                        .is_some();
                    if !shadowed && (*method == "open" || *method == "embed") {
                        let span = ast.expr(expr).span;
                        if args.len() != 1 {
                            self.add_error_at(
                                &format!(
                                    "Lib.{} takes exactly 1 argument (path: str), got {}",
                                    method,
                                    args.len()
                                ),
                                span.line,
                                span.column,
                            );
                            return self.arena.fresh_type_var();
                        }
                        let str_ty = self.make_builtin(Type::Str);
                        let arg_ty = self.infer_expr(args[0], ast, env, Some(str_ty));
                        self.unify_or_constrain(str_ty, arg_ty);
                        let lib_ty = self.make_builtin(Type::Lib);
                        let err_ty = self.ffi_error_ty();
                        let ret = self.arena.make_throw(lib_ty, err_ty);
                        // Mark recv as module-func-recv (IR compilation skips the recv node).
                        let recv_key = crate::sema::Sema::module_expr_key(
                            &self.current_module_name,
                            recv.0 as u64,
                        );
                        self.sema_result.module_func_recv_exprs.insert(recv_key);
                        return ret;
                    }
                }

                // Qualified-name syntax: Type.Ctor(args) (qualified call of a constructor with arguments)
                if let Expr::Ident(type_name) = &ast.expr(*recv).node {
                    if let Some((ctor_type_name, field_type_reprs)) =
                        self.check_qualified_ctor(type_name, method)
                    {
                        // Privacy gate: cross-module construction through a
                        // constructor with any private field is rejected.
                        if let Some(msg) = self.ctor_privacy_error(&ctor_type_name, method) {
                            let span = ast.expr(expr).span;
                            self.add_error_at(&msg, span.line, span.column);
                            return self.arena.fresh_type_var();
                        }
                        if !field_type_reprs.is_empty() {
                            // Constructor with arguments: build a function type and go through call inference
                            let param_types: Vec<TypeHandle> = field_type_reprs
                                .iter()
                                .map(|r| self.type_repr_to_handle(r))
                                .collect();
                            // Capture the diagnostic name before `make_adt` moves it.
                            let ctor_desc =
                                format!("constructor '{method}' of type '{ctor_type_name}'");
                            let ret_ty = self.arena.make_adt(ctor_type_name, Box::new([]));
                            let fn_ty = self.arena.make_fn(param_types.into_boxed_slice(), ret_ty);
                            let (params, return_type) = self.arena.fn_parts(fn_ty);
                            let params: Vec<TypeHandle> = params.to_vec();
                            if args.len() > params.len() {
                                // Constructors never partially apply (Bug #160): over-
                                // arity is a hard error — the extra arguments would be
                                // silently dropped. Under-arity stays legacy default
                                // construction (IR zero-fills the missing fields).
                                let sp = ast.expr(expr).span;
                                self.arity_error(
                                    &ctor_desc,
                                    params.len(),
                                    args.len(),
                                    sp.line,
                                    sp.column,
                                );
                            }
                            for (&param_ty, &arg) in params.iter().zip(args.iter()) {
                                let arg_ty = self.infer_expr(arg, ast, env, Some(param_ty));
                                self.unify_or_constrain(param_ty, arg_ty);
                            }
                            if let Some(exp) = expected {
                                self.unify_or_constrain(return_type, exp);
                            }
                            // Mark recv as module-func-recv (skip recv during IR compilation)
                            let recv_key = crate::sema::Sema::module_expr_key(
                                &self.current_module_name,
                                recv.0 as u64,
                            );
                            self.sema_result.module_func_recv_exprs.insert(recv_key);
                            return return_type;
                        }
                        // Zero-argument constructor in MethodCall: report an error
                        let span = ast.expr(expr).span;
                        self.add_error_at(
                            &format!(
                                "constructor '{}' of type '{}' takes no arguments; use {}.{} syntax",
                                method, type_name, type_name, method
                            ),
                            span.line,
                            span.column,
                        );
                        return self.arena.fresh_type_var();
                    }
                }

                let saved_recv_pos = self.in_recv_position;
                self.in_recv_position = true;
                let saved_async_target = self.async_call_target;
                if *method == "await" && args.is_empty() {
                    self.async_call_target = Some(*recv);
                }
                let errors_before = self.sema_result.errors.len();
                let recv_ty = self.infer_expr(*recv, ast, env, None);
                self.async_call_target = saved_async_target;
                self.in_recv_position = saved_recv_pos;
                // Case #1 root cure (deferred method dispatch): a bare
                // TypeVar/Unknown receiver supports no type-driven dispatch,
                // and the Path-0 free-fn fallback below MUST NOT eagerly unify
                // it with the first same-named candidate (a pending
                // w.method_slots chain got hijacked by types.Arena.get(a, h)
                // this way). Record the call; the post-solver retry pass
                // (check_module_with_env step 9.2) re-infers it once the
                // receiver is bound.
                let bare_var_recv = self.instantiation_ctx.is_none()
                    && matches!(
                        self.arena.get(self.arena.resolve(recv_ty)),
                        Type::TypeVar(_) | Type::Unknown
                    );
                *pending = bare_var_recv;

                // Path 0a: ModuleRef recv → module-path function call.
                // When recv is a ModuleRef (e.g. std.net.UdpSocket), method is a top-level function in that module;
                // look it up by its bare name directly in the module env carried by the ModuleRef (no parent-env traversal).
                let recv_resolved_0a = self.arena.resolve(recv_ty);
                if let Type::ModuleRef(_) = self.arena.get(recv_resolved_0a) {
                    let (mod_path, module_env) = self.arena.module_ref_parts(recv_resolved_0a);
                    if !self.can_access_module_member(mod_path, method) {
                        let sp = ast.expr(expr).span;
                        self.add_error_at(
                            &format!("'{}.{}' is private or not exported", mod_path, method),
                            sp.line, sp.column,
                        );
                        return self.arena.make(Type::Unknown);
                    }
                    let ctors = self.sema_result.module_constructors(
                        &self.current_module_name,
                        mod_path,
                        method,
                    );
                    if ctors.as_ref().is_some_and(Vec::is_empty) {
                        let sp = ast.expr(expr).span;
                        self.add_error_at(
                            &format!("'{mod_path}.{method}' is private or not exported"),
                            sp.line,
                            sp.column,
                        );
                        return self.arena.make(Type::Unknown);
                    }
                    let ctors = ctors.unwrap_or_default();
                    if ctors.len() > 1 {
                        let ctors: Vec<_> = ctors.into_iter().cloned().collect();
                        let recv_key = module_expr_key(&self.current_module_name, recv.0 as u64);
                        self.sema_result.module_func_recv_exprs.insert(recv_key);
                        self.sema_result.module_func_call_targets.insert(recv_key, mod_path.into());
                        return self.infer_overloaded_constructor_call(
                            &ctors, expr, args, ast, env, expected,
                        );
                    }
                    if let Some(msg) = ctors.first().and_then(|c| self.ctor_privacy_error(&c.type_name, method)) {
                        let sp = ast.expr(expr).span;
                        self.add_error_at(&msg, sp.line, sp.column);
                        return self.arena.make(Type::Unknown);
                    }
                    // Own the path up front: the module_func_call_targets
                    // insert below outlives the mutable calls (instantiate/
                    // infer) that end the arena borrow.
                    if self.private_std_function(module_env, method) {
                        let sp = ast.expr(expr).span;
                        self.private_function_error(method, sp.line, sp.column);
                        return self.arena.make(Type::Void);
                    }
                    let mod_path_owned: Box<str> = mod_path.into();
                    let found = self.sema_result.env.lookup_local(module_env, method);
                    if let Some(fn_ty) = found {
                        let fn_ty = self.select_function_pair(expr, fn_ty);
                        let inst_fn = self.consume_turbofish_hints(fn_ty, type_args, ast);
                        if let Type::Fn(_) = self.arena.get(inst_fn) {
                            let (params, return_type) = self.arena.fn_parts(inst_fn);
                            let params: Vec<TypeHandle> = params.to_vec();
                            if params.len() != args.len() {
                                // Module-qualified calls have no partial-application
                                // semantics (Bug #160): wrong arity is a hard error, never
                                // a min()-truncated launch that garbage-fills the missing
                                // parameter slots at runtime (the "async bare-call null").
                                let sp = ast.expr(expr).span;
                                self.arity_error(
                                    &format!("function '{mod_path_owned}.{method}'"),
                                    params.len(),
                                    args.len(),
                                    sp.line,
                                    sp.column,
                                );
                            }
                            let n = params.len().min(args.len());
                            for i in 0..n {
                                let arg_ty = self.infer_expr(args[i], ast, env, Some(params[i]));
                                let sp = ast.expr(args[i]).span;
                                self.unify_call_arg(
                                    params[i],
                                    arg_ty,
                                    sp.line,
                                    sp.column,
                                    matches!(
                                        &ast.expr(args[i]).node,
                                        crate::ast::Ast::Expr::NullLit
                                    ),
                                );
                            }
                            // Qualified-constructor adjudication (S2 doctrine):
                            // when the module binding is the constructor Fn
                            // (its return Adt owns a constructor of this name),
                            // record the canonical type so IR's ID path builds
                            // the right record — the bare-name string fallback
                            // there mis-picks when several modules declare
                            // same-named types.
                            let ret_resolved = self.arena.resolve(return_type);
                            if let Type::Adt(_) = self.arena.get(ret_resolved) {
                                let (adt_name, _) = self.arena.adt_parts(ret_resolved);
                                let is_module_ctor = self
                                    .sema_result
                                    .get_ctor_defs(method)
                                    .iter()
                                    .any(|c| c.type_name.as_ref() == adt_name);
                                if is_module_ctor {
                                    let rec_mod = self
                                        .instantiation_ctx
                                        .as_ref()
                                        .map(|i| i.module_name.clone())
                                        .unwrap_or_else(|| self.current_module_name.clone());
                                    let call_expr = expr.0 as u64;
                                    let adt_owned = adt_name.to_string();
                                    self.sema_result
                                        .record_ctor_resolution(&rec_mod, call_expr, &adt_owned);
                                }
                            }
                            // Mark recv as a module-function-call receiver so IR compilation does not pass recv.
                            // (Consistent with path 0b: ModuleRef recv has Module.fun(args) semantics.)
                            let recv_key =
                                module_expr_key(&self.current_module_name, recv.0 as u64);
                            self.sema_result.module_func_recv_exprs.insert(recv_key);
                            // Root fix for module short-name collisions: record
                            // the import-resolved module path so IR binds this
                            // call by the full mangled key ("sub.Parse.parse")
                            // instead of the contested short key ("Parse.parse"
                            // vs "std.json.Parse.parse").
                            self.sema_result
                                .module_func_call_targets
                                .insert(recv_key, mod_path_owned.clone());
                            return return_type;
                        }
                    }
                    // Zero-arg constructor with '()' syntax (`A.TEf()`): the
                    // module binding is the constructor VALUE (Adt), not a
                    // Fn — mirror the bare `Unit()` form (Bug #69 family).
                    // Record the ctor resolution so IR builds the nullary
                    // record-construct on the ID path.
                    if let Some(binding) = found {
                        if args.is_empty() {
                            let v_resolved = self.arena.resolve(binding);
                            if let Type::Adt(_) = self.arena.get(v_resolved) {
                                let (adt_name, _) = self.arena.adt_parts(v_resolved);
                                let is_module_ctor = self
                                    .sema_result
                                    .get_ctor_defs(method)
                                    .iter()
                                    .any(|c| c.type_name.as_ref() == adt_name);
                                if is_module_ctor {
                                    let rec_mod = self
                                        .instantiation_ctx
                                        .as_ref()
                                        .map(|i| i.module_name.clone())
                                        .unwrap_or_else(|| self.current_module_name.clone());
                                    let call_expr = expr.0 as u64;
                                    let adt_owned = adt_name.to_string();
                                    self.sema_result
                                        .record_ctor_resolution(&rec_mod, call_expr, &adt_owned);
                                    let recv_key =
                                        module_expr_key(&self.current_module_name, recv.0 as u64);
                                    self.sema_result.module_func_recv_exprs.insert(recv_key);
                                    return binding;
                                }
                            }
                        }
                    }
                }

                // Path 0b: constructor recv (type name == module name) → module function call (Zig-style @This semantics).
                // When recv is a type constructor (Fn, with return_type Adt) and the type name matches a module name,
                // look up free functions by the method's bare name in that module's env.
                // Typical scenario: after `import std.time.Duration`, Duration.from_millis(100),
                // where Duration is both a type and a module (file with the same name; predefine redefine overwrote the ModuleRef).
                if let Type::Fn(_) = self.arena.get(recv_resolved_0a) {
                    // Turbofish on the ctor-fn recv () binds the
                    // CTOR's own params; the callee below gets its own hint
                    // consumption (see inst_fn below).
                    let (_, ret_ty) = self.arena.fn_parts(recv_resolved_0a);
                    let ret_resolved = self.arena.resolve(ret_ty);
                    if let Type::Adt(_) = self.arena.get(ret_resolved) {
                        let type_name = self.arena.adt_parts(ret_resolved).0.to_string();
                        // Guard: `TypeName.method(args)` must not dispatch to a TYPE
                        // method. Type methods carry an implicit `this` at param slot 0
                        // while this call site passes no receiver, so the IR would land
                        // every argument one slot left of its parameter (silent garbage).
                        // Type methods are callable via an instance `x.m(args)` or the
                        // bare form `m(recv, args)`; factories belong at module level
                        // (e.g. Instant.now()).
                        let is_type_method = self
                            .sema_result
                            .get_type_def(&type_name)
                            .map(|def| {
                                def.methods.iter().any(|m| m.name.as_ref() == *method)
                            })
                            .unwrap_or(false);
                        if is_type_method {
                            let span = ast.expr(expr).span;
                            self.add_error_at(
                                &format!(
                                    "method '{}.{}' cannot be called through the type name; call it on an instance (x.{}(..)) or via the bare form {}(instance, ..), or move the factory to module level",
                                    display_type_name(&type_name), method, method, method
                                ),
                                span.line,
                                span.column,
                            );
                            return self.arena.fresh_type_var();
                        }
                        // ctor_module_envs is keyed by the BARE ctor name —
                        // a canonical (module-qualified) type name matches by
                        // tail segment.
                        let mod_env = self.ctor_module_envs.get(&type_name).or_else(|| {
                            type_name
                                .rsplit('.')
                                .next()
                                .and_then(|bare| self.ctor_module_envs.get(bare))
                        });
                        if let Some(&mod_env) = mod_env.filter(|_| self.is_compiler_module()) {
                            if let Some(fn_ty) = self.sema_result.env.lookup_local(mod_env, method)
                            {
                                let fn_ty = self.select_function_pair(expr, fn_ty);
                                let inst_fn = self.consume_turbofish_hints(fn_ty, type_args, ast);
                                if let Type::Fn(_) = self.arena.get(inst_fn) {
                                    let (params, return_type) = self.arena.fn_parts(inst_fn);
                                    let params: Vec<TypeHandle> = params.to_vec();
                                    let n = params.len().min(args.len());
                                    for i in 0..n {
                                        let arg_ty =
                                            self.infer_expr(args[i], ast, env, Some(params[i]));
                                        let sp = ast.expr(args[i]).span;
                                        self.unify_call_arg(
                                            params[i],
                                            arg_ty,
                                            sp.line,
                                            sp.column,
                                            matches!(
                                                &ast.expr(args[i]).node,
                                                crate::ast::Ast::Expr::NullLit
                                            ),
                                        );
                                    }
                                    // Mark recv as a module-function-call receiver so IR compilation does not pass recv.
                                    let recv_key =
                                        module_expr_key(&self.current_module_name, recv.0 as u64);
                                    self.sema_result.module_func_recv_exprs.insert(recv_key);
                                    return return_type;
                                }
                            }
                        }
                    }
                }

                // Language-level intrinsic tagging: await/recv are recognized uniformly by sema
                // and registered into method_dispatches for IR consumption (eliminates IR-side string guards).
                // Await accepts async results and the event sources supported by the runtime.
                if *method == "await" && args.is_empty() {
                    let nominal_timer = self
                        .arena
                        .type_name_concrete(recv_resolved_0a)
                        .is_some_and(|name| name.rsplit('.').next() == Some("Timer"));
                    let awaitable = nominal_timer
                        || matches!(
                            self.arena.get(recv_resolved_0a),
                            Type::Async(_) | Type::Channel(_) | Type::Receiver(_) | Type::Timer(_)
                        );
                    if !awaitable {
                        if bare_var_recv && self.sema_result.errors.len() != errors_before {
                            return self.arena.fresh_type_var();
                        }
                        let span = ast.expr(expr).span;
                        self.add_error_at(
                            "await() requires an Async<T>, Timer, Channel<T>, or Receiver<T> value",
                            span.line,
                            span.column,
                        );
                        return self.make_builtin(Type::Void);
                    }
                }
                {
                    let intrinsic = if *method == "await" && args.is_empty() {
                        Some(crate::sema::Sema::IntrinsicKind::Await)
                    } else if *method == "recv" && args.is_empty() {
                        match self.arena.get(recv_resolved_0a) {
                            Type::Channel(_) | Type::Receiver(_) => {
                                Some(crate::sema::Sema::IntrinsicKind::ChannelAwait)
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if intrinsic.is_some() {
                        let key = crate::sema::Sema::module_expr_key(
                            &self.current_module_name,
                            expr.0 as u64,
                        );
                        self.sema_result.method_dispatches.insert(
                            key,
                            crate::sema::Sema::DispatchInfo {
                                trait_id: 0,
                                method_idx: 0,
                                impl_fn_idx: 0,
                                instance_id: 0,
                                intrinsic,
                            },
                        );
                    }
                }

                // Path 1 (preferred): type-aware method lookup.
                // lookup_method_type looks up the receiver's type against witness_table / func_sigs / builtin methods,
                // ensuring same-named methods (e.g. Instant.add_duration vs DateTime.add_duration) dispatch to the correct signature.
                let prefer_async_method = self.async_call_target == Some(expr);
                let old_prefer_async = self.prefer_async_method;
                self.prefer_async_method = prefer_async_method;
                let method_fn_ty = {
                    let call_span = ast.expr(expr).span;
                    self.lookup_method_type(recv_ty, method, call_span.line, call_span.column)
                };
                self.prefer_async_method = old_prefer_async;
                if let Some(fn_ty) = method_fn_ty {
                    let inst_fn = self.instantiate_fn_type(fn_ty);
                    if let Type::Fn(_) = self.arena.get(inst_fn) {
                        if let Type::Trait(_) | Type::TraitObject(_) =
                            self.arena.get(self.arena.resolve(recv_ty))
                        {
                            let trait_name = match self.arena.get(self.arena.resolve(recv_ty)) {
                                Type::Trait(_) => self
                                    .arena
                                    .trait_parts(self.arena.resolve(recv_ty))
                                    .0
                                    .to_string(),
                                _ => self
                                    .arena
                                    .trait_object_parts(self.arena.resolve(recv_ty))
                                    .0
                                    .to_string(),
                            };
                            if let (Some(trait_idx), Some(method_idx)) = (
                                self.sema_result.trait_def_idx(&trait_name),
                                self.sema_result.get_trait_def(&trait_name).and_then(|td| {
                                    td.methods.iter().position(|m| {
                                        m.name.as_ref() == *method
                                            && m.is_async == prefer_async_method
                                    })
                                }),
                            ) {
                                let key = crate::sema::Sema::module_expr_key(
                                    &self.current_module_name,
                                    expr.0 as u64,
                                );
                                self.sema_result
                                    .trait_dispatch_targets
                                    .insert(key, (trait_idx, method_idx as u16));
                            }
                        }
                        // S4: record the resolved dispatch target — the recv's
                        // Adt name → type_def_idx, then the method's position
                        // in its method table. IR path-2 consumes this first.
                        let recv_resolved = self.arena.resolve(recv_ty);
                        if let Type::Adt(_) = self.arena.get(recv_resolved) {
                            let (recv_type_name, _) = self.arena.adt_parts(recv_resolved);
                            if let Some(tidx) = self.sema_result.type_def_idx(recv_type_name) {
                                if let Some(def) = self.sema_result.type_defs.get(&tidx) {
                                    let candidates: Vec<_> = def
                                        .methods
                                        .iter()
                                        .enumerate()
                                        .filter(|(_, m)| m.name.as_ref() == *method)
                                        .collect();
                                    let selected = if candidates.len() <= 1 {
                                        candidates.first().map(|(i, _)| *i)
                                    } else {
                                        candidates
                                            .iter()
                                            .find(|(_, m)| m.is_async == prefer_async_method)
                                            .map(|(i, _)| *i)
                                    };
                                    if let Some(midx) = selected {
                                        let rec_mod = self
                                            .instantiation_ctx
                                            .as_ref()
                                            .map(|i| i.module_name.clone())
                                            .unwrap_or_else(|| self.current_module_name.clone());
                                        self.sema_result.record_dispatch_target(
                                            &rec_mod,
                                            expr.0 as u64,
                                            tidx,
                                            midx as u16,
                                        );
                                    }
                                }
                            }
                        }
                        let (params, return_type) = self.arena.fn_parts(inst_fn);
                        let selected_async = matches!(
                            self.arena.get(self.arena.resolve(return_type)),
                            Type::Async(_)
                        );
                        let method_key = crate::sema::Sema::module_expr_key(
                            &self.current_module_name,
                            expr.0 as u64,
                        );
                        self.sema_result
                            .method_async_calls
                            .insert(method_key, selected_async);
                        let params: Vec<TypeHandle> = params.to_vec();
                        // Bind the signature's type parameters from the RECEIVER
                        // (this occupies param slot 0). Without this, wits.get(i)
                        // on List<WEnt> left T pending (the args pin nothing about
                        // it), coalesce/field chains kept pending vars alive, and
                        // downstream method calls on them fell into the poisoned
                        // Path-0 free-fn fallback (case #1).
                        if !params.is_empty() {
                            let _ = self.arena.unify(params[0], recv_ty);
                        }
                        // The first parameter is self; skip it.
                        let n = params.len().min(args.len() + 1);
                        for i in 1..n {
                            let arg_ty = self.infer_expr(args[i - 1], ast, env, Some(params[i]));
                            let sp = ast.expr(args[i - 1]).span;
                            self.unify_call_arg(
                                params[i],
                                arg_ty,
                                sp.line,
                                sp.column,
                                matches!(
                                    &ast.expr(args[i - 1]).node,
                                    crate::ast::Ast::Expr::NullLit
                                ),
                            );
                        }
                        return return_type;
                    }
                }

                // Path 0 (fallback): look up a binding named after the method as an Fn type in env (free function with a self parameter).
                // Use lookup_with_pred to skip same-named non-function bindings (e.g. a local variable shadowing a free function).
                // In Frond `recv.method(args)` is sugar for `method(recv, args)`.
                // SKIPPED for bare-var receivers (case #1): the eager
                // unify(params[0], var) below is the hijack vector; the
                // deferred retry pass resolves these after solving.
                if !bare_var_recv {
                    if let Some(fn_ty) = self.sema_result.env.lookup_with_pred(env, method, |ty| {
                        let r = self.arena.resolve(ty);
                        matches!(self.arena.get(r), Type::Fn(_))
                    }) {
                        let fn_ty = self.select_function_pair(expr, fn_ty);
                        let inst_fn = self.consume_turbofish_hints(fn_ty, type_args, ast);
                        if let Type::Fn(_) = self.arena.get(inst_fn) {
                            let (params, return_type) = self.arena.fn_parts(inst_fn);
                            let params: Vec<TypeHandle> = params.to_vec();
                            // Candidacy gate (Bug #103): this fallback used to accept
                            // ANY same-named binding — receiver type and arity were
                            // never checked, so `x.format()` on i32 dispatched to
                            // std Format.format (stdlib is globally env-visible by
                            // design) and panicked at runtime. A binding is a
                            // candidate only if its arity matches AND its first
                            // parameter can accept the receiver: unify is the test
                            // (it succeeds for str ↔ T[] — byte semantics — so
                            // `"abc".iter()` keeps resolving here). A HARD failure
                            // on two concrete types rejects the candidate and lets
                            // resolution continue to the "no method" fallback;
                            // TypeVar/Unknown receivers keep the lenient
                            // constraint path (the solver may still bind them).
                            let arity_ok = params.len() == args.len() + 1;
                            let recv_ok = if params.is_empty() {
                                true
                            } else {
                                match self.arena.unify(params[0], recv_ty) {
                                    Ok(_) => true,
                                    Err(_) => {
                                        // Lenient only when a TypeVar survives ANYWHERE in
                                        // either type (e.g. iter<T>'s `T[]`: head is a concrete
                                        // Array but the element is fresh — the solver binds it
                                        // later, which is how `"abc".iter()` resolves). Two
                                        // fully-concrete types that cannot unify = hard reject.
                                        let pending =
                                            |t: TypeHandle| type_contains_typevar(&self.arena, t);
                                        if pending(params[0]) || pending(recv_ty) {
                                            self.unify_or_constrain(params[0], recv_ty);
                                            true
                                        } else {
                                            false
                                        }
                                    }
                                }
                            };
                            if arity_ok && recv_ok {
                                // The first parameter is self/receiver: unify recv with params[0].
                                // This lets the free function's generic parameters be inferred from the receiver's type (e.g. iter<T> infers T from arr: T[]).
                                if !params.is_empty() {
                                    self.unify_or_constrain(params[0], recv_ty);
                                }
                                // The remaining parameters are inferred from args.
                                let n = params.len().min(args.len() + 1);
                                for i in 1..n {
                                    let arg_ty =
                                        self.infer_expr(args[i - 1], ast, env, Some(params[i]));
                                    let sp = ast.expr(args[i - 1]).span;
                                    self.unify_call_arg(
                                        params[i],
                                        arg_ty,
                                        sp.line,
                                        sp.column,
                                        matches!(
                                            &ast.expr(args[i - 1]).node,
                                            crate::ast::Ast::Expr::NullLit
                                        ),
                                    );
                                }
                                return return_type;
                            }
                            // Not a candidate: fall through to the paths below.
                        }
                    }
                }

                // await is a general suspend semantic: it produces no value; it only suspends the frame waiting for an event.
                // The IR layer uses infer_event_source_kind to decide the event-source kind based on the recv type
                // (AsyncJoin/Channel/Timer); the Sema layer uniformly returns void.
                if *method == "await" && args.is_empty() {
                    return self.make_builtin(Type::Void);
                }

                // reflect trait methods (auto-impl): any receiver type gets reflect methods
                // (format/type_name/kind/field_count/...) without explicit trait declaration.
                // This is the Sema-side recognition that pairs with Builder::lookup_intrinsic +
                // reflect_method_intrinsic — the method call type-checks here, and lowers to a
                // CF_REFLECT_* compute_fn at IR build time.
                if let Some(ret_ty) = self.reflect_method_return_type(*method, args.len(), recv_ty)
                {
                    // Infer args (for type-checking side effects) but discard their constraints.
                    for &a in args.iter() {
                        let _ = self.infer_expr(a, ast, env, None);
                    }
                    return ret_ty;
                }

                // Lib / ForeignFn builtin methods (structural, reflect-style):
                // lookup/has_symbol/close on `Lib`; call (any arity) on `ForeignFn[R]`.
                // Pairs with Builder::lib_method_intrinsic — the call type-checks here
                // and lowers to a CF_LIB_* / CF_FFN_CALL compute_fn at IR build time.
                {
                    let recv_resolved_l = self.arena.resolve(recv_ty);
                    let recv_ct = self.arena.get(recv_resolved_l);
                    let needs_lib_dispatch = matches!(recv_ct, Type::Lib)
                        || (matches!(recv_ct, Type::ForeignFn(_)) && *method == "call");
                    if needs_lib_dispatch {
                        for &a in args.iter() {
                            let _ = self.infer_expr(a, ast, env, None);
                        }
                        let ret_ty = self.lib_method_return_type(
                            recv_ct,
                            recv_resolved_l,
                            method,
                            args.len(),
                            expected,
                        );
                        return match ret_ty {
                            Some(t) => t,
                            None => {
                                // Wrong arity for the recognized Lib method.
                                let span = ast.expr(expr).span;
                                self.add_error_at(
                                    &format!("bad Lib method call '{}': lookup takes (name: str, args: str); has_symbol takes (name: str); close takes no args", method),
                                    span.line,
                                    span.column,
                                );
                                self.arena.fresh_type_var()
                            }
                        };
                    }
                }

                // Fallback: infer arguments and return a fresh var.
                // For a receiver whose type is already determined (not TypeVar/Unknown/Never), report "method does not exist"
                // to help the user locate the problem; for a TypeVar receiver, silently return a fresh var (inference pending, deferred to the solver).
                let span = ast.expr(expr).span;
                let recv_resolved = self.arena.resolve(recv_ty);
                match self.arena.get(recv_resolved) {
                    Type::TypeVar(_) | Type::Unknown | Type::Never => {
                        // Receiver type pending; silently return a fresh var.
                    }
                    Type::Void => {
                        // void receiver: handled by the IR layer (void method call).
                    }
                    ct => {
                        // Receiver type is determined but method lookup failed: report an error.
                        let recv_name = self
                            .arena
                            .type_name(recv_resolved)
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| format!("{:?}", ct));
                        self.add_error_at(
                            &format!("no method '{}' on type '{}'", method, recv_name),
                            span.line,
                            span.column,
                        );
                    }
                }
                for &a in args.iter() {
                    let _ = self.infer_expr(a, ast, env, None);
                }
                self.arena.fresh_type_var()
            }
            _ => unreachable!("infer_method_call_expr called on non-MethodCall expression"),
        }
    }

    /// HM turbofish consumption for method-sugar calls (instantiation-time
    /// binding; see instantiate_fn_type_with_hints). Returns the instantiated
    /// signature: plain when no hints, hint-bound otherwise.
    pub(super) fn consume_turbofish_hints(
        &mut self,
        fn_ty: TypeHandle,
        type_args: &Option<std::vec::Vec<AstTypeRef>>,
        ast: &AstArena<'_>,
    ) -> TypeHandle {
        let hints: &[AstTypeRef] = type_args.as_deref().unwrap_or(&[]);
        if hints.is_empty() {
            return self.instantiate_fn_type(fn_ty);
        }
        self.instantiate_fn_type_with_hints(fn_ty, hints, ast)
    }

    /// Builds a Type::Fn type from the owned data of a MethodSigInfo.
    /// Both parameters and the return type are fully resolved from TypeRepr via type_repr_to_handle,
    /// correctly handling nested generics (e.g. Async<Throw<T, E>>), arrays, Nullable, and other compound types,
    /// overcoming the limitation that type_name only stores the top-level name.
    pub(super) fn build_fn_type_from_sig(
        &mut self,
        param_type_reprs: Vec<TypeRepr>,
        return_type_repr: Option<TypeRepr>,
        _recv_ty: TypeHandle,
    ) -> TypeHandle {
        // ThisType is resolved by type_repr_to_handle via current_this_type();
        // the caller (lookup_method_type) has already pushed recv_ty as self_type.
        let params: Vec<TypeHandle> = param_type_reprs
            .iter()
            .map(|repr| self.type_repr_to_handle(repr))
            .collect();
        let return_type = match return_type_repr {
            Some(repr) => self.type_repr_to_handle(&repr),
            None => self.arena.fresh_type_var(),
        };
        self.arena.make_fn(params.into_boxed_slice(), return_type)
    }

    /// Constructs a TypeHandle from a self-contained TypeRepr (does not depend on AstArena references).
    /// Mirrors the logic of type_from_ast_with_params, but reads from TypeRepr instead of AST TypeNode.
    /// Used to restore cross-module method return types (MethodSigInfo.return_type_repr).
    pub(super) fn type_repr_to_handle(&mut self, repr: &TypeRepr) -> TypeHandle {
        match repr {
            TypeRepr::Named(name) => {
                let empty_map: FxHashMap<String, TypeHandle> = FxHashMap::default();
                let mut visiting = FxHashSet::default();
                self.resolve_name_to_type(
                    name.as_ref(),
                    &empty_map,
                    &mut visiting,
                    crate::ast::Ast::Span::new(0, 0),
                )
            }
            TypeRepr::ThisType => match self.current_this_type() {
                Some(ty) => ty,
                None => self.arena.fresh_type_var(),
            },
            TypeRepr::Generic(name, args) => {
                let new_args: Vec<TypeHandle> =
                    args.iter().map(|a| self.type_repr_to_handle(a)).collect();
                let args_box: Box<[TypeHandle]> = new_args.into_boxed_slice();

                // Builtin generic types (Throw/Atomic/Async/Channel, etc.) construct dedicated Type variants.
                if is_builtin_generic_type(name) {
                    return self.make_builtin_generic(name.clone(), args_box);
                }
                // trait definition → Trait type (module-scoped canonical).
                if self.sema_result.is_trait_annotation(name) {
                    let canonical = self.sema_result.resolve_trait_key(name);
                    return self.arena.make_trait(canonical.into(), args_box);
                }
                // User-defined generic ADT.
                let has_type_params = self
                    .sema_result
                    .get_type_def(name)
                    .map(|d| !d.type_params.is_empty())
                    .unwrap_or(false);
                if has_type_params {
                    return self.arena.make_adt(name.clone(), args_box);
                }
                // Fallback: construct a Generic (may be undefined or a forward reference; reported on later use).
                self.arena.make_generic(name.clone(), args_box)
            }
            TypeRepr::Nullable(inner) => {
                let inner_ty = self.type_repr_to_handle(inner);
                self.arena.make_nullable(inner_ty)
            }
            TypeRepr::Ref(inner) => {
                let inner_ty = self.type_repr_to_handle(inner);
                self.arena.make_ref(inner_ty, false)
            }
            TypeRepr::RawPtr(inner) => {
                let inner_ty = self.type_repr_to_handle(inner);
                self.arena.make_ref(inner_ty, true)
            }
            TypeRepr::Function(params, return_type) => {
                let p: Vec<TypeHandle> =
                    params.iter().map(|a| self.type_repr_to_handle(a)).collect();
                let r = self.type_repr_to_handle(return_type);
                self.arena.make_fn(p.into_boxed_slice(), r)
            }
            TypeRepr::Array(elem, size) => {
                let elem_ty = self.type_repr_to_handle(elem);
                self.arena.make_fixed_array(elem_ty, *size)
            }
        }
    }

    /// Looks up the method signature for an object type (returns a function type whose first parameter is self).
    /// Infer `super.method(args)` — static dispatch to the bound trait-default
    /// implementation of the enclosing type.
    ///
    /// `super` is a layer view of `this`, not a value: the call resolves to the
    /// trait default that `method` is bound to on the enclosing type (explicit
    /// delegate `= A.m` or unique provider), bypassing the type's own override.
    /// The resolved `(trait_idx, method_idx)` is recorded into
    /// `sema_result.super_dispatches` for the IR builder, and the
    /// (type, trait, method) triple into `super_targets` so the monomorph phase
    /// generates the specialized default subgraph even for overriding types.
    fn infer_super_method_call(
        &mut self,
        expr: ExprId,
        ast: &AstArena<'_>,
        env: EnvId,
        expected: Option<TypeHandle>,
        method: &str,
        args: &[ExprId],
    ) -> TypeHandle {
        use crate::sema::Sema::MethodBinding;
        let span = ast.expr(expr).span;
        let is_async = self.async_call_target == Some(expr);

        // ── Base-type super (inheritance): when the enclosing type has
        // concrete bases and the method lives on one of them, super.m targets
        // the BASE's implementation, one level up — checked ahead of the
        // trait-default layer (the dispatch chain is own → base → trait).
        {
            let type_name2: Box<str> = self
                .current_this_type()
                .and_then(|t| {
                    let r = self.arena.resolve(t);
                    match self.arena.get(r) {
                        Type::Adt(_) => {
                            let (n, _) = self.arena.adt_parts(r);
                            Some(n.into())
                        }
                        _ => None,
                    }
                })
                .unwrap_or_default();
            if !type_name2.is_empty() {
                let bases: Vec<Box<str>> = self
                    .sema_result
                    .get_type_def(type_name2.as_ref())
                    .map(|d| d.bases.to_vec())
                    .unwrap_or_default();
                let mut hits: Vec<(&Box<str>, u16)> = Vec::new();
                for b in &bases {
                    if let Some(mi) =
                        self.sema_result
                            .lookup_method_idx_mode(b.as_ref(), method, is_async)
                    {
                        hits.push((b, mi));
                    }
                }
                if hits.len() > 1 {
                    self.add_error_at(
                        &format!(
                            "ambiguous super: method '{}' exists on multiple bases [{}]; disambiguate by overriding and calling the base explicitly",
                            method,
                            hits.iter().map(|(b, _)| b.as_ref()).collect::<Vec<_>>().join(", ")
                        ),
                        span.line,
                        span.column,
                    );
                    return self.arena.fresh_type_var();
                }
                if let Some((b, mi)) = hits.first().map(|(bn, m)| ((*bn).clone(), *m)) {
                    // Owned snapshot of the base method's sig (borrow hygiene:
                    // the arg inference below re-borrows self).
                    let sig_owned: Option<crate::sema::Sema::MethodSigInfo> = self
                        .sema_result
                        .get_type_def(b.as_ref())
                        .and_then(|d| d.methods.get(mi as usize).cloned());
                    if let Some(sig) = sig_owned {
                        // Type-check args against the base method's signature
                        // (reprs → handles; `this` occupies param slot 0).
                        let inst_fn = {
                            let pt: Vec<TypeHandle> = sig
                                .param_type_reprs
                                .iter()
                                .map(|r| self.type_repr_to_handle(r))
                                .collect();
                            let rt = sig
                                .return_type_repr
                                .as_ref()
                                .map(|r| self.type_repr_to_handle(r))
                                .unwrap_or_else(|| self.arena.make(Type::Unknown));
                            self.arena.make_fn(pt.into_boxed_slice(), rt)
                        };
                        if let Type::Fn(_) = self.arena.get(inst_fn) {
                            let (params, return_type) = self.arena.fn_parts(inst_fn);
                            let params: Vec<TypeHandle> = params.to_vec();
                            let n = params.len().min(args.len() + 1);
                            for i in 1..n {
                                let arg_ty =
                                    self.infer_expr(args[i - 1], ast, env, Some(params[i]));
                                let sp = ast.expr(args[i - 1]).span;
                                self.unify_call_arg(
                                    params[i],
                                    arg_ty,
                                    sp.line,
                                    sp.column,
                                    matches!(
                                        &ast.expr(args[i - 1]).node,
                                        crate::ast::Ast::Expr::NullLit
                                    ),
                                );
                            }
                            let key = module_expr_key(&self.current_module_name, expr.0 as u64);
                            self.sema_result
                                .super_base_dispatches
                                .insert(key, (b.clone(), method.into(), is_async));
                            return return_type;
                        }
                    }
                }
            }
        }

        // Inside a child trait's default method, `super.m()` targets the
        // PARENT trait's default (trait inheritance). Resolution mirrors the
        // type-side super: unique parent provider (or a descendant parent
        // shadowing others), recorded via the existing super_dispatches /
        // super_targets machinery so the parent default specializes for each
        // implementing type.
        if let Some(trait_name) = self.current_trait_name.clone() {
            let parents = self.sema_result.trait_parent_closure(trait_name.as_ref());
            let mut providers: Vec<Box<str>> = parents
                .iter()
                .filter(|p| {
                    self.sema_result
                        .get_trait_def(p.as_ref())
                        .map(|td| {
                            td.methods.iter().any(|m| {
                                m.name.as_ref() == method && m.is_async == is_async && m.has_body
                            })
                        })
                        .unwrap_or(false)
                })
                .cloned()
                .collect();
            // Descendant shadowing among parents (a nearer parent re-declared m).
            if providers.len() > 1 {
                let mut winner: Option<usize> = None;
                for (i, c) in providers.iter().enumerate() {
                    if providers.iter().all(|o| {
                        o.as_ref() == c.as_ref()
                            || self
                                .sema_result
                                .trait_parent_closure(c.as_ref())
                                .iter()
                                .any(|a| a.as_ref() == o.as_ref())
                    }) {
                        winner = Some(i);
                        break;
                    }
                }
                if let Some(i) = winner {
                    providers.remove(i);
                    providers.truncate(1);
                }
            }
            match providers.len() {
                0 => {
                    self.add_error_at(
                        &format!(
                            "super: no parent trait of '{}' provides a default '{}'",
                            crate::sema::Sema::display_type_name(trait_name.as_ref()),
                            method
                        ),
                        span.line,
                        span.column,
                    );
                    return self.arena.fresh_type_var();
                }
                1 => {
                    let parent = providers.remove(0);
                    let sig = self
                        .sema_result
                        .get_trait_def(parent.as_ref())
                        .and_then(|td| {
                            td.methods
                                .iter()
                                .enumerate()
                                .find(|(_, m)| m.name.as_ref() == method && m.is_async == is_async)
                                .map(|(i, m)| (i as u16, m.param_count, m.return_type, m.has_body))
                        });
                    let Some((method_idx, param_count, return_type, has_body)) = sig else {
                        self.add_error_at(
                            &format!(
                                "super: parent trait '{}' method '{method}' could not be resolved",
                                crate::sema::Sema::display_type_name(parent.as_ref())
                            ),
                            span.line,
                            span.column,
                        );
                        return self.arena.fresh_type_var();
                    };
                    let _ = param_count;
                    if !has_body {
                        self.add_error_at(
                            &format!("super: parent trait '{parent}' method '{method}' has no default body"),
                            span.line,
                            span.column,
                        );
                        return self.arena.fresh_type_var();
                    }
                    let trait_idx = self.sema_result.trait_def_idx(parent.as_ref());
                    let Some(trait_idx) = trait_idx else {
                        self.add_error_at(
                            &format!("super: parent trait '{parent}' index missing"),
                            span.line,
                            span.column,
                        );
                        return self.arena.fresh_type_var();
                    };
                    let key = module_expr_key(&self.current_module_name, expr.0 as u64);
                    self.sema_result
                        .super_dispatches
                        .insert(key, (trait_idx, method_idx));
                    return return_type;
                }
                _ => {
                    let list = providers
                        .iter()
                        .map(|s| s.as_ref())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.add_error_at(
                        &format!(
                            "ambiguous super: parents of '{trait_name}' [{list}] all provide a default '{method}'"
                        ),
                        span.line,
                        span.column,
                    );
                    return self.arena.fresh_type_var();
                }
            }
        }
        let traits: Vec<Box<str>> = match self.current_type_decl_traits.clone() {
            Some(t) => t,
            None => {
                self.add_error_at(
                    "super is only valid inside a type method",
                    span.line,
                    span.column,
                );
                return self.arena.fresh_type_var();
            }
        };
        // The enclosing type's name (from the pushed `this` type) — needed to
        // consult the declared methods' delegate annotations.
        let type_name: Box<str> = self
            .current_this_type()
            .and_then(|t| {
                let r = self.arena.resolve(t);
                match self.arena.get(r) {
                    Type::Adt(_) => {
                        let (n, _) = self.arena.adt_parts(r);
                        Some(n.into())
                    }
                    _ => None,
                }
            })
            .unwrap_or_default();
        if type_name.is_empty() {
            self.add_error_at(
                "super: the enclosing type could not be determined",
                span.line,
                span.column,
            );
            return self.arena.fresh_type_var();
        }

        let binding = self
            .sema_result
            .resolve_method_binding(&traits, &type_name, method, is_async);
        let trait_name: Box<str> = match binding {
            MethodBinding::Bound { trait_name, .. } => trait_name,
            MethodBinding::Ambiguous(list) => {
                self.add_error_at(
                    &format!(
                        "ambiguous super: '{}' has default implementations from [{}]; bind it explicitly on the method ('... = Trait.{}')",
                        method,
                        list.iter().map(|s| s.as_ref()).collect::<Vec<_>>().join(", "),
                        method,
                    ),
                    span.line,
                    span.column,
                );
                return self.arena.fresh_type_var();
            }
            MethodBinding::Unbound => {
                self.add_error_at(
                    &format!(
                        "no trait default '{}' is available via super on type '{}'",
                        method, type_name
                    ),
                    span.line,
                    span.column,
                );
                return self.arena.fresh_type_var();
            }
        };

        // Trait method signature (position + shape) for type-checking the call.
        let trait_idx = self.sema_result.trait_def_idx(trait_name.as_ref());
        let sig = self
            .sema_result
            .get_trait_def(trait_name.as_ref())
            .and_then(|td| {
                td.methods
                    .iter()
                    .enumerate()
                    .find(|(_, m)| m.name.as_ref() == method && m.is_async == is_async)
                    .map(|(i, m)| (i as u16, m.param_count, m.return_type, m.has_body))
            });
        let (trait_idx, method_idx, param_count, return_type, has_body) = match (trait_idx, sig) {
            (Some(t), Some((mi, pc, rt, hb))) => (t, mi, pc, rt, hb),
            _ => {
                self.add_error_at(
                    &format!(
                        "super: trait '{}' or its method '{}' could not be resolved",
                        trait_name, method
                    ),
                    span.line,
                    span.column,
                );
                return self.arena.fresh_type_var();
            }
        };
        if !has_body {
            self.add_error_at(
                &format!(
                    "super: trait '{}' method '{}' has no default body to call",
                    trait_name, method
                ),
                span.line,
                span.column,
            );
            return self.arena.fresh_type_var();
        }

        // Build the callable type (mirror of the trait-typed receiver path):
        // params[0] is `this`; the remaining parameters are inferred from args.
        let this_ty = self
            .current_this_type()
            .unwrap_or_else(|| self.arena.fresh_type_var());
        let params: Vec<TypeHandle> = (0..param_count)
            .map(|i| {
                if i == 0 {
                    this_ty
                } else {
                    self.arena.fresh_type_var()
                }
            })
            .collect();
        let fn_ty = self.arena.make_fn(params.into_boxed_slice(), return_type);
        let inst_fn = self.instantiate_fn_type(fn_ty);
        if let Type::Fn(_) = self.arena.get(inst_fn) {
            let (param_types, ret_ty) = self.arena.fn_parts(inst_fn);
            let param_types: Vec<TypeHandle> = param_types.to_vec();
            let n = param_types.len().min(args.len() + 1);
            for i in 1..n {
                let arg_ty = self.infer_expr(args[i - 1], ast, env, Some(param_types[i]));
                let sp = ast.expr(args[i - 1]).span;
                self.unify_call_arg(
                    param_types[i],
                    arg_ty,
                    sp.line,
                    sp.column,
                    matches!(&ast.expr(args[i - 1]).node, crate::ast::Ast::Expr::NullLit),
                );
            }
            if let Some(exp) = expected {
                self.unify_or_constrain(ret_ty, exp);
            }
            // Record the static dispatch target for the IR builder and mark the
            // (type, trait, method) triple as needing a default subgraph.
            let key = module_expr_key(&self.current_module_name, expr.0 as u64);
            self.sema_result
                .super_dispatches
                .insert(key, (trait_idx, method_idx));
            self.sema_result.super_targets.insert((
                type_name.clone(),
                trait_name.clone(),
                method.into(),
                is_async,
            ));
            return ret_ty;
        }
        self.arena.fresh_type_var()
    }

    pub(super) fn lookup_method_type(
        &mut self,
        recv_ty: TypeHandle,
        method: &str,
        line: u32,
        column: u32,
    ) -> Option<TypeHandle> {
        let resolved = self.arena.resolve(recv_ty);

        // ── Receiver normalization ──
        // Wrapper types (Nullable/Ref) recursively forward method lookup to the inner type,
        // so calls like s?.len() / (&arr).len() auto-unwrap to the correct method table.
        // Nullable's own methods (is_null) are handled via the unified TypeDefInfo path and are not forwarded.
        match self.arena.get(resolved) {
            Type::Nullable(_) => {
                // Nullable's own method (is_null) goes through the TypeDefInfo("nullable") path;
                // other methods are recursively forwarded to the inner type.
                if method != "is_null" {
                    let inner = self.arena.nullable_inner(resolved);
                    return self.lookup_method_type(inner, method, line, column);
                }
            }
            Type::Ref(_) => {
                // Ref auto-deref: method lookup on &T forwards to T.
                let inner = self.arena.ref_parts(resolved).0;
                return self.lookup_method_type(inner, method, line, column);
            }
            _ => {}
        }

        // Module-scoped name resolution for the SIGNATURE below: a method's
        // TypeRepr names resolve in the DECLARING type's module, not the
        // caller's — otherwise a local `type List` shadowing std.collections.List
        // would hijack the std signature's own `List<T>` references.
        // A BARE receiver name on a type handle is a std-context creation
        // (user-module handles are always canonical/dotted): resolve it with
        // the exact std-first key, not the caller's shadow scope.
        let saved_module_ctx = self.sema_result.current_module_name.clone();
        let sig_module: Option<Box<str>> = self.arena.type_name(resolved).and_then(|tn| {
            let def = if tn.contains('.') {
                self.sema_result.get_type_def(tn)
            } else {
                self.sema_result
                    .type_def_idx(tn)
                    .and_then(|i| self.sema_result.type_defs.get(&i))
            };
            def.and_then(|d| d.constructors.first().map(|c| c.def_module.clone()))
        });
        if let Some(m) = sig_module {
            self.sema_result.current_module_name = m.to_string();
        }
        let result = self.lookup_method_type_impl(resolved, method, line, column);
        self.sema_result.current_module_name = saved_module_ctx;
        result
    }

    fn lookup_method_type_impl(
        &mut self,
        resolved: TypeHandle,
        method: &str,
        line: u32,
        column: u32,
    ) -> Option<TypeHandle> {
        // Privacy gate: type methods are module-scoped unless `pub`. Report and
        // still resolve the signature — returning None sends the caller into a
        // lookup-retry fallback loop that can wedge the fixpoint solver.
        if let Some(tn) = self.arena.type_name(resolved).map(|s| s.to_string()) {
            if let Some(msg) = self.method_privacy_error(&tn, method) {
                self.add_error_at(&msg, line, column);
            }
        }
        // Push recv_ty as the Self type so that, inside build_fn_type_from_sig,
        // type_repr_to_handle(ThisType) resolves to the receiver type correctly,
        // without special-casing the first parameter by position.
        self.push_this_type(resolved);

        // Generic type-parameter binding: bind the type definition's type-parameter names (e.g. "T") to the concrete
        // type arguments in the receiver type, so that T in a method signature (e.g. `pub fun next(&self): T?`)
        // is resolved via type_binding_stack to the corresponding type argument in the receiver,
        // rather than producing an orphan fresh_type_var.
        //
        // Handles Adt (user-defined generics) and builtin types (Array/Nullable/Throw/Generic) uniformly,
        // so that generic parameters in builtin-type method signatures also bind correctly.
        let mut pushed_bindings = false;
        let builtin_bindings: Option<(Box<str>, Vec<TypeHandle>)> = match self.arena.get(resolved) {
            Type::Adt(_) => {
                let (name, type_args) = self.arena.adt_parts(resolved);
                Some((name.into(), type_args.to_vec()))
            }
            Type::Array(_) => {
                let (element_type, _) = self.arena.array_parts(resolved);
                Some(("array".into(), vec![element_type]))
            }
            Type::Nullable(_) => {
                let inner = self.arena.nullable_inner(resolved);
                Some(("nullable".into(), vec![inner]))
            }
            Type::Throw(_) => {
                let (value_type, error_type) = self.arena.throw_parts(resolved);
                Some(("Throw".into(), vec![value_type, error_type]))
            }
            // Builtin generic dedicated variants: extract element/value types as type_args bindings.
            Type::Channel(_) => Some(("Channel".into(), vec![self.arena.channel_elem(resolved)])),
            Type::Async(_) => Some(("Async".into(), vec![self.arena.async_value(resolved)])),
            Type::Lazy(_) => Some(("Lazy".into(), vec![self.arena.lazy_value(resolved)])),
            Type::Atomic(_) => Some(("Atomic".into(), vec![self.arena.atomic_elem(resolved)])),
            Type::Sender(_) => Some(("Sender".into(), vec![self.arena.sender_elem(resolved)])),
            Type::Receiver(_) => {
                Some(("Receiver".into(), vec![self.arena.receiver_elem(resolved)]))
            }
            Type::Generic(_) => {
                let (name, args) = self.arena.generic_parts(resolved);
                Some((name.into(), args.to_vec()))
            }
            _ => None,
        };
        if let Some((type_name, actual_args)) = builtin_bindings {
            if let Some(def) = self.sema_result.get_type_def(type_name.as_ref()) {
                if !def.type_params.is_empty() && def.type_params.len() == actual_args.len() {
                    self.type_binding_stack.push();
                    for (pname, &arg) in def.type_params.iter().zip(actual_args.iter()) {
                        self.type_binding_stack.insert_top(pname.as_ref(), arg);
                    }
                    pushed_bindings = true;
                }
            }
        }

        let result = self.lookup_method_type_inner(resolved, method);
        if pushed_bindings {
            self.pop_type_bindings();
        }
        self.pop_this_type();
        result
    }

    pub(super) fn lookup_method_type_inner(
        &mut self,
        resolved: TypeHandle,
        method: &str,
    ) -> Option<TypeHandle> {
        match self.arena.get(resolved) {
            Type::Trait(_) => {
                let (name, _) = self.arena.trait_parts(resolved);
                // For a trait type (e.g. l: Logger), look up trait_def.methods directly to restore the method signature;
                // parameters use fresh_type_var (a trait method's exact parameter types are determined by the implementing type).
                if let Some(td) = self.sema_result.get_trait_def(name) {
                    if let Some(sig) =
                        select_trait_method(td.methods.iter(), method, self.prefer_async_method)
                    {
                        // params[0] is self, bound to the receiver type (resolved) to avoid producing an orphan TypeVar;
                        // the remaining parameters still use fresh_type_var (exact types are determined by the implementing type).
                        let params: Vec<TypeHandle> = (0..sig.param_count)
                            .map(|i| {
                                if i == 0 {
                                    resolved
                                } else {
                                    self.arena.fresh_type_var()
                                }
                            })
                            .collect();
                        let return_type = sig.return_type;
                        return Some(self.arena.make_fn(params.into_boxed_slice(), return_type));
                    }
                }
            }
            Type::TypeVar(idx) => {
                // Inside a trait default method, current_this_type() is a rigid TypeVar
                // representing the (unknown) implementing type. Method lookup must consult
                // the current trait's method signatures rather than the receiver's (nonexistent)
                // method table. This enables bare `method()` calls inside trait default bodies.
                if self.arena.type_vars[idx as usize].is_rigid {
                    if let Some(ref trait_name) = self.current_trait_name {
                        // Trait inheritance: the effective surface includes the
                        // transitive parents' methods (bare parent-default
                        // calls inside a child trait's default body).
                        let sig = self
                            .sema_result
                            .get_trait_def(trait_name)
                            .and_then(|td| {
                                select_trait_method(
                                    td.methods.iter(),
                                    method,
                                    self.prefer_async_method,
                                )
                            })
                            .or_else(|| {
                                let methods = self.sema_result.trait_effective_methods(trait_name);
                                select_trait_method(
                                    methods.into_iter().map(|(_, sig)| sig),
                                    method,
                                    self.prefer_async_method,
                                )
                            });
                        if let Some(sig) = sig {
                            let params: Vec<TypeHandle> = (0..sig.param_count)
                                .map(|i| {
                                    if i == 0 {
                                        resolved
                                    } else {
                                        self.arena.fresh_type_var()
                                    }
                                })
                                .collect();
                            let return_type = sig.return_type;
                            return Some(
                                self.arena.make_fn(params.into_boxed_slice(), return_type),
                            );
                        }
                    }
                }
            }
            _ => {}
        }

        // Builtin type-name mapping: Array/Nullable/Throw are structural variants where arena.type_name returns None
        // or recurses to the inner type. Method lookup needs a unified type name to query type_def_index;
        // map them here to the synthetic TypeDefInfo names used at registration.
        let type_name: Option<String> = match self.arena.get(resolved) {
            Type::Array(_) => Some("array".to_string()),
            Type::Str => Some("str".to_string()),
            Type::Nullable(_) => Some("nullable".to_string()),
            Type::Throw(_) => Some("Throw".to_string()),
            _ => self.arena.type_name(resolved).map(|s| s.to_string()),
        };

        // v2 convergence: path 1 — query witness_table (trait method dispatch, indexed by type_id).
        if let Some(ref name) = type_name {
            let type_id = self
                .sema_result
                .type_def_idx(name.as_str())
                .map(|idx| dynamic_type_id(idx));
            if let Some(tid) = type_id {
                for entry in self.sema_result.witness_table.entries() {
                    if entry.type_id != tid {
                        continue;
                    }
                    // Get the signature from TypeDefInfo.methods (looked up by method_name).
                    // Extract owned data to release the sema_result borrow.
                    let sig_data: Option<(Vec<TypeRepr>, Option<TypeRepr>)> =
                        if let Some(type_idx) = self.sema_result.type_def_idx(name.as_str()) {
                            let candidates: Vec<_> = self.sema_result.type_defs[&type_idx]
                                .methods
                                .iter()
                                .filter(|m| m.name.as_ref() == method)
                                .collect();
                            let selected = if candidates.len() <= 1 {
                                candidates.first().copied()
                            } else {
                                candidates
                                    .iter()
                                    .copied()
                                    .find(|sig| sig.is_async == self.prefer_async_method)
                            };
                            selected.map(|sig| {
                                (sig.param_type_reprs.to_vec(), sig.return_type_repr.clone())
                            })
                        } else {
                            None
                        };
                    if let Some((param_type_reprs, return_type_repr)) = sig_data {
                        return Some(self.build_fn_type_from_sig(
                            param_type_reprs,
                            return_type_repr,
                            resolved,
                        ));
                    }
                    // TypeDefInfo.methods miss → query trait_def.methods (trait default methods).
                    // When a type implements a trait via `type T: Trait = ...` without overriding a method,
                    // method_slots is empty and the method signature is obtained from trait_def.
                    let trait_sig_data: Option<(u8, TypeHandle)> = self
                        .sema_result
                        .get_trait_def(entry.trait_name.as_ref())
                        .and_then(|td| {
                            select_trait_method(td.methods.iter(), method, self.prefer_async_method)
                        })
                        .map(|m| (m.param_count, m.return_type));
                    if let Some((param_count, return_type)) = trait_sig_data {
                        // params[0] is self, bound to the receiver type (resolved) to avoid producing an orphan TypeVar;
                        // the remaining parameters use fresh_type_var (exact types are determined by the implementing type).
                        let params: Vec<TypeHandle> = (0..param_count)
                            .map(|i| {
                                if i == 0 {
                                    resolved
                                } else {
                                    self.arena.fresh_type_var()
                                }
                            })
                            .collect();
                        return Some(self.arena.make_fn(params.into_boxed_slice(), return_type));
                    }
                    // The current trait does not have this method; continue checking other trait implementations.
                }
            }
        }

        // v2: path 1.5 — TraitObject receiver; restore the real signature from method_sigs.
        // First extract the sig data (param_count + return_type) into owned variables,
        // releasing the arena.types borrow before constructing the Fn type.
        let trait_sig_data: Option<(u8, TypeHandle)> =
            if let Type::TraitObject(_) = self.arena.get(resolved) {
                let (_, method_sigs) = self.arena.trait_object_parts(resolved);
                select_trait_method(method_sigs.iter(), method, self.prefer_async_method)
                    .map(|sig| (sig.param_count, sig.return_type))
            } else {
                None
            };
        if let Some((param_count, return_type)) = trait_sig_data {
            // params[0] is self, bound to the receiver type (resolved) to avoid producing an orphan TypeVar;
            // the remaining parameters use fresh_type_var (exact types are determined by the implementing type).
            let params: Vec<TypeHandle> = (0..param_count)
                .map(|i| {
                    if i == 0 {
                        resolved
                    } else {
                        self.arena.fresh_type_var()
                    }
                })
                .collect();
            return Some(self.arena.make_fn(params.into_boxed_slice(), return_type));
        }

        // v2 convergence: path 2 — query TypeDefInfo.methods (the type's own methods, indexed by method_idx).
        if let Some(ref name) = type_name {
            let sig_data: Option<(Vec<TypeRepr>, Option<TypeRepr>)> = if let Some(type_idx) =
                self.sema_result.type_def_idx(name.as_str())
            {
                let candidates: Vec<_> = self.sema_result.type_defs[&type_idx]
                    .methods
                    .iter()
                    .filter(|m| m.name.as_ref() == method)
                    .collect();
                let selected = if candidates.len() <= 1 {
                    candidates.first().copied()
                } else {
                    candidates
                        .iter()
                        .copied()
                        .find(|sig| sig.is_async == self.prefer_async_method)
                };
                selected.map(|sig| (sig.param_type_reprs.to_vec(), sig.return_type_repr.clone()))
            } else {
                None
            };
            if let Some((param_type_reprs, return_type_repr)) = sig_data {
                return Some(self.build_fn_type_from_sig(
                    param_type_reprs,
                    return_type_repr,
                    resolved,
                ));
            }
        }

        None
    }

    /// Try resolving `name` as an instance field of `this_ty` (implicit this).
    /// Returns the field type on success, None on failure (no error reported).
    /// Used by the Ident fallback when lexical lookup fails inside a method body.
    pub(super) fn try_implicit_this_field(
        &mut self,
        this_ty: TypeHandle,
        name: &str,
    ) -> Option<TypeHandle> {
        let resolved = self.arena.resolve(this_ty);
        // Ref auto-deref: field access on &T forwards to T.
        let inner = match self.arena.get(resolved) {
            Type::Ref(_) => self.arena.ref_parts(resolved).0,
            _ => resolved,
        };
        // Inside a trait default method, this_ty is a rigid TypeVar.
        // We can't verify field existence at trait definition time (the implementing
        // type provides the fields). Be permissive: treat the bare identifier as an
        // implicit this field access and return a fresh_type_var, matching the old
        // behavior where self.field on a TypeVar silently returned a fresh_type_var.
        // Field resolution is deferred to monomorphization specialization.
        if let Type::TypeVar(_) = self.arena.get(inner) {
            return Some(self.arena.fresh_type_var());
        }
        let type_name = self.arena.type_name(inner)?.to_string();
        let field_id = self.sema_result.lookup_field_id(&type_name, name)?;
        // Look up the constructor from the TYPE definition (not ctor_def_index,
        // which can return a wrong constructor when multiple types share the same
        // constructor name, e.g. FileKind.File vs type File = File(...)).
        let def = self.sema_result.get_type_def(&type_name)?;
        let kind = def.kind;
        let repr = {
            let ctor = def.constructors.iter().find(|c| {
                c.field_names
                    .iter()
                    .any(|fname| fname.as_deref() == Some(name))
            })?;
            let idx = match kind {
                TypeDefKind::Record => field_id as usize,
                _ => (field_id as usize).saturating_sub(1),
            };
            ctor.field_type_reprs.get(idx).cloned()?
        };
        Some(self.type_repr_to_handle(&repr))
    }

    // Resolve composite field types against the receiver, even when the
    // receiver is itself an expression (for example, cells[i].value).
    pub(super) fn receiver_field_type(
        &mut self,
        receiver: TypeHandle,
        repr: &TypeRepr,
        params: &[Box<str>],
    ) -> TypeHandle {
        if params.is_empty() {
            return self.type_repr_to_handle(repr);
        }
        let args = match self.arena.get(receiver) {
            Type::Adt(_) => self.arena.adt_parts(receiver).1,
            Type::Generic(_) => self.arena.generic_parts(receiver).1,
            _ => return self.type_repr_to_handle(repr),
        };
        if args.len() != params.len() {
            return self.type_repr_to_handle(repr);
        }
        self.type_binding_stack.push();
        for (param, &arg) in params.iter().zip(args.iter()) {
            self.type_binding_stack.insert_top(param, arg);
        }
        let ty = self.type_repr_to_handle(repr);
        self.pop_type_bindings();
        ty
    }

    /// Looks up the field type for an object type.
    /// line/column are used to locate errors when the field does not exist (passed in by the caller from the AST span).
    pub(super) fn lookup_field_type(
        &mut self,
        recv_ty: TypeHandle,
        field: &str,
        line: u32,
        column: u32,
    ) -> TypeHandle {
        let resolved = self.arena.resolve(recv_ty);

        // Ref auto-deref: field access on &T forwards to T.
        // For reference types like &Record / &Adt, strip the Ref first and then take the normal field-lookup path,
        // to avoid the type_name indirection returning None (and silently failing) when the inner is a TypeVar.
        if let Type::Ref(_) = self.arena.get(resolved) {
            let inner = self.arena.ref_parts(resolved).0;
            return self.lookup_field_type(inner, field, line, column);
        }

        // ModuleRef field access: look up the field by bare name in the module env carried by the ModuleRef.
        //
        // Use lookup_local (which does not traverse the parent env chain) to handle uniformly:
        // - submodules: ensure_module_env registers the submodule's short name in the parent env when creating the hierarchical env.
        // - in-module symbols: predeclare_declarations has registered functions/constructors into module_env.
        // On miss, report an error; no string concatenation or prefix check is needed.
        if let Type::ModuleRef(_) = self.arena.get(resolved) {
            let (path, module_env) = self.arena.module_ref_parts(resolved);
            // A module reference is a capability to the exported surface of
            // that module.  Every dotted hop is checked before the local env
            // is consulted, so a private declaration cannot be reached by
            // spelling its path directly.  Compiler-owned ABI modules and
            // code inside the declaring module retain their implementation
            // access.
            if !self.can_access_module_member(path, field) {
                self.add_error_at(
                    &format!("'{}.{}' is private or not exported", path, field),
                    line, column,
                );
                return self.arena.make(Type::Unknown);
            }
            if self.private_std_function(module_env, field) {
                self.private_function_error(field, line, column);
                return self.arena.make(Type::Unknown);
            }
            if !self.is_compiler_module() {
                if let Some(ctors) = self.sema_result.module_constructors(
                    &self.current_module_name, path, field,
                ) {
                    let denied = if ctors.is_empty() {
                        Some(format!("'{path}.{field}' is private or not exported"))
                    } else {
                        ctors.iter().find_map(|c| self.ctor_privacy_error(&c.type_name, field))
                    };
                    if let Some(msg) = denied {
                        self.add_error_at(&msg, line, column);
                        return self.arena.make(Type::Unknown);
                    }
                }
            }
            if let Some(sym_ty) = self.sema_result.env.lookup_local(module_env, field) {
                return sym_ty;
            }
            self.add_error_at(
                &format!("no module or symbol '{}.{}'", path, field),
                line,
                column,
            );
            return self.arena.make(Type::Unknown);
        }

        let type_name = self.arena.type_name(resolved).map(|s| s.to_string());
        if let Some(name) = type_name {
            if let Some(field_id) = self.sema_result.lookup_field_id(&name, field) {
                // Privacy gate: fields are module-scoped unless `pub`. Record the
                // error but keep resolving the REAL field type — returning Unknown
                // here sends the fixpoint solver into a unify loop.
                if let Some(msg) = self.field_privacy_error(&name, field) {
                    self.add_error_at(&msg, line, column);
                }
                // Look up the constructor from the TYPE definition (not ctor_def_index,
                // which can return a wrong constructor when multiple types share the same
                // constructor name, e.g. FileKind.File vs type File = File(...)).
                if let Some(def) = self.sema_result.get_type_def(&name) {
                    let kind = def.kind;
                    let idx = match kind {
                        TypeDefKind::Record => field_id as usize,
                        _ => (field_id as usize).saturating_sub(1),
                    };
                    // Find the constructor that actually has this field.
                    if let Some(repr) = def
                        .constructors
                        .iter()
                        .find(|c| {
                            c.field_names
                                .iter()
                                .any(|fname| fname.as_deref() == Some(field))
                        })
                        .and_then(|ctor| ctor.field_type_reprs.get(idx).cloned())
                    {
                        let params = def.type_params.clone();
                        return self.receiver_field_type(resolved, &repr, &params);
                    }
                    return self.arena.fresh_type_var();
                }
            }
        }
        // Record structural fields.
        let ct = self.arena.get(resolved);
        if let Type::Record(_) = ct {
            let fields = self.arena.record_fields(resolved);
            for f in fields.iter() {
                if f.name.as_deref() == Some(field) {
                    return f.ty;
                }
            }
        }
        // Channel<T>.sender / .receiver fields: return Sender<T> / Receiver<T>.
        // (Already supported at runtime in Value.rs; the Sema layer fills in the type signature.)
        if let Type::Channel(_) = ct {
            let elem = self.arena.channel_elem(resolved);
            match field {
                "sender" => return self.arena.make_sender(elem),
                "receiver" => return self.arena.make_receiver(elem),
                _ => {}
            }
        }
        // Field not found: for a determined type, report a "no such field" error (consistent with the method-call fallback);
        // for pending types (TypeVar/Unknown/Never/Void), silently return a fresh var, deferring to the solver's global diagnostics.
        match ct {
            Type::Record(_) => {
                self.add_error_at(
                    &format!("no such field '{}' on this type", field),
                    line,
                    column,
                );
                self.arena.fresh_type_var()
            }
            Type::Adt(_) => {
                let (name, _) = self.arena.adt_parts(resolved);
                // For a registered Adt type, report a "no such field" error; for unregistered ones, permissively allow.
                if self.sema_result.get_type_def(name).is_some() {
                    self.add_error_at(
                        &format!("no such field '{}' on type '{}'", field, name),
                        line,
                        column,
                    );
                }
                self.arena.fresh_type_var()
            }
            // Pending types: silently return a fresh var (inference pending, deferred to the solver's global diagnostics).
            Type::TypeVar(_) | Type::Unknown | Type::Never | Type::Void => {
                self.arena.fresh_type_var()
            }
            // Determined type but field lookup failed: report an error.
            ct_other => {
                let recv_name = self
                    .arena
                    .type_name(resolved)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("{:?}", ct_other));
                self.add_error_at(
                    &format!("no such field '{}' on type '{}'", field, recv_name),
                    line,
                    column,
                );
                self.arena.fresh_type_var()
            }
        }
    }

    // ── infer_stmt ──
}

/// Deep TypeVar scan (Bug #103 candidacy gate): true when a TypeVar survives
/// anywhere in the type — top-level OR nested (e.g. `T[]`'s element). Such
/// types stay on the lenient constraint path; only fully-concrete types can
/// hard-reject a Path 0 free-function candidate.
pub(super) fn type_contains_typevar(arena: &crate::types::Arena::TypeArena, h: TypeHandle) -> bool {
    let resolved = arena.resolve(h);
    if matches!(arena.get(resolved), Type::TypeVar(_) | Type::Unknown) {
        return true;
    }
    let mut found = false;
    arena.for_each_child(resolved, |child| {
        if !found && type_contains_typevar(arena, child) {
            found = true;
        }
    });
    found
}

//! Unify — Unification, widening, propagate/throw checking. Mechanically split from Inference.rs (no logic changes).

use super::*;

impl<'a> InferContext<'a> {
    /// Side-effect-free structural type equality check: does not modify any TypeVar and triggers no unify side effects.
    /// Used when matching trait method signatures to compare parameter and return types.
    ///
    /// Delegates to the free function `types_equal` to avoid maintaining two copies of the structural-equality logic.
    pub fn types_structurally_equal(&self, a: TypeHandle, b: TypeHandle) -> bool {
        types_equal(self.arena, a, b)
    }

    /// Checks the directional fixed-length contract from an expected type to
    /// the value supplied for it. Dynamic arrays remain valid for dynamic
    /// array slots, while a fixed-length slot requires a statically known
    /// matching length.
    pub(super) fn fixed_array_length_mismatch(
        &self,
        expected: TypeHandle,
        actual: TypeHandle,
    ) -> Option<String> {
        use crate::types::Ty::Type;

        fn inspect(
            ctx: &InferContext<'_>,
            expected: TypeHandle,
            actual: TypeHandle,
            depth: usize,
            seen: &mut std::collections::HashSet<(u32, u32)>,
        ) -> Option<String> {
            if depth >= 64 {
                return None;
            }
            let expected = ctx.arena.resolve(expected);
            let actual = ctx.arena.resolve(actual);
            if expected == actual || !seen.insert((expected.0, actual.0)) {
                return None;
            }

            let expected_ty = ctx.arena.get(expected);
            let actual_ty = ctx.arena.get(actual);
            match (expected_ty, actual_ty) {
                (Type::TypeVar(_), _)
                | (_, Type::TypeVar(_) | Type::Unknown | Type::Never | Type::Void) => None,
                (Type::Array(_), Type::Array(_)) => {
                    let (expected_elem, expected_size) = ctx.arena.array_parts(expected);
                    let (actual_elem, actual_size) = ctx.arena.array_parts(actual);
                    if ctx.arena.array_is_fixed(expected) {
                        if let Some(expected_size) = expected_size {
                            match actual_size {
                                Some(actual_size) if actual_size == expected_size => {}
                                Some(actual_size) => {
                                    return Some(format!(
                                        "fixed array length mismatch: expected {}, found {}",
                                        expected_size, actual_size
                                    ));
                                }
                                None => {
                                    return Some(format!(
                                        "cannot verify fixed array length {} from a dynamically sized array",
                                        expected_size
                                    ));
                                }
                            }
                        }
                    }
                    inspect(ctx, expected_elem, actual_elem, depth + 1, seen)
                }
                (Type::Nullable(_), Type::Nullable(_)) => inspect(
                    ctx,
                    ctx.arena.nullable_inner(expected),
                    ctx.arena.nullable_inner(actual),
                    depth + 1,
                    seen,
                ),
                (Type::Nullable(_), _) => inspect(
                    ctx,
                    ctx.arena.nullable_inner(expected),
                    actual,
                    depth + 1,
                    seen,
                ),
                (Type::Throw(_), Type::Throw(_)) => {
                    let (expected_value, expected_error) = ctx.arena.throw_parts(expected);
                    let (actual_value, actual_error) = ctx.arena.throw_parts(actual);
                    inspect(ctx, expected_value, actual_value, depth + 1, seen)
                        .or_else(|| inspect(ctx, expected_error, actual_error, depth + 1, seen))
                }
                (Type::Throw(_), _) => inspect(
                    ctx,
                    ctx.arena.throw_parts(expected).0,
                    actual,
                    depth + 1,
                    seen,
                ),
                (Type::Ref(_), Type::Ref(_)) => inspect(
                    ctx,
                    ctx.arena.ref_parts(expected).0,
                    ctx.arena.ref_parts(actual).0,
                    depth + 1,
                    seen,
                ),
                (Type::Async(_), Type::Async(_)) => inspect(
                    ctx,
                    ctx.arena.async_value(expected),
                    ctx.arena.async_value(actual),
                    depth + 1,
                    seen,
                ),
                (Type::Record(_), Type::Record(_)) => {
                    let expected_fields = ctx.arena.record_fields(expected);
                    let actual_fields = ctx.arena.record_fields(actual);
                    if expected_fields.len() != actual_fields.len() {
                        return None;
                    }
                    expected_fields
                        .iter()
                        .zip(actual_fields.iter())
                        .find_map(|(e, a)| inspect(ctx, e.ty, a.ty, depth + 1, seen))
                }
                (Type::Adt(_), Type::Adt(_)) => {
                    let (expected_name, expected_args) = ctx.arena.adt_parts(expected);
                    let (actual_name, actual_args) = ctx.arena.adt_parts(actual);
                    if expected_name != actual_name || expected_args.len() != actual_args.len() {
                        return None;
                    }
                    expected_args
                        .iter()
                        .zip(actual_args.iter())
                        .find_map(|(&e, &a)| inspect(ctx, e, a, depth + 1, seen))
                }
                (Type::Generic(_), Type::Generic(_)) => {
                    let (expected_name, expected_args) = ctx.arena.generic_parts(expected);
                    let (actual_name, actual_args) = ctx.arena.generic_parts(actual);
                    if expected_name != actual_name || expected_args.len() != actual_args.len() {
                        return None;
                    }
                    expected_args
                        .iter()
                        .zip(actual_args.iter())
                        .find_map(|(&e, &a)| inspect(ctx, e, a, depth + 1, seen))
                }
                (Type::Fn(_), Type::Fn(_)) => {
                    let (expected_params, expected_ret) = ctx.arena.fn_parts(expected);
                    let (actual_params, actual_ret) = ctx.arena.fn_parts(actual);
                    if expected_params.len() != actual_params.len() {
                        return None;
                    }
                    expected_params
                        .iter()
                        .zip(actual_params.iter())
                        .find_map(|(&e, &a)| inspect(ctx, e, a, depth + 1, seen))
                        .or_else(|| inspect(ctx, expected_ret, actual_ret, depth + 1, seen))
                }
                _ => None,
            }
        }

        inspect(
            self,
            expected,
            actual,
            0,
            &mut std::collections::HashSet::new(),
        )
    }

    // ── throw_check methods ──

    /// Unifies a function's declared return type with the type inferred from its body.
    /// Applies special relaxation for nullable/throw return types: when the body returns void (early exit / throw),
    /// it is not treated as a mismatch; otherwise it tries a widening unification and falls back to a strict unify on failure.
    pub fn unify_return_type(
        &mut self,
        declared: TypeHandle,
        inferred: TypeHandle,
        line: u32,
        column: u32,
    ) -> Result<(), UnifyError> {
        let r_declared = self.arena.resolve(declared);
        let r_inferred = self.arena.resolve(inferred);

        let declared_ty = self.arena.get(r_declared);
        let inferred_ty = self.arena.get(r_inferred);

        // An async declaration exposes Async<X>, while its body produces X.
        // Returning another Async handle therefore requires the explicit
        // nested result type Async<Async<X>> and an explicit await to flatten.
        if let Type::Async(_) = declared_ty {
            let da = self.arena.async_value(r_declared);
            // Strip exactly the function wrapper. If its declared result is
            // itself Async, compare that nested handle without stripping it.
            if matches!(self.arena.get(self.arena.resolve(da)), Type::Async(_)) {
                if let Some(mismatch) = self.fixed_array_length_mismatch(da, r_inferred) {
                    self.add_error_at(&format!("return type mismatch: {}", mismatch), line, column);
                }
                return self.arena.unify(da, r_inferred);
            }
            return self.unify_return_type(da, r_inferred, line, column);
        }

        if let Some(mismatch) = self.fixed_array_length_mismatch(r_declared, r_inferred) {
            self.add_error_at(&format!("return type mismatch: {}", mismatch), line, column);
        }

        match declared_ty {
            Type::Nullable(_) => match inferred_ty {
                Type::Nullable(_) => self.arena.unify(declared, inferred),
                Type::Void => Ok(()), // The body produced no value; compatible with nullable.
                _ => {
                    let inner_ty = self.arena.nullable_inner(r_declared);
                    match self.try_widen_unify(inner_ty, r_inferred) {
                        Ok(_) => Ok(()),
                        Err(_) => self.arena.unify(inner_ty, r_inferred),
                    }
                }
            },
            Type::Throw(_) => match inferred_ty {
                Type::Throw(_) => match self.try_widen_unify(declared, inferred) {
                    Ok(_) => Ok(()),
                    Err(_) => self.arena.unify(declared, inferred),
                },
                Type::Void => Ok(()), // The body produced no value; compatible with throw.
                _ => {
                    let (vt, _) = self.arena.throw_parts(r_declared);
                    match self.try_widen_unify(vt, r_inferred) {
                        Ok(_) => Ok(()),
                        Err(_) => self.arena.unify(vt, r_inferred),
                    }
                }
            },
            _ => {
                // Unwrap-leak guard: a Nullable/Throw body value flowing into a
                // plain declared return type compiles via the symmetric widening
                // rules but leaks null/Err to callers. The caller of
                // unify_return_type only requeues on Err, so report here.
                // Exception: `Throw<void, E>` carries no value payload — a void
                // function whose tail calls a throwing function is an
                // established idiom and stays legal.
                if let Some(kind) = self.unwrap_leak_kind(r_declared, r_inferred) {
                    let void_payload = kind == "throw" && {
                        let (vt, _) = self.arena.throw_parts(r_inferred);
                        matches!(
                            self.arena.get(self.arena.resolve(vt)),
                            crate::types::Ty::Type::Void
                        )
                    };
                    if !void_payload {
                        self.add_error_at(
                            &format!(
                                "return type mismatch: body evaluates to a {} value ('{}') but the declared return type is '{}' — unwrap explicitly ('?? default', '!', '?', or an '!= null' narrowed branch)",
                                kind,
                                self.arena.display(r_inferred),
                                self.arena.display(r_declared)
                            ),
                            line,
                            column,
                        );
                        return Err(UnifyError::TypeMismatch);
                    }
                }
                match self.try_widen_unify(r_declared, r_inferred) {
                    Ok(_) => Ok(()),
                    Err(_) => self.arena.unify(declared, inferred),
                }
            }
        }
    }

    /// Return the value type that an async body must produce. The function
    /// signature stores the task wrapper, while deferred return constraints
    /// must compare the body against its single result layer.
    pub(crate) fn return_body_type(&mut self, declared: TypeHandle, is_async: bool) -> TypeHandle {
        let resolved = self.arena.resolve(declared);
        if is_async && matches!(self.arena.get(resolved), Type::Async(_)) {
            self.arena.async_value(resolved)
        } else {
            resolved
        }
    }

    /// Unifies a value from a `return` statement with the already unwrapped
    /// result type stored in `expected_return`. Re-wrap it once so
    /// `unify_return_type` removes only its synthetic function layer, keeping
    /// an explicitly nested `Async<T>` result intact.
    pub(crate) fn unify_body_return_type(
        &mut self,
        expected: TypeHandle,
        inferred: TypeHandle,
        line: u32,
        column: u32,
    ) -> Result<(), UnifyError> {
        let wrapped = self.arena.make_async(expected);
        self.unify_return_type(wrapped, inferred, line, column)
    }

    /// Immediately unifies two types; on failure, registers an Equality constraint for the fixpoint iteration to retry.
    ///
    /// Replaces the `let _ = self.arena.unify(t1, t2)` pattern:
    /// - unify succeeds → bind immediately (preserves inference-order advantages).
    /// - unify fails → register an Equality constraint with the solver, retried by the fixpoint iteration
    ///   (other constraints may bind the relevant TypeVars first, making a later unify succeed).
    #[inline]
    pub fn unify_or_constrain(&mut self, t1: TypeHandle, t2: TypeHandle) {
        // Instantiation mode: skip HM constraint solving (types were already checked in the sema HM stage).
        if self.instantiation_ctx.is_some() {
            return;
        }
        // Lazy<T> subsumption: Lazy<T> auto-unwraps to T when the context expects T.
        // This makes `lazy(1i32) + 3i32` type-check (Lazy<i32> unwraps to i32).
        {
            let InferContext { arena, .. } = self;
            let ra = arena.resolve(t1);
            let rb = arena.resolve(t2);
            let a_is_lazy = matches!(arena.get(ra), Type::Lazy(_));
            let b_is_lazy = matches!(arena.get(rb), Type::Lazy(_));
            if a_is_lazy && !b_is_lazy {
                let inner = arena.lazy_value(ra);
                self.unify_or_constrain(inner, t2);
                return;
            }
            if b_is_lazy && !a_is_lazy {
                let inner = arena.lazy_value(rb);
                self.unify_or_constrain(t1, inner);
                return;
            }
        }
        // Record candidate before unify so finalize_solution can detect ambiguity when
        // the same TypeVar is required to bind to multiple distinct concrete types
        // (Bug #83: `pair(1i32, 2i64)` silently bound T to i32). Without this, only
        // failed unifies recorded candidates, so a TypeVar bound by the first
        // successful unify + a conflicting failed unify would show a single candidate.
        let InferContext { arena, solver, .. } = self;
        solver.record_candidate(arena, t1, t2);
        if arena.unify(t1, t2).is_err() {
            solver.add_equality(t1, t2);
        }
    }

    /// Inheritance substitution check for concrete Adt pairs: returns
    /// `Some(None)` when `arg` may substitute for `param` (param is on the
    /// arg's first-base chain), `Some(Some(msg))` with a dedicated message
    /// when the base IS in the chain but not first (view offsets unsupported),
    /// and `None` when unrelated (fall through to the generic mismatch).
    fn inheritance_substitutable(
        &self,
        param: TypeHandle,
        arg: TypeHandle,
    ) -> Option<Option<String>> {
        let rp = self.arena.resolve(param);
        let ra = self.arena.resolve(arg);
        let (pname, _) = match self.arena.get(rp) {
            crate::types::Ty::Type::Adt(_) => self.arena.adt_parts(rp),
            _ => return None,
        };
        let (aname, _) = match self.arena.get(ra) {
            crate::types::Ty::Type::Adt(_) => self.arena.adt_parts(ra),
            _ => return None,
        };
        if pname == aname {
            return None; // same type: not this path's concern
        }
        // Walk the arg's base chain: first-base links are layout-compatible;
        // non-first links are not yet substitutable.
        let mut ok = false;
        let mut late = false;
        let mut current: Option<Box<str>> = Some(aname.into());
        let mut hops = 0usize;
        while let Some(cn) = current {
            if hops > 64 {
                break;
            }
            let def = self.sema_result.get_type_def(cn.as_ref())?;
            let mut next: Option<Box<str>> = None;
            for (i, b) in def.bases.iter().enumerate() {
                if b.as_ref() == pname {
                    if i == 0 && !late {
                        ok = true;
                    } else {
                        late = true;
                        ok = false;
                    }
                }
                if i == 0 {
                    next = Some(b.clone());
                }
            }
            if ok || late {
                break;
            }
            current = next;
            hops += 1;
        }
        let _ = late;
        // Non-first bases: allowed — method calls dispatch per-child (the
        // inherited bodies compile against the child layout), so passing
        // through methods is layout-correct. Direct FIELD access through a
        // non-first-base-typed receiver remains first-base-only (fields are
        // name-keyed at runtime anyway).
        if ok || late {
            return Some(None);
        }
        None
    }

    /// Call-site argument check with the hard-concrete rule: when BOTH the
    /// parameter and the argument are fully concrete (no TypeVar anywhere) and
    /// cannot unify, no solver iteration can ever reconcile them — report the
    /// mismatch immediately. This closes the silent str-through-Path hole
    /// (`File.open("x", ..)` compiled and shifted every argument one ABI slot
    /// at runtime). TypeVars/literals keep the lenient constraint path (the
    /// soft-unify wall stdlib relies on stays intact).
    /// Detects a silent unwrap leak: `value` carries an explicit Nullable/Throw
    /// wrapper while `target` does not. Flowing such a value into a plain slot
    /// compiles (try_widen_unify's symmetric "compatible with" rules) but the
    /// null/Err payload survives to runtime, where arithmetic reads it as 0
    /// (`null + 1 == 1`) and a leaked `Ok(100)` loses its payload entirely.
    /// Unwrapping must be explicit: `?? default`, `!`, `?`, or an `!= null`
    /// flow-narrowed branch. Returns the wrapper kind on leak.
    pub fn unwrap_leak_kind(&self, target: TypeHandle, value: TypeHandle) -> Option<&'static str> {
        use crate::types::Ty::Type;
        let rt = self.arena.resolve(target);
        let rv = self.arena.resolve(value);
        match (self.arena.get(rt), self.arena.get(rv)) {
            // Target wrapped too (or inference incomplete): let the normal
            // symmetric inner-unify path decide.
            (Type::Nullable(_), _) | (Type::TypeVar(_), _) | (_, Type::TypeVar(_)) => None,
            (_, Type::Nullable(_)) => Some("nullable"),
            (Type::Throw(_), _) => None,
            (_, Type::Throw(_)) => Some("throw"),
            _ => None,
        }
    }

    pub fn unify_call_arg(
        &mut self,
        param: TypeHandle,
        arg: TypeHandle,
        line: u32,
        column: u32,
        arg_is_null_lit: bool,
    ) {
        if let Some(mismatch) = self.fixed_array_length_mismatch(param, arg) {
            self.add_error_at(
                &format!("argument type mismatch: {}", mismatch),
                line,
                column,
            );
            return;
        }
        let (concrete_pair, hard_fail) = {
            let InferContext { arena, .. } = self;
            let rp = arena.resolve(param);
            let ra = arena.resolve(arg);
            use super::CallInfer::type_contains_typevar;
            let concrete_pair =
                !type_contains_typevar(arena, rp) && !type_contains_typevar(arena, ra);
            let hard_fail = arena.unify(rp, ra).is_err();
            (concrete_pair, hard_fail)
        };
        // Numeric pairs are exempt: implicit width widening (i64 -> i128 etc.)
        // is an established lenient path the stdlib leans on; this sentinel is
        // for STRUCTURAL mismatches (str into Path, Path into str?, ...).
        let both_numeric = self.arena.get(self.arena.resolve(param)).is_numeric()
            && self.arena.get(self.arena.resolve(arg)).is_numeric();
        // The builtin `Error` interface accepts ANY error type (throw-family
        // covariance): exempt it from the structural check.
        let param_is_error_iface = matches!(
            self.arena.get(self.arena.resolve(param)),
            crate::types::Ty::Type::Adt(_)
        ) && {
            let (name, _) = self.arena.adt_parts(self.arena.resolve(param));
            name == "Error"
        };
        if concrete_pair && !both_numeric && !param_is_error_iface && hard_fail {
            // Unwrap-leak guard (the REVERSE of the widening below): a value
            // wrapped in Nullable/Throw flowing into a plain parameter would
            // compile via try_widen_unify's symmetric rules but leak its
            // null/Err payload to runtime (null + 1 == 1; Ok(100) reads as 0).
            // Null LITERALS are exempt: `pick(5, null)` participates in
            // generic null-join (Bug #159) — the Nullable<tv> shape comes
            // from the expected hint, not from a leaking value.
            if let Some(kind) = self
                .unwrap_leak_kind(param, arg)
                .filter(|_| !arg_is_null_lit)
            {
                self.add_error_at(
                    &format!(
                        "argument type incompatible: cannot pass a {} value where '{}' is expected — unwrap explicitly ('?? default', '!', '?', or an '!= null' narrowed branch)",
                        kind,
                        self.arena.display(self.arena.resolve(param))
                    ),
                    line,
                    column,
                );
                return;
            }
            // Nullable/throw structural promotion (T -> T?) is legitimate for
            // concrete pairs; only when BOTH the plain unify and the widening
            // path fail is it a real mismatch (stdlib passes str into str?
            // parameters, and str? unwraps into str receivers).
            let widened = self.try_widen_unify(param, arg).is_ok();
            // Inheritance substitution: a CHILD value may flow into a
            // base-typed parameter when the base is on the child's
            // FIRST-base chain (prefix layout compatibility — later bases
            // need view offsets, not yet supported).
            if !widened {
                if let Some(msg) = self.inheritance_substitutable(param, arg) {
                    if let Some(m) = msg {
                        self.add_error_at(&m, line, column);
                    }
                    return;
                }
            }
            // Trait-param substitution (incl. trait inheritance): a concrete
            // type with a witness for the trait — or a CHILD trait of it —
            // flows into a trait-typed parameter (runtime dispatches via the
            // vtable fallback table).
            if !widened {
                let rp = self.arena.resolve(param);
                let ra = self.arena.resolve(arg);
                // Trait-typed parameter — as Type::Trait or (the common
                // annotation lowering) an Adt placeholder naming a trait.
                let tname: Option<&str> = match self.arena.get(rp) {
                    crate::types::Ty::Type::Trait(_) => Some(self.arena.trait_parts(rp).0),
                    crate::types::Ty::Type::Adt(_) => {
                        let (n, _) = self.arena.adt_parts(rp);
                        if self.sema_result.get_trait_def(n).is_some() {
                            Some(n)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(tname) = tname {
                    if let crate::types::Ty::Type::Adt(_) = self.arena.get(ra) {
                        let (aname, _) = self.arena.adt_parts(ra);
                        let has_witness = self.sema_result.witness_table.entries().any(|e| {
                            e.trait_name.as_ref() == tname && {
                                self.sema_result
                                    .type_id_to_name
                                    .get(&e.type_id)
                                    .map(|n| n.as_ref() == aname)
                                    .unwrap_or(false)
                            }
                        });
                        if has_witness {
                            return;
                        }
                    }
                }
            }
            if !widened {
                let p_str = format!("{}", self.arena.display(self.arena.resolve(param)));
                let a_str = format!("{}", self.arena.display(self.arena.resolve(arg)));
                self.add_error_at(
                    &format!(
                        "argument type mismatch: cannot pass '{}' where '{}' is expected",
                        a_str, p_str
                    ),
                    line,
                    column,
                );
                return;
            }
        }
        self.unify_or_constrain(param, arg);
    }

    /// Attempts a widening unification of two types and returns the unified type.
    /// First tries a strict unify; on failure, if both are numeric, picks one per the widening rules;
    /// otherwise handles structural compatibility for nullable/throw vs. ordinary types, void, etc.
    pub fn try_widen_unify(
        &mut self,
        t1: TypeHandle,
        t2: TypeHandle,
    ) -> Result<TypeHandle, UnifyError> {
        let r1 = self.arena.resolve(t1);
        let r2 = self.arena.resolve(t2);

        // never unifies with any type as the other type.
        if matches!(self.arena.get(r1), Type::Never) {
            return Ok(r2);
        }
        if matches!(self.arena.get(r2), Type::Never) {
            return Ok(r1);
        }

        // First try a strict unify.
        if self.arena.unify(r1, r2).is_ok() {
            return Ok(r1);
        }

        let c1 = self.arena.get(r1);
        let c2 = self.arena.get(r2);

        // Bug #60 (Plan A fully strict): numeric widening is removed — different numeric types
        // are no longer implicitly promoted; an explicit cast is required. Strict unify has already
        // been attempted above and failed; numeric type pairs fall through to the match's _ branch and return TypeMismatch.

        match (c1, c2) {
            (Type::Nullable(_), _) => match c2 {
                Type::Nullable(_) => {
                    let i1 = self.arena.resolve(self.arena.nullable_inner(r1));
                    let i2 = self.arena.resolve(self.arena.nullable_inner(r2));
                    match self.arena.unify(i1, i2) {
                        Ok(_) => Ok(r1),
                        Err(_) => Err(UnifyError::TypeMismatch),
                    }
                }
                Type::Void => Ok(r1), // void can be treated as the "empty" value of a nullable.
                _ => {
                    // nullable<T> is compatible with T.
                    let inner1_ty = self.arena.nullable_inner(r1);
                    match self.arena.unify(inner1_ty, r2) {
                        Ok(_) => Ok(r1),
                        Err(_) => Err(UnifyError::TypeMismatch),
                    }
                }
            },
            (Type::Throw(_), _) => match c2 {
                Type::Throw(_) => {
                    let (vt1, et1) = self.arena.throw_parts(r1);
                    let (vt2, et2) = self.arena.throw_parts(r2);
                    let v1 = self.arena.resolve(vt1);
                    let v2 = self.arena.resolve(vt2);
                    let e1 = self.arena.resolve(et1);
                    let e2 = self.arena.resolve(et2);
                    self.arena.unify(e1, e2)?;
                    match self.arena.unify(v1, v2) {
                        Ok(_) => Ok(r1),
                        Err(_) => {
                            // Recursively call try_widen_unify to handle structural compatibility for Nullable/Throw etc.,
                            // but no longer performs numeric widening (Plan A fully strict).
                            match self.try_widen_unify(v1, v2) {
                                Ok(_) => Ok(r1),
                                Err(_) => Err(UnifyError::TypeMismatch),
                            }
                        }
                    }
                }
                Type::Void => Ok(r1), // void can be treated as throw's "no value taken".
                _ => {
                    // Throw<T, E> is compatible with T (value dimension only).
                    let (vt1_ty, _) = self.arena.throw_parts(r1);
                    match self.arena.unify(vt1_ty, r2) {
                        Ok(_) => Ok(r1),
                        Err(_) => Err(UnifyError::TypeMismatch),
                    }
                }
            },
            (Type::Void, _) => match c2 {
                Type::Nullable(_) | Type::Throw(_) => Ok(r2),
                _ => Err(UnifyError::TypeMismatch),
            },
            (_, Type::Nullable(_)) => {
                // T is compatible with nullable<T>; unify as nullable.
                let inner2_ty = self.arena.nullable_inner(r2);
                self.arena.unify(r1, inner2_ty)?;
                Ok(r2)
            }
            (_, Type::Throw(_)) => {
                // T is compatible with Throw<T, E>; unify as throw.
                let (vt2_ty, _) = self.arena.throw_parts(r2);
                self.arena.unify(r1, vt2_ty)?;
                Ok(r2)
            }
            _ => Err(UnifyError::TypeMismatch),
        }
    }

    /// Checks the legality of the propagation operator `?` on an expression and returns the unfolded type.
    ///
    /// `expected_return` is the enclosing function body's result type. Async
    /// callable wrappers have already been removed by `return_body_type`.
    ///
    /// - nullable: unfolds to the inner type.
    /// - throw: unfolds to the value type and unifies error_type with the enclosing function's error_type.
    /// - TypeVar: deferred until constraint solving determines the final return type.
    /// - other types: reports an error and returns the original type.
    pub fn check_propagate(
        &mut self,
        resolved_inner: TypeHandle,
        inner_ty: TypeHandle,
        expected_return: Option<TypeHandle>,
        expected_value: Option<TypeHandle>,
        line: u32,
        column: u32,
    ) -> TypeHandle {
        let ct = self.arena.get(resolved_inner);
        match ct {
            Type::Nullable(_) => {
                self.check_propagation_operand(
                    resolved_inner,
                    expected_return,
                    self.in_defer,
                    line,
                    column,
                );
                self.arena.nullable_inner(resolved_inner)
            }
            Type::Throw(_) => {
                let value_type = self.arena.throw_parts(resolved_inner).0;
                self.check_propagation_operand(
                    resolved_inner,
                    expected_return,
                    self.in_defer,
                    line,
                    column,
                );
                value_type
            }
            Type::TypeVar(_) => {
                let output = self.arena.fresh_type_var();
                self.pending_propagation_operands.push((
                    resolved_inner,
                    output,
                    expected_return,
                    self.in_defer,
                    line,
                    column,
                ));
                if let Some(expected) = expected_value {
                    self.unify_or_constrain(output, expected);
                }
                output
            }
            _ => {
                self.add_error_at(
                    "propagation operator '?' cannot be used on a non-nullable, non-throw expression",
                    line,
                    column,
                );
                inner_ty
            }
        }
    }

    fn check_propagation_operand(
        &mut self,
        operand: TypeHandle,
        expected_return: Option<TypeHandle>,
        in_defer: bool,
        line: u32,
        column: u32,
    ) {
        if in_defer {
            return;
        }
        let resolved = self.arena.resolve(operand);
        match self.arena.get(resolved) {
            Type::Nullable(_) => self.require_return_kind(
                expected_return,
                PropagationReturnRequirement::Nullable,
                line,
                column,
            ),
            Type::Throw(_) => {
                let error_type = self.arena.throw_parts(resolved).1;
                self.require_return_kind(
                    expected_return,
                    PropagationReturnRequirement::Throw(error_type),
                    line,
                    column,
                );
            }
            _ => {}
        }
    }

    /// A throw statement raises an error from a Throw-returning function.
    pub fn check_throw_stmt(
        &mut self,
        thrown_ty: TypeHandle,
        expected_return: Option<TypeHandle>,
        line: u32,
        column: u32,
    ) {
        self.require_return_kind(
            expected_return,
            PropagationReturnRequirement::ThrowStatement(thrown_ty),
            line,
            column,
        );
    }

    fn require_return_kind(
        &mut self,
        expected: Option<TypeHandle>,
        requirement: PropagationReturnRequirement,
        line: u32,
        column: u32,
    ) {
        let Some(expected) = expected else {
            self.report_return_requirement(requirement, line, column);
            return;
        };
        let resolved = self.arena.resolve(expected);
        if matches!(self.arena.get(resolved), Type::TypeVar(_) | Type::Unknown) {
            self.pending_return_requirements
                .push((resolved, requirement, line, column));
            return;
        }
        self.check_return_requirement(resolved, requirement, line, column);
    }

    pub(super) fn resolve_concrete_pending_return_requirements(&mut self) {
        let operands = std::mem::take(&mut self.pending_propagation_operands);
        for (operand, output, expected, in_defer, line, column) in operands {
            let resolved = self.arena.resolve(operand);
            match self.arena.get(resolved) {
                Type::TypeVar(_) | Type::Unknown => self.pending_propagation_operands.push((
                    resolved, output, expected, in_defer, line, column,
                )),
                Type::Nullable(_) => {
                    let value = self.arena.nullable_inner(resolved);
                    self.unify_deferred_propagation_output(output, value, line, column);
                    self.check_propagation_operand(resolved, expected, in_defer, line, column);
                }
                Type::Throw(_) => {
                    let value = self.arena.throw_parts(resolved).0;
                    self.unify_deferred_propagation_output(output, value, line, column);
                    self.check_propagation_operand(resolved, expected, in_defer, line, column);
                }
                _ => self.add_error_at(
                    "propagation operator '?' cannot be used on a non-nullable, non-throw expression",
                    line,
                    column,
                ),
            }
        }
        let pending = std::mem::take(&mut self.pending_return_requirements);
        for (expected, requirement, line, column) in pending {
            let resolved = self.arena.resolve(expected);
            if matches!(self.arena.get(resolved), Type::TypeVar(_) | Type::Unknown) {
                self.pending_return_requirements
                    .push((resolved, requirement, line, column));
            } else {
                self.check_return_requirement(resolved, requirement, line, column);
            }
        }
    }

    pub(super) fn validate_pending_return_requirements(&mut self) {
        let operands = std::mem::take(&mut self.pending_propagation_operands);
        for (operand, output, expected, in_defer, line, column) in operands {
            let resolved = self.arena.resolve(operand);
            match self.arena.get(resolved) {
                Type::Nullable(_) => {
                    let value = self.arena.nullable_inner(resolved);
                    self.unify_deferred_propagation_output(output, value, line, column);
                    self.check_propagation_operand(resolved, expected, in_defer, line, column);
                }
                Type::Throw(_) => {
                    let value = self.arena.throw_parts(resolved).0;
                    self.unify_deferred_propagation_output(output, value, line, column);
                    self.check_propagation_operand(resolved, expected, in_defer, line, column);
                }
                _ => self.add_error_at(
                    "propagation operator '?' cannot be used on a non-nullable, non-throw expression",
                    line,
                    column,
                ),
            }
        }
        let pending = std::mem::take(&mut self.pending_return_requirements);
        for (expected, requirement, line, column) in pending {
            let resolved = self.arena.resolve(expected);
            if matches!(self.arena.get(resolved), Type::TypeVar(_) | Type::Unknown) {
                self.report_return_requirement(requirement, line, column);
            } else {
                self.check_return_requirement(resolved, requirement, line, column);
            }
        }
    }

    fn unify_deferred_propagation_output(
        &mut self,
        output: TypeHandle,
        value: TypeHandle,
        line: u32,
        column: u32,
    ) {
        if self.try_widen_unify(output, value).is_err() {
            self.add_error_at(
                "propagation result type does not match its expected value type",
                line,
                column,
            );
        }
    }

    fn check_return_requirement(
        &mut self,
        expected: TypeHandle,
        requirement: PropagationReturnRequirement,
        line: u32,
        column: u32,
    ) {
        let resolved = self.arena.resolve(expected);
        match (requirement, self.arena.get(resolved)) {
            (PropagationReturnRequirement::Nullable, Type::Nullable(_) | Type::Void) => {}
            (PropagationReturnRequirement::Throw(source_error), Type::Throw(_)) => {
                let (_, target_error) = self.arena.throw_parts(resolved);
                self.check_throw_error_type(
                    source_error,
                    target_error,
                    "'?' error type does not match the enclosing Throw return type",
                    line,
                    column,
                );
            }
            (PropagationReturnRequirement::Throw(_), Type::Void) => {}
            (PropagationReturnRequirement::ThrowStatement(source_error), Type::Throw(_)) => {
                let (_, target_error) = self.arena.throw_parts(resolved);
                self.check_throw_error_type(
                    source_error,
                    target_error,
                    "'throw' error type does not match the enclosing Throw return type",
                    line,
                    column,
                );
            }
            _ => self.report_return_requirement(requirement, line, column),
        }
    }

    fn check_throw_error_type(
        &mut self,
        source_error: TypeHandle,
        target_error: TypeHandle,
        message: &str,
        line: u32,
        column: u32,
    ) {
        let strict_match = self.arena.unify(source_error, target_error).is_ok();
        let target_is_error_interface = matches!(
            self.arena.get(self.arena.resolve(target_error)),
            Type::Adt(_)
        ) && {
            let (name, _) = self.arena.adt_parts(self.arena.resolve(target_error));
            name == "Error"
        };
        if !strict_match
            && !target_is_error_interface
            && self
                .inheritance_substitutable(target_error, source_error)
                .is_none()
        {
            self.add_error_at(message, line, column);
        }
    }

    fn report_return_requirement(
        &mut self,
        requirement: PropagationReturnRequirement,
        line: u32,
        column: u32,
    ) {
        let message = match requirement {
            PropagationReturnRequirement::Nullable => {
                "nullable '?' requires a nullable or void return type"
            }
            PropagationReturnRequirement::Throw(_) => "'?' requires a Throw or void return type",
            PropagationReturnRequirement::ThrowStatement(_) => {
                "throw statement requires a Throw<T, E> return type"
            }
        };
        self.add_error_at(message, line, column);
    }

    // ── infer_expr / infer_stmt / infer_pattern placeholders (implemented below) ──
}

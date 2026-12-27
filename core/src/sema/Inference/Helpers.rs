//! Helpers — Small shared inference helpers and literal-name utilities. Mechanically split from Inference.rs (no logic changes).

use super::*;

impl<'a> InferContext<'a> {
    /// Diagnose a cold task returned from an async body whose declared result
    /// is a non-Async type. A type variable remains eligible to infer an
    /// explicitly nested `Async<T>` result.
    pub(super) fn check_async_body_task_result(
        &mut self,
        what: &str,
        declared: TypeHandle,
        inferred: TypeHandle,
        is_async: bool,
        line: u32,
        column: u32,
    ) {
        if !is_async || !matches!(self.arena.get(self.arena.resolve(inferred)), Type::Async(_)) {
            return;
        }
        let declared = self.arena.resolve(declared);
        let result_ty = match self.arena.get(declared) {
            Type::Async(_) => self.arena.async_value(declared),
            _ => return,
        };
        if matches!(
            self.arena.get(self.arena.resolve(result_ty)),
            Type::Async(_) | Type::TypeVar(_) | Type::Unknown
        ) {
            return;
        }
        self.add_error_at(
            &format!("{what} returns a cold Async<T> handle where its result value is expected; await it or declare a nested Async<Async<T>> result"),
            line,
            column,
        );
    }

    pub(super) fn check_async_return_annotation(
        &mut self,
        what: &str,
        is_async: bool,
        return_type: Option<crate::ast::Ast::TypeRef>,
        ast: &AstArena<'_>,
        line: u32,
        column: u32,
    ) {
        let declared_async = return_type
            .map(|ty| self.type_from_ast(ty, ast))
            .is_some_and(|ty| matches!(self.arena.get(self.arena.resolve(ty)), Type::Async(_)));
        if is_async && !declared_async {
            self.add_error_at(
                &format!("{what} must declare its result as Async<T>"),
                line,
                column,
            );
        } else if !is_async && declared_async {
            self.add_error_at(
                &format!("{what} cannot return Async<T>; declare it 'async fun'"),
                line,
                column,
            );
        }
    }

    /// Returns the TypeHandle for a builtin scalar type (helper).
    pub(super) fn make_builtin(&mut self, ty: Type) -> TypeHandle {
        self.arena.make(ty)
    }

    /// Constructs the dedicated Type variant for a builtin generic type (Throw/Channel/Async/Lazy/Atomic/Sender/Receiver).
    /// Falls back to Type::Generic on arity mismatch (fault-tolerant; sema already constrains builtin generic arity).
    pub(super) fn make_builtin_generic(
        &mut self,
        name: Box<str>,
        args: Box<[TypeHandle]>,
    ) -> TypeHandle {
        match name.as_ref() {
            "Throw" if args.len() == 2 => self.arena.make_throw(args[0], args[1]),
            "Channel" if args.len() == 1 => self.arena.make_channel(args[0]),
            "Async" if args.len() == 1 => self.arena.make_async(args[0]),
            "Lazy" if args.len() == 1 => self.arena.make_lazy(args[0]),
            "Atomic" if args.len() == 1 => self.arena.make_atomic(args[0]),
            "Sender" if args.len() == 1 => self.arena.make_sender(args[0]),
            "Receiver" if args.len() == 1 => self.arena.make_receiver(args[0]),
            "ForeignFn" if args.len() == 1 => self.arena.make_foreign_fn(args[0]),
            _ => self.arena.make_generic(name, args),
        }
    }

    /// Determines whether an expression is a literal (used by peer_type_binary callers).
    pub(super) fn expr_is_literal(ast: &AstArena<'_>, expr: ExprId) -> bool {
        matches!(
            ast.expr(expr).node,
            Expr::IntLit { .. }
                | Expr::FloatLit { .. }
                | Expr::BoolLit(_)
                | Expr::CharLit(_)
                | Expr::StrLit(_)
                | Expr::NullLit
                | Expr::VoidLit
        )
    }

    /// Returns true if the expression has an explicitly declared numeric type
    /// that cannot be silently promoted. This includes:
    /// - Suffixed numeric literals (e.g. `1i32`, `2.0f64`)
    /// - Identifier references (variables with declared types)
    /// Computed expressions (binary ops, calls, etc.) are NOT "explicitly typed"
    /// because their type may result from bare-literal promotion internally.
    pub(super) fn expr_is_explicitly_typed_numeric(ast: &AstArena<'_>, expr: ExprId) -> bool {
        match ast.expr(expr).node {
            Expr::IntLit {
                suffix: Some(_), ..
            }
            | Expr::FloatLit {
                suffix: Some(_), ..
            } => true,
            Expr::Ident(_) => true,
            _ => false,
        }
    }

    /// Check numeric binary operation type compatibility (Bug #73, #74).
    ///
    /// Rules (consistent with user preference: Rust-style strict typing,
    /// bare literals promotable, explicitly typed operands require cast):
    /// 1. Types already equal → OK
    /// 2. Cross-category (int vs float): always error (no implicit int↔float conversion)
    /// 3. Same category different bit width: error only if both sides are
    ///    explicitly typed (suffixed literal or variable identifier)
    pub(super) fn check_numeric_binop_compat(
        &mut self,
        ast: &AstArena<'_>,
        lhs: ExprId,
        rhs: ExprId,
        left_ty: TypeHandle,
        right_ty: TypeHandle,
        span: crate::ast::Ast::Span,
    ) {
        // Nullable wrappers peel away: `a == 42` with a: i64? must undergo the
        // SAME width/category check as `x == 42` with x: i64. Previously the
        // nullable wrapper made is_int()/is_float() both false, silently
        // skipping every check (mixed-width compared at runtime by tag → false).
        let left_ty = self.unwrap_ref(left_ty);
        let right_ty = self.unwrap_ref(right_ty);

        // If types are already equal, no issue.
        if types_equal(self.arena, left_ty, right_ty) {
            return;
        }

        let lc = self.arena.get(left_ty);
        let rc = self.arena.get(right_ty);

        let left_str = format!("{}", self.arena.display(left_ty));
        let right_str = format!("{}", self.arena.display(right_ty));

        // Cross-category (int vs float): always error — no implicit int↔float conversion.
        if (lc.is_int() && rc.is_float()) || (lc.is_float() && rc.is_int()) {
            self.add_error_at(
                &format!(
                    "type mismatch: cannot operate on '{}' and '{}' without explicit cast (int/float category mismatch)",
                    left_str, right_str
                ),
                span.line,
                span.column,
            );
            return;
        }

        // Same category, different bit widths: error only if both sides are
        // explicitly typed (suffixed literal or variable identifier).
        // Computed expressions (e.g. `1.0 / 0.0`) may derive their type from
        // bare-literal promotion, so they are not treated as "explicitly typed".
        let left_explicit = Self::expr_is_explicitly_typed_numeric(ast, lhs);
        let right_explicit = Self::expr_is_explicitly_typed_numeric(ast, rhs);
        if left_explicit && right_explicit {
            self.add_error_at(
                &format!(
                    "type mismatch: cannot operate on '{}' and '{}' without explicit cast (different bit widths)",
                    left_str, right_str
                ),
                span.line,
                span.column,
            );
        }
    }

    /// Dereferences a ref/nullable type, returning the inner type; for non-ref/nullable types returns the original type.
    /// SafeAccess `?.` on a Nullable needs to unwrap the inner type to look up fields, matching how method calls unwrap Nullable.
    pub(super) fn unwrap_ref(&self, ty: TypeHandle) -> TypeHandle {
        let resolved = self.arena.resolve(ty);
        match self.arena.get(resolved) {
            Type::Ref(_) => self.arena.ref_parts(resolved).0,
            Type::Nullable(_) => self.arena.nullable_inner(resolved),
            _ => resolved,
        }
    }

    /// Structurally extracts the element type from an iterator type.
    /// Covers all standard iterator shapes:
    /// - Array<T> → T (arrays are not iterators, but the element type is extracted for constraints).
    /// - ArrayIter<T> / Iter<T> / RangeIterator → T.
    /// - Iterator of Map<K,V> → Entry<K,V>.
    /// - Str → char.
    /// - Throw<T,E> → T (destructured directly so that iterating over a Throw yields value-typed elements).
    /// Returns None on failure (the caller falls back to fresh_type_var + a constraint).
    pub(super) fn extract_iterator_element(&mut self, h: TypeHandle) -> Option<TypeHandle> {
        let ty = self.arena.get(h);
        match ty {
            Type::Array(_) => Some(self.arena.array_parts(h).0),
            Type::Str => Some(self.make_builtin(Type::Char)),
            Type::Generic(_) => {
                let (name, args) = self.arena.generic_parts(h);
                match name {
                    // Standard iterators: ArrayIter<T>, Iter<T>, RangeIterator (no args; element is i64).
                    "ArrayIter" | "Iter" if args.len() == 1 => Some(args[0]),
                    "RangeIterator" => Some(self.make_builtin(Type::I64)),
                    // Map iterators return Entry<K,V>.
                    "MapIter" | "MapKeys" | "MapValues" if args.len() == 1 => Some(args[0]),
                    "Map" if args.len() == 2 => {
                        let entry_ty = self
                            .arena
                            .make_generic("Entry".into(), args.to_vec().into_boxed_slice());
                        Some(entry_ty)
                    }
                    _ => None,
                }
            }
            Type::Throw(_) => Some(self.arena.throw_parts(h).0),
            _ => None,
        }
    }

    /// Return type for an auto-impl reflect trait method, or `None` if `method`
    /// is not a reflect method. This pairs with `Builder::reflect_method_intrinsic`
    /// to give every type access to reflect methods without explicit trait impl.
    ///
    /// Must stay in sync with:
    /// - `ir/Builder.rs::reflect_method_intrinsic` (method-name → IntrinsicKind)
    /// - `ir/Compute.rs` compute_reflect_* (the runtime implementation)
    pub(super) fn reflect_method_return_type(
        &mut self,
        method: &str,
        arg_count: usize,
        recv_ty: TypeHandle,
    ) -> Option<TypeHandle> {
        // Nullary reflect methods (receiver only, arg_count == 0).
        let nullary: Option<TypeHandle> = match method {
            "repr" | "type_name" | "kind" | "constructor" => Some(self.make_builtin(Type::Str)),
            "size" | "alignment" => Some(self.make_builtin(Type::U32)),
            "field_count" => Some(self.make_builtin(Type::U16)),
            // Deep copy returns the receiver's own type (resolved: a TypeVar
            // receiver in a generic context clones to the same typevar).
            "clone" => Some(self.arena.resolve(recv_ty)),
            _ => None,
        };
        if let Some(ty) = nullary {
            return (arg_count == 0).then_some(ty);
        }
        // Unary-index reflect methods (receiver + index, arg_count == 1).
        let unary: Option<TypeHandle> = match method {
            "field_name" => Some(self.make_builtin(Type::Str)),
            _ => None,
        };
        if let Some(ty) = unary {
            return (arg_count == 1).then_some(ty);
        }
        None
    }

    /// Return type for a `Lib` / `ForeignFn` builtin method, or `None` if
    /// (recv_ty, method) is not a Lib-family method call. This pairs with
    /// `ir/Builder` structural lowering and `ir/Compute.rs` compute_lib_* /
    /// compute_ffn_call (the runtime).
    ///
    /// `lookup`'s `R` is a FRESH TYPE VAR: the method-call path does not
    /// propagate expected types, so R is solved either by the caller unifying
    /// `expected` (when present) or downstream — the `Ok(f)` pattern binding
    /// plus a `val f: ForeignFn<u64>` annotation, or a use of `f.call`'s
    /// result. The IR layer reads the solved R at build time
    /// (lib_lookup_ret_tag).
    pub(super) fn lib_method_return_type(
        &mut self,
        recv_ty: Type,
        recv_handle: TypeHandle,
        method: &str,
        arg_count: usize,
        expected: Option<TypeHandle>,
    ) -> Option<TypeHandle> {
        match (recv_ty, method) {
            (Type::Lib, "lookup") if arg_count == 2 => {
                let r = self.arena.fresh_type_var();
                let ff = self.arena.make_foreign_fn(r);
                let err = self.ffi_error_ty();
                let ret = self.arena.make_throw(ff, err);
                if let Some(exp) = expected {
                    self.unify_or_constrain(ret, exp);
                }
                Some(ret)
            }
            (Type::Lib, "has_symbol") if arg_count == 1 => Some(self.make_builtin(Type::Bool)),
            (Type::Lib, "address_of") if arg_count == 1 => Some(self.make_builtin(Type::U64)),
            (Type::Lib, "close") if arg_count == 0 => Some(self.make_builtin(Type::Void)),
            (Type::ForeignFn(_), "call") => {
                // Any arity ≥ 0; the return type is the receiver's R.
                let ret = self.arena.foreign_fn_ret(recv_handle);
                let err = self.ffi_error_ty();
                Some(self.arena.make_throw(ret, err))
            }
            _ => None,
        }
    }

    /// The `FfiError` type as seen from the Lib builtin methods. Declared in
    /// `std/ffi/FfiError.frond`; resolved by name here (Adt unify is
    /// name-based, so this handle interops with the declared one).
    pub(super) fn ffi_error_ty(&mut self) -> TypeHandle {
        self.arena.make_adt("FfiError".into(), Box::new([]))
    }

    /// Integer suffix → corresponding integer TypeHandle (derived from `BUILTIN_TABLE`; returns `None` on miss).
    pub(super) fn int_suffix_to_type(&mut self, suffix: &str) -> Option<TypeHandle> {
        let tag = crate::types::ValueTag::from_name(suffix)?;
        if tag.is_int() {
            Some(self.arena.from_scalar_name(suffix))
        } else {
            None
        }
    }

    /// Float suffix → corresponding float TypeHandle (derived from `BUILTIN_TABLE`; returns `None` on miss).
    pub(super) fn float_suffix_to_type(&mut self, suffix: &str) -> Option<TypeHandle> {
        let tag = crate::types::ValueTag::from_name(suffix)?;
        if tag.is_float() {
            Some(self.arena.from_scalar_name(suffix))
        } else {
            None
        }
    }

    /// Bug #61: render the type annotation string — if the annotation is a named type and is an alias, preserve the alias name.
    pub(super) fn display_type_annotation(
        &self,
        ta: AstTypeRef,
        ast: &AstArena<'_>,
        annot_ty: TypeHandle,
    ) -> String {
        let type_node = &ast.ty(ta).node;
        if let crate::ast::Ast::TypeNode::Named { name } = type_node {
            if let Some(td) = self.sema_result.get_type_def(name) {
                if td.kind == TypeDefKind::Alias {
                    return (*name).to_string();
                }
            }
        }
        format!("{}", self.arena.display(annot_ty))
    }
}

/// Range-check an integer literal's raw text against the target scalar type's range.
/// Returns `Some(error message)` when out of range or unparseable; `None` when in range.
/// Mirrors `ir::Builder::check_int_range` so sema and IR report consistently (Bug #72: stage consistency).
pub(super) fn check_int_literal_range(raw: &str, tag: crate::types::ValueTag) -> Option<String> {
    let cleaned: String = raw.chars().filter(|c| *c != '_').collect();
    let (digits, radix) = cleaned
        .strip_prefix("0x")
        .map(|s| (s, 16u32))
        .or_else(|| cleaned.strip_prefix("0o").map(|s| (s, 8)))
        .or_else(|| cleaned.strip_prefix("0b").map(|s| (s, 2)))
        .unwrap_or((cleaned.as_str(), 10));
    // i128/u128 literals cannot overflow their own parse; only syntax errors are possible.
    match tag {
        crate::types::ValueTag::I128 => {
            return match i128::from_str_radix(digits, radix) {
                Ok(_) => None,
                Err(_) => Some(format!("invalid integer literal '{}'", raw)),
            };
        }
        crate::types::ValueTag::U128 => {
            return match u128::from_str_radix(digits, radix) {
                Ok(_) => None,
                Err(_) => Some(format!("invalid integer literal '{}'", raw)),
            };
        }
        _ => {}
    }
    let (min, max, name): (i128, i128, &str) = match tag {
        crate::types::ValueTag::I8 => (i8::MIN as i128, i8::MAX as i128, "i8"),
        crate::types::ValueTag::I16 => (i16::MIN as i128, i16::MAX as i128, "i16"),
        crate::types::ValueTag::I32 => (i32::MIN as i128, i32::MAX as i128, "i32"),
        crate::types::ValueTag::I64 => (i64::MIN as i128, i64::MAX as i128, "i64"),
        crate::types::ValueTag::U8 => (0, u8::MAX as i128, "u8"),
        crate::types::ValueTag::U16 => (0, u16::MAX as i128, "u16"),
        crate::types::ValueTag::U32 => (0, u32::MAX as i128, "u32"),
        crate::types::ValueTag::U64 => (0, u64::MAX as i128, "u64"),
        crate::types::ValueTag::Isize => (isize::MIN as i128, isize::MAX as i128, "isize"),
        crate::types::ValueTag::Usize => (0, usize::MAX as i128, "usize"),
        _ => return None,
    };
    match i128::from_str_radix(digits, radix) {
        Ok(v) if v < min || v > max => Some(format!(
            "integer literal '{}' is out of range for {} (valid range: {}..={})",
            raw, name, min, max
        )),
        Ok(_) => None,
        Err(_) => Some(format!("invalid integer literal '{}'", raw)),
    }
}

/// Inference context: encapsulates all state needed for type inference.
///
/// Lifetime: a single TypeArena is shared across the whole module's sema stage; InferContext holds a `&mut` reference to it.
/// Instantiation-mode context: used when resolving types in a monomorphized function body.
///
/// Design: two-phase writes to avoid aliasing conflicts.
/// - Runtime type results are staged in local_expr_types.
/// - After the run completes, take_local_expr_types() transfers them into MonomorphInstance.expr_types.
///
/// Does not hold func_decls (lifetime-bearing references); monomorphization triggers in the Call branch are orchestrated externally.

/// Builtin scalar name → Type (single derivation point, replacing the three previously duplicated
/// match sites).
///
/// Derived from `Type::BUILTIN_TABLE`: look up ValueTag by name, then dispatch to Type by ValueTag.
/// The name → ValueTag mapping comes from a single source of truth.
///
/// Type names are uniformly lower-case (consistent with .frond source syntax): null/void/bool/char/str
/// and the numeric types.
pub(super) fn name_to_concrete(name: &str) -> Option<Type> {
    use crate::types::{builtin_info_by_name, ValueTag};
    let info = builtin_info_by_name(name)?;
    let ct = match info.value_tag {
        ValueTag::I8 => Type::I8,
        ValueTag::I16 => Type::I16,
        ValueTag::I32 => Type::I32,
        ValueTag::I64 => Type::I64,
        ValueTag::I128 => Type::I128,
        ValueTag::U8 => Type::U8,
        ValueTag::U16 => Type::U16,
        ValueTag::U32 => Type::U32,
        ValueTag::U64 => Type::U64,
        ValueTag::U128 => Type::U128,
        ValueTag::Isize => Type::Isize,
        ValueTag::Usize => Type::Usize,
        ValueTag::F16 => Type::F16,
        ValueTag::F32 => Type::F32,
        ValueTag::F64 => Type::F64,
        ValueTag::F128 => Type::F128,
        ValueTag::Bool => Type::Bool,
        ValueTag::Char => Type::Char,
        ValueTag::Ref => Type::Str, // str's value_tag is Ref.
        ValueTag::Null => Type::Null,
        ValueTag::Void => Type::Void,
    };
    Some(ct)
}

/// Returns all numeric builtin type names + Type (derived from BUILTIN_TABLE).
///
/// Replaces the original static `NUMERIC_BUILTIN_NAMES` table; automatically syncs with
/// BUILTIN_TABLE changes.
/// Includes all scalars (including bool/char, consistent with the original table); excludes
/// str/null/void.
pub(super) fn numeric_builtin_names() -> Vec<(&'static str, Type)> {
    use crate::types::{ValueTag, BUILTIN_TABLE};
    BUILTIN_TABLE
        .iter()
        .filter(|s| !matches!(s.value_tag, ValueTag::Ref | ValueTag::Null | ValueTag::Void))
        .filter_map(|s| {
            let ct = name_to_concrete(s.name)?;
            Some((s.name, ct))
        })
        .collect()
}

// ── Missing return value check (Bug: non-void function with no tail expression) ──

/// Reachable ways to leave a loop-body expression. Return, throw and continue
/// have neither outcome. A nested loop consumes its own breaks.
#[derive(Clone, Copy, Default)]
struct LoopFlow {
    next: bool,
    breaks: bool,
}

impl LoopFlow {
    const NEXT: Self = Self {
        next: true,
        breaks: false,
    };

    fn either(self, other: Self) -> Self {
        Self {
            next: self.next || other.next,
            breaks: self.breaks || other.breaks,
        }
    }

    fn then(self, f: impl FnOnce() -> Self) -> Self {
        if !self.next {
            return self;
        }
        let mut next = f();
        next.breaks |= self.breaks;
        next
    }
}

fn stmt_flow(ast: &AstArena<'_>, stmt: StmtId) -> LoopFlow {
    let node = &ast.stmt(stmt).node;
    match node {
        Stmt::Break => LoopFlow {
            next: false,
            breaks: true,
        },
        Stmt::Continue => LoopFlow::default(),
        Stmt::Loop { body } => LoopFlow {
            next: expr_flow(ast, *body).breaks,
            breaks: false,
        },
        Stmt::For { iterable, .. } => expr_flow(ast, *iterable),
        Stmt::While { condition, body }
            if matches!(ast.expr(*condition).node, Expr::BoolLit(true)) =>
        {
            LoopFlow {
                next: loop_can_break(ast, *body),
                breaks: false,
            }
        }
        Stmt::While { condition, .. } => expr_flow(ast, *condition),
        Stmt::LocalDecl { .. } | Stmt::Defer { .. } => LoopFlow::NEXT,
        _ => {
            let mut flow = LoopFlow::NEXT;
            let _ = node.try_for_each_expr(|child| advance_flow(&mut flow, ast, child));
            if matches!(node, Stmt::Return { .. } | Stmt::Throw { .. }) {
                flow.next = false;
            }
            flow
        }
    }
}

fn advance_flow(
    flow: &mut LoopFlow,
    ast: &AstArena<'_>,
    child: ExprId,
) -> std::ops::ControlFlow<()> {
    *flow = flow.then(|| expr_flow(ast, child));
    if flow.next {
        std::ops::ControlFlow::Continue(())
    } else {
        std::ops::ControlFlow::Break(())
    }
}

fn expr_flow(ast: &AstArena<'_>, expr: ExprId) -> LoopFlow {
    let node = &ast.expr(expr).node;
    match node {
        Expr::Block { stmts, trailing } => {
            let mut flow = LoopFlow::NEXT;
            for &stmt in stmts {
                flow = flow.then(|| stmt_flow(ast, stmt));
                if !flow.next {
                    return flow;
                }
            }
            flow.then(|| trailing.map_or(LoopFlow::NEXT, |tail| expr_flow(ast, tail)))
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => expr_flow(ast, *cond).then(|| {
            let otherwise = || else_branch.map_or(LoopFlow::NEXT, |e| expr_flow(ast, e));
            match ast.expr(*cond).node {
                Expr::BoolLit(true) => expr_flow(ast, *then_branch),
                Expr::BoolLit(false) => otherwise(),
                _ => expr_flow(ast, *then_branch).either(otherwise()),
            }
        }),
        Expr::Match { scrutinee, arms } => expr_flow(ast, *scrutinee).then(|| {
            arms.iter().fold(LoopFlow::default(), |flow, arm| {
                let guard = arm.guard.map_or(LoopFlow::NEXT, |g| expr_flow(ast, g));
                flow.either(guard.then(|| expr_flow(ast, arm.body)))
            })
        }),
        Expr::Select(arms) => arms.iter().fold(LoopFlow::default(), |flow, arm| {
            use crate::ast::Ast::SelectArm;
            let (source, body) = match arm {
                SelectArm::Receive {
                    channel_expr, body, ..
                } => (channel_expr, body),
                SelectArm::Timeout { duration, body } => (duration, body),
            };
            flow.either(expr_flow(ast, *source).then(|| expr_flow(ast, *body)))
        }),
        Expr::Binary {
            op: BinaryOp::And | BinaryOp::Or | BinaryOp::Elvis,
            lhs,
            rhs,
        }
        | Expr::Elvis { lhs, rhs } => {
            expr_flow(ast, *lhs).then(|| LoopFlow::NEXT.either(expr_flow(ast, *rhs)))
        }
        Expr::SafeMethodCall { recv, args, .. } => expr_flow(ast, *recv).then(|| {
            let mut flow = LoopFlow::NEXT;
            for &arg in args {
                flow = flow.then(|| expr_flow(ast, arg));
            }
            LoopFlow::NEXT.either(flow)
        }),
        Expr::Lazy(_) => LoopFlow::NEXT,
        _ => {
            let mut flow = LoopFlow::NEXT;
            let _ = node.try_for_each_expr(|child| advance_flow(&mut flow, ast, child));
            flow
        }
    }
}

pub(super) fn loop_can_break(ast: &AstArena<'_>, body: ExprId) -> bool {
    expr_flow(ast, body).breaks
}

impl<'a> InferContext<'a> {
    /// A branch join can have a value type even when another arm falls through
    /// without a value. Inspect only the expressions in return position.
    fn tail_missing_value(&self, ast: &AstArena<'_>, expr: ExprId) -> bool {
        let key = module_expr_key(&self.current_module_name, expr.0 as u64);
        let info = self
            .instantiation_ctx
            .as_ref()
            .and_then(|ctx| {
                ctx.local_expr_types
                    .get(&module_expr_key(&ctx.module_name, expr.0 as u64))
            })
            .or_else(|| self.sema_result.get_expr(key));
        let ty = info.map(|info| self.arena.get(self.arena.resolve(info.ty)));
        if matches!(ty, Some(Type::Never)) {
            return false;
        }
        match &ast.expr(expr).node {
            Expr::Block { trailing, .. } => {
                trailing.is_none_or(|tail| self.tail_missing_value(ast, tail))
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let otherwise = || else_branch.is_none_or(|e| self.tail_missing_value(ast, e));
                match ast.expr(*cond).node {
                    Expr::BoolLit(true) => self.tail_missing_value(ast, *then_branch),
                    Expr::BoolLit(false) => otherwise(),
                    _ => self.tail_missing_value(ast, *then_branch) || otherwise(),
                }
            }
            Expr::Match { arms, .. } => arms
                .iter()
                .any(|arm| self.tail_missing_value(ast, arm.body)),
            Expr::Select(arms) => arms.iter().any(|arm| {
                use crate::ast::Ast::SelectArm;
                let (SelectArm::Receive { body, .. } | SelectArm::Timeout { body, .. }) = arm;
                self.tail_missing_value(ast, *body)
            }),
            _ => false,
        }
    }

    pub(super) fn check_missing_return_value(
        &mut self,
        what: &str,
        ret_ty: TypeHandle,
        body: ExprId,
        body_ty: TypeHandle,
        ast: &AstArena<'_>,
        line: u32,
        column: u32,
    ) {
        // Async<X> carries X as its produced value: Async<void> needs no value.
        let mut ret_ty = ret_ty;
        loop {
            let resolved = self.arena.resolve(ret_ty);
            match self.arena.get(resolved) {
                Type::Void => return,
                Type::Async(_) => ret_ty = self.arena.async_value(resolved),
                _ => break,
            }
        }
        if matches!(self.arena.get(self.arena.resolve(body_ty)), Type::Never)
            || !self.tail_missing_value(ast, body)
        {
            return;
        }
        let ret_str = format!("{}", self.arena.display(ret_ty));
        self.add_error_at(
            &format!(
                "missing return value: {what} declares return type '{ret_str}' but a path reaches the end of its body without a value"
            ),
            line,
            column,
        );
    }

    /// Bug class 2026-08-17 (from_datetime_utc / scanln): a SYNC function
    /// declaring `Throw<..>` whose body tail is a bare non-Throw value leaks
    /// the payload where Throw was declared — every caller-side
    /// `match { Ok/Err }` then panics at runtime ("non-exhaustive match").
    /// Async functions are checked against the inner result type by
    /// `unify_return_type`. Unsolved TypeVars are skipped because the fixpoint
    /// solver may still bind them to Throw.
    /// Ordinary functions cannot expose Async<T>. Restricting Async results
    /// to async declarations lets the call syntax and await rules rely on the
    /// declaration's execution mode.
    pub(super) fn check_sync_fun_async_return(
        &mut self,
        what: &str,
        ret_ty: TypeHandle,
        body_ty: TypeHandle,
        body: ExprId,
        ast: &AstArena<'_>,
        line: u32,
        column: u32,
    ) {
        let declared_async = matches!(self.arena.get(self.arena.resolve(ret_ty)), Type::Async(_));
        let body_async = matches!(self.arena.get(self.arena.resolve(body_ty)), Type::Async(_));
        if !declared_async && !body_async {
            return;
        }
        let async_ty = if declared_async { ret_ty } else { body_ty };
        let ret_str = format!("{}", self.arena.display(async_ty));
        self.add_error_at(
            &format!(
                "{what} returns '{ret_str}', but ordinary functions cannot return Async<T>; declare it 'async fun'"
            ),
            line,
            column,
        );
        let _ = (body, ast);
    }

    pub(super) fn check_throw_tail_wrapped(
        &mut self,
        what: &str,
        ret_ty: TypeHandle,
        body: ExprId,
        body_ty: TypeHandle,
        ast: &AstArena<'_>,
        line: u32,
        column: u32,
    ) {
        if !matches!(self.arena.get(self.arena.resolve(ret_ty)), Type::Throw(_)) {
            return;
        }
        match self.arena.get(self.arena.resolve(body_ty)) {
            Type::Throw(_) | Type::TypeVar(_) | Type::Unknown | Type::Never | Type::Void => return,
            _ => {}
        }
        // A block without a trailing expression has no tail value at all —
        // check_missing_return_value owns that case; don't double-report.
        if let Expr::Block { trailing: None, .. } = &ast.expr(body).node {
            return;
        }
        let ret_str = format!("{}", self.arena.display(ret_ty));
        let tail_str = format!("{}", self.arena.display(body_ty));
        self.add_error_at(
            &format!(
                "{what} declares return type '{ret_str}' but its tail evaluates to '{tail_str}': wrap it in Ok(..) — sync functions do not auto-wrap (a trailing '?' unwraps)"
            ),
            line,
            column,
        );
    }
}

// =========================================================================
// Visibility gates — fields/methods default to module-scoped unless `pub`
// =========================================================================
impl<'a> InferContext<'a> {
    /// Privacy gate for record/ADT FIELDS. Returns Some(message) when `field`
    /// of `type_name` is not accessible from the current module. Types without
    /// a registered TypeDefInfo (builtin scalars/arrays) stay open.
    pub(super) fn field_privacy_error(&self, type_name: &str, field: &str) -> Option<String> {
        let def = self.sema_result.get_type_def(type_name)?;
        let ctor = def
            .constructors
            .iter()
            .find(|c| c.field_names.iter().any(|f| f.as_deref() == Some(field)))?;
        if ctor.def_module.as_ref() == self.current_module_name.as_str() {
            return None;
        }
        let idx = ctor
            .field_names
            .iter()
            .position(|f| f.as_deref() == Some(field))?;
        let is_pub = ctor.field_is_pub.get(idx).copied().unwrap_or(true);
        if is_pub {
            None
        } else {
            Some(format!(
                "field '{}.{}' is private (module-scoped): mark it pub or use an accessor",
                type_name, field
            ))
        }
    }

    /// Privacy gate for cross-module construction: rejected when the constructor
    /// has ANY private NAMED field. Positional (unnamed) fields are enum payload,
    /// not encapsulated data — they follow the type's own visibility (same rule
    /// the newtype single field already uses), so `IpAddr.V4(x)` keeps working
    /// cross-module while `File(fd, ...)` stays constructible only in-module.
    pub(super) fn ctor_privacy_error(&self, type_name: &str, ctor_name: &str) -> Option<String> {
        // The owner has already been resolved. Looking up its bare name in the
        // caller again could substitute a local namesake for an imported type.
        let idx = self.sema_result.type_def_idx(type_name)?;
        let def = self.sema_result.type_defs.get(&idx)?;
        let ctor = def
            .constructors
            .iter()
            .find(|c| c.name.as_ref() == ctor_name)?;
        if ctor.def_module.as_ref() == self.current_module_name.as_str() {
            return None;
        }
        let any_private = ctor
            .field_names
            .iter()
            .enumerate()
            .any(|(i, f)| f.is_some() && !ctor.field_is_pub.get(i).copied().unwrap_or(true));
        if any_private {
            let label = if type_name.rsplit('.').next() == Some(ctor_name) {
                type_name.to_owned()
            } else {
                format!("{type_name}.{ctor_name}")
            };
            Some(format!(
                "constructor '{label}' has private fields: cannot be constructed outside module '{}'",
                ctor.def_module
            ))
        } else {
            None
        }
    }

    /// Privacy gate for TYPE METHODS: private (module-scoped) unless `pub`.
    pub(super) fn method_privacy_error(&self, type_name: &str, method: &str) -> Option<String> {
        let def = self.sema_result.get_type_def(type_name)?;
        let def_module = def
            .constructors
            .first()
            .map(|c| c.def_module.clone())
            .unwrap_or_default();
        if def_module.as_ref() == self.current_module_name.as_str() {
            return None;
        }
        let candidates: Vec<_> = def
            .methods
            .iter()
            .filter(|m| m.name.as_ref() == method)
            .collect();
        let m = if candidates.len() <= 1 {
            candidates.first().copied()?
        } else {
            candidates
                .iter()
                .copied()
                .find(|m| m.is_async == self.prefer_async_method)?
        };
        if m.is_pub {
            None
        } else {
            Some(format!(
                "method '{}.{}' is private (module-scoped): mark it pub to call outside module '{}'",
                type_name, method, def_module
            ))
        }
    }
}

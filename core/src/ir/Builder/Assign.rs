//! Assign — Assignment lowering: ident / assign / compound assign. Mechanically split from Builder.rs (no logic changes).

use super::*;

impl<'a> IrBuilder<'a> {
    pub(super) fn compile_function_value(&mut self, subgraph_id: SubGraphId) -> NodeId {
        let arity = self.graph.subgraphs[subgraph_id.0 as usize].param_count;
        let inputs_offset = self.graph.inputs_pool.push(&[]);
        let node = self.graph.add_node(Node {
            kind: NodeKind::BinOp,
            input_count: 0,
            inputs_offset,
            compute_fn: CF_CLOSURE_CONSTRUCT,
        });
        self.graph.set_closure_info(
            node,
            ClosureInfo {
                subgraph_id,
                arity,
                self_upvalue_idx: -1,
            },
        );
        node
    }

    /// A constructor value is a capture-free function whose parameters feed
    /// the ordinary construction node. Only sema's chosen owner is eligible.
    pub(super) fn compile_constructor_value(
        &mut self,
        expr: crate::ast::Ast::ExprId,
        name: &str,
    ) -> Option<NodeId> {
        let key = crate::sema::Sema::module_expr_key(self.expr_key_module(), expr.0 as u64);
        let owner = self.sema.symbols.resolve(*self.sema.ctor_resolutions.get(&key)?);
        let idx = self.sema.type_def_idx(owner)?;
        let ctor = self.sema.type_defs.get(&idx)?.constructors.iter()
            .find(|c| c.name.as_ref() == name && !c.field_type_reprs.is_empty())?;
        let info = self.ctor_field_info(ctor)?;
        let Ok(arity) = u8::try_from(ctor.field_type_reprs.len()) else {
            self.errors.push(format!("too many parameters in constructor '{owner}.{name}'"));
            return Some(self.compile_const());
        };
        let sg = self.register_subgraph_placeholder(name, arity, false);
        let params: Vec<_> = (0..arity).map(|_| self.compile_const()).collect();
        let result = self.emit_constructor(info, name, &params);
        let body = &mut self.graph.subgraphs[sg.0 as usize];
        body.entry_node = params[0];
        body.return_node = result;
        body.node_range = (params[0], NodeId(result.0 + 1));
        Some(self.compile_function_value(sg))
    }

    /// Compile an `Expr::Ident(name)` reference: local var, captured/outer var, implicit-this
    /// field access, global load, or nullary ADT/type constructor.
    pub(super) fn compile_ident(&mut self, expr_id: crate::ast::Ast::ExprId, name: &str) -> NodeId {
        // Cell-backed binding (place model): name reads route through the
        // shared Cell (CF_DEREF_READ on the cell node), so `*r = v` and
        // `x = v` writes are observed in source order.
        // COMPILE-TIME FORWARDING (C1-③, the mem2reg equivalent): when the
        // Builder knows the cell's current value (last store, non-escaped),
        // the read reuses that node directly — a zero-cost SSA edge, exactly
        // the pre-place-model lowering for straight-line code. Barriers
        // (loop bodies, branch exits, defer bodies) drop the memory and fall
        // back to real loads.
        // `current_effect` is appended as a DIRECT input on the load path
        // (scheduler-ordering only — the compute fn reads inputs[0]): a
        // CF_SEQ wrapper would not stop the read from firing before a prior
        // cell/deref write (the SEQ merely waits for both, it does not order
        // input computation). Same pattern as `compile_global_load`.
        if let Some(cell_node) = self.lookup_cell_binding(name) {
            if let Some(value_node) = self.cell_forwarded_value(cell_node) {
                return match self.current_effect {
                    Some(eff) => self.chain_effects(Some(eff), value_node),
                    None => value_node,
                };
            }
            let (input_count, inputs_offset) = match self.current_effect {
                Some(eff) => (2, self.graph.inputs_pool.push(&[cell_node, eff])),
                None => (1, self.graph.inputs_pool.push(&[cell_node])),
            };
            let load_node = self.graph.add_node(Node {
                kind: NodeKind::UnOp,
                input_count,
                inputs_offset,
                compute_fn: CF_DEREF_READ,
            });
            // Remember the load as the cell's current value: subsequent reads
            // in the SAME body execution reuse it (the load node re-executes
            // every iteration / dominates later same-frame code, so the
            // forwarded value is the live one).
            self.track_cell_store(cell_node, load_node);
            return load_node;
        }
        match self.lookup_var(name) {
            Some(node_id) => {
                // When `current_effect` exists, create a CF_SEQ dependency node to ensure the
                // variable read executes only after prior side effects complete.
                // This prevents an expression from reading a stale value before a WriteBack in
                // a while/loop subgraph updates it.
                // Consistent with the `current_effect` dependency mechanism in
                // `compile_global_load`.
                match self.current_effect {
                    Some(eff) => self.chain_effects(Some(eff), node_id),
                    None => node_id,
                }
            }
            None => {
                // Implicit this: bare identifier resolved to an instance field by sema.
                // Sema marks such accesses on `ExprInfo.implicit_this`; synthesize an explicit
                // `this.<field>` FieldAccess node. The method variant is handled in the Call
                // branch (it needs the argument list).
                if let Some(access) = self.expr_implicit_this(expr_id).cloned() {
                    if let crate::sema::Sema::ImplicitThisAccess::Field(field) = access {
                        let this_node = self
                            .lookup_var("this")
                            .expect("this binding must exist in method body");
                        return self.build_implicit_field_access(this_node, &field);
                    }
                    // Method variant handled in Call branch.
                }
                match self.lookup_global_var(name) {
                    Some(slot) => self.compile_global_load(slot),
                    None => {
                        // A named function used as a value (e.g. Thread.spawn(work))
                        // uses the same callable representation as a capture-free
                        // lambda. Respect lexical shadowing and module resolution.
                        if self.expr_type_handle(expr_id).is_some_and(|ty| {
                            matches!(self.type_arena.get(ty), crate::types::Type::Fn(_))
                        }) {
                            let ctor_name = self.sema.pattern_constructor_name(self.expr_key_module(), name);
                            if let Some(node) = self.compile_constructor_value(expr_id, ctor_name) {
                                return node;
                            }
                            match self.resolve_func("function_value", name, None, None) {
                                Some(Ok(subgraph_id)) => {
                                    return self.compile_function_value(subgraph_id);
                                }
                                Some(Err(diag)) => self.errors.push(diag),
                                None => {}
                            }
                        }
                        // Nullary ADT / type constructor detection: when an Ident is neither a
                        // local nor a global variable, check whether it is a nullary constructor
                        // (e.g. `Lt`/`Leaf`/`Red`) and compile it as a nullary construct node.
                        // Parameterized constructor values were handled above.
                        // A newtype always has an inner value, so it can never be nullary.
                        // S2 ID path first (NAME_RESOLUTION_PLAN): sema's expected-type
                        // adjudication (infer_nullary_ctor_with_expected) recorded the owning
                        // type — the bare-name ctor tables below are first-wins and pick the
                        // WRONG entry under cross-module same-named constructors (case #0:
                        // nullary `TDK.TAdt` vs unary `Ty.TAdt` silently compiled to void).
                        let selected = self.sema.selected_constructor(self.expr_key_module(), name);
                        let name = selected.map_or(name, |ctor| ctor.name.as_ref());
                        let tf_info = self
                            .ctor_tf_info_from_resolution(expr_id, name, 0)
                            .or_else(|| selected.and_then(|ctor| self.ctor_field_info(ctor)))
                            .or_else(|| self.lookup_constructor_field_names(name))
                            .or_else(|| self.lookup_type_field_names(name));
                        match tf_info {
                            Some(info)
                                if info.field_names.is_empty()
                                    && info.kind != RecordLitKind::Newtype =>
                            {
                                let inputs_offset = self.graph.inputs_pool.push(&[]);
                                let node = self.graph.add_node(Node {
                                    kind: NodeKind::BinOp,
                                    input_count: 0,
                                    inputs_offset,
                                    compute_fn: CF_RECORD_CONSTRUCT, // record_construct
                                });
                                self.graph.set_record_lit_info(
                                    node,
                                    RecordLitInfo {
                                        type_name: info.type_name.clone(),
                                        field_names: Vec::new(),
                                        constructor: name.to_string(),
                                        kind: info.kind,
                                        field_tags: Vec::new(),
                                    },
                                );
                                node
                            }
                            Some(_) => {
                                // A constructor with fields referenced as a bare VALUE.
                                // The old silent `compile_const()` produced a void that
                                // surfaced as far-away non-exhaustive match panics —
                                // report at the reference site instead. EXEMPT module
                                // receivers (`Path.from(..)`: the Ident names a module
                                // AND its type; Path 0 never consumes the compiled
                                // receiver node, so the void was harmless there).
                                let is_module_recv = {
                                    let key = crate::sema::Sema::module_expr_key(
                                        self.expr_key_module(),
                                        expr_id.0 as u64,
                                    );
                                    self.sema.module_func_recv_exprs.contains(&key)
                                };
                                if !is_module_recv {
                                    let sp = self.current_module().arena.expr(expr_id).span;
                                    self.errors.push(format!(
                                        "constructor '{}' requires arguments; it is not a value at {}:{} [mod={}]",
                                        name, sp.line, sp.column, self.current_module().name
                                    ));
                                }
                                self.compile_const()
                            }
                            None => self.compile_const(),
                        }
                    }
                }
            }
        }
    }

    /// Compile an `Expr::Assign { target, value }` expression.
    ///
    /// Used for assignments in expression contexts such as defer bodies.
    /// Consistent with the `Ident` logic of `Stmt::Assignment`:
    ///   captured variable -> WriteBack; outer variable -> WriteBack;
    ///   global variable -> global_store; local -> bind_var.
    pub(super) fn compile_assign(
        &mut self,
        target: crate::ast::Ast::ExprId,
        value: crate::ast::Ast::ExprId,
    ) -> NodeId {
        let raw_val = self.compile_subexpr(value);
        let val_node = self.chain_effects(self.current_effect, raw_val);
        let target_expr = &self.current_module().arena.expr(target).node;
        match target_expr {
            crate::ast::Ast::Expr::Ident(name) => {
                // Cell-backed binding (mirror of Stmt::Assignment): `x = v`
                // writes through the shared Cell; no rebind (reads route
                // through the cell). Effect rides as a direct trailing input
                // (scheduler ordering only).
                if let Some(cell_node) = self.lookup_cell_binding(name) {
                    let (input_count, inputs_offset) = match self.current_effect {
                        Some(eff) => (3, self.graph.inputs_pool.push(&[cell_node, val_node, eff])),
                        None => (2, self.graph.inputs_pool.push(&[cell_node, val_node])),
                    };
                    let write_node = self.graph.add_node(Node {
                        kind: NodeKind::BinOp,
                        input_count,
                        inputs_offset,
                        compute_fn: CF_DEREF_WRITE,
                    });
                    self.track_cell_store(cell_node, val_node);
                    self.current_effect = Some(write_node);
                    return self.compile_void_const();
                }
                // Implicit-this field assignment: `field = value` inside a method body
                // resolves to `this.field = value`. Without this, the bare name would
                // create a local binding instead of mutating the instance field.
                if let Some(crate::sema::Sema::ImplicitThisAccess::Field(field)) =
                    self.expr_implicit_this(target).cloned()
                {
                    let this_node = self
                        .lookup_var("this")
                        .expect("this binding must exist in method body");
                    let off = self.graph.inputs_pool.push(&[this_node, val_node]);
                    let set_node = self.graph.add_node(Node {
                        kind: NodeKind::BinOp,
                        input_count: 2,
                        inputs_offset: off,
                        compute_fn: CF_RECORD_FIELD_SET,
                    });
                    self.graph.set_field_set_name(set_node, field.to_string());
                    // Bug #99: chain the field set into the effect order so later reads
                    // of the field in the same method execute after the write (e.g. the
                    // exponent `if` reading `pos` after the fraction loop advanced it).
                    self.current_effect = Some(self.chain_effects(self.current_effect, set_node));
                    return self.compile_void_const();
                }
                // B/C deletion: the WriteBack ladder is gone (all assigned
                // names are cell-backed; the cell path above handles them).
                // Remaining: globals store, plain rebind.
                if let Some(slot) = self.lookup_global_var(name) {
                    let store_node = self.compile_global_store(val_node, slot);
                    self.current_effect = Some(store_node);
                } else {
                    self.bind_var(name, val_node);
                }
            }
            crate::ast::Ast::Expr::FieldAccess { recv: obj, field } => {
                let obj_node = self.compile_subexpr(*obj);
                let off = self.graph.inputs_pool.push(&[obj_node, val_node]);
                let set_node = self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: off,
                    compute_fn: CF_RECORD_FIELD_SET, // record_field_set
                });
                self.graph.set_field_set_name(set_node, field.to_string());
                self.current_effect = Some(self.chain_effects(self.current_effect, set_node));
            }
            // `recv?.field = value`: skip the assignment when `obj` is null.
            crate::ast::Ast::Expr::SafeAccess { recv: obj, field } => {
                let obj_node = self.compile_subexpr(*obj);
                let off = self.graph.inputs_pool.push(&[obj_node, val_node]);
                let set_node = self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: off,
                    compute_fn: CF_RECORD_FIELD_SET, // record_field_set
                });
                self.graph.set_field_set_name(set_node, field.to_string());
                self.graph.set_safe_op(set_node);
                self.current_effect = Some(self.chain_effects(self.current_effect, set_node));
            }
            // `*ref = value` → compute_deref_write(282)
            crate::ast::Ast::Expr::Deref(ref_inner) => {
                let ref_node = self.compile_subexpr(*ref_inner);
                let off = self.graph.inputs_pool.push(&[ref_node, val_node]);
                let write_node = self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: off,
                    compute_fn: CF_DEREF_WRITE, // compute_deref_write
                });
                self.current_effect = Some(self.chain_effects(self.current_effect, write_node));
            }
            _ => {}
        }
        self.compile_void_const()
    }

    /// Compile an `Expr::CompoundAssign { op, target, value }` expression: `target op= value`.
    pub(super) fn compile_compound_assign(
        &mut self,
        op: crate::ast::Ast::CompoundAssignOp,
        target: crate::ast::Ast::ExprId,
        value: crate::ast::Ast::ExprId,
    ) -> NodeId {
        let val_node = self.compile_subexpr(value);
        let target_expr = &self.current_module().arena.expr(target).node;
        let bin_compute = self.compound_assign_op_to_compute_fn(op, target);
        match target_expr {
            crate::ast::Ast::Expr::Ident(name) => {
                // Implicit-this field compound assignment: `field op= value` inside a
                // method body resolves to `this.field op= value`.
                if let Some(crate::sema::Sema::ImplicitThisAccess::Field(field)) =
                    self.expr_implicit_this(target).cloned()
                {
                    let this_node = self
                        .lookup_var("this")
                        .expect("this binding must exist in method body");
                    // Read the current field value.
                    let get_off = self.graph.inputs_pool.push(&[this_node]);
                    let get_node = self.graph.add_node(Node {
                        kind: NodeKind::FieldAccess,
                        input_count: 1,
                        inputs_offset: get_off,
                        compute_fn: CF_RECORD_FIELD_GET,
                    });
                    // Operation.
                    let bin_off = self.graph.inputs_pool.push(&[get_node, val_node]);
                    let result_node = self.graph.add_node(Node {
                        kind: NodeKind::BinOp,
                        input_count: 2,
                        inputs_offset: bin_off,
                        compute_fn: bin_compute,
                    });
                    // Write back.
                    let set_off = self.graph.inputs_pool.push(&[this_node, result_node]);
                    let set_node = self.graph.add_node(Node {
                        kind: NodeKind::BinOp,
                        input_count: 2,
                        inputs_offset: set_off,
                        compute_fn: CF_RECORD_FIELD_SET,
                    });
                    self.graph.set_field_set_name(set_node, field.to_string());
                    return result_node;
                }
                let cur_node = self
                    .lookup_var(name)
                    .unwrap_or_else(|| self.compile_placeholder());
                let off = self.graph.inputs_pool.push(&[cur_node, val_node]);
                let result_node = self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: off,
                    compute_fn: bin_compute,
                });
                self.bind_var(name, result_node);
                result_node
            }
            crate::ast::Ast::Expr::FieldAccess { recv: obj, field }
            | crate::ast::Ast::Expr::SafeAccess { recv: obj, field } => {
                let obj_node = self.compile_subexpr(*obj);
                // Read the current field value.
                let get_off = self.graph.inputs_pool.push(&[obj_node]);
                let get_node = self.graph.add_node(Node {
                    kind: NodeKind::FieldAccess,
                    input_count: 1,
                    inputs_offset: get_off,
                    compute_fn: CF_RECORD_FIELD_GET, // record_field_get
                });
                // The field_get node needs the field name metadata to know which field to extract.
                // compute_record_field_get reads the name via field_set_name (same metadata as field_set).
                self.graph.set_field_set_name(get_node, field.to_string());
                // Operation.
                let bin_off = self.graph.inputs_pool.push(&[get_node, val_node]);
                let result_node = self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: bin_off,
                    compute_fn: bin_compute,
                });
                // Write back. The set_node MUST be chained into the effect graph,
                // otherwise DCE drops it and the field mutation never executes.
                let set_off = self.graph.inputs_pool.push(&[obj_node, result_node]);
                let set_node = self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: set_off,
                    compute_fn: CF_RECORD_FIELD_SET, // record_field_set
                });
                self.graph.set_field_set_name(set_node, field.to_string());
                self.chain_effects(self.current_effect, set_node)
            }
            // `*ref op= value` -> read Cell + operation + write back to Cell.
            crate::ast::Ast::Expr::Deref(ref_inner) => {
                let ref_node = self.compile_subexpr(*ref_inner);
                // Read the current value: compute_deref_read (281).
                let read_off = self.graph.inputs_pool.push(&[ref_node]);
                let read_node = self.graph.add_node(Node {
                    kind: NodeKind::UnOp,
                    input_count: 1,
                    inputs_offset: read_off,
                    compute_fn: CF_DEREF_READ,
                });
                // Operation.
                let bin_off = self.graph.inputs_pool.push(&[read_node, val_node]);
                let result_node = self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: bin_off,
                    compute_fn: bin_compute,
                });
                // Write back to Cell: compute_deref_write (282).
                let write_off = self.graph.inputs_pool.push(&[ref_node, result_node]);
                let _write_node = self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: write_off,
                    compute_fn: CF_DEREF_WRITE,
                });
                result_node
            }
            _ => self.compile_void_const(),
        }
    }
}

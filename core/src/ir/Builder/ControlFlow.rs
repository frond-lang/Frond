//! ControlFlow — Control-flow lowering: if / branch / defer / panic / match / patterns. Mechanically split from Builder.rs (no logic changes).

use super::*;

impl<'a> IrBuilder<'a> {
    /// Compile an `If` expression into a Gate node + two branch subgraphs.
    ///
    /// `cond` is compiled into a condition node; `then`/`else` are each compiled into independent
    /// subgraphs.
    /// The Gate node's `condition_input` points to the cond node, and `branches` carries the
    /// branch subgraph ids.
    /// Branch subgraphs take no parameters (closure variable capture is deferred to a later
    /// stage).
    pub(super) fn compile_if(
        &mut self,
        cond: crate::ast::Ast::ExprId,
        then_branch: crate::ast::Ast::ExprId,
        else_branch: Option<crate::ast::Ast::ExprId>,
    ) -> NodeId {
        // The condition is not in tail position: its value only selects a branch for the Gate
        // rather than being returned directly.
        // The branch result expressions inherit the current tail position (the value of the `if`
        // expression equals the value of the selected branch).
        let cond_node = self.compile_subexpr(cond);
        // Save `current_effect`: branch compilation (`compile_branch_subgraph`) does not restore
        // `current_effect`, so side effects in the else branch (e.g. a non-tail-recursion
        // interception barrier) would leak into the Gate's effect dependency, causing the Gate
        // to wait for the barrier to become ready and prevent completion along the base-case path.
        let prev_effect = self.current_effect;
        self.current_effect = None;
        let (then_sg, then_inputs) = self.compile_branch_subgraph(then_branch);
        let (else_sg, else_inputs) = match else_branch {
            Some(e) => self.compile_branch_subgraph(e),
            None => (self.compile_void_subgraph(), Vec::new()),
        };
        self.current_effect = prev_effect;
        // The Gate depends on `cond_node` (the condition value) and `current_effect` (the prior
        // side effects in the effect chain), ensuring the Gate executes only after prior
        // statements (e.g. `println`) complete.
        let gate_inputs: Vec<NodeId> = match self.current_effect {
            Some(eff) => vec![cond_node, eff],
            None => vec![cond_node],
        };
        let inputs_offset = self.graph.inputs_pool.push(&gate_inputs);
        let gate_node = self.graph.add_node(Node {
            kind: NodeKind::Gate,
            input_count: gate_inputs.len() as u8,
            inputs_offset,
            compute_fn: CF_GATE_LAUNCH,
        });
        self.graph.set_gate_branches(
            gate_node,
            GateBranches {
                capture: false,
                condition_input: cond_node,
                branches: vec![(true, then_sg, then_inputs), (false, else_sg, else_inputs)],
            },
        );
        gate_node
    }

    /// Compile a branch expression into a subgraph (an `If` then/else branch, a Match arm body,
    /// or a defer body).
    ///
    /// A branch subgraph executes in an independent child frame and cannot directly access the
    /// parent frame's value table.
    /// Therefore, the free variables in the branch expression (identifiers referencing outer
    /// scopes) must be captured:
    /// 1. Collect all identifiers within the expression.
    /// 2. Filter out those already bound in the current scope stack (i.e. outer variables).
    /// 3. Create capture nodes at the start of the subgraph (Const placeholders); at runtime
    ///    the Gate/defer injects the values.
    /// 4. Bind the captured names to the capture nodes, so the compiled body references the
    ///    capture nodes rather than the outer nodes.
    ///
    /// Returns `(subgraph id, list of captured outer nodes)`.
    /// The caller passes the outer-node list as `GateBranches.branch_inputs`; the Gate node
    /// injects the captured values via `start_subgraph` when launching the subgraph.
    pub(super) fn compile_branch_subgraph(
        &mut self,
        expr: crate::ast::Ast::ExprId,
    ) -> (SubGraphId, Vec<NodeId>) {
        let node_start = self.graph.nodes.len() as u32;

        // Frame-chain passthrough (`root_frame_ptr`) lets the branch subgraph directly reference
        // outer nodes without a capture mechanism (no local copy is created; assignments write
        // back to the root frame via WriteBack).
        // `branch_inputs` is empty: the Gate injects no arguments; nodes inside the branch read
        // outer variables via `get_value_by_global` frame-chain backtracking.
        self.enter_scope();
        let prev_sg_start = self.current_sg_start;
        self.current_sg_start = node_start;

        // W3C: pre-register the branch subgraph so its id is stable across the
        // body compile (nested lambdas also add subgraphs). build_await_node
        // registers EventSourceDecls directly into it — structurally correct
        // scoping replacing the old post-hoc migration from the function sg
        // (Bug #24).
        let sg_id = SubGraphId(self.graph.subgraphs.len() as u32);
        self.graph.add_subgraph(SubGraph {
            converter_generated: false,
            id: sg_id,
            node_range: (NodeId(node_start), NodeId(node_start)),
            param_count: 0,
            entry_node: NodeId(node_start),
            return_node: NodeId(node_start),
            has_suspend: false,
            cancel_on_no_waiters: false,
            arithmetic_error_return: false,
            event_source_decls: Vec::new(),
            defer_table: Vec::new(),
            loop_kind: LoopKind::None,
            loop_parent_sg: None,
            cond_node: None,
            function_id: self.current_function_id,
            iter_next_node: None,
            upvalue_count: 0,
            upvalue_outer_nodes: Vec::new(),
            nested_ranges: Vec::new(),
            reset_plan: None,
        });
        let prev_branch_sg = self.current_branch_sg;
        self.current_branch_sg = Some(sg_id);

        // Place-model forwarding barrier (branch-like): values stored BEFORE
        // the branch dominate the body (forwarding stays valid inside), while
        // stores made INSIDE must not survive the exit — snapshot now,
        // restore after the body compile.
        let cell_barrier = self.cell_barrier_enter();

        let raw_return = self.compile_expr(expr);
        // Link any pending effect into the return node so side-effecting expressions
        // (e.g. `defer b.v = 77` compiles to an Assign with a field_set in current_effect)
        // are not orphaned. Without this, the set_node has no consumer and is dropped by DCE.
        // Only chain when there IS a pending effect (avoids spurious seq nodes for pure branches).
        let return_node = match self.current_effect {
            Some(eff) if eff != raw_return => self.chain_effects(Some(eff), raw_return),
            _ => raw_return,
        };
        drop(cell_barrier);
        self.cell_barrier_exit();
        self.current_sg_start = prev_sg_start;
        self.current_branch_sg = prev_branch_sg;
        self.exit_scope();

        let node_end = self.graph.nodes.len() as u32;
        {
            let sg = &mut self.graph.subgraphs[sg_id.0 as usize];
            sg.node_range = (NodeId(node_start), NodeId(node_end));
            sg.return_node = return_node;
            // has_suspend stays false (historical behavior for branch sgs;
            // their frames are same_function branch frames).
        }
        (sg_id, Vec::new())
    }

    /// Compile a void subgraph (used when there is no `else` branch).
    pub(super) fn compile_void_subgraph(&mut self) -> SubGraphId {
        let inputs_offset = self.graph.inputs_pool.push(&[]);
        let node = self.graph.add_node(Node {
            kind: NodeKind::Const,
            input_count: 0,
            inputs_offset,
            compute_fn: CF_NOOP,
        });
        self.graph.const_values[node.0 as usize] = Some(ConstValue::Void);
        let sg_id = SubGraphId(self.graph.subgraphs.len() as u32);
        self.graph.add_subgraph(SubGraph {
            converter_generated: false,
            id: sg_id,
            node_range: (node, NodeId(node.0 + 1)),
            param_count: 0,
            entry_node: node,
            return_node: node,
            has_suspend: false,
            cancel_on_no_waiters: false,
            arithmetic_error_return: false,
            event_source_decls: Vec::new(),
            defer_table: Vec::new(),
            loop_kind: LoopKind::None,
            loop_parent_sg: None,
            cond_node: None,
            function_id: self.current_function_id,
            iter_next_node: None,
            upvalue_count: 0,
            upvalue_outer_nodes: Vec::new(),
            nested_ranges: Vec::new(),
            reset_plan: None,
        });
        sg_id
    }

    /// Compile a defer-run exit subgraph for loops.
    ///
    /// Contains a single CF_DEFER_RUN node that drains the loop frame's `defer_stack`
    /// (accumulated by CF_DEFER_REGISTER during each iteration) in LIFO order and
    /// executes each defer body with its captured loop-variable value.
    /// Used as the "exit" branch (void_sg replacement) for For/While loops.
    pub(super) fn compile_defer_run_subgraph(&mut self) -> SubGraphId {
        let inputs_offset = self.graph.inputs_pool.push(&[]);
        let node = self.graph.add_node(Node {
            kind: NodeKind::BinOp,
            input_count: 0,
            inputs_offset,
            compute_fn: CF_DEFER_RUN,
        });
        let sg_id = SubGraphId(self.graph.subgraphs.len() as u32);
        self.graph.add_subgraph(SubGraph {
            converter_generated: false,
            id: sg_id,
            node_range: (node, NodeId(node.0 + 1)),
            param_count: 0,
            entry_node: node,
            return_node: node,
            has_suspend: false,
            cancel_on_no_waiters: false,
            arithmetic_error_return: false,
            event_source_decls: Vec::new(),
            defer_table: Vec::new(),
            loop_kind: LoopKind::None,
            loop_parent_sg: None,
            cond_node: None,
            function_id: self.current_function_id,
            iter_next_node: None,
            upvalue_count: 0,
            upvalue_outer_nodes: Vec::new(),
            nested_ranges: Vec::new(),
            reset_plan: None,
        });
        sg_id
    }

    /// Short description of a match's arm patterns (panic-fallback label).
    fn match_arms_label(&self, arms: &[crate::ast::Ast::MatchArm]) -> String {
        let arena = &self.current_module().arena;
        let module = &self.current_module().name;
        let parts: Vec<String> = arms
            .iter()
            .map(|a| self.pattern_desc(a.pattern, arena))
            .collect();
        format!("{}: match arms [{}]", module, parts.join(" | "))
    }

    fn pattern_desc(
        &self,
        pat: crate::ast::Ast::PatternId,
        arena: &crate::ast::Ast::AstArena<'_>,
    ) -> String {
        use crate::ast::Ast::Pattern as P;
        match &arena.pattern(pat).node {
            P::Wildcard => "_".into(),
            P::Variable { name } => (*name).into(),
            P::Literal(_) => "<lit>".into(),
            P::Constructor { name, .. } => (*name).into(),
            P::Record { .. } => "{..}".into(),
            P::OrPattern { left, right } => {
                format!(
                    "{}|{}",
                    self.pattern_desc(*left, arena),
                    self.pattern_desc(*right, arena)
                )
            }
            P::Guard { pattern, .. } => format!("{} if", self.pattern_desc(*pattern, arena)),
        }
    }

    /// `compile_panic_subgraph` with a match-arm label: carried on the panic
    /// node via `pattern_ctor_names` and printed by `compute_match_fallback`
    /// — identifies WHICH source match tripped at runtime.
    pub(super) fn compile_panic_subgraph_labeled(&mut self, label: String) -> SubGraphId {
        let inputs_offset = self.graph.inputs_pool.push(&[]);
        let node = self.graph.add_node(Node {
            kind: NodeKind::BinOp,
            input_count: 0,
            inputs_offset,
            compute_fn: CF_MATCH_FALLBACK,
        });
        if !label.is_empty() {
            self.graph.set_pattern_ctor_name(node, label);
        }
        let sg_id = SubGraphId(self.graph.subgraphs.len() as u32);
        self.graph.add_subgraph(SubGraph {
            converter_generated: false,
            id: sg_id,
            node_range: (node, NodeId(node.0 + 1)),
            param_count: 0,
            entry_node: node,
            return_node: node,
            has_suspend: false,
            cancel_on_no_waiters: false,
            arithmetic_error_return: false,
            event_source_decls: Vec::new(),
            defer_table: Vec::new(),
            loop_kind: LoopKind::None,
            loop_parent_sg: None,
            cond_node: None,
            function_id: self.current_function_id,
            iter_next_node: None,
            upvalue_count: 0,
            upvalue_outer_nodes: Vec::new(),
            nested_ranges: Vec::new(),
            reset_plan: None,
        });
        sg_id
    }

    ///
    /// Each arm is compiled into a Gate:
    /// - discriminant node = pattern match result (bool), used as the Gate's condition_input
    /// - Gate(true) -> arm body subgraph
    /// - Gate(false) -> next arm's Gate subgraph (as the else branch)
    ///
    /// Chain structure (built from the last arm backwards): each non-first arm's Gate + pattern is wrapped as an independent
    /// subgraph (param_count=1, receiving the scrutinee as a parameter), serving as the previous arm's else branch.
    /// The first arm's Gate stays in the parent frame; return_node = that Gate.
    ///
    /// The scrutinee is injected layer by layer into the wrap subgraphs' param nodes via the Gate's branch inputs,
    /// so that pattern discrimination inside each wrap subgraph can access the scrutinee.
    ///
    /// Two-phase compilation:
    /// 1. Front to back: compile each arm's pattern discriminant + variable binding + body subgraph
    /// 2. Back to front: build the Gate else chain, wrapping the wrap subgraphs
    ///
    /// Pattern variables are bound to field-extraction nodes via bind_var; the body subgraph accesses them through the frame chain.
    pub(super) fn compile_match(
        &mut self,
        scrutinee: crate::ast::Ast::ExprId,
        arms: &[crate::ast::Ast::MatchArm],
    ) -> NodeId {
        // Empty match: return a void constant node to avoid panic
        if arms.is_empty() {
            return self.compile_void_const();
        }

        let scrutinee_node = self.compile_subexpr(scrutinee);
        let n_arms = arms.len();

        // Phase 1: front to back, compile each arm's pattern + body
        struct ArmData {
            wrap_start: u32,
            scrutinee_in_frame: NodeId,
            cond_node: NodeId,
            body_sg: SubGraphId,
            body_inputs: Vec<NodeId>,
            // The current_effect before this arm is compiled; used for Gate construction.
            // compile_branch_subgraph does not isolate current_effect, so side effects in later arm bodies
            // (such as the Continue barrier intercepted by non_tail_rec) leak into the prior arm's Gate input,
            // causing the prior arm to never execute (Bug #56).
            effect_before: Option<NodeId>,
        }

        let mut arm_data: Vec<ArmData> = Vec::with_capacity(n_arms);

        for (i, arm) in arms.iter().enumerate() {
            let wrap_start = self.graph.nodes.len() as u32;

            // Save the current effect: this arm's Gate should only depend on side effects completed before it,
            // not on side effects produced by later arm body compilation.
            let effect_before = self.current_effect;

            // Scrutinee source: i==0 uses scrutinee_node directly in the parent frame; i>0 uses a param node
            let scrutinee_in_frame = if i == 0 {
                scrutinee_node
            } else {
                let off = self.graph.inputs_pool.push(&[]);
                self.graph.add_node(Node {
                    kind: NodeKind::Const,
                    input_count: 0,
                    inputs_offset: off,
                    compute_fn: CF_NOOP,
                })
            };

            // Enter a scope to bind pattern variables
            self.enter_scope();

            // Compile the pattern: produce the discriminant node + bind variables to field-extraction nodes.
            // The scrutinee's static type drives literal-pattern equality routing
            // (see pattern_scrutinee_ty / int_pattern_eq_fn) and the ctor-match
            // null gate (pattern_scrutinee_nullable / handle_nullability).
            self.pattern_scrutinee_ty = self.expr_type_name(scrutinee).map(Box::from);
            self.pattern_scrutinee_nullable = self
                .expr_type_handle(scrutinee)
                .and_then(|h| self.handle_nullability(h));
            let pattern_node = self.compile_pattern_match(scrutinee_in_frame, arm.pattern, None);
            self.pattern_scrutinee_ty = None;
            self.pattern_scrutinee_nullable = None;

            // Guard condition: pattern_match && guard
            let cond_node = if let Some(guard) = arm.guard {
                let guard_node = self.compile_subexpr(guard);
                self.compile_bool_and(pattern_node, guard_node)
            } else {
                pattern_node
            };

            // Compile the body subgraph (pattern variables are look-up-able in the scope)
            let (body_sg, body_inputs) = self.compile_branch_subgraph(arm.body);

            self.exit_scope();

            arm_data.push(ArmData {
                wrap_start,
                scrutinee_in_frame,
                cond_node,
                body_sg,
                body_inputs,
                effect_before,
            });
        }

        // Phase 2: back to front, build the Gate else chain
        let mut pending_else_sg: Option<SubGraphId> = None;
        let mut result_gate: Option<NodeId> = None;

        for (i, ad) in arm_data.iter().enumerate().rev() {
            // All arms use cond_node as the discriminant.
            // This ensures the Gate depends on the field-extraction nodes (via cond_node's dependency chain),
            // so the variable-bound field-extraction nodes execute before the Gate.
            // If the last arm is an exhaustive match (e.g. _), cond_node is true with no extra cost.
            let pattern_node = ad.cond_node;

            // false branch: if there is a pending_else (from i+1), use it and pass in the current frame's scrutinee.
            // If there is no else (non-exhaustive match), use a panic subgraph as runtime safety net.
            let (false_sg, false_inputs) = match pending_else_sg {
                Some(else_sg) => (else_sg, vec![ad.scrutinee_in_frame]),
                None => (
                    self.compile_panic_subgraph_labeled(self.match_arms_label(arms)),
                    Vec::new(),
                ),
            };

            // The Gate depends on pattern_node (the condition value) and the effect before this arm was compiled (prior side effects).
            // Use the arm-level effect_before rather than the global current_effect:
            // compile_branch_subgraph does not isolate current_effect, so side effects in later arm bodies
            // (such as the Continue barrier intercepted by non_tail_rec) leak into the prior arm's Gate,
            // causing the prior arm to never execute (Bug #56).
            let gate_inputs: Vec<NodeId> = match ad.effect_before {
                Some(eff) => vec![pattern_node, eff],
                None => vec![pattern_node],
            };
            let gate_off = self.graph.inputs_pool.push(&gate_inputs);
            let gate_node = self.graph.add_node(Node {
                kind: NodeKind::Gate,
                input_count: gate_inputs.len() as u8,
                inputs_offset: gate_off,
                compute_fn: CF_GATE_LAUNCH,
            });
            self.graph.set_gate_branches(
                gate_node,
                GateBranches {
                    capture: false,
                    condition_input: pattern_node,
                    branches: vec![
                        (true, ad.body_sg, ad.body_inputs.clone()),
                        (false, false_sg, false_inputs),
                    ],
                },
            );

            if i == 0 {
                result_gate = Some(gate_node);
            } else {
                let wrap_end = self.graph.nodes.len() as u32;
                let wrap_sg = SubGraphId(self.graph.subgraphs.len() as u32);
                self.graph.add_subgraph(SubGraph {
                    converter_generated: false,
                    id: wrap_sg,
                    node_range: (NodeId(ad.wrap_start), NodeId(wrap_end)),
                    param_count: 1,
                    entry_node: NodeId(ad.wrap_start),
                    return_node: gate_node,
                    has_suspend: false,
                    cancel_on_no_waiters: false,
                    arithmetic_error_return: false,
                    event_source_decls: Vec::new(),
                    defer_table: Vec::new(),
                    loop_kind: LoopKind::None,
                    loop_parent_sg: None,
                    cond_node: None,
                    function_id: self.current_function_id,
                    iter_next_node: None,
                    upvalue_count: 0,
                    upvalue_outer_nodes: Vec::new(),
                    nested_ranges: Vec::new(),
                    reset_plan: None,
                });
                pending_else_sg = Some(wrap_sg);
            }
        }

        result_gate.expect("match must have at least one arm")
    }

    /// Compile a pattern-match discriminant node (returns bool), binding pattern variables to field-extraction nodes.
    ///
    /// Recursively handles all pattern types:
    /// - Wildcard/Variable -> const(true); Variable binds the variable to the scrutinee
    /// - Literal -> eq(scrutinee, lit), selecting compute_fn by type
    /// - Constructor -> constructor-name discriminant + recursive sub-patterns
    /// - Record -> field extraction + recursive sub-patterns
    /// - OrPattern -> left_match || right_match
    /// - Guard -> pattern_match && condition
    pub(super) fn compile_pattern_match(
        &mut self,
        scrutinee_node: NodeId,
        pattern_id: crate::ast::Ast::PatternId,
        parent_match: Option<NodeId>,
    ) -> NodeId {
        let pattern = self.current_module().arena.pattern(pattern_id);
        let module_name = self.current_module().name.to_string();
        match &pattern.node {
            crate::ast::Ast::Pattern::Wildcard => self.compile_bool_const(true),
            crate::ast::Ast::Pattern::Variable { name } => {
                // Sema distinguishes nullary constructors from variable bindings,
                // including lowercase aliases of constructor names.
                if let Some(type_name) = self
                    .sema
                    .pattern_ctor_types
                    .get(&(module_name, pattern_id.0))
                {
                    self.compile_pattern_constructor(
                        scrutinee_node,
                        name,
                        &[],
                        Some(type_name),
                        parent_match,
                    )
                } else {
                    self.bind_var(name, scrutinee_node);
                    self.compile_bool_const(true)
                }
            }
            crate::ast::Ast::Pattern::Literal(pl) => {
                self.compile_pattern_literal_match(scrutinee_node, pl)
            }
            crate::ast::Ast::Pattern::Constructor { name, patterns } => {
                let type_name = self
                    .sema
                    .pattern_ctor_types
                    .get(&(module_name, pattern_id.0))
                    .map(|s| s.as_ref());
                self.compile_pattern_constructor(
                    scrutinee_node,
                    name,
                    patterns,
                    type_name,
                    parent_match,
                )
            }
            crate::ast::Ast::Pattern::Record { fields } => {
                self.compile_pattern_record(scrutinee_node, fields, parent_match)
            }
            crate::ast::Ast::Pattern::OrPattern { left, right } => {
                let left_match = self.compile_pattern_match(scrutinee_node, *left, parent_match);
                let right_match = self.compile_pattern_match(scrutinee_node, *right, parent_match);
                self.compile_bool_or(left_match, right_match)
            }
            crate::ast::Ast::Pattern::Guard { pattern, condition } => {
                let pattern_match =
                    self.compile_pattern_match(scrutinee_node, *pattern, parent_match);
                let cond_node = self.compile_subexpr(*condition);
                self.compile_bool_and(pattern_match, cond_node)
            }
        }
    }

    /// Compile a literal pattern discriminant node.
    pub(super) fn compile_pattern_literal_match(
        &mut self,
        scrutinee_node: NodeId,
        pl: &crate::ast::Ast::PatternLiteral,
    ) -> NodeId {
        match pl {
            crate::ast::Ast::PatternLiteral::Null => {
                // null discriminant: compute_is_null (idx 34)
                let off = self.graph.inputs_pool.push(&[scrutinee_node]);
                self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 1,
                    inputs_offset: off,
                    compute_fn: CF_IS_NULL,
                })
            }
            crate::ast::Ast::PatternLiteral::String(s) => {
                // string discriminant: compute_pattern_str_eq (idx 276)
                let str_node = self.compile_str_const(s);
                let off = self.graph.inputs_pool.push(&[scrutinee_node, str_node]);
                self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: off,
                    compute_fn: CF_PATTERN_STR_EQ,
                })
            }
            crate::ast::Ast::PatternLiteral::Int(s) => {
                let lit_node = self.compile_pattern_literal(pl);
                let compute_fn = self.int_pattern_eq_fn(s);
                let off = self.graph.inputs_pool.push(&[scrutinee_node, lit_node]);
                self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: off,
                    compute_fn,
                })
            }
            crate::ast::Ast::PatternLiteral::Float(s) => {
                let lit_node = self.compile_pattern_literal(pl);
                // f128/f32/f16 suffixes need CF_EQ_OBJ for exact comparison (avoiding f128->f64 precision loss)
                // f64 or no suffix uses CF_EQ_F64 (f32/f16->f64 is lossless)
                let cleaned: String = s.chars().filter(|c| *c != '_').collect();
                let (_, suffix) = detect_float_suffix(&cleaned);
                // The scrutinee's width wins over the literal's spelling: an
                // f128 scrutinee must not compare via as_f64 (60-bit loss).
                let scrutinee_is_f128 = self
                    .pattern_scrutinee_ty
                    .as_deref()
                    .and_then(crate::value::ValueTag::from_name)
                    .is_some_and(|t| matches!(t, crate::value::ValueTag::F128));
                let compute_fn = if scrutinee_is_f128 {
                    CF_EQ_OBJ
                } else {
                    match suffix {
                        Some("f128") | Some("f32") | Some("f16") => CF_EQ_OBJ,
                        _ => CF_EQ_F64,
                    }
                };
                let off = self.graph.inputs_pool.push(&[scrutinee_node, lit_node]);
                self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: off,
                    compute_fn,
                })
            }
            crate::ast::Ast::PatternLiteral::Bool(_) => {
                let lit_node = self.compile_pattern_literal(pl);
                let off = self.graph.inputs_pool.push(&[scrutinee_node, lit_node]);
                self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: off,
                    compute_fn: CF_EQ_BOOL, // eq_bool
                })
            }
            crate::ast::Ast::PatternLiteral::Char(_) => {
                let lit_node = self.compile_pattern_literal(pl);
                let off = self.graph.inputs_pool.push(&[scrutinee_node, lit_node]);
                self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 2,
                    inputs_offset: off,
                    compute_fn: CF_EQ_I32, // eq_i32 (char stored as i32)
                })
            }
        }
    }

    /// Select the compute_fn for integer literal equality discriminant.
    /// Equality compute_fn for an integer literal pattern, routed by the
    /// scrutinee's static type (exact-width comparison) when known. The legacy
    /// route guessed from the literal's suffix and defaulted to eq_i32, which
    /// truncates both operands: i64 4294967296 falsely matched pattern 0.
    /// Float scrutinees and soft-typed (typevar/composite) scrutinees fall to
    /// the generic comparator — its numeric cross-tag equality is width-exact.
    pub(super) fn int_pattern_eq_fn(&self, s: &str) -> ComputeFnId {
        use crate::value::ValueTag;
        if let Some(t) = self.pattern_scrutinee_ty.as_deref() {
            return match ValueTag::from_name(t) {
                Some(ValueTag::U128) => CF_EQ_U128,
                Some(ValueTag::I128) => CF_EQ_I128,
                Some(ValueTag::I64 | ValueTag::U64 | ValueTag::Isize | ValueTag::Usize) => {
                    CF_EQ_I64
                }
                Some(ValueTag::Bool) => CF_EQ_BOOL,
                // Integer literals on float scrutinees: generic numeric (as_f64
                // on the int pattern loses nothing below 2^53, but the generic
                // path is exact at every magnitude).
                Some(ValueTag::F16 | ValueTag::F32 | ValueTag::F64 | ValueTag::F128) => CF_EQ_OBJ,
                // 8/16/32-bit integers and char: as_i32 is injective within
                // these widths, so eq_i32 is exact.
                Some(_) => CF_EQ_I32,
                // Soft typevar / unknown type name: generic numeric comparison.
                None => CF_EQ_OBJ,
            };
        }
        self.select_literal_eq_fn(s, false)
    }

    pub(super) fn select_literal_eq_fn(&self, s: &str, _is_unsigned: bool) -> ComputeFnId {
        // Strip hex/binary/octal prefix so 'x'/'b'/'o' is not mistaken for a type suffix.
        let stripped = if s.starts_with("0x")
            || s.starts_with("0X")
            || s.starts_with("0b")
            || s.starts_with("0B")
            || s.starts_with("0o")
            || s.starts_with("0O")
        {
            &s[2..]
        } else {
            s
        };
        // Dispatch via ValueTag::from_name + TypeFamily to eliminate string comparison
        if let Some(suffix) = stripped.find(|c: char| c.is_ascii_alphabetic()) {
            let suffix_str = &stripped[suffix..];
            if let Some(tag) = crate::value::ValueTag::from_name(suffix_str) {
                let ty = crate::types::Type::from(tag);
                use crate::types::TypeFamily;
                return match ty.family() {
                    TypeFamily::SignedInt64 | TypeFamily::UnsignedInt64 => CF_EQ_I64,
                    TypeFamily::SignedInt128 | TypeFamily::UnsignedInt128 => CF_EQ_I128,
                    _ => CF_EQ_I32,
                };
            }
        }
        CF_EQ_I32 // eq_i32 default
    }

    /// Compile a constructor pattern: constructor-name discriminant + recursive sub-patterns.
    pub(super) fn compile_pattern_constructor(
        &mut self,
        scrutinee_node: NodeId,
        name: &str,
        patterns: &[crate::ast::Ast::PatternRef],
        type_name: Option<&str>,
        parent_match: Option<NodeId>,
    ) -> NodeId {
        // Ctor-match null gate (three-way, driven by pattern_scrutinee_nullable):
        //   Some(false) — statically non-null: a runtime Null is an upstream
        //     binding/eval bug symptom (the historical ctor-match-null class).
        //     Attach a nonnull_assert as an extra scheduling input (compute
        //     reads only inputs[0]; inputs[1] guarantees the assert runs first
        //     — same pattern as and_bool's inputs[2]): Null panics with the
        //     `expr!` semantics instead of silently discriminating to false.
        //   Some(true) — statically nullable (T?): Null legitimately
        //     discriminates to false. Attach an is_null probe as inputs[1]:
        //     its presence tells Compute to stay quiet (vs. the unknown class
        //     below, which keeps the warning). No metadata field needed —
        //     input_count round-trips through .fndo serialization natively.
        //   None — unknown (soft typevar / untyped field): conservative
        //     pass-through, single input; the Compute-side warning stays.
        let null_gate_node = match self.pattern_scrutinee_nullable {
            Some(false) => {
                // The dataflow engine evaluates both operands of pattern AND.
                // A field of another variant can legally contain null at this
                // offset. Assert its declared type only on the matching path.
                let (off, input_count) = match parent_match {
                    Some(parent) => (self.graph.inputs_pool.push(&[scrutinee_node, parent]), 2),
                    None => (self.graph.inputs_pool.push(&[scrutinee_node]), 1),
                };
                self.graph.add_node(Node {
                    kind: NodeKind::UnOp,
                    input_count,
                    inputs_offset: off,
                    compute_fn: CF_NON_NULL_ASSERT,
                })
            }
            Some(true) => {
                let off = self.graph.inputs_pool.push(&[scrutinee_node]);
                self.graph.add_node(Node {
                    kind: NodeKind::BinOp,
                    input_count: 1,
                    inputs_offset: off,
                    compute_fn: CF_IS_NULL,
                })
            }
            None => scrutinee_node,
        };
        // Constructor-name discriminant node
        let ctor_match_node = if self.pattern_scrutinee_nullable.is_some() {
            let ctor_match_off = self
                .graph
                .inputs_pool
                .push(&[scrutinee_node, null_gate_node]);
            self.graph.add_node(Node {
                kind: NodeKind::BinOp,
                input_count: 2,
                inputs_offset: ctor_match_off,
                compute_fn: CF_PATTERN_CTOR_MATCH, // pattern_ctor_match
            })
        } else {
            let ctor_match_off = self.graph.inputs_pool.push(&[scrutinee_node]);
            self.graph.add_node(Node {
                kind: NodeKind::BinOp,
                input_count: 1,
                inputs_offset: ctor_match_off,
                compute_fn: CF_PATTERN_CTOR_MATCH, // pattern_ctor_match
            })
        };
        // Qualified pattern spellings (`A.TEf`) store the bare constructor
        // name: runtime AdtValue constructor names are bare — the module
        // prefix only disambiguated the sema lookup.
        let bare_ctor_name = self
            .sema
            .pattern_constructor_name(self.expr_key_module(), name);
        self.graph
            .set_pattern_ctor_name(ctor_match_node, bare_ctor_name.to_string());
        // Record the constructor's owning type name for runtime disambiguation
        // (same-named constructors across different types, e.g. FileKind.File vs File).
        // Prefer the sema-disambiguated type_name; fall back to get_ctor_def.
        if let Some(tn) = type_name {
            self.graph
                .set_pattern_type_name(ctor_match_node, tn.to_string());
        } else if let Some(ctor_def) = self.sema.get_ctor_def(bare_ctor_name) {
            self.graph
                .set_pattern_type_name(ctor_match_node, ctor_def.type_name.to_string());
        }

        // Nested sub-pattern scrutinee nullability: pre-copy this ctor's
        // per-field nullability (the borrow must end before the &mut self
        // recursion). Disambiguate same-named ctors by the sema-resolved
        // owning type when available; when no def is reachable the field
        // stays None (conservative pass-through).
        let ctor_defs = self.sema.get_ctor_defs(bare_ctor_name);
        let field_nullability: Vec<Option<bool>> = {
            let def = if let Some(tn) = type_name {
                ctor_defs.into_iter().find(|d| &*d.type_name == tn)
            } else {
                ctor_defs.into_iter().next()
            };
            def.map(|d| {
                d.field_types
                    .iter()
                    .map(|&h| self.handle_nullability(h))
                    .collect()
            })
            .unwrap_or_default()
        };

        // Recursively process sub-patterns: extract fields + discriminate
        let matched = match parent_match {
            Some(parent) if !patterns.is_empty() => self.compile_bool_and(parent, ctor_match_node),
            _ => ctor_match_node,
        };
        let mut result = matched;
        for (i, &sub_pattern_id) in patterns.iter().enumerate() {
            // Field-extraction node (by position)
            let field_get_off = self.graph.inputs_pool.push(&[scrutinee_node]);
            let field_get_node = self.graph.add_node(Node {
                kind: NodeKind::BinOp,
                input_count: 1,
                inputs_offset: field_get_off,
                compute_fn: CF_PATTERN_ADT_FIELD_GET, // pattern_adt_field_get
            });
            self.graph.set_pattern_field_index(field_get_node, i as u16);
            // Error(message) is a named projection when a concrete error
            // record is viewed through Error. Throw payloads remain positional.
            if bare_ctor_name == crate::ir::Compute::CTOR_ERR
                && self.graph.pattern_type_name(ctor_match_node.0 as usize) == Some("Error")
            {
                self.graph
                    .set_pattern_type_name(field_get_node, "Error".into());
            }

            // Recursively compile the sub-pattern (may bind variables). The
            // outer scrutinee's type does not describe this FIELD: drop it so
            // nested literal patterns keep their legacy literal-based routing
            // (nullability switches to the i-th FIELD's own type).
            let outer_scrutinee_ty = self.pattern_scrutinee_ty.take();
            let outer_nullable = self.pattern_scrutinee_nullable.take();
            self.pattern_scrutinee_nullable = field_nullability.get(i).copied().flatten();
            let sub_match =
                self.compile_pattern_match(field_get_node, sub_pattern_id, Some(matched));
            self.pattern_scrutinee_ty = outer_scrutinee_ty;
            self.pattern_scrutinee_nullable = outer_nullable;

            // result = result && sub_match
            // field_get_node is an extra dependency input: ensures the variable-bound field-extraction node
            // executes before the Gate triggers (compute_and_bool only reads inputs[0..2]; inputs[2] is for scheduling only)
            let and_off = self
                .graph
                .inputs_pool
                .push(&[result, sub_match, field_get_node]);
            result = self.graph.add_node(Node {
                kind: NodeKind::BinOp,
                input_count: 3,
                inputs_offset: and_off,
                compute_fn: CF_AND_BOOL, // and_bool (ignores inputs[2])
            });
        }

        result
    }

    /// Compile a record pattern: field extraction + recursive sub-patterns.
    pub(super) fn compile_pattern_record(
        &mut self,
        scrutinee_node: NodeId,
        fields: &[crate::ast::Ast::PatternRecordField<'_>],
        parent_match: Option<NodeId>,
    ) -> NodeId {
        let mut result = self.compile_bool_const(true);

        for field in fields.iter() {
            // Field-extraction node (by name, reuses compute_record_field_get idx 30)
            let field_get_off = self.graph.inputs_pool.push(&[scrutinee_node]);
            let field_get_node = self.graph.add_node(Node {
                kind: NodeKind::FieldAccess,
                input_count: 1,
                inputs_offset: field_get_off,
                compute_fn: CF_RECORD_FIELD_GET, // record_field_get
            });
            self.graph
                .set_field_set_name(field_get_node, field.name.to_string());

            // Recursively compile the sub-pattern. The outer scrutinee's type
            // does not describe this FIELD: drop it so nested literal patterns
            // keep their legacy literal-based routing. Record-field types are
            // not tracked here — the field's nullability stays None
            // (conservative pass-through for the ctor-match null gate).
            let outer_scrutinee_ty = self.pattern_scrutinee_ty.take();
            let outer_nullable = self.pattern_scrutinee_nullable.take();
            let sub_match = self.compile_pattern_match(field_get_node, field.pattern, parent_match);
            self.pattern_scrutinee_ty = outer_scrutinee_ty;
            self.pattern_scrutinee_nullable = outer_nullable;

            // field_get_node is an extra dependency input (same as compile_pattern_constructor)
            let and_off = self
                .graph
                .inputs_pool
                .push(&[result, sub_match, field_get_node]);
            result = self.graph.add_node(Node {
                kind: NodeKind::BinOp,
                input_count: 3,
                inputs_offset: and_off,
                compute_fn: CF_AND_BOOL,
            });
        }

        result
    }

    /// Compile a literal pattern into a Const node.
    pub(super) fn compile_pattern_literal(
        &mut self,
        pl: &crate::ast::Ast::PatternLiteral,
    ) -> NodeId {
        let const_val = match pl {
            crate::ast::Ast::PatternLiteral::Int(s) => {
                // Strip underscore separators
                let cleaned: String = s.chars().filter(|c| *c != '_').collect();
                // Detect radix prefix (0x/0b/0o) — the prefix letter must not be
                // mistaken for a type suffix when separating digits from suffix.
                let (radix, skip_prefix) = if cleaned.starts_with("0x") || cleaned.starts_with("0X")
                {
                    (16, 2)
                } else if cleaned.starts_with("0b") || cleaned.starts_with("0B") {
                    (2, 2)
                } else if cleaned.starts_with("0o") || cleaned.starts_with("0O") {
                    (8, 2)
                } else {
                    (10, 0)
                };
                // Hexadecimal digits A-F belong to the number, including
                // when the pattern also has a type suffix.
                let after_prefix = &cleaned[skip_prefix..];
                let suffix_pos = after_prefix.find(|c: char| !c.is_digit(radix));
                let (digits, suffix) = if let Some(pos) = suffix_pos {
                    (&after_prefix[..pos], Some(&after_prefix[pos..]))
                } else {
                    (after_prefix, None)
                };
                // Parse at the literal's own width: i32 first, widening to
                // i64/i128 when the digits overflow or the suffix names a
                // 64-bit-or-wider type. The old i32-only parse overflowed to
                // None for out-of-range literals, leaving the arm's const
                // unpopulated — pattern 4294967296 could never match anything.
                let needs_wide = matches!(
                    suffix,
                    Some("i64" | "u64" | "i128" | "u128" | "isize" | "usize")
                );
                if !needs_wide {
                    if let Ok(v) = i32::from_str_radix(digits, radix) {
                        Some(ConstValue::I32(v))
                    } else {
                        i64::from_str_radix(digits, radix)
                            .ok()
                            .map(ConstValue::I64)
                            .or_else(|| {
                                i128::from_str_radix(digits, radix)
                                    .ok()
                                    .map(ConstValue::I128)
                                    .or_else(|| u128::from_str_radix(digits, radix).ok().map(ConstValue::U128))
                            })
                    }
                } else {
                    i64::from_str_radix(digits, radix)
                        .ok()
                        .map(ConstValue::I64)
                        .or_else(|| {
                            i128::from_str_radix(digits, radix)
                                .ok()
                                .map(ConstValue::I128)
                                .or_else(|| u128::from_str_radix(digits, radix).ok().map(ConstValue::U128))
                        })
                }
            }
            crate::ast::Ast::PatternLiteral::Float(s) => {
                // Strip underscore separators + type suffix (f64/f32/f16/f128)
                // Bug #42: the suffix in pattern-position `0.0f64` caused parse::<f64>() to fail,
                // leaving the Const node's value as None (not pre-populated), so CF_EQ_F64 waited forever for input -> match hang
                // f128 suffix must be stored exactly as F128 to avoid f128->f64 precision loss
                let cleaned: String = s.chars().filter(|c| *c != '_').collect();
                let (stripped, suffix) = detect_float_suffix(&cleaned);
                let is_hex = stripped.starts_with("0x") || stripped.starts_with("0X");
                match suffix {
                    Some("f128") => {
                        if is_hex {
                            parse_hex_float_f128(stripped).map(ConstValue::F128)
                        } else {
                            parse_decimal_f128(stripped).map(ConstValue::F128)
                        }
                    }
                    Some("f32") => {
                        if is_hex {
                            parse_hex_float_f32(stripped).map(ConstValue::F32)
                        } else {
                            stripped.parse::<f32>().ok().map(ConstValue::F32)
                        }
                    }
                    Some("f16") => {
                        if is_hex {
                            parse_hex_float_f16(stripped).map(ConstValue::F16)
                        } else {
                            stripped
                                .parse::<f64>()
                                .ok()
                                .map(|f| ConstValue::F16(crate::value::F16::from_f64(f).to_bits()))
                        }
                    }
                    // f64 or no suffix (default f64): f32/f16->f64 is lossless, can use CF_EQ_F64
                    _ => {
                        if is_hex {
                            parse_hex_float_f64(stripped).map(ConstValue::F64)
                        } else {
                            stripped.parse::<f64>().ok().map(ConstValue::F64)
                        }
                    }
                }
            }
            crate::ast::Ast::PatternLiteral::Bool(b) => Some(ConstValue::Bool(*b)),
            crate::ast::Ast::PatternLiteral::String(_) => {
                Some(ConstValue::Bool(true)) // placeholder; actually uses compile_str_const
            }
            crate::ast::Ast::PatternLiteral::Char(c) => Some(ConstValue::I32(*c as i32)),
            crate::ast::Ast::PatternLiteral::Null => Some(ConstValue::Null),
        };
        let inputs_offset = self.graph.inputs_pool.push(&[]);
        let n = self.graph.add_node(Node {
            kind: NodeKind::Const,
            input_count: 0,
            inputs_offset,
            compute_fn: CF_NOOP,
        });
        self.graph.const_values[n.0 as usize] = const_val;
        n
    }
}

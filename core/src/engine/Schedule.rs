//! Dataflow scheduling core: readiness-scheduling free functions, run_frame_nodes, process_frame.
//!
//! SIMD batching has been pushed down into compute_fn (via EvalContext + do_simd_batch), so the
//! engine hot loop no longer has batching-specialization checks.

use super::AsyncRt::AwaitOutcome;
use super::*;
use crate::ir::Ir::char_from_u32_or_nul;
use crate::ir::Ir::Frame;
use crate::ir::Ir::*;
use crate::value::{AsyncHandle, AsyncStatus, HeapObj, Value};

// =========================================================================
// Frame-operation helper functions (pure, do not depend on Engine state)
// =========================================================================

/// Converts a ConstValue into a Value (constructed directly, without using the arena).
/// `pool` = a byte slice of DataFlowGraph.string_pool; the Str variant reads its string from it.
pub fn alloc_const_value(cv: ConstValue, pool: &[u8]) -> Value {
    match cv {
        ConstValue::I8(v) => Value::i8(v),
        ConstValue::I16(v) => Value::i16(v),
        ConstValue::I32(v) => Value::i32(v),
        ConstValue::I64(v) => Value::i64(v),
        ConstValue::I128(v) => Value::i128(v),
        ConstValue::U8(v) => Value::u8(v),
        ConstValue::U16(v) => Value::u16(v),
        ConstValue::U32(v) => Value::u32(v),
        ConstValue::U64(v) => Value::u64(v),
        ConstValue::U128(v) => Value::u128(v),
        ConstValue::Isize(v) => Value::isize_val(v),
        ConstValue::Usize(v) => Value::usize_val(v),
        ConstValue::F32(v) => Value::f32(v),
        ConstValue::F64(v) => Value::f64(v),
        ConstValue::F16(bits) => Value::f16(crate::value::F16(bits)),
        ConstValue::F128(bytes) => Value::f128(crate::value::F128(bytes)),
        ConstValue::Bool(v) => Value::bool_val(v),
        ConstValue::Char(c) => Value::char_val(char_from_u32_or_nul(c)),
        ConstValue::Null => Value::NULL,
        ConstValue::Void => Value::VOID,
        ConstValue::Str { offset, len } => {
            let off = offset as usize;
            let end = off + len as usize;
            let s = std::str::from_utf8(&pool[off..end]).unwrap_or("");
            Value::str_val(s)
        }
    }
}

/// Frame node initialization: sets node_offset + pending_inputs + prefills Const + enqueues Gate
/// into the ready queue.
pub fn prepare_frame_nodes(frame: &mut Frame, graph: &DataFlowGraph) {
    let sg_id = frame.subgraph_id;
    let (node_start, node_end) = graph.subgraphs[sg_id.0 as usize].node_range;
    let node_count = (node_end.0 - node_start.0) as usize;

    // Set node_offset.
    frame.node_offset = node_start.0;

    // E3: engine-precomputed per-sg template (static for cross-function frames — no parent
    // state participates). Falls back to the legacy derivation when the engine hasn't
    // populated the templates (LSP / sync-interpreter contexts).
    if !graph.sg_initial_pending.is_empty() {
        let tpl = &graph.sg_initial_pending[sg_id.0 as usize];
        frame.pending_inputs[..node_count].copy_from_slice(tpl);
        for &local in &graph.sg_initial_seed[sg_id.0 as usize] {
            if !frame.value_table.is_ready(local.0 as usize) {
                frame.push_ready(local);
            }
        }
        return;
    }

    // Use the precomputed nested_ranges (filled at build time) to avoid a runtime full-graph scan.
    let nested_ranges: &[(u32, u32)] = graph.sg_nested_ranges(sg_id.0 as usize);

    let is_nested = |global_idx: u32| -> bool {
        nested_ranges
            .iter()
            .any(|&(s, e)| global_idx >= s && global_idx < e)
    };

    // 1. Initialize pending_inputs (select Gate -> 0; other nodes count actual in-frame inputs).
    for i in 0..node_count {
        if is_nested((node_start.0 as usize + i) as u32) {
            frame.pending_inputs[i] = PENDING_EXTERNAL;
        } else {
            let graph_node = graph.node(node_start.0 as usize + i);
            if graph_node.kind == NodeKind::EventSource {
                frame.pending_inputs[i] = PENDING_EXTERNAL;
            } else {
                let inputs = graph.inputs(graph_node.inputs_offset, graph_node.input_count);
                let in_frame = inputs
                    .iter()
                    .filter(|&&n| (n.0.wrapping_sub(node_start.0) as usize) < node_count)
                    .count() as u16;
                frame.pending_inputs[i] = in_frame;
            }
        }
    }

    // 2. Enqueue 0-input nodes into the ready queue (Const nodes also take this path — compute_fn
    // returns a value).
    let param_count = graph.subgraphs[sg_id.0 as usize].param_count as usize;
    for i in 0..node_count {
        if i < param_count {
            continue;
        }
        if is_nested((node_start.0 as usize + i) as u32) {
            continue;
        }
        if frame.pending_inputs[i] == 0 && !frame.value_table.is_ready(i) {
            frame.push_ready(NodeId(i as u32));
        }
    }
}

/// E5 linear bail-out: rebuilds the dataflow readiness state (pending_inputs + ready-queue
/// seeds) for the frame's in-range nodes from the current ready bitmap, so the engine can
/// continue the remainder of the subgraph exactly as if it had been driven by the queue all
/// along. Mirrors prepare_frame_nodes / prepare_same_function_frame_sync semantics:
/// pending = count of in-sg-range inputs not ready; nested/EventSource nodes keep
/// PENDING_EXTERNAL; non-branch slots of same_function frames stay untouched.
/// E9 plan execution outcome: Done (finished or control-signaled — the frame
/// machinery takes over) vs Bailed (the remainder needs the dataflow driver).
enum PlanFlow {
    Done,
    Bailed,
}

pub fn rebuild_linear_bailout(frame: &mut Frame, graph: &DataFlowGraph) {
    let sg_id = frame.subgraph_id;
    let (start, end) = graph.subgraphs[sg_id.0 as usize].node_range;
    let start = start.0 as usize;
    let end = end.0 as usize;
    let node_start = frame.node_offset as usize;
    let table_len = frame.value_table.len();
    if table_len == 0 {
        return;
    }
    frame.ready_queue.clear();
    let nested: &[(u32, u32)] = graph.sg_nested_ranges(sg_id.0 as usize);
    let is_nested = |gid: u32| -> bool { nested.iter().any(|&(a, b)| gid >= a && gid < b) };

    for gid in start..end {
        let local = gid.wrapping_sub(node_start);
        if local >= table_len {
            break;
        }
        let node = graph.node(gid);
        if node.kind == NodeKind::EventSource {
            frame.pending_inputs[local] = PENDING_EXTERNAL;
            continue;
        }
        if is_nested(gid as u32) {
            frame.pending_inputs[local] = PENDING_EXTERNAL;
            continue;
        }
        let inputs = graph.inputs(node.inputs_offset, node.input_count);
        let mut pending: u16 = 0;
        for &inp in inputs {
            let il = inp.0 as usize;
            if il >= start && il < end {
                let l = il.wrapping_sub(node_start);
                if l < table_len && !frame.value_table.is_ready(l) {
                    pending += 1;
                }
            }
        }
        frame.pending_inputs[local] = pending;
        if pending == 0 && !frame.value_table.is_ready(local) {
            frame.push_ready(NodeId(local as u32));
        }
    }
}

/// Notifies downstream nodes: decrements pending_inputs, and enqueues them when it reaches zero
/// (with bounds checks + slot-level RC).

/// E7/E9 shared same-frame branch eligibility (graph+frame-derivable part):
/// same-function branch, non-converter, no suspension/event sources, plain
/// target sg, plain/LoopBody caller, non-body, control-signal-free own nodes,
/// non-capturing gate. The pending-dependent bits (is_async, closure_val) and
/// same-frame eligibility stay at the call sites.
/// E7 outer-value snapshot: walks the frame chain (parent first, then root —
/// mirroring `get_value_by_global`) for the nearest frame whose slot for
/// `gid` is ready, and clones that value. None when unready everywhere.
fn snapshot_outer_value(frame: &Frame, gid: NodeId) -> Option<Value> {
    let mut tried_root = false;
    let mut f: *const Frame = frame as *const Frame;
    loop {
        let fr = unsafe { &*f };
        let local = gid.0.wrapping_sub(fr.node_offset) as usize;
        if local < fr.value_table.len() && fr.value_table.is_ready(local) {
            return Some(fr.value_table.get_value(local));
        }
        if !fr.parent_frame_ptr.is_null() {
            f = fr.parent_frame_ptr;
            continue;
        }
        if !tried_root && !fr.root_frame_ptr.is_null() {
            tried_root = true;
            f = fr.root_frame_ptr;
            continue;
        }
        return None;
    }
}

/// L3'': saved caller context for a same-frame callee execution. The callee
/// runs in THIS frame via the tail-call `switch_subgraph` machinery; when it
/// completes (Return signal OR queue exhaustion — expression bodies never
/// emit Return, the value sits in the return_node slot), the caller context
/// is restored and the value written to the call node — replacing the E1
/// child-frame launch (frame acquire + prepare + release).
pub(super) struct SavedCallCtx {
    pub subgraph_id: crate::ir::Ir::SubGraphId,
    pub node_offset: u32,
    pub value_table: crate::ir::Ir::ValueTable,
    pub pending_inputs: Vec<u16>,
    pub ready_queue: std::collections::VecDeque<crate::ir::Ir::NodeId>,
    pub control_signal: crate::ir::Ir::ControlSignal,
    pub suspend_state: crate::ir::Ir::SuspendState,
    pub suspend_event: Option<crate::ir::Ir::RuntimeEvent>,
    pub defer_stack: Vec<crate::ir::Ir::RuntimeDefer>,
    pub branch_relays: Vec<(crate::ir::Ir::NodeId, crate::ir::Ir::NodeId)>,
    pub linear_fresh: bool,
    pub hot_body: Option<(crate::ir::Ir::FrameId, Box<Frame>)>,
    pub cached_child_frame: Option<crate::ir::Ir::FrameId>,
    pub same_fn_prep_cache: Option<Box<(u32, Vec<u8>, Vec<u16>, Vec<crate::ir::Ir::NodeId>)>>,
    pub select_timers: Vec<(usize, crate::ir::Ir::TimerId)>,
    /// The caller's frame chain — restored verbatim (a LoopBody caller's
    /// outer-variable reads walk these; nulling them corrupts resolution).
    pub root_frame_ptr: *mut Frame,
    pub parent_frame_ptr: *mut Frame,
    pub call_node_local: crate::ir::Ir::NodeId,
}

/// L3'' scratch: reusable callee-side table allocations, parked across calls
/// (the pooled-frame equivalent — no per-call malloc/free for the switch).
pub(super) struct L3Scratch {
    pub table: crate::ir::Ir::ValueTable,
    pub pending: Vec<u16>,
    pub queue: std::collections::VecDeque<crate::ir::Ir::NodeId>,
}

/// L3'': pushes the caller context and switches the frame to the callee.
/// Everything `switch_subgraph` resets is either saved here or intentionally
/// kept (construct_cache: gid-keyed, valid across retargets — and RETAINED
/// across calls, unlike a pooled E1 child whose cache is cleared on reuse).
pub(super) fn enter_same_frame_callee(
    frame: &mut Frame,
    graph: &DataFlowGraph,
    target_sg: crate::ir::Ir::SubGraphId,
    args: &[crate::value::Value],
    call_node_local: crate::ir::Ir::NodeId,
    scratch: &mut Vec<L3Scratch>,
) -> SavedCallCtx {
    let sc = scratch.pop().unwrap_or(L3Scratch {
        table: crate::ir::Ir::ValueTable::new(),
        pending: Vec::new(),
        queue: std::collections::VecDeque::new(),
    });
    let ctx = SavedCallCtx {
        subgraph_id: frame.subgraph_id,
        node_offset: frame.node_offset,
        value_table: std::mem::replace(&mut frame.value_table, sc.table),
        pending_inputs: std::mem::replace(&mut frame.pending_inputs, sc.pending),
        ready_queue: std::mem::replace(&mut frame.ready_queue, sc.queue),
        control_signal: frame.control_signal.clone(),
        suspend_state: frame.suspend_state.clone(),
        suspend_event: frame.suspend_event.clone(),
        defer_stack: std::mem::take(&mut frame.defer_stack),
        branch_relays: std::mem::take(&mut frame.branch_relays),
        linear_fresh: frame.linear_fresh,
        hot_body: frame.hot_body.take(),
        cached_child_frame: frame.cached_child_frame.take(),
        same_fn_prep_cache: frame.same_fn_prep_cache.take(),
        select_timers: std::mem::take(&mut frame.select_timers),
        root_frame_ptr: frame.root_frame_ptr,
        parent_frame_ptr: frame.parent_frame_ptr,
        call_node_local,
    };
    switch_subgraph(frame, graph, target_sg, args);
    ctx
}

/// L3'': restores a saved caller context after the callee completed. The
/// return value must be extracted from the callee frame BEFORE this runs.
/// The callee-side allocations are parked back into the scratch for reuse
/// (bounded: v1 callees cannot nest, so the stack stays tiny).
pub(super) fn restore_caller_ctx(
    frame: &mut Frame,
    ctx: SavedCallCtx,
    scratch: &mut Vec<L3Scratch>,
) {
    frame.subgraph_id = ctx.subgraph_id;
    frame.node_offset = ctx.node_offset;
    if scratch.len() < 4 {
        let sc = L3Scratch {
            table: std::mem::replace(&mut frame.value_table, ctx.value_table),
            pending: std::mem::replace(&mut frame.pending_inputs, ctx.pending_inputs),
            queue: std::mem::replace(&mut frame.ready_queue, ctx.ready_queue),
        };
        scratch.push(sc);
    } else {
        frame.value_table = ctx.value_table;
        frame.pending_inputs = ctx.pending_inputs;
        frame.ready_queue = ctx.ready_queue;
    }
    frame.control_signal = ctx.control_signal;
    frame.suspend_state = ctx.suspend_state;
    frame.suspend_event = ctx.suspend_event;
    frame.defer_stack = ctx.defer_stack;
    frame.branch_relays = ctx.branch_relays;
    frame.linear_fresh = ctx.linear_fresh;
    frame.hot_body = ctx.hot_body;
    frame.cached_child_frame = ctx.cached_child_frame;
    frame.same_fn_prep_cache = ctx.same_fn_prep_cache;
    frame.select_timers = ctx.select_timers;
    frame.root_frame_ptr = ctx.root_frame_ptr;
    frame.parent_frame_ptr = ctx.parent_frame_ptr;
    frame.state = FrameState::Ready;
    frame.suspend_state = crate::ir::Ir::SuspendState::NotSuspended;
    frame.suspend_event = None;
}

pub(super) fn same_frame_branch_ok(
    graph: &DataFlowGraph,
    frame: &Frame,
    gate_gid: NodeId,
    target_sg: SubGraphId,
) -> bool {
    let tsg = &graph.subgraphs[target_sg.0 as usize];
    let caller_kind = graph.subgraphs[frame.subgraph_id.0 as usize].loop_kind;
    if tsg.converter_generated
        || tsg.has_suspend
        || !tsg.event_source_decls.is_empty()
        || tsg.loop_kind != crate::ir::Ir::LoopKind::None
        || !matches!(
            caller_kind,
            crate::ir::Ir::LoopKind::None | crate::ir::Ir::LoopKind::LoopBody
        )
        || tsg.function_id != graph.subgraphs[frame.subgraph_id.0 as usize].function_id
        || target_sg.0 == tsg.function_id
    {
        return false;
    }
    let capture = graph
        .gate_branches_at(gate_gid.0 as usize)
        .map(|gb| gb.capture)
        .unwrap_or(false);
    if capture {
        return false;
    }
    graph.branch_control_free[target_sg.0 as usize]
}

/// L3'': restores a caller context saved for same-frame callee execution.
pub(super) fn relay_branch_value(frame: &mut Frame, graph: &DataFlowGraph, local: NodeId) {
    let mut cur = local;
    loop {
        let Some(pos) = frame.branch_relays.iter().position(|(r, _)| *r == cur) else {
            return;
        };
        let (_, gate_local) = frame.branch_relays.swap_remove(pos);
        let offset = frame.node_offset;
        let gate_gid = NodeId(gate_local.0 + offset);
        let cc = graph.downstream_count(gate_gid.0 as usize);
        let v = frame.get_value(cur);
        frame.set_value(gate_local, v, cc);
        notify_downstream(frame, graph, gate_local, gate_gid, NodeId(offset));
        cur = gate_local;
    }
}

pub fn notify_downstream(
    frame: &mut Frame,
    graph: &DataFlowGraph,
    _producer_local: NodeId,
    producer_graph: NodeId,
    node_start: NodeId,
) {
    let downstreams: &[NodeId] = graph.downstream_slice(producer_graph.0 as usize);
    let pending_len = frame.pending_inputs.len();
    for &ds_graph_id in downstreams {
        let ds_local_id = NodeId(ds_graph_id.0.wrapping_sub(node_start.0));
        // Bounds check: skip cross-subgraph downstream.
        if ds_local_id.0 as usize >= pending_len {
            continue;
        }

        // Skip the PENDING_EXTERNAL sentinel (nested-subgraph nodes / EventSource nodes):
        // these nodes are driven by child frames or events and must not be decremented by the
        // parent frame's notify_downstream. Decrementing would corrode the sentinel
        // (65535 -> 65534); after 65535 such decrements it would hit zero and the nested node
        // would be erroneously pushed into the parent frame for execution.
        //
        // Only push_ready when pending decrements from >0 to 0.
        // A node with pending=0 has already been enqueued by prepare_frame_nodes' 0-input
        // enqueue; pushing again would cause it to be executed multiple times (e.g. a Gate node
        // re-triggering child-frame startup, child-frame return values overwriting each other, or
        // a Gate executing early and reading null when the condition value is not ready).
        let pending = frame.pending_inputs[ds_local_id.0 as usize];
        if pending > 0 && pending != PENDING_EXTERNAL {
            let new_pending = pending - 1;
            frame.pending_inputs[ds_local_id.0 as usize] = new_pending;
            if new_pending == 0 && !frame.value_table.is_ready(ds_local_id.0 as usize) {
                frame.push_ready(ds_local_id);
            }
        }
    }
}

/// Extracts the child frame's return value: prefers the Return value carried by control_signal,
/// otherwise reads the return_node value.
pub(super) fn extract_child_return(child: &Frame, graph: &DataFlowGraph) -> Value {
    match &child.control_signal {
        ControlSignal::Return(v) => v.clone(),
        ControlSignal::Break | ControlSignal::Continue => Value::VOID,
        ControlSignal::None => {
            let sg = &graph.subgraphs[child.subgraph_id.0 as usize];
            // child.node_offset: cross-function call = subgraph node_range.0;
            // same-function branch frame = parent function node_start (see
            // Frame.rs prepare_same_function_frame).
            // Use child.node_offset (the actual value) rather than sg.node_range.0 so both cases
            // are handled correctly.
            let return_local = NodeId(sg.return_node.0.wrapping_sub(child.node_offset));
            child.get_value(return_local)
        }
    }
}

// =========================================================================
// impl<S: LockStrategy> Engine<S> — scheduling core methods
// =========================================================================

impl<S: LockStrategy> Engine<S> {
    /// Native stack depth cap for E1 inline synchronous execution. Beyond it, calls fall back to
    /// the queue protocol (which has no native recursion), matching the legacy engine's ability
    /// to run arbitrarily deep recursion. Debug builds use unoptimized multi-KB stack frames, so
    /// the cap is lowered to stay well inside the 1MB Windows main-thread stack (measured: 256
    /// levels overflow in debug, pass in release).
    pub(super) const INLINE_MAX_DEPTH: u32 = if cfg!(debug_assertions) { 48 } else { 256 };

    /// Fairness slice budget: loop iterations before a frame yields back to
    /// the scheduler (amortized yield cost at 2^18 iterations ≈ 0).
    pub(super) const SLICE_ITERS: u64 = 1 << 18;

    /// Executes all ready nodes in the frame until the ready queue is empty or the frame suspends.
    ///
    /// `depth` = current inline-call nesting (E1). process_frame enters at 0; each inline
    /// synchronous child runs at depth+1.
    pub(super) fn run_frame_nodes(
        &self,
        frame: &mut Frame,
        fid: FrameId,
        queue: &QueueHandle<'_>,
        depth: u32,
    ) {
        let graph = frame.graph.clone();

        // L3'': stack of same-frame callee contexts. A leaf call pushes one;
        // its completion (Return or queue exhaustion) pops. Scoped to this
        // dispatch invocation — dropped when the frame finishes.
        let mut l3_saved: Vec<SavedCallCtx> = Vec::new();
        let mut l3_scratch: Vec<L3Scratch> = Vec::new();
        let mut iter_guard: u64 = 0;
        // Fairness slicing: after SLICE_ITERS loop iterations the frame
        // yields — state=Ready back to process_frame's requeue arm, giving
        // every OTHER runnable frame (async tasks, timers, channels) a turn.
        // The loop resumes exactly where it left off: the reset leaves the
        // condition tree re-armed and the gate re-fires on re-dispatch.
        // Amortized cost at 2^18 iterations is sub-nanosecond per iteration.
        let mut slice_iters: u64 = 0;
        loop {
            iter_guard += 1;
            if iter_guard > 500000 {
                // Over the limit: mark Failed to prevent process_frame from re-enqueuing and causing a
                // livelock. process_frame's Failed branch wakes the caller or returns NULL.
                // L3'': a same-frame callee hitting the guard must not fail the
                // CALLER's frame — restore and continue with a NULL result
                // (mirrors E1's Completed-or-Failed writeback).
                if let Some(ctx) = l3_saved.pop() {
                    let cc =
                        graph.downstream_count((ctx.call_node_local.0 + ctx.node_offset) as usize);
                    let call_local = ctx.call_node_local;
                    restore_caller_ctx(frame, ctx, &mut l3_scratch);
                    frame.set_value(call_local, crate::value::Value::NULL, cc);
                    notify_downstream(
                        frame,
                        &graph,
                        call_local,
                        NodeId(call_local.0 + frame.node_offset),
                        NodeId(frame.node_offset),
                    );
                    iter_guard = 0;
                    continue;
                }
                frame.state = FrameState::Failed;
                return;
            }
            // Check the control signal (return/break/continue already triggered).
            if !matches!(frame.control_signal, ControlSignal::None) {
                // L3'': a leaf callee's Return restores the caller context in
                // place and relays the value to the call node — no frame
                // completion, no scheduler round-trip. Cross-function returns
                // are data, not signals, so nothing propagates (same matrix as
                // finish_call_in_caller).
                // Only TAKE a Return: the take runs before the pattern match,
                // so an unguarded take would silently swallow Break/Continue
                // signals (observed: while-break loops forever).
                if matches!(frame.control_signal, ControlSignal::Return(_)) {
                    if let ControlSignal::Return(v) = std::mem::take(&mut frame.control_signal) {
                        if let Some(ctx) = l3_saved.pop() {
                            let cc = graph.downstream_count(
                                (ctx.call_node_local.0 + ctx.node_offset) as usize,
                            );
                            let call_local = ctx.call_node_local;
                            restore_caller_ctx(frame, ctx, &mut l3_scratch);
                            frame.set_value(call_local, v, cc);
                            notify_downstream(
                                frame,
                                &graph,
                                call_local,
                                NodeId(call_local.0 + frame.node_offset),
                                NodeId(frame.node_offset),
                            );
                            if !frame.branch_relays.is_empty() {
                                relay_branch_value(frame, &graph, call_local);
                            }
                            iter_guard = 0;
                            continue;
                        }
                        frame.control_signal = ControlSignal::Return(v);
                    }
                }
                break;
            }
            // Check whether the frame has been cancelled.
            if frame.state == FrameState::Cancelling {
                break;
            }
            // Check whether the frame has suspended.
            if frame.state == FrameState::Suspended {
                return;
            }

            // POP: pop a ready node (local id).
            let local_id = match frame.pop_ready() {
                Some(n) => n,
                None => {
                    // L3'': queue exhaustion inside a same-frame callee = its
                    // completion (expression bodies never emit Return; the
                    // value sits in the return_node slot). Extract, restore,
                    // relay to the call node.
                    if let Some(ctx) = l3_saved.pop() {
                        let ret = extract_child_return(frame, &graph);
                        let cc = graph
                            .downstream_count((ctx.call_node_local.0 + ctx.node_offset) as usize);
                        let call_local = ctx.call_node_local;
                        restore_caller_ctx(frame, ctx, &mut l3_scratch);
                        frame.set_value(call_local, ret, cc);
                        notify_downstream(
                            frame,
                            &graph,
                            call_local,
                            NodeId(call_local.0 + frame.node_offset),
                            NodeId(frame.node_offset),
                        );
                        if !frame.branch_relays.is_empty() {
                            relay_branch_value(frame, &graph, call_local);
                        }
                        continue;
                    }
                    break;
                }
            };

            let node_start = frame.node_offset;
            let graph_node_id = NodeId(local_id.0 + node_start);
            let node = graph.node(graph_node_id.0 as usize);
            frame.cache_node(graph_node_id, node);
            let ctx = EvalContext {
                node_start,
                graph: &graph,
            };

            // COMPUTE: uniformly invoke compute_fn, with no specialization checks.
            let result =
                (graph.compute_fns[node.compute_fn.0 as usize])(frame, graph_node_id, &ctx);

            // MATCH NodeResult: unified side-effect handling.
            match result {
                NodeResult::Value(v) => {
                    let cc = graph.downstream_count(graph_node_id.0 as usize);
                    frame.set_value(local_id, v, cc);
                    notify_downstream(frame, &graph, local_id, graph_node_id, NodeId(node_start));
                    // E7: a same-frame branch's return node just produced the arm
                    // value — relay it to the gate's slot (the dataflow equivalent
                    // of a child frame's completion writeback).
                    if !frame.branch_relays.is_empty() {
                        self.maybe_relay_branch(frame, local_id, &graph);
                    }
                }
                NodeResult::Batch(results) => {
                    for &(lid, ref v) in &results {
                        let gid = NodeId(lid.0 + node_start);
                        let cc = graph.downstream_count(gid.0 as usize);
                        frame.set_value(lid, v.clone(), cc);
                    }
                    for &(lid, _) in &results {
                        frame.ready_queue.retain(|n| *n != lid);
                    }
                    for &(lid, _) in &results {
                        let gid = NodeId(lid.0 + node_start);
                        notify_downstream(frame, &graph, lid, gid, NodeId(node_start));
                    }
                    if !frame.branch_relays.is_empty() {
                        for &(lid, _) in &results {
                            self.maybe_relay_branch(frame, lid, &graph);
                        }
                    }
                }
                NodeResult::Call(pending) => {
                    if pending.is_async {
                        // Async calls evaluate their arguments now but retain a
                        // cold task body. The first await creates and schedules
                        // the task frame.
                        let cancel_on_no_waiters = graph
                            .subgraphs
                            .get(pending.target_sg.0 as usize)
                            .is_some_and(|sg| sg.cancel_on_no_waiters);
                        let task = Value::ref_val(HeapObj::AsyncVal(AsyncHandle::cold(
                            pending.target_sg.0,
                            pending.args,
                            cancel_on_no_waiters,
                        )));
                        let local = pending.call_node_local;
                        let global = NodeId(local.0 + node_start);
                        frame.set_value(local, task, graph.downstream_count(global.0 as usize));
                        notify_downstream(frame, &graph, local, global, NodeId(node_start));
                        if !frame.branch_relays.is_empty() {
                            relay_branch_value(frame, &graph, local);
                        }
                        continue;
                    }
                    // Tail-call graph jump.
                    let graph_call_id = NodeId(pending.call_node_local.0 + frame.node_offset);
                    // Same-function branch-frame guard: when this frame IS an if/match branch
                    // (its value table lives in the parent function's layout — node_offset ≠ its
                    // own subgraph range — and its caller launch node is a Gate in that shared
                    // layout), a tail jump would swap the branch frame in place with the callee:
                    // the callee's completion then writes the Gate node directly as data and the
                    // branch's own CF_RETURN never runs — the branch's Return signal is lost and
                    // the function falls through to its tail expression (wrong result). Route
                    // such calls through the normal call path so the branch frame executes its
                    // Return node and propagates the signal properly.
                    let frame_is_branch = frame.node_offset
                        != graph.subgraphs[frame.subgraph_id.0 as usize]
                            .node_range
                            .0
                             .0;
                    // Only same-function branch frames share the caller's node_offset layout,
                    // so the caller launch node is only resolvable (and only relevant) there.
                    let branch_frame_tail = frame_is_branch
                        && frame
                            .caller
                            .map(|(_, cn)| {
                                graph.node((cn.0 + frame.node_offset) as usize).kind
                                    == NodeKind::Gate
                            })
                            .unwrap_or(false);
                    if graph.tail_call_flag(graph_call_id.0 as usize)
                        && !branch_frame_tail
                        && frame.defer_stack.is_empty()
                    {
                        let caller = frame.caller;
                        let propagate_to_parent = if let Some((caller_fid, call_node)) = caller {
                            let frames = self.frames.lock();
                            if let Some(caller_frame) = frames.get(&caller_fid) {
                                let caller_sg_id = caller_frame.subgraph_id;
                                let caller_loop_kind =
                                    graph.subgraphs[caller_sg_id.0 as usize].loop_kind;
                                let caller_has_caller = caller_frame.caller.is_some();
                                let caller_offset = caller_frame.node_offset;
                                let caller_graph_node = NodeId(call_node.0 + caller_offset);
                                let caller_is_gate =
                                    graph.node(caller_graph_node.0 as usize).kind == NodeKind::Gate;
                                caller_is_gate
                                    && caller_frame.defer_stack.is_empty()
                                    && caller_loop_kind != crate::ir::Ir::LoopKind::LoopBody
                                    && caller_has_caller
                            } else {
                                false
                            }
                        } else {
                            false
                        };

                        if propagate_to_parent {
                            let (caller_fid, _) = caller.unwrap();
                            let orig_caller = {
                                let mut frames = self.frames.lock();
                                frames.remove(&caller_fid).and_then(|cf| cf.caller)
                            };
                            {
                                let mut ew = self.event_waiters.lock();
                                for bucket in ew.values_mut() {
                                    bucket.retain(|f| *f != caller_fid);
                                }
                            }
                            self.pending_completions.lock().remove(&caller_fid);
                            frame.caller = orig_caller;
                            switch_subgraph(frame, &graph, pending.target_sg, &pending.args);
                        } else {
                            switch_subgraph(frame, &graph, pending.target_sg, &pending.args);
                        }
                        continue;
                    }

                    // E7 same-frame branch execution: a same-function branch (match
                    // arm / if arm / short-circuit RHS — no suspension points, no
                    // event sources, non-capturing gate) executes in the CALLER's
                    // frame instead of launching a child frame. The child-frame
                    // launch costs O(parent function) machinery per arm (acquire +
                    // full-table copy + prepare derivation — measured ~1.2µs per
                    // launch, ~6 launches per match_dispatch iteration); the
                    // same-frame launch is O(branch size). Nested gates inside the
                    // branch re-enter this arm and unfold cascades in-frame.
                    // Excluded: suspending/event branches (need real frames),
                    // capture gates (their Return signal must become the gate's
                    // value, not terminate this frame), LoopBody (E2 owns it), and
                    // async spawns.
                    // E7 same-frame branch execution (default on;
                    // the child-frame protocol remains below as the ineligible fallback).
                    // The outer-input snapshot at launch mirrors the child
                    // frame's launch-time copy — without it, branch reads of
                    // enclosing-frame values (loop condition chains) see slots
                    // the E6 boundary delta cleared.
                    if pending.closure_val.is_none() {
                        let gate_gid = NodeId(pending.call_node_local.0 + frame.node_offset);
                        if same_frame_branch_ok(&graph, frame, gate_gid, pending.target_sg) {
                            self.launch_same_frame_branch(
                                frame,
                                pending.call_node_local,
                                pending.target_sg,
                                &pending.args,
                            );
                            continue;
                        }
                    }

                    // Scalar-chain fast call: an eligible pure-leaf subgraph
                    // executes its compiled program in place — no child
                    // frame, no queue round-trip, no compute_fn dispatch.
                    // Bit-identical to the generic path (same arith kernels,
                    // same record construct/field-get semantics). Outer
                    // references (rare in leaves) read from THIS frame.
                    if pending.closure_val.is_none() {
                        // Leaf-call shape only: function-level plain sgs. A
                        // LoopBody/branch/loop target must go through its own
                        // completion protocol (E2 arm / branch relay) —
                        // executing its program here would bypass Continue/
                        // None handling and derail the loop.
                        let tsg = &graph.subgraphs[pending.target_sg.0 as usize];
                        if tsg.loop_kind == crate::ir::Ir::LoopKind::None
                            && tsg.loop_parent_sg.is_none()
                            && tsg.param_count as usize
                                <= pending.args.len().max(tsg.param_count as usize)
                        {
                            if let Some(prog) = graph.scalar_prog(pending.target_sg.0 as usize) {
                                let value = crate::pass::Scalarizer::run_scalar_prog(
                                    &prog,
                                    &pending.args,
                                    frame,
                                );
                                let node_start = frame.node_offset;
                                let graph_node_id = NodeId(pending.call_node_local.0 + node_start);
                                let consumer_count =
                                    graph.downstream_count(graph_node_id.0 as usize);
                                frame.set_value(pending.call_node_local, value, consumer_count);
                                notify_downstream(
                                    frame,
                                    &graph,
                                    pending.call_node_local,
                                    graph_node_id,
                                    NodeId(node_start),
                                );
                                if !frame.branch_relays.is_empty() {
                                    relay_branch_value(frame, &graph, pending.call_node_local);
                                }
                                continue;
                            }
                        }
                    }

                    // LoopBody invocation.
                    let target_loop_kind = graph.subgraphs[pending.target_sg.0 as usize].loop_kind;
                    let is_loop_body = target_loop_kind == crate::ir::Ir::LoopKind::LoopBody;
                    // E1: non-LoopBody synchronous calls run inline (frame built by
                    // start_subgraph_frame below, never registered in the frames map unless it
                    // suspends). Async spawns and depth-exceeded calls keep the queue protocol.
                    let inline_sync = !is_loop_body && depth < Self::INLINE_MAX_DEPTH;
                    if is_loop_body
                        && !graph.subgraphs[pending.target_sg.0 as usize].has_suspend
                        && depth < Self::INLINE_MAX_DEPTH
                    {
                        // E2 loop hot path: drive the body on the current stack, iteration after
                        // iteration, without queue round-trips. Eligibility: body sg has no
                        // suspension point (a suspending body falls back to the queue protocol —
                        // the cached_child_frame mechanism then owns it) and inline depth headroom.
                        // Semantics mirror complete_and_wake_caller's LoopBody arms exactly:
                        // Break/Return exit (+ Bug G defer drain), TailRec base case on None,
                        // Continue/None reset via reset_loop_iteration.
                        let (body_fid, mut body) = if let Some((bfid, b)) = frame.hot_body.take() {
                            (bfid, b)
                        } else if let Some(bfid) = frame.cached_child_frame {
                            match self.frames.lock().remove(&bfid) {
                                Some(b) => (bfid, b),
                                None => self.start_subgraph_frame(
                                    fid,
                                    pending.call_node_local,
                                    pending.target_sg,
                                    &pending.args,
                                    frame,
                                    pending.closure_val.clone(),
                                ),
                            }
                        } else {
                            self.start_subgraph_frame(
                                fid,
                                pending.call_node_local,
                                pending.target_sg,
                                &pending.args,
                                frame,
                                pending.closure_val.clone(),
                            )
                        };

                        // Per-iteration argument injection + chain wiring (same as the map-reuse
                        // path: values set, notify_downstream, Bug #100 in-hand parent pointers).
                        {
                            let target_sg = &graph.subgraphs[pending.target_sg.0 as usize];
                            let param_count = target_sg.param_count as usize;
                            let parent_start = body.node_offset;
                            let branch_start = target_sg.node_range.0 .0;
                            let param_local_offset =
                                (branch_start.wrapping_sub(parent_start)) as usize;
                            for (i, arg) in pending.args.iter().enumerate().take(param_count) {
                                let local_id = NodeId((param_local_offset + i) as u32);
                                let gid = (branch_start as usize) + i;
                                let global_id = NodeId(gid as u32);
                                let consumer_count = graph.downstream_count(gid);
                                body.set_value(local_id, arg.clone(), consumer_count);
                                notify_downstream(
                                    &mut body,
                                    &graph,
                                    local_id,
                                    global_id,
                                    NodeId(parent_start),
                                );
                            }
                            body.caller = Some((fid, pending.call_node_local));
                            {
                                let parent_ptr = frame as *const Frame as *mut Frame;
                                body.parent_frame_ptr = parent_ptr;
                                body.root_frame_ptr = if !frame.root_frame_ptr.is_null() {
                                    frame.root_frame_ptr
                                } else {
                                    parent_ptr
                                };
                            }
                            body.state = FrameState::Ready;
                        }

                        // Scalar-chain fast body: a LoopBody sg whose entire
                        // body scalarizes (records included) executes as a
                        // compiled program — zero frame dispatch this
                        // iteration. Gated to carry-free loops: phi carries
                        // stash from the body frame's slot mirrors, which the
                        // program path never populates. Outer references
                        // (loop-carried cells, enclosing locals) read from
                        // the loop frame; heap cells are the transport.
                        let scalar_body =
                            graph.scalar_prog(pending.target_sg.0 as usize).filter(|_| {
                                graph.subgraphs[frame.subgraph_id.0 as usize]
                                    .reset_plan
                                    .as_ref()
                                    .map_or(true, |p| {
                                        p.carries_value.is_empty() && p.carries_cell.is_empty()
                                    })
                            });
                        if let Some(prog) = scalar_body {
                            let simd_plan = graph
                                .simd_maps
                                .get(frame.subgraph_id.0 as usize)
                                .and_then(|p| p.clone());
                            if let Some(plan) = simd_plan {
                                let co0: Vec<crate::value::Value> = graph
                                    .cond_prog(frame.subgraph_id.0 as usize)
                                    .map(|cp| {
                                        cp.outer_gids
                                            .iter()
                                            .map(|&g| frame.get_value_by_global(NodeId(g)))
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let bo0: Vec<crate::value::Value> = prog
                                    .outer_gids
                                    .iter()
                                    .map(|&g| frame.get_value_by_global(NodeId(g)))
                                    .collect();
                                let cprog0 = graph.cond_prog(frame.subgraph_id.0 as usize).unwrap();
                                if crate::pass::Scalarizer::run_simd_map(
                                    &plan, &prog, &cprog0, &co0, &bo0,
                                ) {
                                    body.control_signal = ControlSignal::None;
                                    body.state = FrameState::Ready;
                                    self.reset_loop_iteration(frame, fid, &mut body);
                                    frame.hot_body = Some((body_fid, body));
                                    iter_guard = 0;
                                    continue;
                                }
                            }
                            if let Some(cprog) = graph.cond_prog(frame.subgraph_id.0 as usize) {
                                // Tight-loop driver: body program + condition
                                // program per iteration — no per-iteration
                                // reset, no node dispatch, no gate relaunch.
                                // Exits into the regular machinery: one final
                                // reset, the condition tree re-evaluates for
                                // real, the gate takes the exit branch.
                                let mut body_exports = Vec::with_capacity(prog.exports.len());
                                let mut condition_exports = Vec::with_capacity(cprog.exports.len());
                                let mut scalar_temps = Vec::with_capacity(
                                    prog.temp_capacity().max(cprog.temp_capacity()),
                                );
                                loop {
                                    slice_iters += 1;
                                    if slice_iters >= Self::SLICE_ITERS {
                                        // Yield mid-loop: the loop state lives in heap
                                        // cells + the while frame's slots — both survive
                                        // the requeue; the reset re-arms the condition
                                        // and the gate re-fires on the next dispatch.
                                        body.control_signal = ControlSignal::None;
                                        body.state = FrameState::Ready;
                                        self.reset_loop_iteration(frame, fid, &mut body);
                                        frame.hot_body = Some((body_fid, body));
                                        frame.state = FrameState::Ready;
                                        return;
                                    }
                                    // Outer values are RE-READ every iteration: the
                                    // optimizer rewrites loop-carried state into
                                    // mutable slots OUTSIDE the body sg — a read-once
                                    // cache would pin the initial value forever.
                                    crate::pass::Scalarizer::run_scalar_prog_ex_with_temps(
                                        &prog,
                                        &pending.args,
                                        frame,
                                        &[],
                                        Some(&mut body_exports),
                                        &mut scalar_temps,
                                    );
                                    // Write the body's exported values back into
                                    // the LOOP FRAME's slots: optimizer-rotated
                                    // loops park the phi in an enclosing-frame
                                    // slot that BOTH the body (as an outer
                                    // read) and the condition consume — without
                                    // the write-back every iteration would read
                                    // the initial value and never terminate.
                                    {
                                        let bns = graph.subgraphs[pending.target_sg.0 as usize]
                                            .node_range
                                            .0
                                             .0;
                                        let foff = frame.node_offset;
                                        for (i, &(bl, _op)) in prog.exports.iter().enumerate() {
                                            let Some(v) = body_exports.get(i) else {
                                                continue;
                                            };
                                            let gid = bns + bl;
                                            let local = gid.wrapping_sub(foff);
                                            if (local as usize) < frame.value_table.len() {
                                                let cc = graph.downstream_count(gid as usize);
                                                frame.set_value(NodeId(local), v.clone(), cc);
                                            }
                                        }
                                    }
                                    let more =
                                        crate::pass::Scalarizer::run_scalar_prog_ex_with_temps(
                                            &cprog,
                                            &[],
                                            frame,
                                            &body_exports,
                                            Some(&mut condition_exports),
                                            &mut scalar_temps,
                                        );
                                    // Write the condition's tree-node slots back
                                    // (the body's next outer re-read consumes
                                    // them — e.g. the loop counter deref).
                                    {
                                        let wns = graph.subgraphs[frame.subgraph_id.0 as usize]
                                            .node_range
                                            .0
                                             .0;
                                        let foff = frame.node_offset;
                                        for (i, &(cslot, _op)) in cprog.exports.iter().enumerate() {
                                            let Some(v) = condition_exports.get(i) else {
                                                continue;
                                            };
                                            let gid = wns + cslot;
                                            let local = gid.wrapping_sub(foff);
                                            if (local as usize) < frame.value_table.len() {
                                                let cc = graph.downstream_count(gid as usize);
                                                frame.set_value(NodeId(local), v.clone(), cc);
                                            }
                                        }
                                    }
                                    let continue_loop = more.as_bool();
                                    drop(more);
                                    // Release each iteration's values in scope-drop order
                                    // while retaining the buffers' allocations for reuse.
                                    condition_exports.clear();
                                    body_exports.clear();
                                    if !continue_loop {
                                        break;
                                    }
                                }
                                body.control_signal = ControlSignal::None;
                                body.state = FrameState::Ready;
                                self.reset_loop_iteration(frame, fid, &mut body);
                                frame.hot_body = Some((body_fid, body));
                                iter_guard = 0;
                                continue;
                            }
                            let _ = crate::pass::Scalarizer::run_scalar_prog(
                                &prog,
                                &pending.args,
                                frame,
                            );
                            body.control_signal = ControlSignal::None;
                            body.state = FrameState::Ready;
                        } else {
                            self.run_frame_dispatch(&mut body, body_fid, queue, depth + 1);
                        }

                        if body.state == FrameState::Cancelled {
                            self.release_frame(body);
                            frame.cached_child_frame = None;
                            frame.state = FrameState::Cancelling;
                            break;
                        }
                        if body.state == FrameState::Suspended {
                            // Body awaits/selects: hand it to the queue protocol (legacy
                            // suspend), where its completion re-enters
                            // complete_and_wake_caller's LoopBody handling.
                            self.frames.lock().insert(body_fid, body);
                            frame.cached_child_frame = Some(body_fid);
                            // The body already registered its wake source. A
                            // second queue entry can run the same cached frame
                            // again after the next iteration has been prepared.
                            self.event_waiters
                                .lock()
                                .entry(RuntimeEvent::SubgraphComplete(body_fid))
                                .or_default()
                                .push(fid);
                            frame.state = FrameState::Suspended;
                            frame.suspend_state = SuspendState::WaitingSubgraph(body_fid);
                            frame.suspend_event = Some(RuntimeEvent::SubgraphComplete(body_fid));
                            return;
                        }

                        match body.control_signal.clone() {
                            ControlSignal::Break | ControlSignal::Return(_) => {
                                let signal = body.control_signal.clone();
                                frame.cached_child_frame = None;
                                frame.control_signal = signal.clone();
                                // finish_frame drains loop defers, including suspended cleanup.
                                self.release_frame(body);
                                // control_signal set: the outer loop breaks and the defer tail
                                // runs; upstream propagation happens through the frame's own
                                // completion path.
                                continue;
                            }
                            ControlSignal::Continue => {
                                self.reset_loop_iteration(frame, fid, &mut body);
                                frame.hot_body = Some((body_fid, body));
                                // A finished body iteration is provable progress, not a
                                // livelock: reset the node-pop guard (long loops legitimately
                                // exceed 500k pops inside one run_frame_nodes invocation).
                                iter_guard = 0;
                                slice_iters += 1;
                                if slice_iters >= Self::SLICE_ITERS {
                                    frame.state = FrameState::Ready;
                                    return;
                                }
                                continue;
                            }
                            ControlSignal::None => {
                                let loop_kind =
                                    graph.subgraphs[frame.subgraph_id.0 as usize].loop_kind;
                                if loop_kind == crate::ir::Ir::LoopKind::TailRec {
                                    // TailRec base case: the body's return value is the
                                    // loop's result.
                                    let return_value = extract_child_return(&body, &graph);
                                    frame.cached_child_frame = None;
                                    frame.control_signal = ControlSignal::Return(return_value);
                                    self.release_frame(body);
                                    continue;
                                }
                                self.reset_loop_iteration(frame, fid, &mut body);
                                frame.hot_body = Some((body_fid, body));
                                iter_guard = 0;
                                slice_iters += 1;
                                if slice_iters >= Self::SLICE_ITERS {
                                    frame.state = FrameState::Ready;
                                    return;
                                }
                                continue;
                            }
                        }
                    }

                    let child_fid = if is_loop_body {
                        if let Some(bfid) = frame.cached_child_frame {
                            let target_sg = &graph.subgraphs[pending.target_sg.0 as usize];
                            let param_count = target_sg.param_count as usize;
                            let mut body_frame = self.frames.lock().remove(&bfid);
                            if let Some(bf) = body_frame.as_mut() {
                                let parent_start = bf.node_offset;
                                let branch_start = target_sg.node_range.0 .0;
                                let param_local_offset =
                                    (branch_start.wrapping_sub(parent_start)) as usize;
                                for (i, arg) in pending.args.iter().enumerate().take(param_count) {
                                    let local_id = NodeId((param_local_offset + i) as u32);
                                    let gid = (branch_start as usize) + i;
                                    let global_id = NodeId(gid as u32);
                                    let consumer_count = graph.downstream_count(gid);
                                    bf.set_value(local_id, arg.clone(), consumer_count);
                                    // Do not push_ready: the parameter value is already set;
                                    // notify_downstream propagates it downstream.
                                    notify_downstream(
                                        bf,
                                        &graph,
                                        local_id,
                                        global_id,
                                        NodeId(parent_start),
                                    );
                                }
                                bf.caller = Some((fid, pending.call_node_local));
                                // Bug #100: keep the frame chain connected on reuse.
                                // Nulling parent_frame_ptr here orphaned the body's
                                // WriteBacks (setup_frame_chain cannot restore them:
                                // the caller is mid-processing, absent from the map),
                                // so loop-variable updates never reached the loop frame
                                // and the condition re-read a stale snapshot forever.
                                // Box addresses are stable across remove/insert (see
                                // process_frame), so the in-hand frame pointer is safe.
                                {
                                    let parent_ptr = frame as *const Frame as *mut Frame;
                                    bf.parent_frame_ptr = parent_ptr;
                                    bf.root_frame_ptr = if !frame.root_frame_ptr.is_null() {
                                        frame.root_frame_ptr
                                    } else {
                                        parent_ptr
                                    };
                                }
                                bf.state = FrameState::Ready;
                            }
                            if let Some(bf) = body_frame {
                                self.frames.lock().insert(bfid, bf);
                            }
                            bfid
                        } else {
                            let bfid = self.start_subgraph(
                                fid,
                                pending.call_node_local,
                                pending.target_sg,
                                &pending.args,
                                frame,
                                pending.closure_val.clone(),
                            );
                            frame.cached_child_frame = Some(bfid);
                            bfid
                        }
                    } else if inline_sync {
                        // Placeholder: the inline path below builds the frame itself (without a
                        // frames-map insert). This arm must not be reachable for is_async.
                        FrameId(u32::MAX)
                    } else {
                        self.start_subgraph(
                            fid,
                            pending.call_node_local,
                            pending.target_sg,
                            &pending.args,
                            frame,
                            pending.closure_val.clone(),
                        )
                    };

                    if inline_sync
                        && pending.closure_val.is_none()
                        && graph.callee_same_frame(pending.target_sg.0 as usize)
                    {
                        // L3'': leaf straight-line callee — execute it in THIS
                        // frame (context swap via the tail-call switch machine)
                        // instead of a child-frame launch. Completion is
                        // intercepted at the Return signal or queue exhaustion.
                        l3_saved.push(enter_same_frame_callee(
                            frame,
                            &graph,
                            pending.target_sg,
                            &pending.args,
                            pending.call_node_local,
                            &mut l3_scratch,
                        ));
                        // Linear-planned callee: run its plan to completion
                        // right here (the E9 fast path the pooled E1 child
                        // gets); completion then lands in the interceptors
                        // (Return at loop top / queue-exhaustion at pop). A
                        // Bailed plan simply falls back to the queue loop.
                        if let Some(bplan) = graph.linear_plan(pending.target_sg.0 as usize) {
                            if !bplan.is_empty() {
                                // switch_subgraph seeded this callee's queue.
                                // The plan consumes those nodes directly. Leaving
                                // seeds behind would execute effects (e.g. spawn
                                // and join) twice when the queue loop resumes.
                                frame.ready_queue.clear();
                                match self.exec_plan(frame, fid, queue, depth, bplan, &graph) {
                                    PlanFlow::Done => frame.ready_queue.clear(),
                                    PlanFlow::Bailed => rebuild_linear_bailout(frame, &graph),
                                }
                            }
                        }
                        continue;
                    } else if inline_sync {
                        // E1: inline synchronous execution. The child frame runs to completion on
                        // the current stack — no frames-map insert, no queue round-trip, the caller
                        // never suspends. On any suspend (await/select/defer-waiter) the exact
                        // legacy queue protocol is re-established below (child registered + caller
                        // suspended on SubgraphComplete), so every wakeup path keeps working.
                        let (child_fid, mut child) = self.start_subgraph_frame(
                            fid,
                            pending.call_node_local,
                            pending.target_sg,
                            &pending.args,
                            frame,
                            pending.closure_val.clone(),
                        );
                        self.run_frame_dispatch(&mut child, child_fid, queue, depth + 1);
                        if child.state == FrameState::Cancelled {
                            self.release_frame(child);
                            frame.state = FrameState::Cancelling;
                            break;
                        }
                        if child.state == FrameState::Ready {
                            // Fairness slice yield (SLICE_ITERS): the child's
                            // loop yielded mid-flight. Requeue it and suspend
                            // the caller on its completion — exactly the
                            // suspend fallback protocol minus the event
                            // registration on the child (the queue push IS the
                            // wakeup).
                            self.frames.lock().insert(child_fid, child);
                            queue.push(child_fid);
                            self.event_waiters
                                .lock()
                                .entry(RuntimeEvent::SubgraphComplete(child_fid))
                                .or_default()
                                .push(fid);
                            frame.state = FrameState::Suspended;
                            frame.suspend_state = SuspendState::WaitingSubgraph(child_fid);
                            frame.suspend_event = Some(RuntimeEvent::SubgraphComplete(child_fid));
                            return;
                        }
                        if child.state == FrameState::Suspended {
                            // This child is waiting for a registered event.
                            // Only its wake source may put it back on the queue.
                            self.frames.lock().insert(child_fid, child);
                            self.event_waiters
                                .lock()
                                .entry(RuntimeEvent::SubgraphComplete(child_fid))
                                .or_default()
                                .push(fid);
                            frame.state = FrameState::Suspended;
                            frame.suspend_state = SuspendState::WaitingSubgraph(child_fid);
                            frame.suspend_event = Some(RuntimeEvent::SubgraphComplete(child_fid));
                            return;
                        }
                        // Completed or Failed: write the result back into the caller (return
                        // value, signal propagation, downstream notify) and keep executing it.
                        super::Subgraph::finish_call_in_caller(
                            frame,
                            pending.call_node_local,
                            &child,
                            &graph,
                        );
                        self.release_frame(child);
                        continue;
                    } else {
                        queue.push(child_fid);
                        self.event_waiters
                            .lock()
                            .entry(RuntimeEvent::SubgraphComplete(child_fid))
                            .or_default()
                            .push(fid);
                        frame.state = FrameState::Suspended;
                        frame.suspend_state = SuspendState::WaitingSubgraph(child_fid);
                        frame.suspend_event = Some(RuntimeEvent::SubgraphComplete(child_fid));
                        return;
                    }
                }
                NodeResult::Await(pending) => {
                    let local = pending.await_node_local;
                    match self.resolve_check_and_register_await(&pending, fid, queue) {
                        AwaitOutcome::Ready(value) => {
                            let global = NodeId(local.0 + frame.node_offset);
                            frame.set_value(
                                local,
                                value,
                                graph.downstream_count(global.0 as usize),
                            );
                            notify_downstream(
                                frame,
                                &graph,
                                local,
                                global,
                                NodeId(frame.node_offset),
                            );
                            if !frame.branch_relays.is_empty() {
                                relay_branch_value(frame, &graph, local);
                            }
                        }
                        AwaitOutcome::Waiting(event) => {
                            frame.state = FrameState::Suspended;
                            frame.suspend_state = SuspendState::WaitingEvent(local);
                            frame.suspend_event = Some(event);
                            return;
                        }
                        AwaitOutcome::Cancelled => {
                            frame.state = FrameState::Cancelling;
                            break;
                        }
                    }
                }
                NodeResult::Cancel(async_id) => {
                    let root = FrameId(async_id.0);
                    let first_request = self.async_join_runtime.lock().begin_cancel(root);
                    if first_request && self.cancel_frame(root, queue) {
                        // The target is the stack currently executing this node.
                        frame.state = FrameState::Cancelling;
                        break;
                    }
                    let consumer_count = graph.downstream_count(graph_node_id.0 as usize);
                    frame.set_value(local_id, Value::VOID, consumer_count);
                    notify_downstream(frame, &graph, local_id, graph_node_id, NodeId(node_start));
                }
                NodeResult::SelectWait(gate_local) => {
                    let info = graph
                        .select_info_at(graph_node_id.0 as usize)
                        .expect("select gate without branch metadata");
                    match self.poll_select(frame, &info) {
                        Some((sg_id, message)) => {
                            let child = self.start_subgraph(
                                fid,
                                gate_local,
                                sg_id,
                                message.as_slice(),
                                frame,
                                None,
                            );
                            queue.push(child);
                            let event = RuntimeEvent::SubgraphComplete(child);
                            self.event_waiters
                                .lock()
                                .entry(event)
                                .or_default()
                                .push(fid);
                            frame.suspend_state = SuspendState::WaitingSubgraph(child);
                            frame.suspend_event = Some(event);
                        }
                        None => {
                            frame.suspend_state = SuspendState::WaitingEvent(gate_local);
                            frame.suspend_event = None;
                        }
                    }
                    frame.state = FrameState::Suspended;
                    return;
                }
                NodeResult::Return(v) => {
                    // L3'': a same-frame callee's explicit return completes
                    // the call in place — restore the caller and relay the
                    // value. MUST live here: the loop-top signal check never
                    // runs after this arm (it breaks the loop), so a stacked
                    // context would strand and the caller state be lost.
                    if let Some(ctx) = l3_saved.pop() {
                        let cc = graph
                            .downstream_count((ctx.call_node_local.0 + ctx.node_offset) as usize);
                        let call_local = ctx.call_node_local;
                        restore_caller_ctx(frame, ctx, &mut l3_scratch);
                        frame.set_value(call_local, v, cc);
                        notify_downstream(
                            frame,
                            &graph,
                            call_local,
                            NodeId(call_local.0 + frame.node_offset),
                            NodeId(frame.node_offset),
                        );
                        if !frame.branch_relays.is_empty() {
                            relay_branch_value(frame, &graph, call_local);
                        }
                        iter_guard = 0;
                        continue;
                    }
                    frame.control_signal = ControlSignal::Return(v);
                    break;
                }
                NodeResult::Break => {
                    frame.control_signal = ControlSignal::Break;
                    break;
                }
                NodeResult::Continue => {
                    frame.control_signal = ControlSignal::Continue;
                    break;
                }
            }
        }

        self.finish_frame(frame, queue, depth);
    }

    /// Pop only registered defers, in reverse order. A suspended cleanup
    /// keeps its parent alive and resumes here, never in the function body.
    fn finish_frame(&self, frame: &mut Frame, queue: &QueueHandle<'_>, depth: u32) {
        if frame.state == FrameState::Suspended {
            return;
        }
        let mut cancelled = frame.state == FrameState::Cancelling
            || matches!(
                frame.suspend_state,
                SuspendState::WaitingDefer {
                    cancelled: true,
                    ..
                }
            );
        frame.suspend_state = SuspendState::NotSuspended;
        // Awaiting a cancelled task can enter cleanup without an explicit
        // cancel request. Make reentrant cancellation idempotent here too.
        if cancelled && frame.caller.is_none() && !frame.defer_stack.is_empty() {
            self.async_join_runtime.lock().begin_cancel(frame.id);
        }
        while let Some(entry) = frame.defer_stack.pop() {
            let mut body = self.init_defer_frame(entry, frame);
            let id = body.id;
            self.run_frame_nodes(&mut body, id, queue, depth + 1);
            match body.state {
                FrameState::Ready | FrameState::Suspended => {
                    if body.state == FrameState::Ready {
                        queue.push(id);
                    }
                    self.frames.lock().insert(id, body);
                    frame.state = FrameState::Suspended;
                    frame.suspend_state = SuspendState::WaitingDefer {
                        child: id,
                        cancelled,
                    };
                    frame.suspend_event = None;
                    return;
                }
                FrameState::Completed => {}
                _ => cancelled = true,
            }
            self.release_frame(body);
        }
        frame.state = if cancelled {
            FrameState::Cancelled
        } else {
            FrameState::Completed
        };
    }

    /// E5 dispatch: fresh frames with a linearized plan run linearly (no readiness machinery);
    /// everything else runs through the dataflow engine. `linear_fresh` is one-shot.
    pub(super) fn run_frame_dispatch(
        &self,
        frame: &mut Frame,
        fid: FrameId,
        queue: &QueueHandle<'_>,
        depth: u32,
    ) {
        if frame.linear_fresh {
            frame.linear_fresh = false;
            if let Some(plan) = self.graph.linear_plan(frame.subgraph_id.0 as usize) {
                if !plan.is_empty() {
                    self.run_linear(frame, fid, plan, queue, depth);
                    return;
                }
            }
        }
        self.run_frame_nodes(frame, fid, queue, depth);
    }

    /// E5 linear runner: executes the sg's own nodes in precomputed topological order —
    /// no pending_inputs countdown, no ready queue, no notify_downstream (values live until
    /// frame end, the documented frame-level fallback semantics). Launch nodes (Gate/Call/
    /// Await/EventSource — is_launch_kind) bail to the dataflow engine, which rebuilds the
    /// readiness state for the remaining nodes and continues seamlessly.
    fn run_linear(
        &self,
        frame: &mut Frame,
        fid: FrameId,
        plan: &[NodeId],
        queue: &QueueHandle<'_>,
        depth: u32,
    ) {
        let graph = frame.graph.clone();

        // The frame's ready queue holds prepare-time seeds (and E2 arg-injection
        // pushes) for OWN nodes — all of which the plan itself runs. They must
        // not survive into the post-gate drain: a stale seed re-executes its
        // node, whose notify can re-arm (and re-fire) an already-executed gate
        // — double same-frame launches and mid-read slot clears.
        frame.ready_queue.clear();

        match self.exec_plan(frame, fid, queue, depth, plan, &graph) {
            PlanFlow::Done => {
                self.finish_frame(frame, queue, depth);
            }
            PlanFlow::Bailed => {
                rebuild_linear_bailout(frame, &graph);
                self.run_frame_nodes(frame, fid, queue, depth);
            }
        }
    }

    /// E9 recursive segmented-linear executor: runs plan nodes directly (no
    /// queue, no pending countdown, no notify). At a Gate, launches the taken
    /// branch same-frame and executes the BRANCH's own linear plan the same
    /// way (recursion); branches without a plan fall back to the queue-based
    /// drain. Relay check on every value produced: a branch's return node
    /// fires its (ret → gate) relay inline.
    fn exec_plan(
        &self,
        frame: &mut Frame,
        fid: FrameId,
        queue: &QueueHandle<'_>,
        depth: u32,
        plan: &[NodeId],
        graph: &DataFlowGraph,
    ) -> PlanFlow {
        let node_start = frame.node_offset;
        for &gid in plan {
            if !matches!(frame.control_signal, ControlSignal::None) {
                return PlanFlow::Done;
            }
            if frame.state == FrameState::Cancelling || frame.state == FrameState::Suspended {
                return PlanFlow::Done;
            }
            let local = NodeId(gid.0.wrapping_sub(node_start));
            if frame.value_table.is_ready(local.0 as usize) {
                continue;
            }
            let node = graph.node(gid.0 as usize);
            frame.cache_node(gid, node);
            let ctx = EvalContext { node_start, graph };
            let result = (graph.compute_fns[node.compute_fn.0 as usize])(frame, gid, &ctx);
            match result {
                NodeResult::Value(v) => {
                    let cc = graph.downstream_count(gid.0 as usize);
                    frame.set_value(local, v, cc);
                    if !frame.branch_relays.is_empty() {
                        self.maybe_relay_branch(frame, local, graph);
                    }
                }
                NodeResult::Batch(results) => {
                    for &(lid, ref v) in &results {
                        let g2 = lid.0 + node_start;
                        let cc = graph.downstream_count(g2 as usize);
                        frame.set_value(lid, v.clone(), cc);
                    }
                    if !frame.branch_relays.is_empty() {
                        for &(lid, _) in &results {
                            self.maybe_relay_branch(frame, lid, graph);
                        }
                    }
                }
                NodeResult::Return(v) => {
                    frame.control_signal = ControlSignal::Return(v);
                    return PlanFlow::Done;
                }
                NodeResult::Break => {
                    frame.control_signal = ControlSignal::Break;
                    return PlanFlow::Done;
                }
                NodeResult::Continue => {
                    frame.control_signal = ControlSignal::Continue;
                    return PlanFlow::Done;
                }
                NodeResult::Call(pending) => {
                    // E9 segmented-linear: a Gate at its topo position. The plan
                    // verifier guaranteed same-frame eligibility statically; the
                    // runtime re-check is defense in depth.
                    let gate_gid = NodeId(pending.call_node_local.0 + node_start);
                    if !pending.is_async
                        && pending.closure_val.is_none()
                        && same_frame_branch_ok(graph, frame, gate_gid, pending.target_sg)
                    {
                        self.launch_same_frame_branch(
                            frame,
                            pending.call_node_local,
                            pending.target_sg,
                            &pending.args,
                        );
                        // Branch's own linear plan → direct recursive execution;
                        // otherwise the queue-based drain (arms with Calls etc.).
                        if let Some(bplan) = graph.linear_plan(pending.target_sg.0 as usize) {
                            if !bplan.is_empty() {
                                match self.exec_plan(frame, fid, queue, depth, bplan, graph) {
                                    PlanFlow::Done => {}
                                    PlanFlow::Bailed => return PlanFlow::Bailed,
                                }
                            }
                        } else {
                            let (ibs, ibe) =
                                graph.subgraphs[pending.target_sg.0 as usize].node_range;
                            if !self.drain_same_frame(frame, graph, (ibs.0, ibe.0)) {
                                return PlanFlow::Bailed;
                            }
                        }
                        continue;
                    }
                    return PlanFlow::Bailed;
                }
                _ => {
                    // Engine-needing result (Await/Cancel/SelectWait):
                    // bail — the dataflow engine re-drives it.
                    return PlanFlow::Bailed;
                }
            }
        }
        PlanFlow::Done
    }

    /// E9 drain: executes the same-frame-injected subtree (branch seeds, plus
    /// anything further launched from it — nested gates recurse through
    /// `launch_same_frame_branch`) until this frame's ready queue is empty.
    /// Returns false when the remainder needs the dataflow driver (a Call that
    /// is not same-frame eligible — cross-function calls, suspends, capture
    /// shapes): the caller bails via rebuild_linear_bailout.
    ///
    /// A scoped re-implementation of run_frame_nodes' steady-state loop minus
    /// suspension bookkeeping; control signals (arm return/break/continue)
    /// stop the drain and propagate to the plan loop / frame.
    fn drain_same_frame(
        &self,
        frame: &mut Frame,
        graph: &DataFlowGraph,
        initial_range: (u32, u32),
    ) -> bool {
        let node_start = frame.node_offset;
        // Range filter: linear-frame pending accounting is NOT consistent (the
        // plan sets values silently; notifies from launched branches decrement
        // stale pendings), so a notify can spuriously arm a PLAN node and push
        // it. Executing it here (before its real inputs are ready) reads
        // garbage. Only nodes INSIDE same-frame-launched branch ranges belong
        // to the drain; everything else is deferred (re-queued untouched —
        // the plan runs plan nodes; stale entries die at frame end).
        let mut ranges: Vec<(u32, u32)> = vec![initial_range];
        let mut deferred: Vec<NodeId> = Vec::new();
        while let Some(local) = frame.pop_ready() {
            if !matches!(frame.control_signal, ControlSignal::None) {
                break;
            }
            if frame.state == FrameState::Cancelling || frame.state == FrameState::Suspended {
                break;
            }
            let gid = NodeId(local.0 + node_start);
            if !ranges.iter().any(|&(a, b)| gid.0 >= a && gid.0 < b) {
                deferred.push(local);
                continue;
            }
            let node = graph.node(gid.0 as usize);
            frame.cache_node(gid, node);
            let ctx = EvalContext { node_start, graph };
            let result = (graph.compute_fns[node.compute_fn.0 as usize])(frame, gid, &ctx);
            match result {
                NodeResult::Value(v) => {
                    let cc = graph.downstream_count(gid.0 as usize);
                    frame.set_value(local, v, cc);
                    notify_downstream(frame, graph, local, gid, NodeId(node_start));
                    if !frame.branch_relays.is_empty() {
                        self.maybe_relay_branch(frame, local, graph);
                    }
                }
                NodeResult::Batch(results) => {
                    for &(lid, ref v) in &results {
                        let g2 = lid.0 + node_start;
                        let cc = graph.downstream_count(g2 as usize);
                        frame.set_value(lid, v.clone(), cc);
                    }
                    for &(lid, _) in &results {
                        frame.ready_queue.retain(|n| *n != lid);
                    }
                    for &(lid, _) in &results {
                        let g2 = NodeId(lid.0 + node_start);
                        notify_downstream(frame, graph, lid, g2, NodeId(node_start));
                    }
                    if !frame.branch_relays.is_empty() {
                        for &(lid, _) in &results {
                            self.maybe_relay_branch(frame, lid, graph);
                        }
                    }
                }
                NodeResult::Call(pending) => {
                    let gate_gid = NodeId(pending.call_node_local.0 + node_start);
                    if !pending.is_async
                        && pending.closure_val.is_none()
                        && same_frame_branch_ok(graph, frame, gate_gid, pending.target_sg)
                    {
                        let (nbs, nbe) = graph.subgraphs[pending.target_sg.0 as usize].node_range;
                        ranges.push((nbs.0, nbe.0));
                        self.launch_same_frame_branch(
                            frame,
                            pending.call_node_local,
                            pending.target_sg,
                            &pending.args,
                        );
                        // seeds were pushed — keep draining
                    } else {
                        return false;
                    }
                }
                NodeResult::Return(v) => {
                    frame.control_signal = ControlSignal::Return(v);
                    for d in deferred {
                        frame.push_ready(d);
                    }
                    return true;
                }
                NodeResult::Break => {
                    frame.control_signal = ControlSignal::Break;
                    for d in deferred {
                        frame.push_ready(d);
                    }
                    return true;
                }
                NodeResult::Continue => {
                    frame.control_signal = ControlSignal::Continue;
                    for d in deferred {
                        frame.push_ready(d);
                    }
                    return true;
                }
                _ => {
                    for d in deferred {
                        frame.push_ready(d);
                    }
                    return false;
                }
            }
        }
        for d in deferred {
            frame.push_ready(d);
        }
        true
    }

    /// Post a terminal outcome once, after all of this frame's defers have
    /// finished. Only synchronous calls unwind into their caller directly.
    fn complete_frame(&self, frame: Box<Frame>, queue: &QueueHandle<'_>) {
        let id = frame.id;
        let cancelled = frame.state != FrameState::Completed;
        if let Some((parent_id, _)) = frame.caller {
            self.event_waiters
                .lock()
                .remove(&RuntimeEvent::SubgraphComplete(id));
            let mut frames = self.frames.lock();
            if let Some(parent) = frames.get_mut(&parent_id) {
                if let SuspendState::WaitingDefer {
                    child,
                    cancelled: pending,
                } = &mut parent.suspend_state
                {
                    debug_assert_eq!(*child, id);
                    *pending |= cancelled;
                    parent.state = FrameState::Ready;
                } else if cancelled {
                    // The child is already unwound. Continue at the parent's
                    // cleanup without injecting a placeholder return value.
                    parent.cached_child_frame = None;
                    parent.suspend_state = SuspendState::NotSuspended;
                    parent.suspend_event = None;
                    parent.state = FrameState::Cancelling;
                } else {
                    drop(frames);
                    self.complete_and_wake_caller(*frame, queue);
                    return;
                }
                drop(frames);
                self.release_frame(frame);
                queue.push(parent_id);
                return;
            }
            drop(frames);
            self.complete_and_wake_caller(*frame, queue);
            return;
        }

        let result = if cancelled {
            Err(())
        } else {
            Ok(extract_child_return(&frame, &self.graph))
        };
        self.release_frame(frame);
        let handle = self.async_join_runtime.lock().active_handle(id);
        let Some(handle) = handle else {
            // The thread entry is the only root without a task handle.
            *self.result.lock() = Some(result);
            return;
        };
        let Some(HeapObj::AsyncVal(task)) = handle.heap_obj() else {
            unreachable!()
        };
        let event = RuntimeEvent::AsyncJoin(AsyncHandleId(id.0));
        match result {
            Ok(value) => {
                task.complete(value.clone());
                self.on_event_arrived(event, value, queue);
                self.async_join_runtime.lock().remove(id);
            }
            Err(()) => {
                task.set_status(AsyncStatus::Cancelled);
                self.cancel_event_waiters(event, queue);
                self.async_join_runtime.lock().remove(id);
            }
        }
    }

    /// Processes one frame: timer check + run_frame_nodes + state transition.
    /// Returns (); the result is communicated via `self.result.lock()`.
    pub(super) fn process_frame(&self, fid: FrameId, queue: &QueueHandle<'_>) {
        // Check for timer events.
        self.check_timers(queue);

        // Take out the frame (keep it boxed: the heap address stays stable across the
        // remove/insert cycle, so parent_frame_ptr/root_frame_ptr held by other frames do not
        // dangle).
        let mut frame_box = match self.frames.lock().remove(&fid) {
            Some(b) => b,
            None => return,
        };
        let frame: &mut Frame = &mut *frame_box;

        // Set up frame-chain pointers: walk the caller chain in the HashMap to set
        // parent_frame_ptr/root_frame_ptr. All parent frames are still in the HashMap at this point
        // (Box addresses are stable).
        self.setup_frame_chain(frame);

        if frame.state == FrameState::Cancelling
            || matches!(frame.suspend_state, SuspendState::WaitingDefer { .. })
        {
            self.finish_frame(frame, queue, 0);
        } else {
            self.run_frame_dispatch(frame, fid, queue, 0);
        }

        // Handle the frame state.
        let state = frame.state;

        match state {
            FrameState::Suspended => {
                if matches!(frame.suspend_state, SuspendState::WaitingDefer { .. }) {
                    self.frames.lock().insert(fid, frame_box);
                    return;
                }
                let event = frame.suspend_event;
                // Insert the frame FIRST, then drain the stashed completions/events.
                // Both rendezvous paths (complete_and_wake_caller / on_event_arrived)
                // stash ONLY when the frame is absent from the map; a pre-insert check
                // races against a stash landing between the (empty) check and the
                // insert — the stash is then never consumed and the frame sleeps
                // forever (the second Multi await-loop hang window; the events side
                // was already fixed this way, the completions side was not).
                self.frames.lock().insert(fid, frame_box);
                // Both stash guards are scoped to their block expressions: released
                // before the take-back below re-acquires frames (nesting either stash
                // lock -> frames deadlocks against the stash writers' frames -> stash
                // paths). The take-back uses a plain `let` — an if-let scrutinee guard
                // would live through the whole body and self-deadlock the
                // non-reentrant parking_lot mutex when the body re-acquires frames.
                let completions: Vec<_> = {
                    let mut pc = self.pending_completions.lock();
                    pc.remove(&fid).unwrap_or_default()
                };
                let stashed_events: Vec<_> = {
                    let mut pe = self.pending_events.lock();
                    pe.remove(&fid).unwrap_or_default()
                };
                if !completions.is_empty() {
                    // Pending completion(s) present: take the frame back, consume the
                    // completion events directly, reinsert Ready, re-queue.
                    let fb_opt = self.frames.lock().remove(&fid);
                    if let Some(mut frame) = fb_opt {
                        // Pending completion(s) present: consume the completion events directly.
                        if let Some(e) = event {
                            if let Some(bucket) = self.event_waiters.lock().get_mut(&e) {
                                bucket.retain(|wf| *wf != fid);
                            }
                        } else {
                            let mut ew = self.event_waiters.lock();
                            for bucket in ew.values_mut() {
                                bucket.retain(|wf| *wf != fid);
                            }
                        }
                        // Use frame.node_offset rather than subgraph.node_range.0 (same-function
                        // branch frame correction).
                        let caller_offset = NodeId(frame.node_offset);
                        // Walk all completions, writing back each return value + propagating the
                        // signal + notifying downstream.
                        for (call_node, return_value, child_signal) in completions {
                            let call_graph_id = NodeId(call_node.0 + caller_offset.0);
                            let consumer_count =
                                self.graph.downstream_count(call_graph_id.0 as usize);
                            frame.set_value(call_node, return_value, consumer_count);
                            if !frame.branch_relays.is_empty() {
                                relay_branch_value(&mut frame, &self.graph, call_node);
                            }
                            // Gate branch subgraph control-signal propagation (consistent with the
                            // normal path in complete_and_wake_caller).
                            // Bug #78: propagate control_signal for all call nodes (not just Gate),
                            // because LoopBody completion may also arrive via pending_completions when
                            // the loop_frame is being processed by another worker. This is deliberately
                            // BROADER than Ir::should_propagate_control_signal: on this race path a
                            // dropped signal cannot be recovered later, so any non-None signal is
                            // forwarded and the receiver's loop/Gate protocol sorts it out.
                            // W4c exception: capture gates must never propagate — the Return is the
                            // inlined value (already written above), not a signal.
                            let capture_gate = self.graph.node(call_graph_id.0 as usize).kind
                                == crate::ir::Ir::NodeKind::Gate
                                && self
                                    .graph
                                    .gate_branches_at(call_graph_id.0 as usize)
                                    .map(|gb| gb.capture)
                                    .unwrap_or(false);
                            if !capture_gate && !matches!(child_signal, ControlSignal::None) {
                                frame.control_signal = child_signal;
                            }
                            notify_downstream(
                                &mut frame,
                                &self.graph,
                                call_node,
                                call_graph_id,
                                caller_offset,
                            );
                        }
                        frame.state = FrameState::Ready;
                        frame.suspend_state = SuspendState::NotSuspended;
                        frame.suspend_event = None;
                        // Put back the same Box (address unchanged).
                        self.frames.lock().insert(fid, frame);
                        queue.push(fid);
                    } else {
                        // Frame concurrently taken (direct wake / cached-body
                        // relaunch): its processing drives it — RE-STASH the
                        // completions so a later suspension still finds them.
                        // Consuming them here without delivery would lose the
                        // wake forever (the join entry / waiter are already gone).
                        let mut pc = self.pending_completions.lock();
                        pc.entry(fid).or_default().extend(completions);
                    }
                } else if !stashed_events.is_empty() {
                    // Events arrived while the frame was absent (multi-slot: the
                    // frame may hold several; a single-slot map used to overwrite
                    // the earlier one — when the survivor was stale the frame's
                    // real wait was lost forever). Apply the FIRST entry matching
                    // the frame's current wait — WaitingEvent on exactly that
                    // event, or select-style suspend_event=None (any readiness
                    // wins). The rest are stale by definition and dropped.
                    let fb_opt = self.frames.lock().remove(&fid);
                    if let Some(mut fb) = fb_opt {
                        let select_form = matches!(fb.suspend_state, SuspendState::WaitingEvent(_))
                            && fb.suspend_event.is_none();
                        let mut applied = false;
                        if matches!(fb.suspend_state, SuspendState::WaitingEvent(_)) {
                            for (evt, evt_val) in stashed_events {
                                if fb.suspend_event == Some(evt) || select_form {
                                    if self.apply_event_to_frame(&mut fb, evt_val) {
                                        applied = true;
                                    }
                                    break;
                                }
                            }
                        }
                        if applied {
                            self.frames.lock().insert(fid, fb);
                            queue.push(fid);
                        } else {
                            self.frames.lock().insert(fid, fb);
                        }
                    } else {
                        // Frame concurrently taken: RE-STASH the events for its
                        // next suspension (see the completions arm above).
                        let mut pe = self.pending_events.lock();
                        pe.entry(fid).or_default().extend(stashed_events);
                    }
                }
            }
            FrameState::Completed | FrameState::Cancelled | FrameState::Failed => {
                // Cycle-collection pressure valve: at frame completion (a
                // quiescent point) collect cyclic garbage when the registry
                // grows past the threshold. Soundness rests on (a) a
                // thread-local registries and one mutator per heap (no local
                // alloc/drop while the mark phase walks raw pointers) and (b)
                // ROOT COMPLETENESS — the sweep replaces every unmarked
                // registered object IN PLACE with Range(0,0), so any live
                // Value location the roots miss is corrupted, not leaked.
                // Root set: every frame table (live + pooled + this completing
                // one) with its construct_cache, the graph's const_cache (the
                // only holder of materialized constants between node
                // executions — its omission swept ""-literals to Range(0,0)
                // mid-run and corrupted str accumulators), pending
                // completions/events, the result, live task handles, the
                // ENGINE arena's ref slots, and the thread_local GLOBAL_ARENA's
                // ref slots (Closure bound_args handles live there, not in
                // self.arena).
                // Leak-suspicion heuristic (乙①): fire only when the live
                // set is LARGE and GROWING. A cyclic leak grows monotonically
                // and is still caught; a stable large live set (e.g. a 1M
                // record array) no longer pays a full-root mark at every
                // frame completion — that transient (roots Vec + marked set)
                // dominated peak RSS on big-live-set programs.
                thread_local! {
                    static VALVE_PREV: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
                }
                let live_now = crate::value::Registry::registered_count();
                let live_prev = VALVE_PREV.replace(live_now);
                // The entry frame's completion IS program end — a full-root
                // mark there is pure transient peak (dead=0 on healthy
                // programs); teardown collection is the correct moment.
                let is_entry =
                    frame.subgraph_id == frame.graph.entry_subgraph.unwrap_or(frame.subgraph_id);
                if !is_entry && live_now > (1 << 16) && live_now > live_prev + (1 << 15) {
                    let mut roots: Vec<crate::value::Value> = Vec::new();
                    // The completing frame itself was already TAKEN out of the
                    // frames map at the top of process_frame and is only held
                    // in the local frame_box — root its value table here too,
                    // or everything referenced solely by this frame (e.g. two
                    // 5万-entry maps in main) reads as garbage and gets its
                    // edges released → use-after-free at teardown.
                    fn frame_roots(f: &Frame, roots: &mut Vec<Value>) {
                        roots.extend(f.value_table.values.iter().cloned());
                        roots.extend(f.construct_cache.iter().map(|(_, v)| v.clone()));
                        roots.extend(f.closure_val.iter().cloned());
                        if let ControlSignal::Return(v) = &f.control_signal {
                            roots.push(v.clone());
                        }
                        for entry in &f.defer_stack {
                            roots.extend(entry.captured_values.iter().cloned());
                        }
                        if let Some((_, body)) = &f.hot_body {
                            frame_roots(body, roots);
                        }
                    }
                    frame_roots(frame, &mut roots);
                    let frames = self.frames.lock();
                    for f in frames.values() {
                        frame_roots(f, &mut roots);
                    }
                    drop(frames);
                    // The graph's materialized constants (shared Arcs, often
                    // the ONLY holder between node executions).
                    roots.extend(self.graph.const_cache.iter().cloned());
                    // Global variables live in graph.global_var_storage (the
                    // place model's GlobalSlotRef home — NOT "the root frame's
                    // slots" as older comments claimed). frondc's loader
                    // caches are globals; without this root the first valve
                    // fire swept the entire module-path/AST-string universe.
                    for slot in self.graph.global_var_storage.iter() {
                        let g = slot.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(v) = g.as_ref() {
                            roots.push(v.clone());
                        }
                    }
                    for table in self.graph.memo_tables.iter() {
                        let entries = table.lock().unwrap_or_else(|e| e.into_inner());
                        roots.extend(entries.values().cloned());
                    }
                    // Engine-side Value holders outside the frame map:
                    // pooled frames, pending completions/events, the final
                    // result, live task handles, and the
                    // arena's handle-backed slots (opaque to the edge walk,
                    // so rooted conservatively here).
                    for f in self.frame_pool.lock().iter() {
                        frame_roots(f, &mut roots);
                    }
                    for v in self.pending_completions.lock().values() {
                        for (_, val, _) in v.iter() {
                            roots.push(val.clone());
                        }
                    }
                    for v in self.pending_events.lock().values() {
                        for (_, val) in v {
                            roots.push(val.clone());
                        }
                    }
                    if let Some(Ok(v)) = self.result.lock().as_ref() {
                        roots.push(v.clone());
                    }
                    self.async_join_runtime.lock().collect_roots(&mut roots);
                    {
                        let arena = self.arena.lock();
                        let mut arcs: Vec<std::sync::Arc<crate::value::HeapObj>> = Vec::new();
                        arena.collect_ref_arcs(&mut arcs);
                        drop(arena);
                        for a in arcs {
                            roots.push(crate::value::Value::from_ref(a));
                        }
                    }
                    // The thread_local GLOBAL_ARENA is a DIFFERENT arena from
                    // self.arena: Closure bound_args (and formerly Newtype
                    // inner) handles are allocated there and were never rooted
                    // by the self.arena pass above.
                    crate::value::ValueArena::with_global(|g| {
                        let mut arcs: Vec<std::sync::Arc<crate::value::HeapObj>> = Vec::new();
                        g.collect_ref_arcs(&mut arcs);
                        for a in arcs {
                            roots.push(crate::value::Value::from_ref(a));
                        }
                    });
                    crate::value::Registry::collect_cycles(&roots);
                }

                self.complete_frame(frame_box, queue);
            }
            _ => {
                // Ready (control signal triggered but not suspended): put back + re-enqueue.
                self.frames.lock().insert(fid, frame_box);
                queue.push(fid);
            }
        }
    }
    /// E7 same-frame branch launch: executes a small same-function branch
    /// subgraph in the CALLER's frame — no child frame, no acquire/copy/prepare.
    ///
    /// Mechanics (mirrors what a fresh child frame would do, scoped to the
    /// branch's own nodes):
    /// 1. Clear the branch's static slot range (params re-injected below; own
    ///    nodes recompute from seeds; nested sub-ranges relaunch themselves).
    /// 2. Initialize `pending_inputs` for the branch's own (non-nested) nodes:
    ///    every in-table input not currently ready. Outer values that are not
    ///    ready yet simply hold the node in THIS frame's queue — same-frame
    ///    notification reaches them, unlike a child frame's cross-frame gap.
    /// 3. Inject the branch arguments into the sg's param slots (notifying
    ///    branch-internal consumers).
    /// 4. Seed 0-pending own non-param nodes (Consts and nodes whose inputs all
    ///    became ready above) into this frame's ready queue.
    /// 5. Register a relay: when the sg's return node produces a value, the
    ///    driver copies it to the gate's slot and notifies the gate's consumers
    ///    (see `maybe_relay_branch`). An already-ready return (param forward /
    ///    outer-value passthrough arm) relays immediately.
    ///
    /// Control signals from the arm (break/continue/return) set THIS frame's
    /// control_signal — the parent IS the frame that must react, matching the
    /// child-frame propagation semantics. Capture gates never reach here
    /// (their Return must become the gate's value instead).
    fn launch_same_frame_branch(
        &self,
        frame: &mut Frame,
        gate_local: NodeId,
        target_sg: SubGraphId,
        args: &[Value],
    ) {
        let graph = frame.graph.clone();
        let sg = &graph.subgraphs[target_sg.0 as usize];
        let (bs, be) = sg.node_range;
        let offset = frame.node_offset;
        let table_len = frame.value_table.len();
        let pending_len = frame.pending_inputs.len();
        let nested: &[(u32, u32)] = graph.sg_nested_ranges(target_sg.0 as usize);
        let is_nested = |gid: u32| nested.iter().any(|&(s, e)| gid >= s && gid < e);

        // 1. Clear the branch's slot range.
        let clear_start = bs.0.wrapping_sub(offset) as usize;
        let clear_end = (be.0.wrapping_sub(offset) as usize).min(table_len);
        frame.value_table.reset_ready_range(clear_start, clear_end);

        // 1.5. Outer-input snapshot (the child-frame scheme's launch-time copy):
        // branch nodes may read enclosing-frame values (e.g. the loop's
        // condition chain) whose slots in THIS frame are unready — the E6
        // delta runs at the iteration boundary BEFORE the loop frame
        // recomputes them, and nothing refreshes them mid-iteration. For
        // each own-node input OUTSIDE this frame's own sg range that is
        // unready here, pull the current value through the frame chain.
        // In-own-range inputs are left pending (this frame computes them).
        {
            let (own_start, own_end) = graph.subgraphs[frame.subgraph_id.0 as usize].node_range;
            for gid in bs.0..be.0 {
                if is_nested(gid) {
                    continue;
                }
                let node = graph.node(gid as usize);
                let inputs = graph.inputs(node.inputs_offset, node.input_count);
                for &inp in inputs {
                    if inp.0 >= own_start.0 && inp.0 < own_end.0 {
                        continue;
                    }
                    let il = inp.0.wrapping_sub(offset) as usize;
                    if il >= table_len || frame.value_table.is_ready(il) {
                        continue;
                    }
                    if let Some(v) = snapshot_outer_value(frame, inp) {
                        frame.value_table.values[il] = v;
                        frame.value_table.set_ready(il);
                    }
                }
            }
        }

        // 2. Own-node pending initialization.
        for gid in bs.0..be.0 {
            if is_nested(gid) {
                continue;
            }
            let local = gid.wrapping_sub(offset) as usize;
            if local >= pending_len || local >= table_len {
                continue;
            }
            let node = graph.node(gid as usize);
            if node.kind == crate::ir::Ir::NodeKind::EventSource {
                // Excluded by eligibility; defensive.
                frame.pending_inputs[local] = PENDING_EXTERNAL;
                continue;
            }
            let inputs = graph.inputs(node.inputs_offset, node.input_count);
            let mut p: u16 = 0;
            for &inp in inputs {
                let il = inp.0.wrapping_sub(offset) as usize;
                if il < table_len && !frame.value_table.is_ready(il) {
                    p += 1;
                }
            }
            frame.pending_inputs[local] = p;
        }

        // 3. Seeds FIRST — strictly BEFORE parameter injection: a node whose
        // pending the injection's notify will drop to 0 gets pushed by that
        // notify exactly once; seeding after the injection would see it as
        // (pending==0, not-ready, still queued) and push it a SECOND time —
        // double execution, double downstream decrements, pending underflow.
        // With params still unready here, their consumers hold pending>0 and
        // are correctly left to the injection's notify.
        let param_count = sg.param_count as usize;
        for gid in bs.0..be.0 {
            if (gid - bs.0) < param_count as u32 {
                continue;
            }
            if is_nested(gid) {
                continue;
            }
            let local = gid.wrapping_sub(offset) as usize;
            if local >= pending_len || local >= table_len {
                continue;
            }
            if frame.pending_inputs[local] == 0 && !frame.value_table.is_ready(local) {
                frame.push_ready(NodeId(local as u32));
            }
        }

        // 4. Parameter injection (+ branch-internal consumer notification).
        for (i, arg) in args.iter().enumerate().take(param_count) {
            let pgid = bs.0 + i as u32;
            let pl = pgid.wrapping_sub(offset) as usize;
            if pl < table_len {
                let cc = graph.downstream_count(pgid as usize);
                frame.set_value(NodeId(pl as u32), arg.clone(), cc);
                notify_downstream(
                    frame,
                    &graph,
                    NodeId(pl as u32),
                    NodeId(pgid),
                    NodeId(offset),
                );
            }
        }

        // 5. Return relay.
        let ret_gid = sg.return_node;
        let ret_local = ret_gid.0.wrapping_sub(offset) as usize;
        if ret_local < table_len
            && (gate_local.0 as usize) < table_len
            && frame.value_table.is_ready(ret_local)
        {
            // Param forward or outer-value passthrough arm: relay now.
            let v = frame.get_value(NodeId(ret_local as u32));
            let gate_gid = NodeId(gate_local.0 + offset);
            let cc = graph.downstream_count(gate_gid.0 as usize);
            frame.set_value(gate_local, v, cc);
            notify_downstream(frame, &graph, gate_local, gate_gid, NodeId(offset));
            self.maybe_relay_branch(frame, gate_local, &graph);
        } else {
            frame
                .branch_relays
                .push((NodeId(ret_local as u32), gate_local));
        }
    }

    /// E7 relay: `local` just produced a value and is a registered branch
    /// return — copy the value to the gate's slot and notify the gate's
    /// consumers. One relay per firing; a re-registered relay for the same
    /// pair is idempotent.
    fn maybe_relay_branch(&self, frame: &mut Frame, local: NodeId, graph: &DataFlowGraph) {
        relay_branch_value(frame, graph, local);
    }
}

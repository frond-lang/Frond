//! Compute.rs — compute_fn table module.
//!
//! Split out of Engine.rs, this module centralizes every `compute_fn` (a
//! build-time bound node computation function), including:
//! - Sentinel constants (THUNK_FRAME_ID / IO / CTOR / TYPE_NAME, etc.)
//! - reflect helpers + UTF-8 decode utilities
//! - compute_fn generation macros (read_node_inputs / impl_cmp_compute / impl_int_ops / impl_float_ops)
//! - All compute_fns (arithmetic / comparison / record / array / string / channel / async / closure, etc.)
//! - Synchronous execution helpers: force_lazy_value_sync / run_frame_sync / run_defers_sync / unwrap_cell
//!
//! The scheduler (Engine.rs) calls these indirectly via `graph.compute_fns[idx]`,
//! and `ir/Ir.rs`'s `build_compute_fn_table` references them through `super::Compute::`.

use super::Ir::*;
use crate::engine::{
    notify_downstream, prepare_defer_frame_sync, prepare_frame_nodes, switch_subgraph,
};
use crate::value::Value;

// =========================================================================
// Sentinel constants — centralized to avoid scattered magic numbers.
// =========================================================================

/// Sentinel `FrameId` used for thunk frames (does not participate in normal
/// allocation, avoiding conflicts with `alloc_frame_id`).
const THUNK_FRAME_ID: FrameId = FrameId(u32::MAX);
/// Sentinel `FrameId` used for the LoopBody fallback subframe (does not
/// participate in normal allocation).
const LOOPBODY_FALLBACK_FRAME_ID: FrameId = FrameId(u32::MAX - 1);

/// Return value (i32) for a successful IO write. Only used in the
/// `#[cfg(not(has_extern_c))]` fallback path.
#[cfg(not(has_extern_c))]
const IO_OK: i32 = 0;
/// Return value (i32) for a failed IO write. Only used in the
/// `#[cfg(not(has_extern_c))]` fallback path.
#[cfg(not(has_extern_c))]
const IO_ERR: i32 = -1;

/// `Result` variant constructor names (kept in sync with the stdlib `Result` type definition).
pub(crate) const CTOR_OK: &str = "Ok";
pub(crate) const CTOR_ERR: &str = "Error";
pub(crate) const CTOR_ERR_ALT: &str = "Err";

fn error_val_matches_ctor(
    error: &crate::value::ErrorValue,
    ctor_name: &str,
    type_name: Option<&str>,
) -> bool {
    if ctor_name == CTOR_ERR {
        return error.type_name == CTOR_ERR
            || error.is_error_subtype
                && type_name.map_or(true, |name| name == CTOR_ERR || name == error.type_name);
    }
    if ctor_name == CTOR_ERR_ALT {
        // Err is a Throw variant. An ErrorVal is the payload of that variant,
        // rather than a Throw value itself.
        return false;
    }
    error.type_name == ctor_name
        && type_name.map_or(true, |name| {
            name == error.type_name
                || name == CTOR_ERR
                || name.rsplit('.').next() == Some(error.type_name.as_str())
        })
}

fn error_val_pattern_field(error: &crate::value::ErrorValue, index: usize) -> Value {
    if index == 0 {
        Value::str_from_string(error.message.clone())
    } else {
        Value::VOID
    }
}

/// reflect type-name constants (single source of truth, shared by
/// `reflect_type_name` / `compute_cast_to_str`).
const TYPE_NAME_NULL: &str = "null";
const TYPE_NAME_VOID: &str = "void";
const TYPE_NAME_STR: &str = "str";
const TYPE_NAME_ARRAY: &str = "array";

// =========================================================================
// Runtime error construction — uniformly uses ErrorVal (isomorphic to Arena::alloc_error_val).
// =========================================================================

/// Constructs a runtime error value by wrapping an `ErrorValue` (the dedicated
/// error type) inside a `ThrowVal::Err`.
///
/// Uses the same `HeapObj::ErrorVal` representation as `ValueArena::alloc_error_val`,
/// eliminating the repeated hand-rolled `RecordValue` pattern across compute_fns.
/// compute_fns have no Arena access, so they construct `Value::ref_val` directly.
pub fn make_error_throw(type_name: &str, msg: &str) -> Value {
    use crate::value::{ErrorValue, HeapObj, ThrowPayload, ThrowValue};
    let err_val = Value::ref_val(HeapObj::ErrorVal(ErrorValue {
        type_name: type_name.to_string(),
        message: msg.to_string(),
        is_error_subtype: true,
    }));
    Value::ref_val(HeapObj::ThrowVal(ThrowValue {
        payload: ThrowPayload::Err(err_val),
    }))
}

/// Constructs a Throw error value for arithmetic errors (divide by zero, shift out of bounds).
/// Consistent with make_error_throw; the error type name is "ArithmeticError".
/// The returned ThrowVal(Err) flows downstream as a NodeResult::Value:
///   - If captured by the user with the `?` operator, compute_propagate triggers a NodeResult::Return early return
///   - If it directly participates in subsequent computation, the semantics match the throw expression (error value propagation)
pub(crate) fn make_arith_throw(kind: &str, msg: &str) -> Value {
    let full_msg = format!("{kind}: {msg}");
    make_error_throw("ArithmeticError", &full_msg)
}

// =========================================================================
// reflect helpers — eliminate duplication between the FFI and fallback paths.
// =========================================================================

/// Returns the reflect kind number of a `Value` (ABI protocol: 0–23).
/// Numbering lives in `crate::types::kind` (single source of truth).
fn reflect_kind(v: &Value) -> u8 {
    use crate::types::kind as k;
    match v {
        Value::Null => k::NULL,
        Value::Void => k::VOID,
        Value::Str(_) => k::STR,
        Value::Scalar(_) => k::PRIMITIVE,
        Value::Record(r) => match r.shape().kind {
            crate::value::ShapeKind::Record => k::RECORD,
            crate::value::ShapeKind::Adt => k::ADT,
            crate::value::ShapeKind::Newtype => k::NEWTYPE,
        },
        Value::Ref(r) => match &**r {
            crate::value::HeapObj::Array(_) => k::ARRAY,
            crate::value::HeapObj::Cell(_) => k::CELL,
            crate::value::HeapObj::ArrayElemRef { .. }
            | crate::value::HeapObj::RecordFieldRef { .. }
            | crate::value::HeapObj::GlobalSlotRef { .. } => k::CELL,
            crate::value::HeapObj::Range(_) => k::RANGE,
            crate::value::HeapObj::Closure(_) => k::CLOSURE,
            crate::value::HeapObj::Partial(_) => k::PARTIAL,
            crate::value::HeapObj::Builtin(_) => k::BUILTIN,
            crate::value::HeapObj::TraitVal(_) => k::TRAIT,
            crate::value::HeapObj::LazyVal(_) => k::LAZY,
            crate::value::HeapObj::ErrorVal(_) => k::ERROR,
            crate::value::HeapObj::ThrowVal(_) => k::THROW,
            crate::value::HeapObj::AtomicVal(_) => k::ATOMIC,
            crate::value::HeapObj::AsyncVal(_) => k::ASYNC,
            crate::value::HeapObj::ChannelVal(_) => k::CHANNEL,
            crate::value::HeapObj::SenderVal(_) => k::SENDER,
            crate::value::HeapObj::ReceiverVal(_) => k::RECEIVER,
            crate::value::HeapObj::CoroutineFrame => k::COROUTINE,
            crate::value::HeapObj::ThreadHandle(_) => k::BUILTIN,
            crate::value::HeapObj::OpaquePtr(_) => k::PTR,
            crate::value::HeapObj::LibVal(_) | crate::value::HeapObj::ForeignFnVal(_) => k::BUILTIN,
        },
    }
}

/// Returns the reflect kind display name of a `Value` (single source of truth,
/// shared by FFI and fallback paths).
fn reflect_kind_str(v: &Value) -> &'static str {
    match v {
        Value::Null => "Null",
        Value::Void => "Void",
        Value::Str(_) => "Str",
        Value::Scalar(_) => "Primitive",
        Value::Record(r) => match r.shape().kind {
            crate::value::ShapeKind::Record => "Record",
            crate::value::ShapeKind::Adt => "Adt",
            crate::value::ShapeKind::Newtype => "Newtype",
        },
        Value::Ref(r) => match &**r {
            crate::value::HeapObj::Array(_) => "Array",
            crate::value::HeapObj::Cell(_) => "Cell",
            crate::value::HeapObj::ArrayElemRef { .. }
            | crate::value::HeapObj::RecordFieldRef { .. }
            | crate::value::HeapObj::GlobalSlotRef { .. } => "Cell",
            crate::value::HeapObj::Range(_) => "Range",
            crate::value::HeapObj::Closure(_) => "Closure",
            crate::value::HeapObj::Partial(_) => "Partial",
            crate::value::HeapObj::Builtin(_) => "Builtin",
            crate::value::HeapObj::TraitVal(_) => "Trait",
            crate::value::HeapObj::LazyVal(_) => "Lazy",
            crate::value::HeapObj::ErrorVal(_) => "Error",
            crate::value::HeapObj::ThrowVal(_) => "Throw",
            crate::value::HeapObj::AtomicVal(_) => "Atomic",
            crate::value::HeapObj::AsyncVal(_) => "Async",
            crate::value::HeapObj::ChannelVal(_) => "Channel",
            crate::value::HeapObj::SenderVal(_) => "Sender",
            crate::value::HeapObj::ReceiverVal(_) => "Receiver",
            crate::value::HeapObj::CoroutineFrame => "Coroutine",
            crate::value::HeapObj::ThreadHandle(_) => "Builtin",
            crate::value::HeapObj::OpaquePtr(_) => "Ptr",
            crate::value::HeapObj::LibVal(_) => "Lib",
            crate::value::HeapObj::ForeignFnVal(_) => "ForeignFn",
        },
    }
}

/// Element-aware array type name: `"u8[]"`, `"i32[]"`, `"str[]"`,
/// `"Point[]"`, nested `"u8[][]"`, ... Falls back to `"array"` when there
/// are no elements to inspect (empty) or they are not uniform — type_name
/// is reflect metadata, not a static type, so the element type is derived
/// from the values in the current array storage.
fn array_type_name(arr: &crate::value::ArrayValue) -> String {
    // SoA presence implies uniform scalar elements — O(1) instead of an
    // O(n) per-element reflect walk (1M-element buffers spent ~20ms there).
    if let Some(soa) = &arr.scalar_soa {
        return format!("{}[]", soa.type_name());
    }
    match arr.elements.first() {
        None => TYPE_NAME_ARRAY.to_string(),
        Some(first) => {
            let first_name = reflect_type_name(first);
            if arr
                .elements
                .iter()
                .all(|e| reflect_type_name(e) == first_name)
            {
                format!("{}[]", first_name)
            } else {
                TYPE_NAME_ARRAY.to_string()
            }
        }
    }
}

/// Returns the type name of a `Value` (single source of truth, shared by FFI,
/// fallback, and `cast_to_str`).
fn reflect_type_name(v: &Value) -> String {
    match v {
        Value::Null => TYPE_NAME_NULL.to_string(),
        Value::Void => TYPE_NAME_VOID.to_string(),
        Value::Str(_) => TYPE_NAME_STR.to_string(),
        Value::Scalar(value) => value.tag().type_name().to_string(),
        Value::Record(rec) => {
            crate::sema::Sema::display_type_name(&rec.shape().type_name).to_string()
        }
        Value::Ref(r) => match &**r {
            crate::value::HeapObj::Array(arr) => array_type_name(arr),
            crate::value::HeapObj::LazyVal(_) => "Lazy".to_string(),
            crate::value::HeapObj::ErrorVal(_) => "Error".to_string(),
            crate::value::HeapObj::ThrowVal(_) => "Throw".to_string(),
            crate::value::HeapObj::AtomicVal(_) => "Atomic".to_string(),
            crate::value::HeapObj::AsyncVal(_) => "Async".to_string(),
            crate::value::HeapObj::ChannelVal(_) => "Channel".to_string(),
            crate::value::HeapObj::SenderVal(_) => "Sender".to_string(),
            crate::value::HeapObj::ReceiverVal(_) => "Receiver".to_string(),
            crate::value::HeapObj::CoroutineFrame => "Coroutine".to_string(),
            crate::value::HeapObj::ThreadHandle(_) => "JoinHandle".to_string(),
            crate::value::HeapObj::Cell(_) => "Cell".to_string(),
            crate::value::HeapObj::ArrayElemRef { .. }
            | crate::value::HeapObj::RecordFieldRef { .. }
            | crate::value::HeapObj::GlobalSlotRef { .. } => "Cell".to_string(),
            crate::value::HeapObj::Range(_) => "Range".to_string(),
            crate::value::HeapObj::Partial(_) => "Partial".to_string(),
            crate::value::HeapObj::Builtin(b) => b.name.clone(),
            crate::value::HeapObj::Closure(_) => "Fn".to_string(),
            crate::value::HeapObj::TraitVal(_) => "Trait".to_string(),
            crate::value::HeapObj::OpaquePtr(op) => op.type_name.to_string(),
            crate::value::HeapObj::LibVal(_) => "Lib".to_string(),
            crate::value::HeapObj::ForeignFnVal(_) => "ForeignFn".to_string(),
        },
    }
}

// =========================================================================
// compute_fn generation macros — batch-generate type-specialized compute functions.
// =========================================================================

/// Boilerplate macro for reading a node's inputs.
///
/// Every compute_fn starts by pulling the node and its inputs slice out of
/// `frame.graph`. These three lines are fully duplicated across 100+ compute_fns.
/// This macro eliminates that duplication.
///
/// Usage (inside a compute_fn body):
/// ```ignore
/// pub fn compute_foo(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
///     read_node_inputs!(frame, node, ctx, graph, n, inputs);
///     let a = with_forced_input(frame, inputs[0], Value::as_i32);
///     ...
/// }
/// ```
/// After expansion, the three bindings `graph`, `n`, and `inputs` are in scope.
/// `inputs` is tied to the lifetime of `graph` (a shared borrow of `ctx.graph`).
macro_rules! read_node_inputs {
    ($frame:ident, $node:ident, $ctx:ident, $graph:ident, $n:ident, $inputs:ident) => {
        let $graph = $ctx.graph;
        let $n = $frame.node_for_compute($node, $graph);
        let $inputs = $graph.inputs($n.inputs_offset, $n.input_count);
    };
}

/// Reads a node input value, auto-forcing LazyVal to its cached/thunk result.
///
/// Lazy<T> subsumption at runtime: when a compute_fn consumes an input that is
/// a LazyVal, it is transparently forced before the accessor is applied.
/// This makes `lazy(1i32) + 3i32` evaluate the thunk and produce 4.
#[inline]
pub fn force_input(frame: &mut Frame, global_node: NodeId) -> Value {
    let v = frame.get_value_by_global(global_node);
    match &v {
        Value::Ref(r) => {
            if let crate::value::HeapObj::LazyVal(lazy) = &**r {
                if lazy.forced.load(std::sync::atomic::Ordering::Relaxed) {
                    return lazy.cached.lock().unwrap().clone().unwrap_or(Value::NULL);
                }
                // Not yet forced: run the thunk via force_lazy_value_sync.
                return force_lazy_value_sync(frame, &v);
            }
            v
        }
        _ => v,
    }
}

/// Applies a read-only scalar accessor directly to an input slot. Most input
/// values are already forced, so cloning them would only add an `Arc` counter
/// update for heap-backed values. Lazy inputs retain the existing force path.
#[inline]
fn with_forced_input<T>(
    frame: &mut Frame,
    global_node: NodeId,
    read: impl FnOnce(&Value) -> T,
) -> T {
    let value = frame.get_value_by_global_ref(global_node);
    if matches!(value, Value::Ref(r) if matches!(&**r, crate::value::HeapObj::LazyVal(_))) {
        return read(&force_input(frame, global_node));
    }
    read(value)
}

/// Batch-generates comparison compute_fns (returns `bool`).
macro_rules! impl_cmp_compute {
    ($($name:ident: $op:tt for $acc:ident);* $(;)?) => {
        $(
            pub fn $name(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                read_node_inputs!(frame, node, ctx, graph, n, inputs);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::bool_val(a $op b)
            }
        )*
    };
}

// =========================================================================
// SIMD batch processing — batch evaluation inside compute_fns (decided
// autonomously by the EvalContext).
// =========================================================================

/// Batch-extracts binary-op inputs → SIMD batch eval → returns a list of
/// `(local NodeId, Value)`. Does not write `frame.value_table` and does not
/// notify downstream — the engine hot loop handles these via `NodeResult::Batch`.
macro_rules! compute_bin_batch_results {
    ($frame:expr, $graph:expr, $locals:expr, $ns:expr, $rust:ty, $ctor:ident, $acc:ident, $batch_fn:ident, $op:expr) => {{
        let n = $locals.len();
        let mut a: Vec<$rust> = Vec::with_capacity(n);
        let mut b: Vec<$rust> = Vec::with_capacity(n);
        for &lid in $locals.iter() {
            let gid = NodeId(lid.0 + $ns);
            let node = $graph.node(gid.0 as usize);
            let inp = $graph.inputs(node.inputs_offset, node.input_count);
            a.push($frame.get_value_by_global_ref(inp[0]).$acc());
            b.push($frame.get_value_by_global_ref(inp[1]).$acc());
        }
        let mut dst = vec![0 as $rust; n];
        crate::value::$batch_fn(&mut dst, &a, &b, $op);
        $locals
            .iter()
            .zip(dst.iter())
            .map(|(&lid, &v)| (lid, Value::$ctor(v)))
            .collect::<Vec<_>>()
    }};
}

/// Batch-extracts comparison-op inputs → SIMD batch eval → returns a list
/// of `(local NodeId, bool Value)`. Does not write `frame.value_table` and does
/// not notify downstream — the engine hot loop handles these via `NodeResult::Batch`.
macro_rules! compute_cmp_batch_results {
    ($frame:expr, $graph:expr, $locals:expr, $ns:expr, $rust:ty, $acc:ident, $batch_fn:ident, $op:expr) => {{
        let n = $locals.len();
        let mut a: Vec<$rust> = Vec::with_capacity(n);
        let mut b: Vec<$rust> = Vec::with_capacity(n);
        for &lid in $locals.iter() {
            let gid = NodeId(lid.0 + $ns);
            let node = $graph.node(gid.0 as usize);
            let inp = $graph.inputs(node.inputs_offset, node.input_count);
            a.push($frame.get_value_by_global_ref(inp[0]).$acc());
            b.push($frame.get_value_by_global_ref(inp[1]).$acc());
        }
        let mut mask = vec![0u8; n];
        crate::value::$batch_fn(&mut mask, &a, &b, $op);
        $locals
            .iter()
            .zip(mask.iter())
            .map(|(&lid, &m)| (lid, Value::bool_val(m != 0)))
            .collect::<Vec<_>>()
    }};
}

/// Batch-extracts unary-op inputs → SIMD batch eval → returns a list of
/// `(local NodeId, Value)`. Does not write `frame.value_table` and does not
/// notify downstream — the engine hot loop handles these via `NodeResult::Batch`.
macro_rules! compute_unary_batch_results {
    ($frame:expr, $graph:expr, $locals:expr, $ns:expr, $rust:ty, $ctor:ident, $acc:ident, $op:expr) => {{
        let n = $locals.len();
        let mut a: Vec<$rust> = Vec::with_capacity(n);
        for &lid in $locals.iter() {
            let gid = NodeId(lid.0 + $ns);
            let node = $graph.node(gid.0 as usize);
            let inp = $graph.inputs(node.inputs_offset, node.input_count);
            a.push($frame.get_value_by_global_ref(inp[0]).$acc());
        }
        let mut dst = vec![0 as $rust; n];
        crate::value::batch_unaryop(&mut dst, &a, $op);
        $locals
            .iter()
            .zip(dst.iter())
            .map(|(&lid, &v)| (lid, Value::$ctor(v)))
            .collect::<Vec<_>>()
    }};
}

/// SIMD batch processing: evaluates a group of same-type, same-op nodes in bulk.
///
/// Reads inputs from the frame, calls the SIMD batch-eval functions in `Value.rs`,
/// and returns a list of `(local NodeId, Value)`. Returns `None` for unsupported
/// types — the caller (the `wrap_fn!` macro) then falls back to per-node evaluation.
/// Does not write `frame.value_table` and does not notify downstream — the engine
/// hot loop handles these via `NodeResult::Batch`.
pub fn do_simd_batch(
    frame: &Frame,
    locals: &[NodeId],
    info: BatchInfo,
    node_start: u32,
) -> Option<Vec<(NodeId, Value)>> {
    use crate::value::{BinOp, CmpOp, UnaryOp, ValueTag};
    let _ = (BinOp::Add, CmpOp::Eq, UnaryOp::Neg); // suppress unused imports
    let graph = &frame.graph;

    if locals.is_empty() {
        return None;
    }

    match info {
        BatchInfo {
            tag,
            op: BatchOp::Bin(op),
        } => {
            match tag {
                ValueTag::I32 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    i32,
                    i32,
                    as_i32,
                    batch_binop_i32,
                    op
                )),
                ValueTag::I64 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    i64,
                    i64,
                    as_i64,
                    batch_binop_i64,
                    op
                )),
                ValueTag::F32 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    f32,
                    f32,
                    as_f32,
                    batch_binop_f32,
                    op
                )),
                ValueTag::F64 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    f64,
                    f64,
                    as_f64,
                    batch_binop_f64,
                    op
                )),
                ValueTag::I8 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    i8,
                    i8,
                    as_i8,
                    batch_binop,
                    op
                )),
                ValueTag::I16 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    i16,
                    i16,
                    as_i16,
                    batch_binop,
                    op
                )),
                ValueTag::U8 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    u8,
                    u8,
                    as_u8,
                    batch_binop,
                    op
                )),
                ValueTag::U16 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    u16,
                    u16,
                    as_u16,
                    batch_binop,
                    op
                )),
                ValueTag::U32 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    u32,
                    u32,
                    as_u32,
                    batch_binop,
                    op
                )),
                ValueTag::U64 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    u64,
                    u64,
                    as_u64,
                    batch_binop,
                    op
                )),
                ValueTag::I128 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    i128,
                    i128,
                    as_i128,
                    batch_binop,
                    op
                )),
                ValueTag::U128 => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    u128,
                    u128,
                    as_u128,
                    batch_binop,
                    op
                )),
                ValueTag::Isize => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    isize,
                    isize_val,
                    as_isize,
                    batch_binop,
                    op
                )),
                ValueTag::Usize => Some(compute_bin_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    usize,
                    usize_val,
                    as_usize,
                    batch_binop,
                    op
                )),
                _ => None, // F16/F128/Bool/Char → unsupported, fall back to single-node path
            }
        }
        BatchInfo {
            tag,
            op: BatchOp::Cmp(op),
        } => {
            match tag {
                ValueTag::F32 => Some(compute_cmp_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    f32,
                    as_f32,
                    batch_cmp_f32,
                    op
                )),
                ValueTag::F64 => Some(compute_cmp_batch_results!(
                    frame,
                    graph,
                    locals,
                    node_start,
                    f64,
                    as_f64,
                    batch_cmp_f64,
                    op
                )),
                ValueTag::I32 => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, i32, as_i32, batch_cmp, op
                )),
                ValueTag::I64 => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, i64, as_i64, batch_cmp, op
                )),
                ValueTag::I8 => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, i8, as_i8, batch_cmp, op
                )),
                ValueTag::I16 => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, i16, as_i16, batch_cmp, op
                )),
                ValueTag::U8 => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, u8, as_u8, batch_cmp, op
                )),
                ValueTag::U16 => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, u16, as_u16, batch_cmp, op
                )),
                ValueTag::U32 => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, u32, as_u32, batch_cmp, op
                )),
                ValueTag::U64 => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, u64, as_u64, batch_cmp, op
                )),
                ValueTag::I128 => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, i128, as_i128, batch_cmp, op
                )),
                ValueTag::U128 => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, u128, as_u128, batch_cmp, op
                )),
                ValueTag::Isize => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, isize, as_isize, batch_cmp, op
                )),
                ValueTag::Usize => Some(compute_cmp_batch_results!(
                    frame, graph, locals, node_start, usize, as_usize, batch_cmp, op
                )),
                _ => None, // F16/F128/Bool/Char → unsupported
            }
        }
        BatchInfo {
            tag,
            op: BatchOp::Unary(op),
        } => {
            match tag {
                ValueTag::I32 => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, i32, i32, as_i32, op
                )),
                ValueTag::I64 => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, i64, i64, as_i64, op
                )),
                ValueTag::I8 => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, i8, i8, as_i8, op
                )),
                ValueTag::I16 => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, i16, i16, as_i16, op
                )),
                ValueTag::U8 => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, u8, u8, as_u8, op
                )),
                ValueTag::U16 => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, u16, u16, as_u16, op
                )),
                ValueTag::U32 => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, u32, u32, as_u32, op
                )),
                ValueTag::U64 => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, u64, u64, as_u64, op
                )),
                ValueTag::I128 => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, i128, i128, as_i128, op
                )),
                ValueTag::U128 => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, u128, u128, as_u128, op
                )),
                ValueTag::Isize => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, isize, isize_val, as_isize, op
                )),
                ValueTag::Usize => Some(compute_unary_batch_results!(
                    frame, graph, locals, node_start, usize, usize_val, as_usize, op
                )),
                _ => None, // F16/F128/F32/F64/Bool/Char → unsupported
            }
        }
    }
}

// =========================================================================
// compute_fns — actual compute functions (build-time bound function indices).
// =========================================================================

/// compute_fn: i32 less-than-or-equal comparison (`<=`).
pub fn compute_le_i32(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let a = with_forced_input(frame, inputs[0], Value::as_i32);
    let b = with_forced_input(frame, inputs[1], Value::as_i32);
    Value::bool_val(a <= b)
}

// ---- i32 comparisons (indices 8–12, 25; arithmetic/bitwise/unary generated by macro) ----

impl_cmp_compute! {
    compute_eq_i32: == for as_i32;
    compute_ne_i32: != for as_i32;
    compute_lt_i32: < for as_i32;
    compute_gt_i32: > for as_i32;
    compute_ge_i32: >= for as_i32;
}

// ---- i64 comparisons (indices 55–60; arithmetic/bitwise/unary generated by macro) ----

impl_cmp_compute! {
    compute_eq_i64: == for as_i64;
    compute_ne_i64: != for as_i64;
    compute_lt_i64: < for as_i64;
    compute_gt_i64: > for as_i64;
    compute_le_i64: <= for as_i64;
    compute_ge_i64: >= for as_i64;
}

// ---- i128 comparisons (indices 69–74; arithmetic/bitwise/unary generated by macro) ----
// The i128 path covers i128/u128 types and supports all integer-typed inputs via `as_int_i128`.

impl_cmp_compute! {
    compute_eq_i128: == for as_int_i128;
    compute_ne_i128: != for as_int_i128;
    compute_lt_i128: < for as_int_i128;
    compute_gt_i128: > for as_int_i128;
    compute_le_i128: <= for as_int_i128;
    compute_ge_i128: >= for as_int_i128;
}

// ---- u128 comparisons (indices 344-349) ----
// The u128 domain exceeds i128: reading through as_int_i128 bit-reinterprets
// the top half as negative i128, INVERTING the ordering for values above
// 2^127. These read via as_u128 (round-trips the bits exactly), comparing in
// the true unsigned domain.

impl_cmp_compute! {
    compute_eq_u128: == for as_u128;
    compute_ne_u128: != for as_u128;
    compute_lt_u128: < for as_u128;
    compute_gt_u128: > for as_u128;
    compute_le_u128: <= for as_u128;
    compute_ge_u128: >= for as_u128;
}

// ---- Integer bitwise operations (indices 78–92) ----
// BitAnd/BitOr/BitXor for i32/i64/i128 families, Shl/Shr for i32/i64/i128 families.
// Read uniformly via `as_int_i128`; results are constructed with the target type.
// Note: the concrete bitwise compute_fns are generated by the `impl_int_ops` macro below.

// =========================================================================
// All primitive-type compute_fns (indices 92+): generated in full per type via the `paste` macro.
// =========================================================================
// Integers: 12 types × 12 ops = 144; floats: 4 types × 6 ops = 24; total = 168.
// Comparisons reuse the per-family shared versions (results are `bool`, inputs are
// read cross-type via `as_int_i128`/`as_float_f64`).
// Arithmetic/bitwise/unary are generated per concrete type, so results carry the
// correct tag and are truncated/wrapped at the type's width.
//
// Type spec table: (type name, Rust type, Value ctor, accessor, is_integer)
// Indices start at 92.

/// Generates the full set of compute_fns for a given integer type
/// (add/sub/mul/div/mod/bitand/bitor/bitxor/shl/shr/neg/bitnot).
///
/// Arithmetic logic reuses the pure arithmetic core in `Value.rs` (the `arith_*`
/// functions), shared by both the runtime and compile-time const-fold.
/// The compute_fn only handles Frame value fetches and Value wrapping; the
/// arithmetic itself has no Frame dependency.
macro_rules! impl_int_ops {
    ($ty:ident, $rust:ty, $ctor:ident, $acc:ident) => {
        pastey::paste! {
            pub fn [<compute_add_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::$ctor(crate::value::[<arith_add_$ty>](a, b))
            }
            pub fn [<compute_sub_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::$ctor(crate::value::[<arith_sub_$ty>](a, b))
            }
            pub fn [<compute_mul_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::$ctor(crate::value::[<arith_mul_$ty>](a, b))
            }
            pub fn [<compute_div_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                match crate::value::[<arith_div_$ty>](a, b) {
                    Some(v) => Value::$ctor(v),
                    None => make_arith_throw("DivideByZero", "integer divide by zero"),
                }
            }
            pub fn [<compute_mod_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                match crate::value::[<arith_mod_$ty>](a, b) {
                    Some(v) => Value::$ctor(v),
                    None => make_arith_throw("DivideByZero", "integer modulo by zero"),
                }
            }
            pub fn [<compute_bitand_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::$ctor(crate::value::[<arith_bitand_$ty>](a, b))
            }
            pub fn [<compute_bitor_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::$ctor(crate::value::[<arith_bitor_$ty>](a, b))
            }
            pub fn [<compute_bitxor_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::$ctor(crate::value::[<arith_bitxor_$ty>](a, b))
            }
            pub fn [<compute_shl_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let shift = with_forced_input(frame, inputs[1], Value::as_i32);
                match crate::value::[<arith_shl_$ty>](a, shift) {
                    Some(v) => Value::$ctor(v),
                    None => make_arith_throw("ShiftOutOfRange", "shift amount out of range"),
                }
            }
            pub fn [<compute_shr_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let shift = with_forced_input(frame, inputs[1], Value::as_i32);
                match crate::value::[<arith_shr_$ty>](a, shift) {
                    Some(v) => Value::$ctor(v),
                    None => make_arith_throw("ShiftOutOfRange", "shift amount out of range"),
                }
            }
            pub fn [<compute_neg_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                Value::$ctor(crate::value::[<arith_neg_$ty>](a))
            }
            pub fn [<compute_bitnot_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                Value::$ctor(crate::value::[<arith_bitnot_$ty>](a))
            }
        }
    };
}

/// Generates the full set of compute_fns for a given float type (add/sub/mul/div/mod/neg).
///
/// Arithmetic logic reuses the pure arithmetic core in `Value.rs` (the `arith_*` functions).
macro_rules! impl_float_ops {
    ($ty:ident, $rust:ty, $ctor:ident, $acc:ident) => {
        pastey::paste! {
            pub fn [<compute_add_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::$ctor(crate::value::[<arith_add_$ty>](a, b))
            }
            pub fn [<compute_sub_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::$ctor(crate::value::[<arith_sub_$ty>](a, b))
            }
            pub fn [<compute_mul_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::$ctor(crate::value::[<arith_mul_$ty>](a, b))
            }
            pub fn [<compute_div_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::$ctor(crate::value::[<arith_div_$ty>](a, b))
            }
            pub fn [<compute_mod_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                let b = with_forced_input(frame, inputs[1], Value::$acc);
                Value::$ctor(crate::value::[<arith_mod_$ty>](a, b))
            }
            pub fn [<compute_neg_$ty>](frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
                let graph = ctx.graph;
                let n = frame.node_for_compute(node, graph);
                let inputs = graph.inputs(n.inputs_offset, n.input_count);
                let a = with_forced_input(frame, inputs[0], Value::$acc);
                Value::$ctor(crate::value::[<arith_neg_$ty>](a))
            }
        }
    };
}

// Integer type expansion (12 types × 12 ops = 144 functions)
impl_int_ops!(i8, i8, i8, as_i8);
impl_int_ops!(i16, i16, i16, as_i16);
impl_int_ops!(i32, i32, i32, as_i32);
impl_int_ops!(i64, i64, i64, as_i64);
impl_int_ops!(i128, i128, i128, as_i128);
impl_int_ops!(u8, u8, u8, as_u8);
impl_int_ops!(u16, u16, u16, as_u16);
impl_int_ops!(u32, u32, u32, as_u32);
impl_int_ops!(u64, u64, u64, as_u64);
impl_int_ops!(u128, u128, u128, as_u128);
impl_int_ops!(isize, isize, isize_val, as_isize);
impl_int_ops!(usize, usize, usize_val, as_usize);

// Float type expansion (4 types × 6 ops = 24 functions)
impl_float_ops!(f16, F16, f16, as_f16);
impl_float_ops!(f32, f32, f32, as_f32);
impl_float_ops!(f64, f64, f64, as_f64);
impl_float_ops!(f128, F128, f128, as_f128);

// ---- f64 comparisons (indices 16–21; arithmetic/unary generated by macro) ----

impl_cmp_compute! {
    compute_eq_f64: == for as_f64;
    compute_ne_f64: != for as_f64;
    compute_lt_f64: < for as_f64;
    compute_gt_f64: > for as_f64;
    compute_le_f64: <= for as_f64;
    compute_ge_f64: >= for as_f64;
}

// ---- f128 comparisons (indices 302–307): IEEE 754 semantics, no precision loss via to_f64 ----
// F128's derived `PartialEq` is a bit-pattern comparison (so `NaN == NaN` is `true`),
// which cannot be used directly for IEEE semantics. Implemented manually here:
//   - NaN compared with anything: eq/lt/gt/le/ge → false, ne → true
//   - -0 == +0 (treated as equal when only the sign bit differs)
//   - Otherwise uses the `totalOrder` sort key (sign-aware bit-pattern)

/// F128 NaN test.
#[inline]
fn f128_is_nan(bits: u128) -> bool {
    (bits >> 112) & 0x7FFF == 0x7FFF && (bits & ((1u128 << 112) - 1)) != 0
}

/// F128 `totalOrder` sort key (for non-NaN values).
#[inline]
fn f128_sort_key(bits: u128) -> u128 {
    // Negative (sign=1): flip all bits → maps to [0, 0x7FFF...FFF].
    // Positive (sign=0): set the sign bit → maps to [0x8000...000, 0xFFFF...FFF].
    // This makes -0 < +0 (totalOrder semantics), -Inf < +Inf, etc.
    if (bits >> 127) != 0 {
        !bits
    } else {
        bits | (1u128 << 127)
    }
}

// ---- F128 comparisons (unified via helper to eliminate 6x duplicated NaN-check logic) ----
const F128_NONZERO_MASK: u128 = 0x7FFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF;

/// Common F128 comparison dispatch: extracts bytes, checks NaN, delegates to `logic`.
/// `nan_result` is the value returned when either operand is NaN (true for ne, false for all others).
#[inline]
fn f128_cmp_with<F>(
    frame: &mut Frame,
    node: NodeId,
    ctx: &EvalContext,
    nan_result: bool,
    logic: F,
) -> Value
where
    F: FnOnce(u128, u128) -> bool,
{
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let a = with_forced_input(frame, inputs[0], Value::as_f128);
    let b = with_forced_input(frame, inputs[1], Value::as_f128);
    let ab = u128::from_le_bytes(a.0);
    let bb = u128::from_le_bytes(b.0);
    let result = if f128_is_nan(ab) || f128_is_nan(bb) {
        nan_result
    } else {
        logic(ab, bb)
    };
    Value::bool_val(result)
}

// Shared F128 comparison kernels (bit-pattern operands). Single source of
// truth for both the compute_fns and the scalar fast path — the two
// must never diverge (NaN and ±0 semantics are deliberate here).
// BUGFIX (2026-09-03): le/ge used strict </> — equal operands returned false.

// NaN handling lives INSIDE the kernels (comparisons false, ne true) so both
// the compute_fns and the scalar fast path share identical semantics.

/// eq: bit-equal (non-NaN), or both operands zero (any sign); NaN → false.
pub(crate) fn f128_eq_bits(ab: u128, bb: u128) -> bool {
    if f128_is_nan(ab) || f128_is_nan(bb) {
        return false;
    }
    ab == bb || (ab | bb) & F128_NONZERO_MASK == 0
}
/// ne: complement of eq; NaN → true.
pub(crate) fn f128_ne_bits(ab: u128, bb: u128) -> bool {
    if f128_is_nan(ab) || f128_is_nan(bb) {
        return true;
    }
    ab != bb && (ab | bb) & F128_NONZERO_MASK != 0
}
/// lt: strict totalOrder; equal/both-zero/NaN → false.
pub(crate) fn f128_lt_bits(ab: u128, bb: u128) -> bool {
    !f128_is_nan(ab)
        && !f128_is_nan(bb)
        && (ab | bb) & F128_NONZERO_MASK != 0
        && f128_sort_key(ab) < f128_sort_key(bb)
}
/// gt: strict totalOrder; equal/both-zero/NaN → false.
pub(crate) fn f128_gt_bits(ab: u128, bb: u128) -> bool {
    !f128_is_nan(ab)
        && !f128_is_nan(bb)
        && (ab | bb) & F128_NONZERO_MASK != 0
        && f128_sort_key(ab) > f128_sort_key(bb)
}
/// le: both-zero true; otherwise key(ab) <= key(bb); NaN → false.
pub(crate) fn f128_le_bits(ab: u128, bb: u128) -> bool {
    if f128_is_nan(ab) || f128_is_nan(bb) {
        return false;
    }
    (ab | bb) & F128_NONZERO_MASK == 0 || f128_sort_key(ab) <= f128_sort_key(bb)
}
/// ge: both-zero true; otherwise key(ab) >= key(bb); NaN → false.
pub(crate) fn f128_ge_bits(ab: u128, bb: u128) -> bool {
    if f128_is_nan(ab) || f128_is_nan(bb) {
        return false;
    }
    (ab | bb) & F128_NONZERO_MASK == 0 || f128_sort_key(ab) >= f128_sort_key(bb)
}

pub fn compute_eq_f128(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    f128_cmp_with(frame, node, ctx, false, f128_eq_bits)
}
pub fn compute_ne_f128(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    f128_cmp_with(frame, node, ctx, true, f128_ne_bits)
}
pub fn compute_lt_f128(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    f128_cmp_with(frame, node, ctx, false, f128_lt_bits)
}
pub fn compute_gt_f128(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    f128_cmp_with(frame, node, ctx, false, f128_gt_bits)
}
pub fn compute_le_f128(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    f128_cmp_with(frame, node, ctx, false, f128_le_bits)
}
pub fn compute_ge_f128(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    f128_cmp_with(frame, node, ctx, false, f128_ge_bits)
}

// ---- bool logic (indices 22–24, 27) ----

/// compute_fn: bool AND (reuses the pure arithmetic core).
pub fn compute_and_bool(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let a = with_forced_input(frame, inputs[0], Value::as_bool);
    let b = with_forced_input(frame, inputs[1], Value::as_bool);
    Value::bool_val(crate::value::arith_and_bool(a, b))
}

/// compute_fn: bool OR (reuses the pure arithmetic core).
pub fn compute_or_bool(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let a = with_forced_input(frame, inputs[0], Value::as_bool);
    let b = with_forced_input(frame, inputs[1], Value::as_bool);
    Value::bool_val(crate::value::arith_or_bool(a, b))
}

/// compute_fn: bool NOT (unary, reuses the pure arithmetic core).
pub fn compute_not_bool(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let a = with_forced_input(frame, inputs[0], Value::as_bool);
    Value::bool_val(crate::value::arith_not_bool(a))
}

/// compute_fn: bool equality.
pub fn compute_eq_bool(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let a = with_forced_input(frame, inputs[0], Value::as_bool);
    let b = with_forced_input(frame, inputs[1], Value::as_bool);
    Value::bool_val(a == b)
}

/// compute_fn: bool inequality (symmetric with `eq_bool`).
pub fn compute_ne_bool(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let a = with_forced_input(frame, inputs[0], Value::as_bool);
    let b = with_forced_input(frame, inputs[1], Value::as_bool);
    Value::bool_val(a != b)
}

// ---- throw wrapping (index 28, no try-catch) ----

/// compute_fn: wraps a value as `ThrowVal(Err)` (used by `throw` statements).
///
/// Frond has no try-catch; `throw` produces a `ThrowVal(Err)` plus a `Return`
/// signal that propagates up to the top level. The Err payload holds the thrown
/// value itself (before Bug #27 was fixed, the original type was wrapped as an
/// `Error(value:v)` record, requiring `Error(Error(v))` nested destructuring).
/// - Input is a `ThrowVal` (already a thrown value) → returned directly (idempotent).
/// - Any other value (scalar/Str/Record/Adt/Array) → wrapped directly as `ThrowVal(Err(v))`.
pub fn compute_throw_wrap_err(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> NodeResult {
    use crate::value::{HeapObj, ThrowPayload, ThrowValue};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let v = force_input(frame, inputs[0]);
    // Already a ThrowVal → re-throw directly (idempotent, supports re-throw).
    if let Some(HeapObj::ThrowVal(_)) = v.heap_obj() {
        return NodeResult::Return(v);
    }
    // Any value becomes the Err payload directly (the original type is no longer wrapped as an Error record).
    let throw_val = Value::ref_val(HeapObj::ThrowVal(ThrowValue {
        payload: ThrowPayload::Err(v),
    }));
    NodeResult::Return(throw_val)
}

/// compute_fn: wraps a value as `ThrowVal(Ok(val))` (used by the `Ok` constructor).
pub fn compute_throw_ok(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{HeapObj, ThrowPayload, ThrowValue};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let val = force_input(frame, inputs[0]);
    Value::ref_val(HeapObj::ThrowVal(ThrowValue {
        payload: ThrowPayload::Ok(val),
    }))
}

/// compute_fn: wraps a value as `ThrowVal(Err(v))` (used by the `Err` constructor).
///
/// The input is typically the result of a `record_construct` node (Record/Adt),
/// but the `Err` constructor treats any value type uniformly: it wraps it
/// directly as `ThrowVal(Err(v))`. Consistent with `compute_throw_wrap_err`, it
/// no longer wraps the original type as `Error(value:v)` (Bug #27).
pub fn compute_throw_err(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{HeapObj, ThrowPayload, ThrowValue};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let v = force_input(frame, inputs[0]);
    Value::ref_val(HeapObj::ThrowVal(ThrowValue {
        payload: ThrowPayload::Err(v),
    }))
}

/// compute_fn (idx 46): the `?` operator (Propagate).
///
/// Input is a `ThrowVal`:
/// - `Ok(val)` → returns `NodeResult::Value(val)` (unwrapped).
/// - `Err(err)` → returns `NodeResult::Return(ThrowVal(Err))`, causing the
///   function to return early with the error.
///
/// Input is a Nullable value:
/// - `null` → returns `NodeResult::Return(null)`, causing the function to
///   return early with null.
/// - non-null → returns `NodeResult::Value(v)` (nullable and non-null values
///   share the same representation, so the value is passed through directly).
pub fn compute_propagate(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> NodeResult {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let v = force_input(frame, inputs[0]);

    if let Some(crate::value::HeapObj::ThrowVal(tv)) = v.heap_obj() {
        match &tv.payload {
            crate::value::ThrowPayload::Ok(val) => NodeResult::Value(val.clone()),
            crate::value::ThrowPayload::Err(_) => {
                // Error propagation: return Return carrying the original ThrowVal(Err), which propagates up the call stack.
                NodeResult::Return(v.clone())
            }
        }
    } else if v.is_null() {
        // Nullable propagation: when the value is null, return Return carrying null to exit early.
        NodeResult::Return(v.clone())
    } else {
        // Non-null Nullable value: pass through directly.
        NodeResult::Value(v)
    }
}

/// `compute_fn` (idx 325): dynamic FFI call for stdlib `@extern("C") #{ }#` functions.
///
/// Reads the `dyn_ffi_info` metadata (symbol + `AbiSig`), marshals the arguments with
/// [`crate::ffi::Marshal`], resolves the symbol address by name via [`crate::ffi::Symbols`]
/// (dlsym self-lookup + cache), and finally invokes it under the C ABI via
/// [`crate::ffi::Abi::CallDynamic::call_dynamic`]. Errors (missing symbol, ABI dispatch
/// failure) become `FfiError` throw values.
///
/// The symbols are compiled and linked into the frond binary by build.rs and resolved at
/// runtime by the system dynamic loader (dlsym / GetProcAddress) — no compile-time binding
/// table is needed.
pub fn compute_dyn_ffi_call(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let info = graph
        .dyn_ffi_info_ref(node.0 as usize)
        .expect("compute_dyn_ffi_call: no dyn_ffi_info");

    // Use the recorded arg_count to separate real args from the trailing effect dependency.
    let arg_count = info.arg_count as usize;
    let mut args = Vec::with_capacity(arg_count);
    for i in 0..arg_count.min(inputs.len()) {
        args.push(force_input(frame, inputs[i]));
    }

    // Marshal Value → AbiSlot
    let mut marshaled = match crate::ffi::Marshal::encode_args(&info.sig, &args) {
        Ok(m) => m,
        Err(e) => {
            return make_ffi_error("CallFailed", &e);
        }
    };

    // Resolve the symbol address by name (dlsym self-lookup + cache).
    let fn_ptr = match crate::ffi::Symbols::resolve(&info.symbol) {
        Some(ptr) => ptr,
        None => {
            return make_ffi_error(
                "SymbolNotFound",
                &format!(
                    "FFI: symbol '{}' not found (dlsym self-lookup failed)",
                    info.symbol
                ),
            )
        }
    };

    // ABI dynamic call (marshaled must outlive this call for str NULL buffers)
    let result =
        match crate::ffi::Abi::CallDynamic::call_dynamic(&info.sig, fn_ptr, &marshaled.slots) {
            Ok(ret) => {
                // u8[] out-params: copy C-side mutations back into the array heap objects.
                crate::ffi::Marshal::apply_writebacks(&mut marshaled);
                crate::ffi::Marshal::decode_ret(&info.sig.ret, ret)
            }
            Err(e) => make_ffi_error("CallFailed", e),
        };
    // Explicitly hold marshaled until after the call completes.
    drop(marshaled);
    result
}

// =========================================================================
// Lib / ForeignFn compute_fns (337-342)
//
// Builtin native-library interop: Lib.open / Lib.embed construct `Lib` handles
// (dlopen / LoadLibraryW via platform::Dylib), lib.lookup resolves a symbol and
// builds a runtime AbiSig (params from the signature string, ret from the
// static ForeignFn[R] annotation carried as the lib_ret_kinds metadata tag),
// and f.call marshals engine Values and invokes the address under the C ABI —
// the same Marshal/Dispatch/decode_ret path as compute_dyn_ffi_call.
// =========================================================================

/// Wraps a value as `ThrowVal(Ok(val))` (mirror of make_error_throw).
fn make_ok_throw(val: Value) -> Value {
    use crate::value::{HeapObj, ThrowPayload, ThrowValue};
    Value::ref_val(HeapObj::ThrowVal(ThrowValue {
        payload: ThrowPayload::Ok(val),
    }))
}

/// Preserve the declared FfiError fields so callers can inspect and match kind.
fn make_ffi_error(kind: &str, message: &str) -> Value {
    use crate::value::{HeapObj, RecordRef, RecordShape, ShapeKind, ThrowPayload, ThrowValue};

    fn shape(type_name: &str, constructor: &str, names: &[&str]) -> std::sync::Arc<RecordShape> {
        let (field_packs, pack_offsets, value_region_bytes) =
            RecordShape::compute_layout(&vec![crate::value::PACK_VALUE_SLOT; names.len()]);
        std::sync::Arc::new(RecordShape {
            type_name: type_name.into(),
            constructor: constructor.into(),
            field_names: names.iter().map(|name| Some((*name).into())).collect::<Vec<_>>().into(),
            kind: ShapeKind::Adt,
            field_packs,
            pack_offsets,
            value_region_bytes,
            disc: crate::value::ctor_disc(type_name, constructor),
        })
    }

    let kind = Value::Record(RecordRef::new(shape("FfiErrorKind", kind, &[]), vec![]));
    let error = Value::Record(RecordRef::new(
        shape("FfiError", "FfiError", &["kind", "message"]),
        vec![kind, Value::str_val(message)],
    ));
    Value::ref_val(HeapObj::ThrowVal(ThrowValue {
        payload: ThrowPayload::Err(error),
    }))
}

fn thread_result(result: Result<Value, String>) -> Value {
    use crate::value::{HeapObj, RecordRef, RecordShape, ShapeKind, ThrowPayload, ThrowValue};
    match result {
        Ok(value) => make_ok_throw(value),
        Err(message) => {
            // Use a normal named-field ADT so both err.message and
            // ThreadError(message) patterns see the declared payload.
            let (field_packs, pack_offsets, value_region_bytes) =
                RecordShape::compute_layout(&[crate::value::PACK_VALUE_SLOT]);
            let shape = std::sync::Arc::new(RecordShape {
                type_name: "ThreadError".into(),
                constructor: "ThreadError".into(),
                field_names: vec![Some("message".into())].into(),
                kind: ShapeKind::Adt,
                field_packs,
                pack_offsets,
                value_region_bytes,
                disc: crate::value::ctor_disc("ThreadError", "ThreadError"),
            });
            let error = Value::Record(RecordRef::new(shape, vec![Value::str_from_string(message)]));
            Value::ref_val(HeapObj::ThrowVal(ThrowValue {
                payload: ThrowPayload::Err(error),
            }))
        }
    }
}

pub fn compute_thread_spawn(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let task = force_input(frame, inputs[0]);
    thread_result(crate::engine::Thread::spawn(graph, &task))
}

pub fn compute_thread_join(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let handle = force_input(frame, inputs[0]);
    thread_result(crate::engine::Thread::join(&handle))
}

pub fn compute_thread_current_id(_: &mut Frame, _: NodeId, _: &EvalContext) -> Value {
    Value::u64(crate::engine::Thread::current_id())
}

pub fn compute_thread_yield_now(_: &mut Frame, _: NodeId, _: &EvalContext) -> Value {
    std::thread::yield_now();
    Value::VOID
}

pub fn compute_thread_is_finished(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let handle = force_input(frame, inputs[0]);
    thread_result(crate::engine::Thread::is_finished(&handle))
}

/// lib_ret_kinds tag ↔ AbiType. The tag is the single-source encoding of the
/// static `ForeignFn[R]` return annotation (see Builder::lib lowering).
pub fn lib_ret_kind_to_abi(tag: u8) -> crate::ffi::Abi::AbiType {
    use crate::ffi::Abi::AbiType;
    match tag {
        1 => AbiType::Int {
            bits: 8,
            signed: true,
        },
        2 => AbiType::Int {
            bits: 16,
            signed: true,
        },
        3 => AbiType::Int {
            bits: 32,
            signed: true,
        },
        4 => AbiType::Int {
            bits: 64,
            signed: true,
        },
        5 => AbiType::Int {
            bits: 8,
            signed: false,
        },
        6 => AbiType::Int {
            bits: 16,
            signed: false,
        },
        7 => AbiType::Int {
            bits: 32,
            signed: false,
        },
        8 => AbiType::Int {
            bits: 64,
            signed: false,
        },
        9 => AbiType::Float32,
        10 => AbiType::Float64,
        11 => AbiType::Int {
            bits: 8,
            signed: false,
        }, // bool
        12 => AbiType::Int {
            bits: 32,
            signed: false,
        }, // char
        13 => AbiType::Ptr,
        _ => AbiType::Void,
    }
}

/// Frond scalar type name → lib_ret_kinds tag (Builder side). Mirrors
/// `lib_ret_kind_to_abi`; returns 0 (void) for anything else.
pub fn abi_name_to_lib_ret_kind(name: &str) -> u8 {
    match name {
        "i8" => 1,
        "i16" => 2,
        "i32" => 3,
        "i64" => 4,
        "isize" => 4,
        "u8" => 5,
        "u16" => 6,
        "u32" => 7,
        "u64" => 8,
        "usize" => 8,
        "f32" => 9,
        "f64" => 10,
        "bool" => 11,
        "char" => 12,
        _ if name.starts_with('*') => 13,
        _ => 0,
    }
}

/// Extracts a `&str` from a forced input value (None when not a str heap obj).
fn input_str(v: &Value) -> Option<&str> {
    v.as_str()
}

/// FNV-1a 64 over the resource bytes — collision-safe filename component for
/// the embed extraction cache.
fn fnv64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Global extraction cache: content hash → extracted temp-file path. Ensures
/// one write per distinct embedded blob per process (and, because the target
/// file is hash-named, reuses files left by previous runs).
static EMBED_CACHE: std::sync::OnceLock<
    std::sync::Mutex<rustc_hash::FxHashMap<u64, std::path::PathBuf>>,
> = std::sync::OnceLock::new();

/// Extract embedded resource bytes to the temp dir (hash-named, idempotent)
/// and return the path.
fn extract_embedded(name: &str, bytes: &[u8]) -> Result<std::path::PathBuf, String> {
    let cache = EMBED_CACHE.get_or_init(|| std::sync::Mutex::new(rustc_hash::FxHashMap::default()));
    let hash = fnv64(bytes);
    if let Some(p) = cache.lock().unwrap().get(&hash) {
        return Ok(p.clone());
    }
    // Preserve the original extension so Windows resolves SxS/dependent dlls by name.
    let base = name.rsplit(['/', '\\']).next().unwrap_or("blob");
    let ext = std::path::Path::new(base)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let file_name = format!("frond-embed-{:016x}{}", hash, ext);
    let path = std::env::temp_dir().join(file_name);
    if !path.exists() {
        std::fs::write(&path, bytes)
            .map_err(|e| format!("embed extract to '{}' failed: {}", path.display(), e))?;
    }
    cache.lock().unwrap().insert(hash, path.clone());
    Ok(path)
}

/// Opens a native library by path and wraps it as a `Lib` value (Throw).
fn open_lib_value(path: &str) -> Value {
    match crate::platform::Dylib::open(path) {
        Ok(handle) => {
            let shared = std::sync::Arc::new(crate::value::LibShared {
                handle,
                path: path.to_string(),
                closed: std::sync::atomic::AtomicBool::new(false),
            });
            make_ok_throw(Value::ref_val(crate::value::HeapObj::LibVal(
                crate::value::LibValue { shared },
            )))
        }
        Err(e) => make_ffi_error("OpenFailed", &format!("Lib.open('{}'): {}", path, e)),
    }
}

/// compute_fn (337): `Lib.open(path)` — dlopen/LoadLibraryW by path.
/// inputs[0] = path str (+ trailing effect dep).
pub fn compute_lib_open(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let path_val = force_input(frame, inputs[0]);
    match input_str(&path_val) {
        Some(path) => open_lib_value(path),
        None => make_ffi_error("Other", "Lib.open: path argument is not a str"),
    }
}

/// compute_fn (338): `Lib.embed(path)` — extract the build-time resource
/// recorded under `embed_infos[node]` to the temp cache and load it.
/// Reads no runtime inputs (the path literal was captured at build time).
pub fn compute_lib_embed(_frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    let graph = ctx.graph;
    let res_idx = graph
        .embed_info(node.0 as usize)
        .expect("compute_lib_embed: no embed_info") as usize;
    let (name, bytes) = match graph.resource(res_idx) {
        Some(r) => r,
        None => return make_ffi_error("Other", "Lib.embed: resource missing from artifact"),
    };
    let bytes: &[u8] = bytes;
    match extract_embedded(&name, bytes) {
        Ok(path) => {
            let p = path.to_string_lossy().into_owned();
            open_lib_value(&p)
        }
        Err(e) => make_ffi_error("OpenFailed", &format!("Lib.embed('{}'): {}", name, e)),
    }
}

/// compute_fn (339): `lib.lookup(name, args_sig): Throw[ForeignFn[R], FfiError]`.
/// The AbiSig return comes from the static R (lib_ret_kinds metadata);
/// params come from the runtime signature string.
pub fn compute_lib_lookup(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{ForeignFnValue, HeapObj, LibValue};
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let lib_val = force_input(frame, inputs[0]);
    let name_val = force_input(frame, inputs[1]);
    let sig_val = force_input(frame, inputs[2]);

    let shared = match lib_val.heap_obj() {
        Some(HeapObj::LibVal(LibValue { shared })) => shared.clone(),
        _ => return make_ffi_error("Other", "lib.lookup: receiver is not a Lib"),
    };
    if shared.closed.load(std::sync::atomic::Ordering::SeqCst) {
        return make_ffi_error(
            "LibClosed",
            &format!("lib.lookup: library '{}' is closed", shared.path),
        );
    }
    let (name, sig_str) = match (input_str(&name_val), input_str(&sig_val)) {
        (Some(n), Some(s)) => (n, s),
        _ => {
            return make_ffi_error(
                "BadSignature",
                "lib.lookup: name and args signature must be str",
            )
        }
    };
    let ret_tag = graph.lib_ret_kind(node.0 as usize).unwrap_or(0);
    let sig = match crate::ffi::Abi::parse_arg_sig(sig_str, lib_ret_kind_to_abi(ret_tag)) {
        Ok(s) => s,
        Err(e) => return make_ffi_error("BadSignature", &format!("lib.lookup('{}'): {}", name, e)),
    };
    match crate::platform::Dylib::symbol(shared.handle, name) {
        Some(addr) => make_ok_throw(Value::ref_val(HeapObj::ForeignFnVal(ForeignFnValue {
            shared,
            addr,
            sig,
            name: name.to_string(),
        }))),
        None => make_ffi_error(
            "SymbolNotFound",
            &format!(
                "lib.lookup: symbol '{}' not found in '{}'",
                name, shared.path
            ),
        ),
    }
}

/// compute_fn (340): `lib.has_symbol(name): bool`.
pub fn compute_lib_has_symbol(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{HeapObj, LibValue};
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let lib_val = force_input(frame, inputs[0]);
    let name_val = force_input(frame, inputs[1]);
    let found = match lib_val.heap_obj() {
        Some(HeapObj::LibVal(LibValue { shared })) => {
            let name = input_str(&name_val).unwrap_or("");
            !shared.closed.load(std::sync::atomic::Ordering::SeqCst)
                && crate::platform::Dylib::symbol(shared.handle, name).is_some()
        }
        _ => false,
    };
    Value::bool_val(found)
}

/// compute_fn (350): `lib.address_of(name): u64` — raw symbol address, 0 when
/// missing or the library is closed. Feeds address-taking C APIs (e.g.
/// mbedtls_ssl_set_bio's send/recv callbacks) without a callable ForeignFn
/// indirection; pair with has_symbol when a 0 needs a diagnostic.
pub fn compute_lib_address_of(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{HeapObj, LibValue};
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let lib_val = force_input(frame, inputs[0]);
    let name_val = force_input(frame, inputs[1]);
    let addr = match lib_val.heap_obj() {
        Some(HeapObj::LibVal(LibValue { shared })) => {
            let name = input_str(&name_val).unwrap_or("");
            if shared.closed.load(std::sync::atomic::Ordering::SeqCst) {
                0u64
            } else {
                match crate::platform::Dylib::symbol(shared.handle, name) {
                    Some(addr) => addr as usize as u64,
                    None => 0u64,
                }
            }
        }
        _ => 0u64,
    };
    Value::u64(addr)
}

/// compute_fn (341): `lib.close(): void` — idempotent; the shared handle makes
/// all derived ForeignFns reject further calls.
pub fn compute_lib_close(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{HeapObj, LibValue};
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let lib_val = force_input(frame, inputs[0]);
    if let Some(HeapObj::LibVal(LibValue { shared })) = lib_val.heap_obj() {
        if !shared
            .closed
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            crate::platform::Dylib::close(shared.handle);
        }
    }
    Value::VOID
}

/// compute_fn (342): `f.call(a1..an): Throw[R, FfiError]` — any arity.
/// inputs[0] = ForeignFn; arg count from the shared closure_call_arg_count
/// metadata slot; marshal → dispatch → writeback → decode, like
/// compute_dyn_ffi_call but with the address+sig carried by the value.
pub fn compute_ffn_call(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::HeapObj;
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let ffn_val = force_input(frame, inputs[0]);
    let ffn = match ffn_val.heap_obj() {
        Some(HeapObj::ForeignFnVal(f)) => f.clone(),
        _ => return make_ffi_error("Other", "call: receiver is not a ForeignFn"),
    };
    if ffn.shared.closed.load(std::sync::atomic::Ordering::SeqCst) {
        return make_ffi_error(
            "LibClosed",
            &format!(
                "call '{}': library '{}' is closed",
                ffn.name, ffn.shared.path
            ),
        );
    }
    let arg_count = graph.closure_call_arg_count(node.0 as usize).unwrap_or(0) as usize;
    let mut args = Vec::with_capacity(arg_count);
    for i in 0..arg_count.min(inputs.len().saturating_sub(1)) {
        args.push(force_input(frame, inputs[i + 1]));
    }
    // Evaluating an argument can close this library through another alias.
    if ffn.shared.closed.load(std::sync::atomic::Ordering::SeqCst) {
        return make_ffi_error(
            "LibClosed",
            &format!("call '{}': library '{}' is closed", ffn.name, ffn.shared.path),
        );
    }
    let mut marshaled = match crate::ffi::Marshal::encode_args(&ffn.sig, &args) {
        Ok(m) => m,
        Err(e) => return make_ffi_error("CallFailed", &format!("call '{}': {}", ffn.name, e)),
    };
    let result =
        match crate::ffi::Abi::CallDynamic::call_dynamic(&ffn.sig, ffn.addr, &marshaled.slots) {
            Ok(ret) => {
                crate::ffi::Marshal::apply_writebacks(&mut marshaled);
                let v = crate::ffi::Marshal::decode_ret(&ffn.sig.ret, ret);
                make_ok_throw(v)
            }
            Err(e) => make_ffi_error("CallFailed", &format!("call '{}': {}", ffn.name, e)),
        };
    drop(marshaled);
    result
}

// =========================================================================
// Standalone reflect compute_fns (290–291)
//
// Split out of `compute_ffi_call` to avoid coupling lazy-force logic with FFI
// dispatch. These are the only reflect operations that involve forcing a
// LazyValue; once separated:
//   - they no longer depend on `ffi_call_name` metadata,
//   - they do not go through the FFI dispatch path, and
//   - the lazy-force logic is colocated with the reflect formatting logic.
// =========================================================================

/// compute_fn (idx 288): `format(x)` / `x.format()` — any value → str.
///
/// Before formatting, forces evaluation of the LazyValue (if the input is
/// lazy), then calls `value::format_value`. Does not depend on
/// `ffi_call_name`; reads `inputs[0]` directly.
pub fn compute_reflect_format(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    let s = crate::value::format_value(&v, 0);
    Value::str_val(&s)
}

/// compute_fn (idx 289): scalar value → str.
///
/// Semantically identical to `compute_reflect_format` (both go through
/// `format_value`); kept as a distinct id for historical compatibility
/// (the two were once separate `@extern("C")` primitives).
pub fn compute_reflect_scalar_to_str(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    let s = crate::value::format_value(&v, 0);
    Value::str_val(&s)
}

// =========================================================================
// reflect compute_fns (326-336): standalone reflect primitives.
// Replaces the @builtin + REFLECT_ENTRIES + CF_FFI_CALL dispatch path.
// Each reads inputs[0] as the receiver value (+ inputs[1] as optional index)
// and delegates to the pure-Rust helpers (`reflect_kind`, `reflect_type_name`,
// etc.) defined earlier in this file, or to value/Reflect.rs for layout.
// =========================================================================

/// compute_fn (326): `v.kind()` → u8 (TypeKind, see types/kind).
pub fn compute_reflect_kind(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    Value::u8(reflect_kind(&v))
}

/// compute_fn (327): `v.type_name()` → str.
pub fn compute_reflect_type_name(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    let name = reflect_type_name(&v);
    Value::str_val(&name)
}

/// compute_fn (328): `v.kind()` → str ("Record"/"Adt"/"Primitive"/...).
pub fn compute_reflect_kind_str(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    let s = reflect_kind_str(&v);
    Value::str_val(s)
}

/// compute_fn (329): `v.size()` → u8 (scalar byte width; 0 for heap objects).
pub fn compute_reflect_size(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    let size: u8 = match &v {
        Value::Scalar(value) => value.tag().byte_width() as u8,
        _ => 0,
    };
    Value::u8(size)
}

/// compute_fn (330): `v.size()` → u32 (aggregate layout size estimate).
pub fn compute_reflect_layout_size(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    Value::u32(crate::value::reflect_layout_size(&v))
}

/// compute_fn (331): `v.alignment()` → u32.
pub fn compute_reflect_layout_align(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    Value::u32(crate::value::reflect_layout_alignment(&v))
}

/// compute_fn (332): `v.field_count()` → u16 (Record/Adt/Newtype/Array).
pub fn compute_reflect_field_count(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    let count: u16 = if let Some(rec) = v.as_record() {
        rec.field_count().min(u16::MAX as usize) as u16
    } else {
        match v.heap_obj() {
            Some(crate::value::HeapObj::Array(a)) => a.len().min(u16::MAX as usize) as u16,
            _ => 0,
        }
    };
    Value::u16(count)
}

/// compute_fn (333): `v.field_name(i)` → str.
pub fn compute_reflect_field_name(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    let i = with_forced_input(frame, inputs[1], Value::as_u16);
    let name = match v.as_record() {
        Some(rec) => rec
            .shape()
            .field_names
            .get(i as usize)
            .and_then(|n| n.as_ref().map(|s| s.to_string()))
            .unwrap_or_default(),
        None => String::new(),
    };
    Value::str_val(&name)
}

/// compute_fn (334): `v.field_value(i)` → Value (child value for recursive reflection).
pub fn compute_reflect_field_value(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    let i = with_forced_input(frame, inputs[1], Value::as_u16);
    if let Some(rec) = v.as_record() {
        return if (i as usize) < rec.field_count() {
            rec.field(i as usize)
        } else {
            Value::NULL
        };
    }
    match v.heap_obj() {
        Some(crate::value::HeapObj::Array(a)) => a.get(i as usize).unwrap_or(Value::NULL),
        _ => Value::NULL,
    }
}

/// compute_fn (335): `v.array_len()` → usize.
pub fn compute_reflect_array_len(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    let len = match v.heap_obj() {
        Some(crate::value::HeapObj::Array(a)) => a.len(),
        _ => 0,
    };
    Value::usize_val(len)
}

/// compute_fn (336): `v.adt_constructor()` → str.
pub fn compute_reflect_adt_ctor(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    let ctor = match v.as_record() {
        Some(r) => r.shape().constructor.to_string(),
        None => String::new(),
    };
    Value::str_val(&ctor)
}

/// compute_fn: type construction (collects field values from inputs and builds
/// a Record/Adt/Newtype HeapObj based on `kind`).
pub fn compute_record_construct(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::RecordRef;
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    // Iterator writes fields straight into the block tail (no intermediate
    // Vec<Value> heap round-trip on the construct hot path).
    let fields_iter = inputs
        .iter()
        .map(|&input_node| frame.get_value_by_global(input_node));
    let arity = inputs.len();
    // E8 nullary cache: a 0-input construct's value is metadata-determined —
    // build once per node, Arc-clone thereafter.
    if inputs.is_empty() {
        if let Some(&(_, ref v)) = frame.construct_cache.iter().find(|(g, _)| *g == node.0) {
            return v.clone();
        }
    }
    // Per-node shared shape (materialized at engine start): the instance
    // clones one Arc instead of allocating type_name + field_names (+ one
    // String per named field) on every construction.
    let shape = graph
        .record_shapes
        .get(node.0 as usize)
        .and_then(Option::as_ref)
        .expect("record construct node has no materialized shape")
        .clone();
    // All three kinds share the single-block representation; shape.kind
    // (materialized from RecordLitKind) preserves the observable kind.
    let _ = arity;
    let built = Value::Record(RecordRef::new_from_iter(shape, fields_iter));
    if inputs.is_empty() {
        frame.construct_cache.push((node.0, built.clone()));
    }
    built
}

/// compute_fn: record field access (fetches a field value from a Record/Adt by field name).
///
/// Unified mechanism: both Record and Adt use `find_field(name)` for name-based
/// lookup, independent of the compile-time `field_idx`. This eliminates the idx
/// fallback and any Record/Adt path divergence.
pub fn compute_record_field_get(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let record_val = force_input(frame, inputs[0]);
    let name = graph.field_set_name(node.0 as usize);
    let make_err = |msg: &str| make_error_throw("FieldError", msg);
    let Some(name) = name else {
        return make_err("field_get node has no field name");
    };
    if let Some(v) = record_val.record_field_get(name) {
        return v;
    }
    match record_val.heap_obj().and_then(|h| h.field_get(name)) {
        Some(v) => v,
        None => make_err(&format!("no such field '{}' on record", name)),
    }
}

/// compute_fn: array construction (collects elements from inputs and builds an ArrayValue).
pub fn compute_array_construct(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{ArrayValue, HeapObj};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let elements: Vec<Value> = inputs
        .iter()
        .map(|&input_node| frame.get_value_by_global(input_node))
        .collect();
    Value::ref_val(HeapObj::Array(ArrayValue::new_runtime(elements)))
}

/// compute_fn: array fill `[value, ..count]` (321).
/// inputs[0] = value to repeat, inputs[1] = count (integer).
/// Returns an array of `count` copies of `value`. Negative or zero count yields empty array.
pub fn compute_array_fill(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{ArrayValue, HeapObj};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let value = frame.get_value_by_global(inputs[0]);
    let count_raw = frame.get_value_by_global(inputs[1]).as_i64();
    if count_raw <= 0 {
        return Value::ref_val(HeapObj::Array(ArrayValue::new(Vec::new())));
    }
    let count = count_raw as usize;
    Value::ref_val(HeapObj::Array(ArrayValue::filled(value, count)))
}

/// compute_fn: stack-allocated record construction (288).
///
/// Used at allocation sites the analyzer marks as non-escaping.
/// The current implementation is identical to `compute_record_construct`
/// (under the Value model, `Arc` is the only reference mechanism), and is kept
/// as a separation point: once the Value model supports frame-local
/// allocation, this function can switch to genuine stack allocation.
pub fn compute_record_construct_stack(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    compute_record_construct(frame, node, ctx)
}

/// compute_fn: stack-allocated array construction (289).
///
/// Used at allocation sites the analyzer marks as non-escaping.
/// The current implementation is identical to `compute_array_construct`, kept
/// as a separation point.
pub fn compute_array_construct_stack(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    compute_array_construct(frame, node, ctx)
}

/// compute_fn: array indexing (fetches an element from an ArrayValue by i32 index).
/// Panics on out-of-bounds or negative index (Rust-style bounds checking).
pub fn compute_array_index(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let recv_val = force_input(frame, inputs[0]);
    let idx_raw = with_forced_input(frame, inputs[1], Value::as_i32);
    if idx_raw < 0 {
        panic!("index {} out of bounds (negative index)", idx_raw);
    }
    let idx = idx_raw as usize;
    if let Some(s) = recv_val.as_str() {
        return s
            .chars()
            .nth(idx)
            .map(|c| Value::char_val(c))
            .unwrap_or_else(|| panic!("index {} out of bounds (len {})", idx, s.chars().count()));
    }
    match recv_val.heap_obj() {
        Some(crate::value::HeapObj::Array(arr)) => arr
            .get(idx)
            .unwrap_or_else(|| panic!("index {} out of bounds (len {})", idx, arr.len())),
        _ => panic!("index on non-indexable type"),
    }
}

/// compute_fn: slicing `recv[start..end]` / `recv[start..=end]`.
///
/// Three inputs: recv, start, end. The `inclusive` flag is read from
/// `graph.slice_inclusive[node]`.
/// - str: sliced by codepoint index, returns a new str.
/// - array: sliced by element index, returns a new array.
/// Out-of-bounds indices are clamped to `[0, len]`, matching Rust slice
/// semantics (no panic).
pub fn compute_slice(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{ArrayValue, HeapObj};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let recv_val = force_input(frame, inputs[0]);
    let start = with_forced_input(frame, inputs[1], Value::as_usize);
    let mut end = with_forced_input(frame, inputs[2], Value::as_usize);
    let inclusive = graph.slice_inclusive(node.0 as usize);
    if inclusive {
        end = end.saturating_add(1);
    }
    let make_err = |msg: &str| make_error_throw("SliceError", msg);
    if let Some(s) = recv_val.as_str() {
        if s.is_ascii() {
            let clamped_start = start.min(s.len());
            let clamped_end = end.min(s.len());
            if clamped_start > clamped_end {
                return make_err(&format!("slice start {clamped_start} > end {clamped_end}"));
            }
            return Value::str_val(&s[clamped_start..clamped_end]);
        }
        if start > end {
            let clamped_start = start.min(s.chars().count());
            if clamped_start > end {
                return make_err(&format!("slice start {clamped_start} > end {end}"));
            }
            // Both bounds clamped to the end of the string.
            return Value::str_val("");
        }
        if start == end {
            return Value::str_val("");
        }
        let byte_offset = |text: &str, index: usize| {
            if index == 0 {
                return 0;
            }
            if index >= text.len() {
                return text.len();
            }
            let mut chars = text.chars();
            chars.nth(index - 1);
            text.len() - chars.as_str().len()
        };
        let tail = &s[byte_offset(s, start)..];
        let byte_end = byte_offset(tail, end - start);
        return Value::str_val(&tail[..byte_end]);
    }
    match recv_val.heap_obj() {
        Some(crate::value::HeapObj::Array(arr)) => {
            let len = arr.len();
            let s = start.min(len);
            let e = end.min(len);
            if s > e {
                return make_err(&format!("slice start {} > end {}", s, e));
            }
            // SoA is truth after marshal writebacks; slice from it when present.
            let (elements, scalar_soa) = if s == e {
                (Vec::new(), None)
            } else if let Some(soa) = &arr.scalar_soa {
                (Vec::new(), Some(soa.slice(s, e)))
            } else {
                (arr.elements[s..e].to_vec(), None)
            };
            Value::ref_val(HeapObj::Array(ArrayValue {
                elements,
                fixed_size: None,
                elem_is_ref: arr.elem_is_ref,
                scalar_soa,
            }))
        }
        _ => make_err("slice on non-sliceable type"),
    }
}

/// compute_fn: string concatenation `lhs + rhs` (both sides must be str).
///
/// Two inputs: lhs, rhs. Returns an error value if either side is not a str.
pub fn compute_str_concat(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let lhs = force_input(frame, inputs[0]);
    let rhs = force_input(frame, inputs[1]);
    let make_err = |msg: &str| make_error_throw("TypeError", msg);
    match (lhs.as_str(), rhs.as_str()) {
        (Some(a), Some(b)) => {
            let total_len = a
                .len()
                .checked_add(b.len())
                .expect("string length overflow");
            Value::str_from_parts([a, b].into_iter(), total_len)
        }
        _ => make_err("str concat on non-str operand"),
    }
}

/// compute_fn (idx 316): multi-input string concatenation.
///
/// All inputs (>=2) are concatenated into a single str in one pass, O(n) time complexity.
/// Used for the compile-time lowering of string interpolation `"a{b}c{d}e"`, replacing the chained `compute_str_concat` which is O(n^2).
/// Inputs have already been converted to str via `compute_reflect_format` in the Builder; here they are concatenated directly.
pub fn compute_str_multi_concat(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    let graph = ctx.graph;
    let n = frame.node_for_compute(node, graph);
    let inputs = graph.inputs(n.inputs_offset, n.input_count);
    if inputs.is_empty() {
        return Value::str_val("");
    }
    // First force-evaluate all inputs and collect Values (to avoid temporary Values being dropped during the loop, which would invalidate references)
    let mut vals: Vec<Value> = Vec::with_capacity(inputs.len());
    for &inp in inputs {
        vals.push(force_input(frame, inp));
    }
    // First pass: compute total length
    let mut total_len: usize = 0;
    for v in &vals {
        match v.as_str() {
            Some(s) => {
                total_len = total_len
                    .checked_add(s.len())
                    .expect("string length overflow");
            }
            None => return make_error_throw("TypeError", "str_multi_concat on non-str operand"),
        }
    }
    Value::str_from_parts(vals.iter().map(|v| v.as_str().unwrap()), total_len)
}

/// compute_fn (idx 317): string array join — `str[] + sep → str`.
///
/// One-shot O(n) concat, replacing the stdlib loop `result = result + seg` (O(n^2)).
/// inputs[0] = str[] array, inputs[1] = sep separator.
pub fn compute_str_array_join(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::HeapObj;
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let arr_val = force_input(frame, inputs[0]);
    let sep_val = force_input(frame, inputs[1]);
    let sep = match sep_val.as_str() {
        Some(s) => s,
        None => return make_error_throw("TypeError", "str_array_join: separator is not str"),
    };
    let array = match arr_val.heap_obj() {
        Some(HeapObj::Array(a)) => a,
        _ => return make_error_throw("TypeError", "str_array_join: first operand is not array"),
    };
    if array.is_empty() {
        return Value::str_val("");
    }
    if array.scalar_soa.is_some() {
        return make_error_throw("TypeError", "str_array_join: array element is not str");
    }
    let elements = &array.elements;
    let mut total_len = sep
        .len()
        .checked_mul(elements.len() - 1)
        .expect("string length overflow");
    for element in elements {
        let Some(s) = element.as_str() else {
            return make_error_throw("TypeError", "str_array_join: array element is not str");
        };
        total_len = total_len
            .checked_add(s.len())
            .expect("string length overflow");
    }
    let first = elements[0].as_str().unwrap();
    let rest = elements[1..]
        .iter()
        .flat_map(|v| [sep, v.as_str().unwrap()]);
    Value::str_from_parts(std::iter::once(first).chain(rest), total_len)
}

/// compute_fn (idx 340): `s.is_empty()` / `arr.is_empty()`.
///
/// Previously declared in Sema with no implementation (phantom method): calling
/// it built a Call node with no target and panicked the engine. Now lowered as
/// an intrinsic on str/array receivers.
pub fn compute_is_empty(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::HeapObj;
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let v = force_input(frame, inputs[0]);
    if let Some(s) = v.as_str() {
        return Value::bool_val(s.is_empty());
    }
    match v.heap_obj() {
        Some(HeapObj::Array(a)) => Value::bool_val(a.is_empty()),
        _ => make_error_throw("TypeError", "is_empty on non-str/non-array operand"),
    }
}

/// compute_fn (idx 268): global variable read.
///
/// No inputs; reads the value from `graph.global_var_storage[slot]`.
/// The slot index is obtained from `graph.global_load_slots[node]`.
/// Global variables do not depend on the frame chain, so any function can read them correctly.
pub fn compute_global_load(frame: &mut Frame, node: NodeId, _ctx: &EvalContext) -> Value {
    let slot = frame
        .graph
        .global_load_slot(node.0 as usize)
        .expect("global_load node has no slot");
    let storage = &frame.graph.global_var_storage;
    let guard = storage[slot as usize].lock().unwrap();
    let val = guard.clone().unwrap_or(Value::NULL);
    val
}

/// compute_fn (idx 269): global variable write.
///
/// `inputs[0]` is the value-source node; the value is written to
/// `graph.global_var_storage[slot]`. The slot index is obtained from
/// `graph.global_store_slots[node]`. Returns the written value (for downstream
/// chained use).
pub fn compute_global_store(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let val = force_input(frame, inputs[0]);
    let slot = graph
        .global_store_slot(node.0 as usize)
        .expect("global_store node has no slot");
    let storage = &frame.graph.global_var_storage;
    *storage[slot as usize].lock().unwrap() = Some(val.clone());
    val
}

/// compute_fn (idx 306): memoization cache lookup.
///
/// `inputs[0..param_count]` are the parameter values (used as the cache key).
/// `MemoInfo.table_index` indexes into `graph.memo_tables`'s hash table.
/// Returns a Record `{hit: bool, value: Value}`:
/// - hit: `hit=true`, `value=cached value`
/// - miss: `hit=false`, `value=Void`
pub fn compute_memo_check(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use std::hash::{Hash, Hasher};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let info = graph
        .memo_info(node.0 as usize)
        .expect("memo_check node has no MemoInfo");
    let param_count = info.param_count as usize;
    // Build the cache key: hash the parameter values into a u64.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let param_vals: Vec<Value> = inputs[..param_count]
        .iter()
        .map(|&inp| frame.get_value_by_global(inp))
        .collect();
    for val in &param_vals {
        val.hash(&mut hasher);
    }
    let key = hasher.finish();
    // Look up the cache table.
    let table = &frame.graph.memo_tables;
    let hit_val = {
        let guard = table[info.table_index as usize].lock().unwrap();
        guard.get(&key).cloned()
    };
    static MEMO_SHAPE: std::sync::OnceLock<std::sync::Arc<crate::value::RecordShape>> =
        std::sync::OnceLock::new();
    let shape = MEMO_SHAPE
        .get_or_init(|| {
            let (fp, po, vr) = crate::value::RecordShape::compute_layout(&[0xFF, 0xFF]);
            std::sync::Arc::new(crate::value::RecordShape {
                type_name: "".into(),
                constructor: "".into(),
                field_names: vec![Some("hit".into()), Some("value".into())].into(),
                kind: crate::value::ShapeKind::Record,
                field_packs: fp,
                pack_offsets: po,
                value_region_bytes: vr,
                disc: 0,
            })
        })
        .clone();
    match hit_val {
        Some(cached) => {
            // Hit: return record(hit=true, value=cached).
            Value::Record(crate::value::RecordRef::new(
                shape,
                vec![Value::bool_val(true), cached],
            ))
        }
        None => {
            // Miss: return record(hit=false, value=void).
            Value::Record(crate::value::RecordRef::new(
                shape,
                vec![Value::bool_val(false), Value::VOID],
            ))
        }
    }
}

/// compute_fn (idx 307): memoization cache write.
///
/// `inputs[0..param_count]` are the parameter values (used as the cache key),
/// and `inputs[param_count]` is the result value. Writes the result into the
/// cache table and then forwards it (for downstream use).
pub fn compute_memo_store(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use std::hash::{Hash, Hasher};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let info = graph
        .memo_info(node.0 as usize)
        .expect("memo_store node has no MemoInfo");
    let param_count = info.param_count as usize;
    let result_val = force_input(frame, inputs[param_count]);
    // Build the cache key.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let param_vals: Vec<Value> = inputs[..param_count]
        .iter()
        .map(|&inp| frame.get_value_by_global(inp))
        .collect();
    for val in &param_vals {
        val.hash(&mut hasher);
    }
    let key = hasher.finish();
    // Write to the cache table.
    let table = &frame.graph.memo_tables;
    {
        let mut guard = table[info.table_index as usize].lock().unwrap();
        guard.insert(key, result_val.clone());
    }
    result_val
}

/// compute_fn (idx 270): record extension.
///
/// `inputs[0]` is the base RecordValue; `inputs[1..]` are the updated field
/// values. `RecordExtendInfo.update_names` gives the field names corresponding
/// to `inputs[1..]`. Clones the base's fields and field names, then either
/// replaces same-named fields or appends new ones per `update_names`, building a
/// new RecordValue (preserving the base's `type_name`).
pub fn compute_record_extend(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let info = graph.record_extend_info_at(node.0 as usize);
    let info = info
        .as_ref()
        .expect("record extend node has no RecordExtendInfo");

    // Take the base RecordValue.
    let base_val = force_input(frame, inputs[0]);
    let base_shape: std::sync::Arc<crate::value::RecordShape> = match base_val.as_record() {
        Some(r) => r.shape().clone(),
        _ => {
            // base not a record: degrade to an empty record; all update fields are appended as new fields.
            {
                let (fp, po, vr) = crate::value::RecordShape::compute_layout(&[]);
                std::sync::Arc::new(crate::value::RecordShape {
                    type_name: "".into(),
                    constructor: "".into(),
                    field_names: Vec::new().into(),
                    kind: crate::value::ShapeKind::Record,
                    field_packs: fp,
                    pack_offsets: po,
                    value_region_bytes: vr,
                    disc: 0,
                })
            }
        }
    };

    // Collect the update values (inputs[1..], in `update_names` order).
    let update_values: Vec<Value> = inputs[1..]
        .iter()
        .map(|&in_node| frame.get_value_by_global(in_node))
        .collect();

    // Result shape = base names with updates applied (replace keeps names;
    // append extends them). The (base shape, node) pair is stable in steady
    // state, so derived shapes are cached by pointer key — zero allocation
    // after the first iteration.
    static EXTEND_SHAPES: std::sync::OnceLock<
        std::sync::Mutex<
            rustc_hash::FxHashMap<(usize, u32), std::sync::Arc<crate::value::RecordShape>>,
        >,
    > = std::sync::OnceLock::new();
    let cache_key = (std::sync::Arc::as_ptr(&base_shape) as usize, node.0 as u32);
    let shape = {
        let mut guard = EXTEND_SHAPES
            .get_or_init(|| std::sync::Mutex::new(rustc_hash::FxHashMap::default()))
            .lock()
            .unwrap();
        if let Some(s) = guard.get(&cache_key) {
            s.clone()
        } else {
            let mut names: Vec<Option<Box<str>>> =
                base_shape.field_names.iter().map(|n| n.clone()).collect();
            for update_name in info.update_names.iter() {
                if !names
                    .iter()
                    .any(|n| n.as_deref() == Some(update_name.as_str()))
                {
                    names.push(Some(update_name.as_str().into()));
                }
            }
            // Derive packs: base packs for base fields; appended fields
            // (beyond the base pack arity) become generic Value slots.
            let base_pack_len = base_shape.field_packs.len();
            let mut tags: Vec<u8> = base_shape.field_packs.clone();
            tags.extend(std::iter::repeat(0xFF).take(names.len().saturating_sub(base_pack_len)));
            let (fp, po, vr) = crate::value::RecordShape::compute_layout(&tags);
            let s = std::sync::Arc::new(crate::value::RecordShape {
                type_name: base_shape.type_name.clone(),
                constructor: base_shape.constructor.clone(),
                field_names: names.into(),
                kind: base_shape.kind,
                field_packs: fp,
                pack_offsets: po,
                value_region_bytes: vr,
                disc: base_shape.disc,
            });
            guard.insert(cache_key, s.clone());
            s
        }
    };

    // Clone the base fields, then replace/append per `update_names`.
    let base_fields: Vec<Value> = match base_val.as_record() {
        Some(r) => (0..r.field_count()).map(|i| r.field(i)).collect(),
        None => Vec::new(),
    };
    let mut fields: Vec<Value> = base_fields;
    for (i, update_name) in info.update_names.iter().enumerate() {
        let update_val = update_values[i].clone();
        // Find the position of a same-named field.
        let pos = shape.field_names.position(update_name);
        match pos {
            Some(idx) => {
                if idx < fields.len() {
                    // Replace the existing field value.
                    fields[idx] = update_val;
                } else {
                    // Appended name beyond the base arity.
                    fields.push(update_val);
                }
            }
            None => unreachable!("extend shape pre-appended every update name"),
        }
    }

    Value::Record(crate::value::RecordRef::new(shape, fields))
}

/// compute_fn (idx 271): atomic construction.
///
/// `inputs[0]` is the initial-value node; it is wrapped in an `AtomicValue`
/// that promotes its local state when first shared with another thread.
pub fn compute_atomic_construct(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{AtomicValue, HeapObj};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let val = force_input(frame, inputs[0]);
    Value::ref_val(HeapObj::AtomicVal(AtomicValue::new(val)))
}

/// compute_fn (idx 312): atomic load.
///
/// Input: the Atomic<T> reference. Returns a clone of the inner value.
pub fn compute_atomic_load(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let recv = force_input(frame, inputs[0]);
    match recv.heap_obj() {
        Some(crate::value::HeapObj::AtomicVal(a)) => a.load(),
        _ => Value::VOID,
    }
}

/// compute_fn (idx 313): atomic store.
///
/// Inputs: [Atomic<T>, new_value]. Stores `new_value` into the atomic and returns void.
pub fn compute_atomic_store(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let recv = force_input(frame, inputs[0]);
    let new_val = force_input(frame, inputs[1]);
    if let Some(crate::value::HeapObj::AtomicVal(a)) = recv.heap_obj() {
        if let Err(message) = a.try_store(new_val) {
            return make_error_throw("AtomicError", &message);
        }
    }
    make_ok_throw(Value::VOID)
}

/// compute_fn (idx 314): atomic swap.
///
/// Inputs: [Atomic<T>, new_value]. Replaces the inner value with `new_value` and
/// returns the previous value.
pub fn compute_atomic_swap(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let recv = force_input(frame, inputs[0]);
    let new_val = force_input(frame, inputs[1]);
    match recv.heap_obj() {
        Some(crate::value::HeapObj::AtomicVal(a)) => a
            .try_swap(new_val)
            .map(make_ok_throw)
            .unwrap_or_else(|message| make_error_throw("AtomicError", &message)),
        _ => make_ok_throw(Value::VOID),
    }
}

/// compute_fn (idx 315): atomic compare-and-exchange.
///
/// Inputs: [Atomic<T>, expected, new]. If the current value equals `expected`,
/// replaces it with `new` and returns true; otherwise returns false.
pub fn compute_atomic_compare_exchange(
    frame: &mut Frame,
    node: NodeId,
    ctx: &EvalContext,
) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let recv = force_input(frame, inputs[0]);
    let expected = force_input(frame, inputs[1]);
    let new_val = force_input(frame, inputs[2]);
    match recv.heap_obj() {
        Some(crate::value::HeapObj::AtomicVal(a)) => a
            .try_compare_exchange(&expected, new_val)
            .map(Value::bool_val)
            .map(make_ok_throw)
            .unwrap_or_else(|message| make_error_throw("AtomicError", &message)),
        _ => make_ok_throw(Value::bool_val(false)),
    }
}

/// compute_fn: pattern match — constructor name discrimination (idx 274).
///
/// Input: scrutinee. Metadata: constructor name (`graph.pattern_ctor_names`).
/// Checks whether the scrutinee is an ADT whose `constructor` matches, or a
/// Record whose `type_name` matches, or a ThrowVal whose constructor name is
/// "Ok"/"Error" matching the corresponding payload variant.
/// Returns `bool`.
pub fn compute_pattern_ctor_match(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    // Peek (borrow) instead of force_input (clone): pattern tests fire 2-3x per
    // match per iteration; the scrutinee's Arc incref/decref pair per test is
    // pure overhead. Lazy thunks still need forcing (rare — fall through).
    let peeked = frame.peek_value_by_global(inputs[0]);
    let forced;
    let val: &Value = match peeked {
        Some(v) if !matches!(v, Value::Ref(r) if matches!(**r, crate::value::HeapObj::LazyVal(_))) => {
            v
        }
        _ => {
            forced = force_input(frame, inputs[0]);
            &forced
        }
    };
    let ctor_name = graph
        .pattern_ctor_name(node.0 as usize)
        .expect("pattern ctor match node has no ctor name");
    if val.is_null() {
        // Null gate (Builder attaches inputs[1] when the scrutinee's static
        // nullability is known): a statically NON-NULL scrutinee never reaches
        // here — its nonnull_assert scheduling input panics first; a NULLABLE
        // (T?) scrutinee discriminates Null to false quietly via the is_null
        // probe marker. input_count == 1 means unknown nullability (soft
        // typevar / untyped field) — keep the warning as fallback diagnostics.
        if n.input_count < 2 {
            let tn = graph.pattern_type_name(node.0 as usize);
            eprintln!(
                "[ctor-match-null] node={:?} local={:?} ctor={} type={:?}",
                node,
                node.0 - frame.node_offset,
                ctor_name,
                tn
            );
        }
        return Value::bool_val(false);
    }
    let type_name = graph.pattern_type_name(node.0 as usize);
    let matched = match val.as_record() {
        Some(r) if ctor_name == CTOR_ERR && type_name == Some(CTOR_ERR) => {
            type_inherits(graph, &r.shape().type_name, CTOR_ERR)
        }
        // ADT: constructor name + owning type name (disambiguates
        // same-named constructors across types). M1 fast path: the engine
        // precomputed the acceptable discriminant set (the disc equivalent
        // of ctor+type+inheritance) — one u32 scan instead of string
        // compares and an inheritance walk per arm.
        Some(r) if r.shape().kind == crate::value::ShapeKind::Adt => {
            let shape = r.shape();
            let set = graph
                .pattern_disc_sets
                .get(node.0 as usize)
                .map_or(&[][..], Box::as_ref);
            if !set.is_empty() {
                set.contains(&shape.disc)
            } else {
                shape.constructor.as_ref() == ctor_name
                    && type_name.map_or(true, |tn| {
                        shape.type_name.as_ref() == tn
                            || type_inherits(graph, shape.type_name.as_ref(), tn)
                    })
            }
        }
        // Record/Newtype patterns key on the TYPE name (ctor name == type
        // name for these kinds).
        Some(r) => {
            let tn = r.shape().type_name.as_ref();
            match type_name {
                Some(want) => tn == want,
                None => tn == ctor_name,
            }
        }
        None => match val.heap_obj() {
            Some(crate::value::HeapObj::ErrorVal(error)) => {
                error_val_matches_ctor(error, ctor_name, type_name)
            }
            Some(crate::value::HeapObj::ThrowVal(tv)) => match &tv.payload {
                crate::value::ThrowPayload::Ok(_) => ctor_name == CTOR_OK,
                crate::value::ThrowPayload::Err(payload) => {
                    if ctor_name == CTOR_ERR || ctor_name == CTOR_ERR_ALT {
                        true
                    } else {
                        // User error-type constructor pattern (e.g. a `MyErr(e)` arm on
                        // Throw<T, MyErr>): match against the THROWN PAYLOAD's constructor
                        // (consistent with `Error(v)` arms, whose sub-patterns bind the
                        // payload). Without this, any error arm not spelled Error/Err
                        // could never match at runtime and fell into the fallback panic.
                        match payload.as_record() {
                            // User error-type constructor payload (e.g. a
                            // `MyErr(e)` arm on Throw<T, MyErr>): match the
                            // payload record's constructor/type via its shape.
                            Some(r) => {
                                let shape = r.shape();
                                if shape.kind == crate::value::ShapeKind::Adt {
                                    shape.constructor.as_ref() == ctor_name
                                        && type_name
                                            .map_or(true, |tn| shape.type_name.as_ref() == tn)
                                } else {
                                    let tn = shape.type_name.as_ref();
                                    match type_name {
                                        Some(want) => tn == want,
                                        None => tn == ctor_name,
                                    }
                                }
                            }
                            None => false,
                        }
                    }
                }
            },
            _ => false,
        },
    };
    Value::bool_val(matched)
}

/// compute_fn: pattern match — positional field extraction from ADT/Record/ThrowVal (idx 275).
///
/// Input: scrutinee. Metadata: field index (`graph.pattern_field_indices`).
/// Fetches a field value from an ADT by position, or from a Record by position,
/// or extracts the inner value from a ThrowVal (index 0: Ok's `val` or Err's
/// `record`). Returns the field value (out-of-bounds returns Void).
pub fn compute_pattern_adt_field_get(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let val = force_input(frame, inputs[0]);
    let idx = graph
        .pattern_field_index(node.0 as usize)
        .expect("pattern adt field get node has no field index") as usize;
    if let Some(r) = val.as_record() {
        if idx == 0 && graph.pattern_type_name(node.0 as usize) == Some(CTOR_ERR) {
            return val.record_field_get("message").unwrap_or(Value::VOID);
        }
        // Records/Adts/Newtypes share the single-block tail; Newtype's
        // single field is fields()[0].
        return if idx < r.field_count() {
            r.field(idx)
        } else {
            Value::VOID
        };
    }
    match val.heap_obj() {
        Some(crate::value::HeapObj::ErrorVal(error)) => error_val_pattern_field(error, idx),
        Some(crate::value::HeapObj::ThrowVal(tv)) => {
            if idx == 0 {
                match &tv.payload {
                    crate::value::ThrowPayload::Ok(v) => v.clone(),
                    // Err holds the thrown value itself (Bug #27); the `v` in
                    // the `Error(v)` match pattern binds directly to the thrown
                    // value, no `Error(Error(v))` nested destructuring needed.
                    crate::value::ThrowPayload::Err(v) => v.clone(),
                }
            } else {
                Value::VOID
            }
        }
        _ => Value::VOID,
    }
}

#[cfg(test)]
mod runtime_error_pattern_tests {
    use super::{error_val_matches_ctor, error_val_pattern_field, CTOR_ERR, CTOR_ERR_ALT};
    use crate::value::ErrorValue;

    fn arithmetic_error() -> ErrorValue {
        ErrorValue {
            type_name: "ArithmeticError".to_string(),
            message: "integer divide by zero".to_string(),
            is_error_subtype: true,
        }
    }

    #[test]
    fn runtime_error_matches_its_concrete_type_and_error_base() {
        let error = arithmetic_error();
        assert!(error_val_matches_ctor(&error, CTOR_ERR, Some(CTOR_ERR)));
        assert!(error_val_matches_ctor(
            &error,
            "ArithmeticError",
            Some("ArithmeticError")
        ));
        assert!(error_val_matches_ctor(
            &error,
            "ArithmeticError",
            Some("std.core.error.Error.ArithmeticError"),
        ));
        assert!(!error_val_matches_ctor(
            &error,
            "FieldError",
            Some("FieldError")
        ));
        assert!(!error_val_matches_ctor(
            &error,
            CTOR_ERR_ALT,
            Some(CTOR_ERR_ALT)
        ));
    }

    #[test]
    fn runtime_error_patterns_extract_the_message_only() {
        let error = arithmetic_error();
        assert_eq!(
            error_val_pattern_field(&error, 0).as_str(),
            Some("integer divide by zero")
        );
        assert!(error_val_pattern_field(&error, 1).is_void());
        let value = crate::value::HeapObj::ErrorVal(error)
            .field_get("message")
            .unwrap();
        assert_eq!(value.as_str(), Some("integer divide by zero"));
        assert!(crate::value::HeapObj::ErrorVal(arithmetic_error())
            .field_get("unknown")
            .is_none());
    }
}

/// compute_fn: pattern match — string equality discrimination (idx 276).
///
/// Inputs: scrutinee, str_const. Compares whether the two values are equal strings.
/// Returns `bool`.
pub fn compute_pattern_str_eq(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let lhs = force_input(frame, inputs[0]);
    let rhs = force_input(frame, inputs[1]);
    match (lhs.as_str(), rhs.as_str()) {
        (Some(a), Some(b)) => Value::bool_val(a == b),
        _ => Value::bool_val(false),
    }
}

/// compute_fn: str comparisons (292–297).
///
/// Compared lexicographically by Unicode codepoint sequence (Rust `str`'s `Ord`
/// semantics; UTF-8 byte order matches codepoint order).
/// Returns `false` when an operand is not a str (for Eq/Le/Ge), or returns
/// `false` without panicking under `Ord` semantics.
/// Uses `Str.compare` (`Ordering`) to avoid redundant allocations.
fn str_compare_operands(
    frame: &mut Frame,
    node: NodeId,
    ctx: &EvalContext,
) -> Option<std::cmp::Ordering> {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let lhs = force_input(frame, inputs[0]);
    let rhs = force_input(frame, inputs[1]);
    match (lhs.as_str(), rhs.as_str()) {
        (Some(a), Some(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

pub fn compute_eq_str(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    Value::bool_val(str_compare_operands(frame, node, ctx) == Some(std::cmp::Ordering::Equal))
}

pub fn compute_ne_str(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    Value::bool_val(str_compare_operands(frame, node, ctx) != Some(std::cmp::Ordering::Equal))
}

pub fn compute_lt_str(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    Value::bool_val(str_compare_operands(frame, node, ctx) == Some(std::cmp::Ordering::Less))
}

pub fn compute_gt_str(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    Value::bool_val(str_compare_operands(frame, node, ctx) == Some(std::cmp::Ordering::Greater))
}

pub fn compute_le_str(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    Value::bool_val(matches!(
        str_compare_operands(frame, node, ctx),
        Some(std::cmp::Ordering::Less) | Some(std::cmp::Ordering::Equal)
    ))
}

pub fn compute_ge_str(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    Value::bool_val(matches!(
        str_compare_operands(frame, node, ctx),
        Some(std::cmp::Ordering::Greater) | Some(std::cmp::Ordering::Equal)
    ))
}

/// compute_fn: generic type conversion — any value → str (idx 277).
///
/// Input: source-value node. Dispatches formatting per `Value` variant to
/// produce a Str:
///   - scalar integer → decimal text using the source type's signedness
///   - scalar float → `as_float_f64().to_string()`
///   - bool → "true"/"false"
///   - char → `String::from(char)`
///   - Str → clone (identity)
///   - Null → "null"
///   - Void → "void"
///   - other Ref → "<non-scalar>"
pub fn compute_cast_to_str(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{HeapObj, ValueTag};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let val = force_input(frame, inputs[0]);
    // Str input: identity — share the Arc instead of formatting a copy.
    if val.is_str() {
        return val;
    }

    let s: String = match &val {
        Value::Str(_) => unreachable!("str identity handled above"),
        Value::Record(r) => crate::value::format_record_value(r),
        Value::Null => TYPE_NAME_NULL.to_string(),
        Value::Void => TYPE_NAME_VOID.to_string(),
        Value::Scalar(value) => {
            let tag = value.tag();
            match tag {
                ValueTag::Bool => val.as_bool().to_string(),
                ValueTag::Char => {
                    let c = val.as_char();
                    let mut buf = [0u8; 4];
                    c.encode_utf8(&mut buf).to_string()
                }
                ValueTag::F16 | ValueTag::F32 | ValueTag::F64 | ValueTag::F128 => {
                    val.as_float_f64().to_string()
                }
                ValueTag::U128 => val.as_u128().to_string(),
                _ => val.as_int_i128().to_string(),
            }
        }
        Value::Ref(r) => match r.as_ref() {
            HeapObj::Array(arr) => {
                // u8[] → str: lossless when the bytes are valid UTF-8; str is
                // UTF-8 by construction (Arc<str>), so invalid bytes are a
                // programming error and fail loudly (previously they were
                // silently replaced with U+FFFD, corrupting binary data).
                use crate::value::ScalarSoA;
                if let Some(ScalarSoA::U8(bytes)) = &arr.scalar_soa {
                    return match std::str::from_utf8(bytes) {
                        Ok(s) => Value::str_val(s),
                        Err(e) => panic!(
                            "u8[] as str: invalid UTF-8 at byte {} — bytes are not text, keep them as u8[]",
                            e.valid_up_to()
                        ),
                    };
                } else if !arr.elem_is_ref {
                    let bytes: Vec<u8> = (0..arr.len())
                        .map(|i| arr.get(i).unwrap().as_int_i128() as u8)
                        .collect();
                    match String::from_utf8(bytes) {
                        Ok(s) => s,
                        Err(e) => panic!(
                            "u8[] as str: invalid UTF-8 at byte {} — bytes are not text, keep them as u8[]",
                            e.utf8_error().valid_up_to()
                        ),
                    }
                } else {
                    "<non-scalar>".to_string()
                }
            }
            _ => "<non-scalar>".to_string(),
        },
    };
    Value::str_from_string(s)
}

/// Convert one scalar `Value` to the target tag (shared by the scalar and
/// array casters: int↔int truncate/extend, int↔float, float↔float).
#[inline]
pub(crate) fn cast_scalar_value(val: &Value, target_tag: crate::value::ValueTag) -> Value {
    use crate::value::ValueTag;
    // Whether the source value is a float.
    let src_is_float = matches!(
        val,
        Value::Scalar(value) if matches!(value.tag(), ValueTag::F16 | ValueTag::F32 | ValueTag::F64 | ValueTag::F128)
    );
    // Read the source value uniformly as f64: floats use `as_float_f64`, integers use `as_int_i128 as f64`.
    let src_f64 = if src_is_float {
        val.as_float_f64()
    } else {
        val.as_int_i128() as f64
    };

    match target_tag {
        ValueTag::I8 => Value::i8(if src_is_float {
            src_f64 as i8
        } else {
            val.as_i8()
        }),
        ValueTag::I16 => Value::i16(if src_is_float {
            src_f64 as i16
        } else {
            val.as_i16()
        }),
        ValueTag::I32 => Value::i32(if src_is_float {
            src_f64 as i32
        } else {
            val.as_i32()
        }),
        ValueTag::I64 => Value::i64(if src_is_float {
            src_f64 as i64
        } else {
            val.as_i64()
        }),
        ValueTag::I128 => Value::i128(if src_is_float {
            src_f64 as i128
        } else {
            val.as_i128()
        }),
        ValueTag::U8 => Value::u8(if src_is_float {
            src_f64 as u8
        } else {
            val.as_u8()
        }),
        ValueTag::U16 => Value::u16(if src_is_float {
            src_f64 as u16
        } else {
            val.as_u16()
        }),
        ValueTag::U32 => Value::u32(if src_is_float {
            src_f64 as u32
        } else {
            val.as_u32()
        }),
        ValueTag::U64 => Value::u64(if src_is_float {
            src_f64 as u64
        } else {
            val.as_u64()
        }),
        ValueTag::U128 => Value::u128(if src_is_float {
            src_f64 as u128
        } else {
            val.as_u128()
        }),
        ValueTag::Isize => Value::isize_val(if src_is_float {
            src_f64 as isize
        } else {
            val.as_isize()
        }),
        ValueTag::Usize => Value::usize_val(if src_is_float {
            src_f64 as usize
        } else {
            val.as_usize()
        }),
        ValueTag::F16 => Value::f16(crate::value::F16::from_f64(src_f64)),
        ValueTag::F32 => Value::f32(src_f64 as f32),
        ValueTag::F64 => Value::f64(src_f64),
        // Use the precise `as_f128()` accessor: integer sources go through from_i128/from_u128, float sources go through to_f64 (already precisely rounded).
        ValueTag::F128 => Value::f128(val.as_f128()),
        ValueTag::Bool => Value::bool_val(if src_is_float {
            src_f64 != 0.0
        } else {
            val.as_int_i128() != 0
        }),
        ValueTag::Char => Value::char_val(char_from_u32_or_nul(if src_is_float {
            src_f64 as u32
        } else {
            val.as_int_i128() as u32
        })),
        _ => unreachable!("non-scalar target_tag {:?} in cast", target_tag),
    }
}

/// compute_fn (idx 347): array cast — `x as T[]`.
///
/// Carries the array through: same-tag scalar elements pass the whole value
/// untouched (SoA kept); different scalar element tags convert element-wise
/// into a new column; non-scalar element targets (str[],
/// records, ...) are reference casts (passthrough). Null passes through.
/// The previous lowering never reached a cast like this — array targets were
/// misread as "i64" and the optimistic scalar cast destroyed the value.
pub fn compute_cast_array(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{ArrayValue, HeapObj, ValueTag};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let val = force_input(frame, inputs[0]);
    if val.is_null() {
        return Value::Null;
    }
    let target_ty = graph
        .cast_target_type(node.0 as usize)
        .expect("cast_array node has no target type");
    let elem_name = target_ty.strip_suffix("[]").unwrap_or(&target_ty);
    let target_tag = match ValueTag::from_name(elem_name) {
        Some(tag) if tag.is_scalar() => tag,
        // Non-scalar element target (str[], record arrays): reference cast.
        _ => return val,
    };
    let arr = match &val {
        Value::Ref(r) => match r.as_ref() {
            HeapObj::Array(a) => a,
            // Permissive passthrough for nonsense casts (`x as i32[]` on a
            // scalar), matching the legacy scalar-cast behavior these call
            // sites used to get.
            _ => return val.clone(),
        },
        _ => return val.clone(),
    };
    // Same-tag fast path (also covers empty arrays): value passes through.
    let same_tag = match &arr.scalar_soa {
        Some(column) => column.tag() == target_tag || arr.is_empty(),
        None => arr
            .elements
            .first()
            .is_none_or(|e| e.scalar_tag() == Some(target_tag)),
    };
    if same_tag {
        return val;
    }
    let converted = arr
        .scalar_soa
        .as_ref()
        .and_then(|column| column.cast_integers(target_tag))
        .unwrap_or_else(|| cast_array_elements(arr, target_tag));
    Value::ref_val(HeapObj::Array(ArrayValue {
        elements: Vec::new(),
        fixed_size: arr.fixed_size,
        elem_is_ref: false,
        scalar_soa: Some(converted),
    }))
}

fn cast_array_elements(
    arr: &crate::value::ArrayValue,
    target_tag: crate::value::ValueTag,
) -> crate::value::ScalarSoA {
    use crate::value::{ScalarSoA, ValueTag};
    let values = (0..arr.len()).map(|i| arr.get(i).unwrap());
    macro_rules! column {
        ($tag:ident, $read:ident) => {
            ScalarSoA::$tag(
                values
                    .map(|v| cast_scalar_value(&v, ValueTag::$tag).$read())
                    .collect(),
            )
        };
    }
    match target_tag {
        ValueTag::I8 => column!(I8, as_i8),
        ValueTag::I16 => column!(I16, as_i16),
        ValueTag::I32 => column!(I32, as_i32),
        ValueTag::I64 => column!(I64, as_i64),
        ValueTag::I128 => column!(I128, as_i128),
        ValueTag::U8 => column!(U8, as_u8),
        ValueTag::U16 => column!(U16, as_u16),
        ValueTag::U32 => column!(U32, as_u32),
        ValueTag::U64 => column!(U64, as_u64),
        ValueTag::U128 => column!(U128, as_u128),
        ValueTag::Isize => column!(Isize, as_isize),
        ValueTag::Usize => column!(Usize, as_usize),
        ValueTag::Bool => column!(Bool, as_bool),
        ValueTag::F64 => column!(F64, as_f64),
        ValueTag::F128 => column!(F128, as_f128),
        ValueTag::Char => ScalarSoA::Char(
            values
                .map(|v| cast_scalar_value(&v, target_tag).as_char() as u32)
                .collect(),
        ),
        ValueTag::F16 => ScalarSoA::F16(
            values
                .map(|v| {
                    let Value::Scalar(scalar) = cast_scalar_value(&v, ValueTag::F16) else {
                        unreachable!()
                    };
                    unsafe { scalar.f16_val }
                })
                .collect(),
        ),
        ValueTag::F32 => ScalarSoA::F32(
            values
                .map(|v| {
                    let Value::Scalar(scalar) = cast_scalar_value(&v, ValueTag::F32) else {
                        unreachable!()
                    };
                    unsafe { scalar.f32_val }
                })
                .collect(),
        ),
        _ => unreachable!("non-scalar array cast target"),
    }
}

/// compute_fn: generic type conversion — scalar → scalar (idx 278).
///
/// Input: source-value node. Metadata: target type name
/// (`graph.cast_target_types`). Covers all scalar-to-scalar conversions:
/// int↔int (truncate/extend), int↔float, float↔float, bool→int, char→int.
/// The target type is read from the `cast_target_types` metadata and the
/// corresponding Value is constructed by dispatching on `ValueTag`.
pub fn compute_cast_scalar(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::ValueTag;
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let val = force_input(frame, inputs[0]);
    // Nullable source (`v as f32?` where v is f64?): null stays null — the
    // cast only touches the present (scalar) payload.
    if val.is_null() {
        return Value::Null;
    }
    let target_ty = graph
        .cast_target_type(node.0 as usize)
        .expect("cast_scalar node has no target type");

    let target_tag = match ValueTag::from_name(target_ty) {
        Some(tag) => tag,
        // Unknown target type: safe cast returns Null, otherwise returns Void.
        None => {
            return if graph.safe_op_flag(node.0 as usize) {
                Value::Null
            } else {
                Value::VOID
            };
        }
    };
    cast_scalar_value(&val, target_tag)
}

/// compute_fn (idx 277): non-null assertion `expr!`.
///
/// Input is a nullable value: `Null` → panic (a programming error, not a
/// recoverable flow); non-Null → returned as-is (Scalar/Ref pass-through, i.e.
/// unwrapping the nullable).
pub fn compute_non_null_assert(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    // Nested constructor tests carry the enclosing match as a second input.
    // Explicit expr! and top-level constructor assertions are unconditional.
    if n.input_count == 2 && !with_forced_input(frame, inputs[1], Value::as_bool) {
        return Value::VOID;
    }
    let v = force_input(frame, inputs[0]);
    if v.is_null() {
        let sg = &graph.subgraphs[frame.subgraph_id.0 as usize];
        let name = graph
            .sg_names
            .get(sg.function_id as usize)
            .map(String::as_str)
            .unwrap_or("");
        panic!(
            "non-null assertion failed: value is null in {name} (function {}, node {})",
            sg.function_id, node.0
        );
    }
    v
}

/// compute_fn (idx 278): take a reference `&expr` (RefOf).
///
/// Wraps the input value in an `Arc<HeapObj::Cell>` and returns
/// `Value::Ref(arc)`. Multiple references share the same Cell (via Arc clone),
/// so writes are visible to all of them. For values that are already a Ref
/// (records, etc.), the same Arc is shared directly (no second wrapping needed).
pub fn compute_ref_of(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    // Place-ref forms (input-count + side-entry dispatch keeps ONE compute fn,
    // so the .fndo table stays compatible):
    //   0 inputs + global_load_slot  -> `&global`   (GlobalSlotRef)
    //   2 inputs                     -> `&arr[i]`   (ArrayElemRef)
    //   1 input + field_set_name     -> `&rec.field` / `&this.field`
    match n.input_count {
        0 => {
            let slot = graph
                .global_load_slot(node.0 as usize)
                .expect("global place-ref node has no slot");
            return Value::ref_val(crate::value::HeapObj::GlobalSlotRef { slot });
        }
        2 => {
            let arr = force_input(frame, inputs[0]);
            let idx = force_input(frame, inputs[1]);
            return Value::ref_val(crate::value::HeapObj::ArrayElemRef { arr, idx });
        }
        _ => {}
    }
    if let Some(field) = graph.field_set_name(node.0 as usize) {
        let rec = force_input(frame, inputs[0]);
        return Value::ref_val(crate::value::HeapObj::RecordFieldRef {
            rec,
            field: field.to_string().into_boxed_str(),
        });
    }
    let v = force_input(frame, inputs[0]);
    match &v {
        // Scalar/Null/Void → wrap in a fresh Cell. Binding-level write-through
        // (`&x` then `x = v` observed through the ref) is handled at COMPILE
        // time by the Builder's static rebinding (name reads/writes route
        // through this same Cell); the runtime ref itself is just the cell.
        Value::Scalar(_) | Value::Null | Value::Void => {
            let cell = crate::value::Cell::new(v.clone());
            Value::ref_val(crate::value::HeapObj::Cell(cell))
        }
        // Str: share the Arc (reference semantics, same as heap refs).
        Value::Str(_) => v.clone(),
        // Record: share the single-block reference.
        Value::Record(_) => v.clone(),
        // Already a heap reference: share the Arc directly (reference semantics, no deep copy).
        Value::Ref(_) => v,
    }
}

/// compute_fn (idx 349): unconditional Cell allocation (place-model
/// decl-site slotting). Boxes ANY value into a fresh Cell — scalars and heap
/// objects alike. Unlike `compute_ref_of` (which shares heap-object Arcs to
/// preserve `&rec` object-reference semantics), this creates the binding's
/// STORAGE location: name reads are loads of this cell, name assignments are
/// stores into it.
pub fn compute_cell_alloc(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let v = force_input(frame, inputs[0]);
    let cell = crate::value::Cell::new(v);
    Value::ref_val(crate::value::HeapObj::Cell(cell))
}

/// compute_fn (idx 279): dereference read `*ref` (Deref).
///
/// Input is an `Arc<HeapObj::Cell>`: returns the value inside the Cell.
/// Input is any other Ref (record/array, etc.): returned as-is (`&rec` shares
/// the Arc, so `*r` is just `rec` itself).
pub fn compute_deref_read(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    // Hot path: borrow the ref value from the input slot directly — no Arc
    // clone per cell read (place-model loops do this every iteration). Cell
    // get() is a scalar copy; place-ref reads borrow the heap object's own
    // fields. Falls through to force_input for pending/lazy inputs and for
    // non-ref pass-through values.
    if let Some(Value::Ref(arc)) = frame.peek_value_by_global(inputs[0]) {
        match &**arc {
            crate::value::HeapObj::Cell(c) => {
                return c.get();
            }
            crate::value::HeapObj::ArrayElemRef { arr, idx } => {
                return place_read_array_elem(arr, idx)
            }
            crate::value::HeapObj::RecordFieldRef { rec, field } => {
                return place_read_record_field(rec, field)
            }
            crate::value::HeapObj::GlobalSlotRef { slot } => {
                let storage = &graph.global_var_storage;
                return storage[*slot as usize]
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or(Value::NULL);
            }
            _ => {}
        }
    }
    let v = force_input(frame, inputs[0]);
    match v.heap_obj() {
        Some(crate::value::HeapObj::Cell(c)) => c.get(),
        // Place refs read their location LIVE (SoA-aware for arrays), so
        // container mutations between ref creation and read are observed.
        Some(crate::value::HeapObj::ArrayElemRef { arr, idx }) => place_read_array_elem(arr, idx),
        Some(crate::value::HeapObj::RecordFieldRef { rec, field }) => {
            place_read_record_field(rec, field)
        }
        Some(crate::value::HeapObj::GlobalSlotRef { slot }) => {
            let storage = &graph.global_var_storage;
            storage[*slot as usize]
                .lock()
                .unwrap()
                .clone()
                .unwrap_or(Value::NULL)
        }
        _ => v,
    }
}

/// Place-ref live element read (mirrors compute_array_index's SoA-aware path
/// and panic messages; OOB is a runtime panic like direct indexing).
fn place_read_array_elem(arr: &Value, idx: &Value) -> Value {
    let idx_raw = idx.as_i32();
    if idx_raw < 0 {
        panic!("index {} out of bounds (negative index)", idx_raw);
    }
    match arr.heap_obj() {
        Some(crate::value::HeapObj::Array(a)) => a
            .get(idx_raw as usize)
            .unwrap_or_else(|| panic!("index {} out of bounds (len {})", idx_raw, a.len())),
        _ => panic!("place ref: index on non-array value"),
    }
}

/// Place-ref live field read (Record by name position, Adt by field name).
fn place_read_record_field(rec: &Value, field: &str) -> Value {
    match rec.as_record() {
        Some(r) => r
            .shape()
            .field_names
            .position(field)
            .map(|i| r.field(i))
            .unwrap_or_else(|| panic!("place ref: record has no field '{}'", field)),
        None => panic!("place ref: field access on non-record value"),
    }
}

/// compute_fn (idx 280): dereference write `*ref = value` (DerefAssign).
///
/// `inputs[0]` is the reference (Cell); `inputs[1]` is the new value. Writes
/// the new value into the Cell and returns the written value (for chained use).
/// Non-Cell references (a record's shared Arc) are left untouched (record field
/// writes go through `record_field_set`).
pub fn compute_deref_write(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    // Hot path (same borrow trick as compute_deref_read): skip the Arc clone
    // on the ref input when its slot is ready. The Cell escapes the immutable
    // frame borrow as a raw pointer so force_input can take &mut frame.
    if let Some(Value::Ref(arc)) = frame.peek_value_by_global(inputs[0]) {
        let cell_raw: *const crate::value::Cell = match &**arc {
            crate::value::HeapObj::Cell(c) => c as *const _,
            _ => std::ptr::null(),
        };
        if !cell_raw.is_null() {
            let new_val = force_input(frame, inputs[1]);
            // SAFETY: the frame (and its slot's Arc) outlives this compute_fn
            // call and the engine executes single-threaded — the Cell is
            // neither freed nor concurrently mutated.
            unsafe { (*cell_raw).set(new_val.clone()) };
            return new_val;
        }
    }
    let ref_val = force_input(frame, inputs[0]);
    let new_val = force_input(frame, inputs[1]);

    match ref_val.heap_obj() {
        Some(crate::value::HeapObj::Cell(c)) => c.set(new_val.clone()),
        // Place refs store into their location — identical semantics to the
        // direct statements (`arr[i] = v` / `rec.f = v` / `g = v`), including
        // SoA materialization and in-place Arc mutation.
        Some(crate::value::HeapObj::ArrayElemRef { arr, idx }) => {
            let idx_raw = idx.as_i32();
            if idx_raw < 0 {
                panic!("index {} out of bounds (negative index)", idx_raw);
            }
            match arr.heap_ref() {
                Some(arc) => array_store_inplace(&arc, idx_raw as usize, &new_val),
                None => panic!("place ref: index on non-array value"),
            }
        }
        Some(crate::value::HeapObj::RecordFieldRef { rec, field }) => match rec.as_record() {
            Some(r) => record_field_set_inplace(r, field, &new_val),
            None => panic!("place ref: field access on non-record value"),
        },
        Some(crate::value::HeapObj::GlobalSlotRef { slot }) => {
            *graph.global_var_storage[*slot as usize].lock().unwrap() = Some(new_val.clone());
        }
        _ => {}
    }
    new_val
}

/// compute_fn: record field assignment (in-place mutation of a RecordValue's
/// field; returns void).
///
/// A loop body can reference a receiver computed in its condition. After
/// frame reuse the local mirror may be empty. Resolve the live receiver
/// through the same frame chain as reads before mutating the shared object.
pub fn compute_record_field_set(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let new_value = force_input(frame, inputs[1]);
    let field_name = graph
        .field_set_name(node.0 as usize)
        .expect("field set node has no field name");
    // &self semantics: mutate the Arc's underlying HeapObj directly, so the
    // change is visible to all owners. This is critical for iterator-style
    // patterns (next() mutating self.pos): the for loop passes the iterator
    // reference via tail recursion; if COW kicked in, pos would never update →
    // infinite loop.
    //
    // Arc::make_mut would COW when refcount > 1, breaking &self reference
    // semantics. Here we obtain a mutable pointer via Arc::as_ptr and mutate
    // directly, bypassing Rust's aliasing rules.
    //
    // Safety: the engine executes single-threaded (LockStrategy::Single is
    // lock-free; Multi is mutually exclusive at the frame level). The caller
    // frame is Suspended while the callee runs, so there is no concurrent
    // access to the same HeapObj. The Arc's refcount is unchanged (no clone or
    // drop), only the heap data is mutated.
    if let Value::Record(r) = frame.get_value_by_global_ref(inputs[0]) {
        record_field_set_inplace(r, field_name, &new_value);
    }
    Value::VOID
}

/// Shared in-place record/ADT field store (used by `rec.f = v` statements and
/// place-ref deref writes). Mutates the heap object through `Arc::as_ptr`,
/// bypassing COW so every owner of the Arc observes the write — see
/// compute_record_field_set for the safety argument (single-threaded engine).
pub(crate) fn record_field_set_inplace(
    rec: &crate::value::RecordRef,
    field_name: &str,
    new_value: &Value,
) {
    // Single-writer in-place tail write (same aliasing argument as the old
    // Arc::as_ptr mutation: the engine executes one frame at a time and the
    // owning frame is suspended while callees run).
    if let Some(idx) = rec.shape().field_names.position(field_name) {
        if idx < rec.field_count() {
            unsafe { rec.set_field(idx, new_value.clone()) };
        }
    }
}

/// compute_fn (idx 299): array index store `arr[i] = x`.
///
/// Three inputs: arr, index, value. Mutates the Array heap object's `elements`
/// vector in place. Same semantics as `record_field_set`: mutates the heap data
/// directly via `Arc::as_ptr` to preserve `&self` reference semantics (the
/// change is visible to all owners).
///
/// Safety: the engine executes single-threaded; the caller frame is Suspended
/// while the callee runs, so there is no concurrent access. Out-of-bounds
/// indices grow the array to `idx + 1` (padding with Void), matching dynamic-array semantics.
pub fn compute_array_store(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let idx = with_forced_input(frame, inputs[1], Value::as_usize);
    let new_value = force_input(frame, inputs[2]);

    // As for field stores, a condition such as i < arr.len() may own arr.
    if let Value::Ref(arc) = frame.get_value_by_global_ref(inputs[0]) {
        array_store_inplace(arc, idx, &new_value);
    }
    Value::VOID
}

/// Same alias and single-threaded execution contract as array_store_inplace.
pub fn compute_sort_scalars(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let value = force_input(frame, inputs[0]);
    if let Value::Ref(arc) = value {
        let ptr = std::sync::Arc::as_ptr(&arc) as *mut crate::value::HeapObj;
        if let crate::value::HeapObj::Array(array) = unsafe { &mut *ptr } {
            array.sort_scalars();
        }
    }
    Value::VOID
}

/// Shared in-place array element store (used by `arr[i] = v` statements and
/// place-ref deref writes). Mutates the heap object through `Arc::as_ptr`
/// (same safety argument as compute_array_store).
pub(crate) fn array_store_inplace(
    arr_arc: &std::sync::Arc<crate::value::HeapObj>,
    idx: usize,
    new_value: &Value,
) {
    let ptr = std::sync::Arc::as_ptr(arr_arc) as *mut crate::value::HeapObj;
    unsafe {
        if let crate::value::HeapObj::Array(arr) = &mut *ptr {
            arr.store(idx, new_value);
        }
    }
}

/// compute_fn: null check (checks whether a value is null; returns `bool`).
pub fn compute_is_null(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let val = force_input(frame, inputs[0]);
    let is_null = val.is_null();
    Value::bool_val(is_null)
}

/// compute_fn: length (returns i32, matching the default integer-arithmetic type).
/// - Array: element count.
/// - Str: Unicode codepoint count (consistent with `str[i]` indexing, both
///   counted by codepoint).
pub fn compute_array_len(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let val = force_input(frame, inputs[0]);
    if let Some(s) = val.as_str() {
        return Value::i32(s.chars().count() as i32);
    }
    let len = match val.heap_obj() {
        Some(crate::value::HeapObj::Array(arr)) => arr.len() as i32,
        _ => 0,
    };
    Value::i32(len)
}

/// Strings carry a separate Arc, independent of the heap object variant.
fn same_reference(lhs: &Value, rhs: &Value) -> bool {
    match (lhs, rhs) {
        (Value::Ref(a), Value::Ref(b)) => std::sync::Arc::ptr_eq(a, b),
        (Value::Str(a), Value::Str(b)) => std::sync::Arc::ptr_eq(a, b),
        _ => false,
    }
}

/// compute_fn: reference equality comparison (`===`).
pub fn compute_ref_eq(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let lhs = force_input(frame, inputs[0]);
    let rhs = force_input(frame, inputs[1]);
    Value::bool_val(same_reference(&lhs, &rhs))
}

/// compute_fn: reference inequality comparison (`!==`), the negation of RefEq.
pub fn compute_ref_neq(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let lhs = force_input(frame, inputs[0]);
    let rhs = force_input(frame, inputs[1]);
    Value::bool_val(!same_reference(&lhs, &rhs))
}

/// compute_fn: semantic equality for composite types (record/adt/newtype/array/closure/throw, etc.).
/// Refs go through `heap_equals` for deep comparison; scalars/Null/Void fall
/// back to `value_equals`.
pub fn compute_eq_obj(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let lhs = force_input(frame, inputs[0]);
    let rhs = force_input(frame, inputs[1]);
    let eq = crate::value::ValueArena::with_global(|arena| {
        crate::value::value_equals_with_arena(&lhs, &rhs, arena)
    });
    Value::bool_val(eq)
}

/// compute_fn: semantic inequality for composite types; the negation of `compute_eq_obj`.
pub fn compute_ne_obj(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let lhs = force_input(frame, inputs[0]);
    let rhs = force_input(frame, inputs[1]);
    let neq = crate::value::ValueArena::with_global(|arena| {
        !crate::value::value_equals_with_arena(&lhs, &rhs, arena)
    });
    Value::bool_val(neq)
}

/// compute_fn: list concatenation (ConcatList) — concatenates two Arrays into a new Array.
pub fn compute_concat_list(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{ArrayValue, HeapObj};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let lhs = force_input(frame, inputs[0]);
    let rhs = force_input(frame, inputs[1]);
    match (lhs.heap_obj(), rhs.heap_obj()) {
        (Some(HeapObj::Array(a)), Some(HeapObj::Array(b))) => {
            let mut elements = Vec::with_capacity(a.len() + b.len());
            let push_truth = |arr: &crate::value::ArrayValue, out: &mut Vec<Value>| {
                if let Some(soa) = &arr.scalar_soa {
                    for i in 0..arr.len() {
                        out.push(soa.get_value(i).unwrap_or(Value::VOID));
                    }
                } else {
                    out.extend(arr.elements.iter().cloned());
                }
            };
            push_truth(a, &mut elements);
            push_truth(b, &mut elements);
            Value::ref_val(HeapObj::Array(ArrayValue::new_runtime(elements)))
        }
        _ => make_error_throw("TypeError", "list concat on non-array operand"),
    }
}

/// compute_fn: range generation (Range, `a..b`, half-open).
pub fn compute_range(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{HeapObj, Range};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let start = with_forced_input(frame, inputs[0], Value::as_i64);
    let end = with_forced_input(frame, inputs[1], Value::as_i64);
    Value::ref_val(HeapObj::Range(Range::new(start, end, false)))
}

/// compute_fn: range generation (RangeInclusive, `a..=b`, closed).
pub fn compute_range_inclusive(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{HeapObj, Range};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let start = with_forced_input(frame, inputs[0], Value::as_i64);
    let end = with_forced_input(frame, inputs[1], Value::as_i64);
    Value::ref_val(HeapObj::Range(Range::new(start, end, true)))
}

/// compute_fn: Elvis operation (`lhs ?? rhs`).
///
/// Uniformly handles Nullable and Throw, the two "potentially-absent value"
/// types (Bug #28):
/// - `ThrowVal(Ok(v))` → returns `v` (unwraps the success value).
/// - `ThrowVal(Err(_))` → returns `rhs` (default value on error).
/// - `null` (Nullable) → returns `rhs`.
/// - any other non-null value → returns `lhs`.
pub fn compute_elvis(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let lhs = force_input(frame, inputs[0]);
    // Throw type: Ok unwraps, Err uses the default value.
    if let Some(crate::value::HeapObj::ThrowVal(tv)) = lhs.heap_obj() {
        return match &tv.payload {
            crate::value::ThrowPayload::Ok(v) => v.clone(),
            crate::value::ThrowPayload::Err(_) => force_input(frame, inputs[1]),
        };
    }
    // Nullable type: null uses the default value; non-null returns lhs.
    if lhs.is_null() {
        force_input(frame, inputs[1])
    } else {
        lhs
    }
}

/// compute_fn: Call node launches a subgraph (collects arguments + sets
/// `frame.pending_call`).
///
/// Unifies the sync/async call path: `is_async` is derived from
/// `target_sg.has_suspend`, and the core loop decides whether to spawn a
/// subframe + suspend the current frame after observing `pending_call`.
/// Does not call `start_subgraph` directly (compute_fns have no Engine reference).
pub fn compute_call_launch(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> NodeResult {
    let graph = ctx.graph;
    let call_node_local = NodeId(node.0.wrapping_sub(frame.node_offset));

    // safe_op short-circuit: `?.method(args)` returns Null when the receiver is null, without invoking the call.
    if graph.safe_op_flag(node.0 as usize) {
        let n = frame.node_for_compute(node, graph);
        if n.input_count > 0 {
            let inputs = graph.inputs(n.inputs_offset, n.input_count);
            let recv = force_input(frame, inputs[0]);
            if recv.is_null() {
                return NodeResult::Value(Value::Null);
            }
        }
    }

    // Static binding: has call_target → collect args + return NodeResult::Call.
    if let Some(target_sg) = graph.call_target(node.0 as usize) {
        let is_async = graph.subgraphs[target_sg.0 as usize].has_suspend;
        let param_count = graph.subgraphs[target_sg.0 as usize].param_count as usize;
        let n = frame.node_for_compute(node, graph);
        let inputs = graph.inputs(n.inputs_offset, n.input_count);
        let args: Vec<Value> = inputs
            .iter()
            .take(param_count)
            .map(|&in_node| frame.get_value_by_global(in_node))
            .collect();

        return NodeResult::Call(PendingCall {
            target_sg,
            args,
            call_node_local,
            is_async,
            closure_val: None,
        });
    }

    // Dynamic dispatch: vtable_call_methods (queries the method subgraph at runtime from a TraitVal).
    if let Some(method_idx) = graph.vtable_call_method(node.0 as usize) {
        let n = frame.node_for_compute(node, graph);
        let inputs = graph.inputs(n.inputs_offset, n.input_count);
        let recv_val = force_input(frame, inputs[0]);

        let (target_sg, upvalues): (SubGraphId, Vec<Value>) =
            if let Some(rec) = recv_val.as_record() {
                // Concrete record/ADT passed as a trait-typed parameter: use the
                // vtable_fallback_dispatch table to statically resolve the method subgraph
                // by the value's type_name (from the shared shape).
                let type_name: &str = rec.shape().type_name.as_ref();
                let found = graph
                    .vtable_fallback_dispatch
                    .iter()
                    .find(|((mi, tn), _)| *mi == method_idx && tn.as_ref() == type_name)
                    .map(|(_, sg)| *sg);
                match found {
                    Some(sg) => {
                        // Static dispatch: the receiver (inputs[0]) IS the `this` parameter.
                        // Build args = [recv, ...method_args], matching the method subgraph's
                        // param_count (which includes `this` as param 0).
                        let sg_def = &graph.subgraphs[sg.0 as usize];
                        let arity = sg_def.param_count as usize;
                        let mut static_args: Vec<Value> = Vec::with_capacity(arity);
                        // inputs[0] = receiver (this), inputs[1..] = method args
                        for &in_node in inputs.iter().take(arity) {
                            static_args.push(frame.get_value_by_global(in_node));
                        }
                        return NodeResult::Call(PendingCall {
                            target_sg: sg,
                            args: static_args,
                            call_node_local,
                            is_async: sg_def.has_suspend,
                            closure_val: None,
                        });
                    }
                    None => {
                        return NodeResult::Value(crate::value::Value::NULL);
                    }
                }
            } else {
                match recv_val.heap_obj() {
                    Some(crate::value::HeapObj::TraitVal(tv)) => {
                        let idx = method_idx as usize;
                        match tv.method_values.get(idx).and_then(|v| v.heap_obj()) {
                            Some(crate::value::HeapObj::Closure(c)) => {
                                (SubGraphId(c.func_id), c.upvalues.clone())
                            }
                            _ => panic!("vtable method_idx {} is not a Closure", method_idx),
                        }
                    }
                    _ => {
                        return NodeResult::Value(crate::value::Value::NULL);
                    }
                }
            };

        let is_async = graph.subgraphs[target_sg.0 as usize].has_suspend;
        let arity = (graph.subgraphs[target_sg.0 as usize].param_count as usize)
            .saturating_sub(upvalues.len());
        let mut args: Vec<Value> = Vec::with_capacity(arity + upvalues.len());
        for &in_node in inputs.iter().skip(1).take(arity) {
            args.push(frame.get_value_by_global(in_node));
        }
        args.extend(upvalues);

        return NodeResult::Call(PendingCall {
            target_sg,
            args,
            call_node_local,
            is_async,
            closure_val: None,
        });
    }

    // Neither present: the compiler guarantees a Call node has a binding (static
    // target or vtable dispatch). A missing binding is a broken invariant — fail
    // loudly instead of silently producing VOID (which masked target-less Call
    // nodes compiled from unknown callees, e.g. scalar-constructor typos like
    // `u64(x)`, for months).
    panic!(
        "call node {:?} (sg {}) has no call_target and no vtable dispatch — broken compiler invariant",
        node, frame.subgraph_id.0
    );
}

/// compute_fn: Gate node selects a branch + returns `NodeResult::Call`.
pub fn compute_gate_launch(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> NodeResult {
    let graph = ctx.graph;
    let branches = graph
        .gate_branches_at(node.0 as usize)
        .expect("Gate node has no branches");

    // Read the condition value.
    let cond = frame
        .get_value_by_global_ref(branches.condition_input)
        .as_bool();

    // Select a branch (borrowed — no branch-inputs clone per Gate execution).
    let (target_sg, branch_inputs) = branches
        .branches
        .iter()
        .find(|(c, _, _)| *c == cond)
        .map(|(_, sg, inputs)| (*sg, inputs.as_slice()))
        .expect("no matching gate branch");

    // Collect arguments.
    let param_count = graph.subgraphs[target_sg.0 as usize].param_count as usize;
    let args: Vec<Value> = branch_inputs
        .iter()
        .take(param_count)
        .map(|&n| frame.get_value_by_global(n))
        .collect();

    let gate_node_local = NodeId(node.0.wrapping_sub(frame.node_offset));

    NodeResult::Call(PendingCall {
        target_sg,
        args,
        call_node_local: gate_node_local,
        is_async: false,
        closure_val: None,
    })
}

/// compute_await (idx 38): the await node returns `NodeResult::Await`.
///
/// Spec 4.4: event source not ready → await not ready → frame has no more ready
/// nodes → suspend. When the core loop receives `NodeResult::Await`, it resolves
/// the event source → checks readiness → if ready, injects the value and
/// continues; if not ready, suspends.
pub fn compute_await(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> NodeResult {
    use crate::ir::Ir::PendingAwait;

    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    // inputs[0] = event-object node (AsyncHandle/Channel/Timer).
    let event_obj = force_input(frame, inputs[0]);
    let await_node_local = NodeId(node.0.wrapping_sub(frame.node_offset));

    // The EventSource node is read from the await_event_sources table (a metadata reference, not a data dependency).
    let es_node = graph.await_event_source(node.0 as usize);
    let event_kind = match es_node {
        Some(es) => graph
            .subgraphs
            .get(frame.subgraph_id.0 as usize)
            .and_then(|sg| {
                sg.event_source_decls
                    .iter()
                    .find(|d| d.node == es)
                    .map(|d| d.kind)
            })
            .unwrap_or(EventSourceKind::AsyncJoin),
        None => EventSourceKind::AsyncJoin,
    };

    NodeResult::Await(PendingAwait {
        await_node_local,
        event_obj,
        event_kind,
    })
}

/// compute_channel_create (idx 283): creates a ChannelValue heap object.
///
/// Input: `inputs[0] = capacity` (usize).
/// Output: `Value::ref_val(HeapObj::ChannelVal(Arc<ChannelValue>))`.
pub fn compute_channel_create(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let capacity = with_forced_input(frame, inputs[0], Value::as_usize);
    Value::ref_val(crate::value::HeapObj::ChannelVal(std::sync::Arc::new(
        crate::value::ChannelValue::new(capacity),
    )))
}

/// Send publishes readiness to the subscribed engines. Returning a normal
/// value also keeps the linear executor from replaying an already sent message.
pub fn compute_channel_send(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let ch_val = force_input(frame, inputs[0]);
    let val = force_input(frame, inputs[1]);
    let make_err = |msg: &str| make_error_throw("ChannelError", msg);
    let ch = match ch_val.heap_obj().and_then(|h| h.channel()) {
        Some(ch) => ch,
        None => return make_err("send on non-channel value"),
    };
    match ch.send(val) {
        Ok(()) => make_ok_throw(Value::VOID),
        Err(e) => make_err(e.message()),
    }
}

/// compute_channel_close (idx 285): closes the channel.
///
/// Input: `inputs[0] = channel ref`.
pub fn compute_channel_close(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let ch_val = force_input(frame, inputs[0]);
    let ch = ch_val
        .heap_obj()
        .and_then(|h| h.channel())
        .expect("close on non-channel value");
    ch.close();
    Value::VOID
}

/// compute_fn: closure construction (idx 40).
///
/// Reads the subgraph id + arity from `graph.closure_infos`, merges the inputs
/// (captured values) to construct a Closure heap object. The node's inputs are
/// the captured upvalues (in the order of `captured` in `compile_lambda`).
pub fn compute_closure_construct(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{Cell, Closure, HeapObj};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let info = graph
        .closure_info(node.0 as usize)
        .expect("closure construct node has no ClosureInfo");
    // Wrap each upvalue in a Cell so that escaping closures (cross-function
    // calls) can persist upvalue mutations via the Cell's interior mutability.
    let upvalues: Vec<Value> = inputs
        .iter()
        .map(|&in_node| frame.get_value_by_global(in_node))
        .map(|v| Value::ref_val(HeapObj::Cell(Cell::new(v))))
        .collect();
    let cell_bits = if upvalues.len() >= 8 {
        0xFF
    } else {
        (1u8 << upvalues.len()) - 1
    };
    Value::ref_val(HeapObj::Closure(Closure {
        func_id: info.subgraph_id.0,
        arity: info.arity,
        upvalues,
        bound_args: Vec::new(),
        self_upvalue_idx: info.self_upvalue_idx,
        upvalue_ref_bits: 0,
        cell_upvalues: cell_bits,
        detached: false,
    }))
}

/// compute_fn: inline_trait construction (idx 266).
///
/// Reads the trait name + method list from `graph.trait_construct_infos`,
/// merges the node's inputs (each method's upvalues concatenated in order) to
/// build multiple Closures, and packs them into a TraitValue heap object.
pub fn compute_trait_construct(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{Closure, HeapObj, TraitValue};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let info = graph.trait_construct_info_at(node.0 as usize);
    let info = info
        .as_ref()
        .expect("trait construct node has no TraitConstructInfo");

    // Slice `inputs` per each method's `upvalue_count` in order, and build each method's Closure.
    let mut method_values: Vec<Value> = Vec::with_capacity(info.methods.len());
    let mut input_cursor = 0usize;
    for m in &info.methods {
        let upvalue_count = m.upvalue_count as usize;
        let upvalues: Vec<Value> = inputs[input_cursor..input_cursor + upvalue_count]
            .iter()
            .map(|&in_node| frame.get_value_by_global(in_node))
            .collect();
        input_cursor += upvalue_count;
        method_values.push(Value::ref_val(HeapObj::Closure(Closure {
            func_id: m.subgraph_id.0,
            arity: m.arity,
            upvalues,
            bound_args: Vec::new(),
            self_upvalue_idx: -1,
            upvalue_ref_bits: 0,
            cell_upvalues: 0,
            detached: false,
        })));
    }

    Value::ref_val(HeapObj::TraitVal(TraitValue {
        trait_name: info.trait_name.clone(),
        method_names: info.method_names.clone(),
        method_values,
        data: None,
        owned: true,
    }))
}

/// compute_fn: lazy construction (idx 267).
///
/// Reads the thunk subgraph id from `graph.lazy_construct_infos`, merges the
/// node's inputs (upvalues) to construct a LazyValue heap object. The thunk is
/// unevaluated; on the first force it starts subgraph computation and caches
/// the result.
pub fn compute_lazy_construct(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{Closure, HeapObj, LazyValue};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let info = graph
        .lazy_construct_info(node.0 as usize)
        .expect("lazy construct node has no LazyConstructInfo");

    // Collect upvalues from `inputs` into a Closure (used when the thunk is first forced).
    let upvalues: Vec<Value> = inputs
        .iter()
        .map(|&in_node| frame.get_value_by_global(in_node))
        .collect();

    // Wrap the thunk subgraph in a Closure (func_id = thunk_sg) and store it as
    // LazyValue.data. On force, take the Closure from `data`, start subgraph
    // computation, and cache the result in `cached`.
    let thunk_closure = Value::ref_val(HeapObj::Closure(Closure {
        func_id: info.thunk_sg.0,
        arity: 0,
        upvalues,
        bound_args: Vec::new(),
        self_upvalue_idx: -1,
        upvalue_ref_bits: 0,
        cell_upvalues: 0,
        detached: false,
    }));

    Value::ref_val(HeapObj::LazyVal(LazyValue {
        cached: std::sync::Mutex::new(None),
        forced: std::sync::atomic::AtomicBool::new(false),
        data: Some(thunk_closure),
    }))
}

// =========================================================================
// LazyValue force mechanism: synchronously executes the thunk subgraph and caches the result.
// =========================================================================

/// Forces evaluation of a LazyValue: synchronously executes the thunk subgraph
/// and returns the result.
///
/// If already forced, returns the cached value directly; otherwise creates a
/// thunk frame, runs it synchronously to completion, caches the result in the
/// LazyValue (updated in place via `Arc::make_mut`), and returns the result.
///
/// Called by `compute_reflect_format` / `compute_reflect_scalar_to_str` to
/// force lazy values before formatting.
pub fn force_lazy_value_sync(caller_frame: &mut Frame, lazy_val: &Value) -> Value {
    use crate::value::HeapObj;

    // Extract the LazyValue reference.
    let arc = match lazy_val {
        Value::Ref(r) => r,
        _ => return lazy_val.clone(), // not a LazyValue, return directly
    };

    // Check whether already forced.
    {
        if let HeapObj::LazyVal(lazy) = &**arc {
            if lazy.forced.load(std::sync::atomic::Ordering::Relaxed) {
                return lazy.cached.lock().unwrap().clone().unwrap_or(Value::NULL);
            }
        } else {
            return lazy_val.clone(); // not a LazyVal, return directly
        }
    }

    // Take the thunk Closure.
    let closure = {
        let HeapObj::LazyVal(lazy) = &**arc else {
            return lazy_val.clone();
        };
        match &lazy.data {
            Some(v) => match v.heap_obj() {
                Some(HeapObj::Closure(c)) => c.clone(),
                _ => return Value::NULL,
            },
            None => return Value::NULL,
        }
    };

    let graph = caller_frame.graph.clone();
    let thunk_sg = SubGraphId(closure.func_id);

    // Create the thunk frame.
    let (node_start, node_end) = graph.subgraphs[thunk_sg.0 as usize].node_range;
    let node_count = (node_end.0 - node_start.0) as usize;
    let mut thunk_frame = Frame::new(THUNK_FRAME_ID, thunk_sg, node_count, graph.clone());
    prepare_frame_nodes(&mut thunk_frame, &graph);

    // Inject upvalues as arguments.
    let offset = node_start.0 as usize;
    let param_count = graph.subgraphs[thunk_sg.0 as usize].param_count as usize;
    for (i, arg) in closure.upvalues.iter().enumerate().take(param_count) {
        let local_id = NodeId(i as u32);
        let consumer_count = graph.downstream_count(offset + i);
        thunk_frame.set_value(local_id, arg.clone(), consumer_count);
        thunk_frame.push_ready(local_id);
    }

    // The thunk frame's upvalues have been injected as arguments (loop above);
    // outer variables are not accessed via `parent_frame_ptr`. Set to null to
    // avoid the caller_frame's `&mut` borrow forming aliased UB with the raw
    // pointer deref.
    thunk_frame.parent_frame_ptr = std::ptr::null_mut();

    // Synchronously execute the thunk frame.
    let result = run_frame_sync(&mut thunk_frame, &graph);

    // Cache the result in the LazyValue (updated via the Mutex/AtomicBool's interior mutability).
    if let HeapObj::LazyVal(lazy) = &**arc {
        lazy.forced
            .store(true, std::sync::atomic::Ordering::Relaxed);
        *lazy.cached.lock().unwrap() = Some(result.clone());
    }

    result
}

/// Synchronous-path loop-iteration reset: after a LoopBody finishes a
/// Continue/None, resets the loop frame's cond/gate/iter_next so it re-enters
/// the next iteration.
///
/// Mirrors `Engine::reset_loop_iteration` but does not handle body_frame reuse
/// (the sync path creates a new child_frame for each iteration, never reusing).
/// The sync path is not driven by a frame queue; instead, the
/// `run_frame_sync_inner` main loop pops nodes directly from the `ready_queue`,
/// so after reset, cond/iter_next are pushed and picked up again by the main loop.
fn reset_loop_frame_for_next_iteration(frame: &mut Frame, graph: &DataFlowGraph) {
    let loop_sg_id = frame.subgraph_id;
    let (loop_kind, cond_node, return_node, iter_next_node) = {
        let sg = &graph.subgraphs[loop_sg_id.0 as usize];
        (
            sg.loop_kind,
            sg.cond_node,
            sg.return_node,
            sg.iter_next_node,
        )
    };
    let loop_offset = frame.node_offset;

    // 0. Clear the ready_queue (must precede pushing cond/iter_next).
    // If not cleared, stale ready entries would execute before cond/iter_next,
    // referencing outdated values.
    frame.ready_queue.clear();

    // 1. For loop: reset iter_next_node.
    if loop_kind == LoopKind::For {
        if let Some(next_node) = iter_next_node {
            let next_local = NodeId(next_node.0.wrapping_sub(loop_offset));
            let i = next_local.0 as usize;
            if i < frame.pending_inputs.len() {
                frame.pending_inputs[i] = 0;
            }
            if i < frame.value_table.len() {
                frame.value_table.reset_slot(i);
            }
            frame.push_ready(next_local);
        }
    }

    // 2. Reset cond_node.
    if let Some(cond_node) = cond_node {
        let cond_local = NodeId(cond_node.0.wrapping_sub(loop_offset));
        let i = cond_local.0 as usize;
        if loop_kind == LoopKind::For {
            // For loop cond depends on iter_next, pending=1.
            if i < frame.pending_inputs.len() {
                frame.pending_inputs[i] = 1;
            }
            if i < frame.value_table.len() {
                frame.value_table.reset_slot(i);
            }
        } else {
            // While/Loop cond has no input dependency, pending=0.
            if i < frame.pending_inputs.len() {
                frame.pending_inputs[i] = 0;
            }
            if i < frame.value_table.len() {
                frame.value_table.reset_slot(i);
            }
            // Re-pre-fill a Const cond_node.
            if graph.node(cond_node.0 as usize).kind == NodeKind::Const {
                if let Some(cv) = graph.const_value(cond_node.0 as usize) {
                    let handle = cv.to_value(graph.string_pool_slice());
                    let consumer_count = graph.downstream_count(cond_node.0 as usize);
                    frame.set_value(cond_local, handle, consumer_count);
                }
            }
            frame.push_ready(cond_local);
        }
    }

    // 3. Reset the Gate node (= return_node; pending=1, waits for cond notify).
    let gate_local = NodeId(return_node.0.wrapping_sub(loop_offset));
    let gi = gate_local.0 as usize;
    if gi < frame.pending_inputs.len() {
        frame.pending_inputs[gi] = 1;
    }
    if gi < frame.value_table.len() {
        frame.value_table.reset_slot(gi);
    }

    // 4. Reset loop-frame state.
    frame.control_signal = ControlSignal::None;
    frame.state = FrameState::Ready;
}

/// Synchronously runs a frame to completion, handling nested function calls,
/// control signals, and vtable dispatch.
///
/// This is the synchronous simplified version of Engine's async execution model:
/// - Nodes within a frame are scheduled by the ready queue.
/// - On a Call node, recursively calls `run_frame_sync` to execute the subframe.
/// - Control signals (return/break/continue) terminate the loop.
///
/// Defer execution: after the frame finishes (any termination path), runs the
/// defer bodies in `defer_table` in LIFO order. Defer bodies are run via
/// recursive `run_frame_sync` (supports nested defers).
fn run_frame_sync(frame: &mut Frame, graph: &DataFlowGraph) -> Value {
    let result = run_frame_sync_inner(frame, graph);
    // Execute defers (LIFO): any termination path runs the defers.
    run_defers_sync(frame, graph);
    result
}

/// Executes the defer bodies registered on the frame's runtime `defer_stack`
/// (LIFO order; only defers whose registration node executed are present).
/// A defer body is an independent subgraph; a new frame is created and run
/// synchronously via `run_frame_sync`.
fn run_defers_sync(frame: &mut Frame, graph: &DataFlowGraph) {
    let entries = std::mem::take(&mut frame.defer_stack);
    run_defer_entries_sync(frame, &entries, graph);
}

/// Inner implementation of `run_frame_sync` (does not execute defers).
///
/// Unified hot loop: pop → compute_fn → match NodeResult.
/// - Call: recursively create a subframe + run synchronously + inject the return value.
/// - Return/Break/Continue: set `control_signal` to terminate the loop.
/// - Await/Cancel/SelectWait: not supported on the sync path, returns NULL.
///
/// Not supported: async/await, channel/timer events, select, loop-body reuse.
/// Suitable for thunk subgraphs (pure computation + synchronous function calls).
fn run_frame_sync_inner(frame: &mut Frame, graph: &DataFlowGraph) -> Value {
    use crate::ir::Ir::{ControlSignal, LoopKind, NodeKind};

    let mut iter_guard: u64 = 0;
    loop {
        iter_guard += 1;
        if iter_guard > 100000 {
            return Value::NULL;
        }
        // 1. Check the control signal.
        let cs = frame.control_signal.clone();
        match cs {
            ControlSignal::Return(v) => return v,
            ControlSignal::Break | ControlSignal::Continue => return Value::VOID,
            ControlSignal::None => {}
        }

        // 2. POP.
        let local_id = match frame.pop_ready() {
            Some(n) => n,
            None => {
                let sg = &graph.subgraphs[frame.subgraph_id.0 as usize];
                let return_local = sg.return_node.0.wrapping_sub(frame.node_offset);
                if (return_local as usize) < frame.value_table.len()
                    && !frame.value_table.is_ready(return_local as usize)
                {
                    return Value::NULL;
                }
                return frame.get_value_by_global(sg.return_node);
            }
        };

        let node_start = frame.node_offset;
        let graph_node_id = NodeId(local_id.0 + node_start);
        let node = graph.node(graph_node_id.0 as usize);
        frame.cache_node(graph_node_id, node);
        let ctx = EvalContext { node_start, graph };

        // 3. COMPUTE.
        let result = (graph.compute_fns[node.compute_fn.0 as usize])(frame, graph_node_id, &ctx);

        // 4. MATCH NodeResult
        match result {
            NodeResult::Value(v) => {
                let cc = graph.downstream_count(graph_node_id.0 as usize);
                frame.set_value(local_id, v, cc);
                notify_downstream(frame, graph, local_id, graph_node_id, NodeId(node_start));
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
                    notify_downstream(frame, graph, lid, gid, NodeId(node_start));
                }
            }
            NodeResult::Call(pending) => {
                // Tail call: reuse the current frame.
                if graph.tail_call_flag(graph_node_id.0 as usize) {
                    switch_subgraph(frame, graph, pending.target_sg, &pending.args);
                    continue;
                }

                let target_loop_kind = graph.subgraphs[pending.target_sg.0 as usize].loop_kind;

                // LoopBody: loop-body reuse is not supported (thunks should not contain loops); fall back to a normal call.
                let (child_start, child_end) =
                    graph.subgraphs[pending.target_sg.0 as usize].node_range;
                let child_count = (child_end.0 - child_start.0) as usize;
                let mut child_frame = Frame::new(
                    LOOPBODY_FALLBACK_FRAME_ID,
                    pending.target_sg,
                    child_count,
                    frame.graph.clone(),
                );
                prepare_frame_nodes(&mut child_frame, graph);

                // Inject arguments.
                let child_offset = child_start.0 as usize;
                let child_param_count =
                    graph.subgraphs[pending.target_sg.0 as usize].param_count as usize;
                for (i, arg) in pending.args.iter().enumerate().take(child_param_count) {
                    let lid = NodeId(i as u32);
                    let cc = graph.downstream_count(child_offset + i);
                    child_frame.set_value(lid, arg.clone(), cc);
                    child_frame.push_ready(lid);
                }

                // Set up the frame-chain pointers.
                let same_function = graph.subgraphs[frame.subgraph_id.0 as usize].function_id
                    == graph.subgraphs[pending.target_sg.0 as usize].function_id
                    && !pending
                        .closure_val
                        .as_ref()
                        .and_then(Value::heap_obj)
                        .is_some_and(crate::value::HeapObj::is_detached_closure);
                child_frame.parent_frame_ptr = if same_function {
                    frame as *mut Frame
                } else {
                    std::ptr::null_mut()
                };
                child_frame.root_frame_ptr = if same_function {
                    if frame.root_frame_ptr.is_null() {
                        frame as *mut Frame
                    } else {
                        frame.root_frame_ptr
                    }
                } else {
                    std::ptr::null_mut()
                };
                child_frame.closure_val = pending.closure_val.clone();

                // Synchronously execute the child frame.
                let child_result = run_frame_sync(&mut child_frame, graph);
                let child_signal = child_frame.control_signal.clone();

                // Inject the return value into the current frame.
                let consumer_count = graph.downstream_count(graph_node_id.0 as usize);
                frame.set_value(
                    pending.call_node_local,
                    child_result.clone(),
                    consumer_count,
                );

                // Bug #65: do NOT unconditionally propagate ThrowVal(Err) as a Return
                // signal here. A function call returning a Throw value is *data* that
                // should flow to downstream consumers (match / let / `?`). Only the `?`
                // operator (compute_propagate) and `throw` statements convert Throw
                // errors into control-flow Returns. Propagating here made the caller
                // exit immediately after any throwing callee, even when the caller
                // handled the error with a match — so code after the call site was
                // silently skipped.
                // Control-flow propagation for Gate branches / loop frames is handled
                // below (consistent with the async path in Subgraph.rs).

                // Shared propagation matrix (Ir::should_propagate_control_signal).
                // child_loop_kind = None here: on the sync path, Gate branches are
                // ordinary branch subgraphs, and loop-frame completions are handled
                // by the LoopBody protocol below — so only the Gate column applies.
                // W4c capture gates: the Return is the inlined value (data), never
                // a signal.
                let is_gate = graph.node(graph_node_id.0 as usize).kind == NodeKind::Gate;
                let capture_gate = is_gate
                    && graph
                        .gate_branches_at(graph_node_id.0 as usize)
                        .map(|gb| gb.capture)
                        .unwrap_or(false);
                if !capture_gate
                    && crate::ir::Ir::should_propagate_control_signal(
                        &child_signal,
                        is_gate,
                        LoopKind::None,
                    )
                {
                    frame.control_signal = child_signal;
                    continue;
                }

                // LoopBody completion handling.
                if target_loop_kind == LoopKind::LoopBody {
                    match child_signal {
                        ControlSignal::Break | ControlSignal::Return(_) => {
                            frame.control_signal = child_signal;
                            continue;
                        }
                        ControlSignal::Continue => {
                            reset_loop_frame_for_next_iteration(frame, graph);
                            continue;
                        }
                        ControlSignal::None => {
                            let loop_kind = graph.subgraphs[frame.subgraph_id.0 as usize].loop_kind;
                            if loop_kind == LoopKind::TailRec {
                                frame.control_signal = ControlSignal::Return(child_result);
                                continue;
                            } else {
                                reset_loop_frame_for_next_iteration(frame, graph);
                                continue;
                            }
                        }
                    }
                }

                notify_downstream(
                    frame,
                    graph,
                    pending.call_node_local,
                    graph_node_id,
                    NodeId(node_start),
                );
            }
            NodeResult::Return(v) => {
                frame.control_signal = ControlSignal::Return(v);
                continue;
            }
            NodeResult::Break => {
                frame.control_signal = ControlSignal::Break;
                continue;
            }
            NodeResult::Continue => {
                frame.control_signal = ControlSignal::Continue;
                continue;
            }
            // Not supported on the sync path: async/await, channel/timer, select.
            NodeResult::Await(_) | NodeResult::Cancel(_) | NodeResult::SelectWait(_) => {
                return Value::NULL;
            }
        }
    }
}

/// compute_fn: partial application construction (idx 286).
///
/// Reads the subgraph id + bound_count from `partial_infos`, merges the inputs
/// (already-bound argument values) to construct `HeapObj::Partial`.
/// `remaining_arity = subgraph.param_count - bound_count`.
/// For top-level function partial application, upvalues are empty and `self_upvalue_idx = -1`.
pub fn compute_partial_construct(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{HeapObj, PartialApplication};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let info = graph
        .partial_info(node.0 as usize)
        .expect("partial construct node has no PartialInfo");
    let bound_args: Vec<Value> = inputs
        .iter()
        .map(|&in_node| frame.get_value_by_global(in_node))
        .collect();
    let param_count = graph.subgraphs[info.subgraph_id.0 as usize].param_count as usize;
    let remaining_arity = param_count.saturating_sub(bound_args.len()) as u8;
    Value::ref_val(HeapObj::Partial(PartialApplication {
        func_id: info.subgraph_id.0,
        upvalues: Vec::new(),
        bound_args,
        remaining_arity,
        self_upvalue_idx: -1,
        detached: false,
    }))
}

/// compute_str_bytes (idx 287): `str.bytes()` -> `u8[]`.
/// Constructs a `u8` array from the UTF-8 byte sequence of a `Str`.
pub fn compute_str_bytes(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    use crate::value::{ArrayValue, HeapObj};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let val = force_input(frame, inputs[0]);
    let bytes = val.as_str().unwrap_or_default().as_bytes();
    Value::ref_val(HeapObj::Array(ArrayValue {
        elements: Vec::new(),
        fixed_size: None,
        elem_is_ref: false,
        scalar_soa: (!bytes.is_empty()).then(|| crate::value::ScalarSoA::U8(bytes.to_vec())),
    }))
}

/// compute_fn: callable value invocation (idx 41) — uniformly handles `Closure | Partial`.
///
/// `inputs[0]` = callable value node, `inputs[1..1+arg_count]` = call argument nodes
/// (`arg_count` is read from the `closure_call_arg_counts` metadata, excluding the
/// closure value and effect dependencies).
///
/// Unified call semantics:
/// - Closure: `needed_arity = subgraph.param_count - upvalues.len()`
/// - Partial: `needed_arity = remaining_arity`
///
/// When the new argument count < `needed_arity` -> produce a new `Partial` (chained partial application);
/// When the new argument count >= `needed_arity` -> merge `bound_args` + new args + upvalues, set `pending_call`.
/// Unwraps a `Cell`-wrapped upvalue: if the value is a `Cell`, returns a clone of the inner value;
/// otherwise returns a clone as-is.
/// Used by `compute_closure_call` to convert `Cell` upvalues into raw values injected into the child frame parameters.
pub(crate) fn unwrap_cell(v: &Value) -> Value {
    match v.heap_obj() {
        Some(crate::value::HeapObj::Cell(cell)) => cell.get(),
        _ => v.clone(),
    }
}

pub fn compute_closure_call(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> NodeResult {
    use crate::value::{HeapObj, PartialApplication};
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let callable_val = force_input(frame, inputs[0]);
    // safe_op short-circuit: `?.method(args)` returns Null when the receiver is null.
    if graph.safe_op_flag(node.0 as usize) && callable_val.is_null() {
        return NodeResult::Value(Value::Null);
    }

    // Read the actual argument count from metadata (excluding closure value and effect dependencies).
    let arg_count = graph
        .closure_call_arg_count(node.0 as usize)
        .expect("closure_call node has no arg_count") as usize;
    let new_args: Vec<Value> = inputs
        .iter()
        .skip(1)
        .take(arg_count)
        .map(|&in_node| frame.get_value_by_global(in_node))
        .collect();

    // Uniformly extract the launch info of the callable value.
    let (func_id, upvalues, bound_args, needed_arity, self_upvalue_idx) =
        match callable_val.heap_obj() {
            Some(HeapObj::Closure(c)) => {
                let total_params = graph.subgraphs[c.func_id as usize].param_count as usize;
                let needed = total_params.saturating_sub(c.upvalues.len());
                let upvalues: Vec<Value> = c.upvalues.iter().map(|v| unwrap_cell(v)).collect();
                (c.func_id, upvalues, Vec::new(), needed, c.self_upvalue_idx)
            }
            Some(HeapObj::Partial(p)) => {
                let upvalues: Vec<Value> = p.upvalues.iter().map(|v| unwrap_cell(v)).collect();
                (
                    p.func_id,
                    upvalues,
                    p.bound_args.clone(),
                    p.remaining_arity as usize,
                    p.self_upvalue_idx,
                )
            }
            _ => panic!("compute_closure_call: input is not callable (Closure or Partial)"),
        };

    // Chained partial application: insufficient new args -> produce a new Partial.
    if new_args.len() < needed_arity {
        let provided = new_args.len();
        let mut extended = bound_args;
        extended.extend(new_args);
        let new_remaining = needed_arity - provided;
        return NodeResult::Value(Value::ref_val(HeapObj::Partial(PartialApplication {
            func_id,
            upvalues,
            bound_args: extended,
            remaining_arity: new_remaining as u8,
            self_upvalue_idx,
            detached: callable_val
                .heap_obj()
                .is_some_and(HeapObj::is_detached_closure),
        })));
    }

    // Full arity: merge `bound_args` + `new_args[..needed]` + upvalues, return `NodeResult::Call`.
    let target_sg = SubGraphId(func_id);
    let call_node_local = NodeId(node.0.wrapping_sub(frame.node_offset));
    let upvalues_len = upvalues.len();
    let mut args: Vec<Value> = Vec::with_capacity(bound_args.len() + needed_arity + upvalues_len);
    args.extend(bound_args);
    args.extend(new_args.iter().take(needed_arity).cloned());
    args.extend(upvalues);

    // Recursive closure: inject the self reference into the upvalue slot at `self_upvalue_idx`.
    // Bounds check: prevent usize underflow and array out-of-bounds (`self_upvalue_idx` must fall within the upvalues range).
    if self_upvalue_idx >= 0 {
        assert!(
            upvalues_len <= args.len(),
            "upvalues_len exceeds args.len()"
        );
        let self_upvalue_idx = self_upvalue_idx as usize;
        assert!(
            self_upvalue_idx < upvalues_len,
            "self_upvalue_idx out of bounds"
        );
        let upvalues_start = args.len() - upvalues_len;
        let self_idx = upvalues_start + self_upvalue_idx;
        assert!(self_idx < args.len(), "self_idx out of bounds");
        args[self_idx] = callable_val.clone();
    }

    NodeResult::Call(PendingCall {
        target_sg,
        args,
        call_node_local,
        is_async: graph.subgraphs[target_sg.0 as usize].has_suspend,
        closure_val: Some(callable_val.clone()),
    })
}

/// Request cancellation of a task owned by the current scheduler.
pub fn compute_cancel_async_handle(
    frame: &mut Frame,
    node: NodeId,
    ctx: &EvalContext,
) -> NodeResult {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let handle_val = force_input(frame, inputs[0]);
    // safe_op short-circuit: `?.cancel()` returns Null when the receiver is null.
    if graph.safe_op_flag(node.0 as usize) && handle_val.is_null() {
        return NodeResult::Value(Value::Null);
    }
    match handle_val.heap_obj() {
        Some(crate::value::HeapObj::AsyncVal(task)) => {
            if task.cancel_if_cold() {
                NodeResult::Value(Value::VOID)
            } else {
                match task.task_id() {
                    Some(id) => NodeResult::Cancel(crate::ir::Ir::AsyncHandleId(id)),
                    None => NodeResult::Value(Value::VOID),
                }
            }
        }
        // Older graphs can produce an already-completed inline value.
        _ => NodeResult::Value(Value::VOID),
    }
}

/// compute_fn: select gate node (idx 43) — returns `NodeResult::SelectWait`.
///
/// Upon receiving this, the core loop checks the ready state of all branch event
/// sources (it has access to the full Engine state).
pub fn compute_select_gate(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> NodeResult {
    let graph = ctx.graph;
    // Verify that the gate node actually has a bound SelectInfo.
    let info = graph.select_info_at(node.0 as usize);
    let _ = info.as_ref().expect("select gate node has no SelectInfo");
    let gate_local = NodeId(node.0.wrapping_sub(frame.node_offset));
    NodeResult::SelectWait(gate_local)
}

/// noop compute_fn (matches the real signature).
pub fn noop_compute_real(_frame: &mut Frame, _node: NodeId, _ctx: &EvalContext) -> Value {
    Value::VOID
}

/// compute_fn for Const nodes (new signature, not wrapped via `wrap_fn!`).
/// Materializes a value from the `const_values` table and returns it.
/// Non-Const nodes (which also use `CF_NOOP`) return `Value::VOID` (compatible with `noop_compute_real`).
///
/// E0 perf: when the engine populated `const_cache` (EngineRef::new), serve the materialized
/// Value directly (a 24-byte clone / Arc bump) instead of re-materializing per execution —
/// string consts used to cost 2 heap allocations every time they executed.
pub fn compute_const(_frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> NodeResult {
    let graph = ctx.graph;
    if graph.const_cache_indices.len() == graph.node_count() {
        return NodeResult::Value(
            graph
                .cached_const(node.0 as usize)
                .cloned()
                .unwrap_or(Value::VOID),
        );
    }
    if let Some(cv) = graph.const_value(node.0 as usize) {
        NodeResult::Value(crate::engine::alloc_const_value(
            cv,
            graph.string_pool_slice(),
        ))
    } else {
        NodeResult::Value(Value::VOID)
    }
}

/// compute_return (idx 311): extracts the input value and returns `NodeResult::Return`.
///
/// `inputs[0]` = return value. Optional `inputs[1]` = prior side-effect dependency
/// (used only for readiness checks; its value is ignored).
/// Replaces the old `control_signal_nodes[SignalKind::Return]` table lookup.
pub fn compute_return(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> NodeResult {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    let v = force_input(frame, inputs[0]);
    NodeResult::Return(v)
}

/// compute_break (idx 312): returns `NodeResult::Break`.
///
/// Optional `inputs[0]` = prior side-effect dependency (used only for readiness
/// checks; its value is ignored).
/// Replaces the old `control_signal_nodes[SignalKind::Break]` table lookup.
pub fn compute_break(_frame: &mut Frame, _node: NodeId, _ctx: &EvalContext) -> NodeResult {
    NodeResult::Break
}

/// compute_continue (idx 313): returns `NodeResult::Continue`.
///
/// Optional `inputs[0]` = prior side-effect dependency (used only for readiness
/// checks; its value is ignored).
/// Replaces the old `control_signal_nodes[SignalKind::Continue]` table lookup.
pub fn compute_continue(_frame: &mut Frame, _node: NodeId, _ctx: &EvalContext) -> NodeResult {
    NodeResult::Continue
}

/// Whether `child` (transitively) inherits `ancestor` per the graph's
/// inheritance links (sema TypeDefInfo.bases, embedded at build time).
fn type_inherits(graph: &crate::ir::Ir::DataFlowGraph, child: &str, ancestor: &str) -> bool {
    if child == ancestor {
        return true;
    }
    let mut frontier: Vec<&str> = vec![child];
    let mut hops = 0;
    while let Some(c) = frontier.pop() {
        hops += 1;
        if hops > 64 {
            return false;
        }
        for (cn, bn) in &graph.inheritance_links {
            if cn.as_ref() == c {
                if bn.as_ref() == ancestor {
                    return true;
                }
                frontier.push(bn.as_ref());
            }
        }
    }
    false
}

/// compute_fn (idx 311): match fallback — panics when no match arm matches.
/// This is a runtime safety net; sema's exhaustiveness check should prevent
/// reaching this node for ADT matches. For non-ADT matches without a catch-all,
/// this serves as the unconditional panic.
pub fn compute_match_fallback(frame: &mut Frame, node: NodeId, _ctx: &EvalContext) -> NodeResult {
    let sg = &frame.graph.subgraphs[frame.subgraph_id.0 as usize];
    let fn_name = frame
        .graph
        .sg_names
        .get(sg.function_id as usize)
        .cloned()
        .unwrap_or_default();
    // Debug: dump nearby values (inputs of the dispatch comparator).
    let mut nearby = String::new();
    let local = (node.0 - frame.node_offset) as usize;
    if local >= 3 {
        for probe in [local - 3, local - 2, local - 1] {
            let v = frame.value_table.get_value(probe);
            nearby.push_str(&format!(" v{}={:?}", probe, v));
        }
    }
    // Caller chain: frame → caller frames (names via sg_names of each fn_id).
    let mut chain = format!("{}", fn_name);
    let mut caller = frame.caller;
    let mut hops = 0;
    while let Some((fid, _cn)) = caller {
        if hops > 12 {
            break;
        }
        // Look up the caller frame's name through the engine's frame table —
        // not directly accessible here; approximate with sg id only.
        chain.push_str(&format!(" <- frame{}", fid.0));
        caller = None;
        hops += 1;
    }
    // Match-arm label (compile-time diagnosis aid): identifies which source
    // match tripped.
    let arms_label = frame
        .graph
        .pattern_ctor_names
        .get(node.0 as usize)
        .and_then(|s| s.clone())
        .unwrap_or_default();
    panic!(
        "non-exhaustive match: no arm matched at runtime [fn={} sg={} node={:?} local={:?} arms=[{}] near={} chain={}]",
        fn_name, frame.subgraph_id.0, node, node.0 - frame.node_offset, arms_label, nearby, chain
    );
}

/// compute_fn (idx 47): sequence node — waits for all inputs to be ready, then returns
/// the value of the last input.
///
/// Used for statement sequencing: `inputs = [prev_effect, current_value]`, returns `current_value`.
/// `prev_effect` acts only as a data-dependency edge (ordering constraint) to ensure the previous
/// statement completes before the current one executes.
pub fn compute_seq(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, n, inputs);
    if n.input_count == 0 {
        return Value::VOID;
    }
    let last_input = inputs[n.input_count as usize - 1];
    frame.get_value_by_global(last_input)
}

/// compute_defer_register (idx 322): registers a defer body onto the loop frame's
/// `defer_stack`.
///
/// The node's `call_target` stores the defer body subgraph; the node's inputs are the
/// captured loop-variable NodeIds whose **current values** are snapshotted at registration
/// time. The entry is pushed onto the **loop frame's** defer_stack (accessed via
/// `parent_frame_ptr`), which persists across iterations (reset_loop_iteration does not
/// clear it). The loop-exit `CF_DEFER_RUN` node (in void_sg) drains the stack in LIFO
/// order and executes each defer body with its captured values.
pub fn compute_defer_register(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> NodeResult {
    let graph = ctx.graph;
    let n = frame.node_for_compute(node, graph);
    let body_sg = match graph.call_target(node.0 as usize) {
        Some(sg) => sg,
        None => return NodeResult::Value(Value::VOID),
    };
    let inputs = graph.inputs(n.inputs_offset, n.input_count);
    let captured_nodes: Vec<NodeId> = inputs.to_vec();
    let captured_values: Vec<Value> = inputs
        .iter()
        .map(|&inp| frame.get_value_by_global(inp))
        .collect();
    let entry = RuntimeDefer {
        body_subgraph: body_sg,
        captured_nodes,
        captured_values,
    };
    // Push to the loop frame's defer_stack (via parent_frame_ptr). The loop frame persists
    // across iterations; reset_loop_iteration does not clear defer_stack.
    if !frame.parent_frame_ptr.is_null() {
        unsafe { &mut *frame.parent_frame_ptr }
            .defer_stack
            .push(entry);
    } else {
        frame.defer_stack.push(entry);
    }
    NodeResult::Value(Value::VOID)
}

/// compute_block_defer_register (idx 324): function-level defer registration.
///
/// Emitted in the statement stream at the defer's position (execution-gated: a
/// defer never reached — e.g. an error `?`-exit before the binding it captures —
/// never registers and never runs; the old static defer_table drained
/// unconditionally on every exit path, which crashed natively on unbound slots).
///
/// input[0] is an explicit effect dependency (used solely for dataflow ordering
/// so zero-capture defers do not fire at frame start); captured NodeIds are
/// inputs[1..] (scheduling only — the drain reads captures live via the frame
/// chain, Bug #47).
///
/// The entry is pushed onto the CURRENTLY EXECUTING frame's defer_stack:
/// - defer at function top level → the function body frame → drained at
///   function exit (finish_frame / run_defers_sync);
/// - defer inside a branch block → the branch frame → drained at block exit
///   (block-scoped semantics, matching the old Bug #66 inline cleanup);
/// - recursive/nested calls each own their frame → per-call LIFO unwind.
/// root_frame_ptr must NOT be used: recursive calls of the same function share
/// the root-frame chain, which misroutes inner calls' defers onto the outermost
/// frame (observed: every recursion level's defer reading the deepest call's
/// values).
pub fn compute_block_defer_register(
    frame: &mut Frame,
    node: NodeId,
    ctx: &EvalContext,
) -> NodeResult {
    let graph = ctx.graph;
    let Some(body_subgraph) = graph.call_target(node.0 as usize) else {
        return NodeResult::Value(Value::VOID);
    };
    // Block defers read the latest values through their parent frame.
    // Only loop defers snapshot the variables for each iteration.
    let entry = RuntimeDefer {
        body_subgraph,
        captured_nodes: Vec::new(),
        captured_values: Vec::new(),
    };
    frame.defer_stack.push(entry);
    NodeResult::Value(Value::VOID)
}
/// LIFO cleanup for the synchronous evaluator. The scheduler uses
/// finish_frame so an async defer can suspend and resume normally.
pub fn run_defer_entries_sync(
    parent_frame: &Frame,
    defers: &[RuntimeDefer],
    graph: &DataFlowGraph,
) {
    for entry in defers.iter().rev() {
        let mut defer_frame = prepare_defer_frame_sync(parent_frame, entry.body_subgraph, graph);
        // Inject captured values: overwrite the value-table slots of the captured NodeIds
        // so the defer body reads the snapshotted (per-iteration) values.
        let parent_offset = defer_frame.node_offset;
        for (i, val) in entry.captured_values.iter().enumerate() {
            let captured_gid = entry.captured_nodes[i];
            let local = captured_gid.0.wrapping_sub(parent_offset);
            if (local as usize) < defer_frame.value_table.len() {
                let cc = graph.downstream_count(captured_gid.0 as usize);
                defer_frame.set_value(NodeId(local), val.clone(), cc);
                defer_frame.ready_queue.retain(|n| n.0 != local);
            }
        }
        let _ = run_frame_sync(&mut defer_frame, graph);
    }
}

/// A loop exit is a zero-input marker. Its owning frame drains the
/// stack on exit, allowing each defer to suspend on the local scheduler.
/// An explicit block drain still runs at the point of the instruction.
pub fn compute_defer_run(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> NodeResult {
    let graph = ctx.graph;
    if frame.node_for_compute(node, graph).input_count == 0 {
        return NodeResult::Value(Value::VOID);
    }
    // An explicit drain uses the enclosing frame when present.
    let defers: Vec<RuntimeDefer> = if !frame.parent_frame_ptr.is_null() {
        unsafe { &mut *frame.parent_frame_ptr }
            .defer_stack
            .drain(..)
            .collect()
    } else {
        frame.defer_stack.drain(..).collect()
    };
    if defers.is_empty() {
        return NodeResult::Value(Value::VOID);
    }
    // Use the LOOP FRAME as the parent for defer body frames (not root_frame_ptr).
    // root_frame_ptr walks to the outermost same-function frame (e.g. main), but variables
    // like `log` are declared in the function that directly contains the loop (e.g. test2).
    // The loop frame (parent_frame_ptr) has these variables ready (copied from its parent
    // via start_subgraph's same_function path).
    let loop_frame: &Frame = if !frame.parent_frame_ptr.is_null() {
        unsafe { &*frame.parent_frame_ptr }
    } else {
        frame
    };
    run_defer_entries_sync(loop_frame, &defers, &graph);
    NodeResult::Value(Value::VOID)
}

/// compute_fn (351): `v.clone()` — deep copy of the data domain.
///
/// Arrays (incl. SoA scalar storage) and records recurse into fresh heap
/// objects; immutable leaves and runtime identities (closures, channels,
/// FFI pointers, ...) share the Arc — see `value::Arena::deep_clone_data_value`.
pub fn compute_reflect_clone(frame: &mut Frame, node: NodeId, ctx: &EvalContext) -> Value {
    read_node_inputs!(frame, node, ctx, graph, _n, inputs);
    let v = force_input(frame, inputs[0]);
    let v = force_lazy_value_sync(frame, &v);
    crate::value::Arena::deep_clone_data_value(&v)
}

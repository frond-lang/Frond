//! OS threads, each with a local interpreter, heap and event loop.
//! Only immutable code and explicitly transferable data cross
//! the boundary. In particular, neither Value nor DataFlowGraph is Send.

use super::EngineRef;
use crate::ir::Ir::{DataFlowGraph, SubGraphId};
use crate::solidify::{Format, Spec::GraphMemory};
use crate::value::{
    HeapObj,
    Transfer::{Promotions, Snapshot},
    Value,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
thread_local! {
    static ID: u64 = NEXT_ID.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn current_id() -> u64 {
    ID.with(|id| *id)
}

// Aliases and explicit clones consume the same join right. Dropping the
// final reference drops Rust's join handle (detach, never block in Drop).
type Worker = thread::JoinHandle<Result<Snapshot, String>>;

#[derive(Debug, Clone)]
pub struct Handle(Rc<RefCell<Option<Worker>>>);

impl Handle {
    pub(crate) fn same_handle(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

pub(crate) fn join(handle: &Value) -> Result<Value, String> {
    let Some(HeapObj::ThreadHandle(handle)) = handle.heap_obj() else {
        return Err("invalid thread handle".into());
    };
    let worker = handle
        .0
        .borrow_mut()
        .take()
        .ok_or("thread already joined")?;
    let result = worker.join().map_err(|panic| {
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("unknown panic");
        format!("worker panicked: {message}")
    })??;
    Ok(result.restore().0)
}

pub(crate) fn spawn(graph: &DataFlowGraph, task: &Value) -> Result<Value, String> {
    let Some(HeapObj::Closure(closure)) = task.heap_obj() else {
        return Err("thread task must be a zero-argument function".into());
    };
    let entry = SubGraphId(closure.func_id);
    let sg = graph
        .subgraphs
        .get(entry.0 as usize)
        .ok_or("invalid thread entry")?;
    if sg.node_range.0 == sg.node_range.1 {
        return Err("thread task has no executable body".into());
    }
    if sg.has_suspend {
        return Err("an async thread entry would return Async<T>. Await it inside a synchronous thread task".into());
    }
    if closure.arity != 0 || sg.param_count as usize != closure.upvalues.len() {
        return Err("thread task must take no arguments".into());
    }
    let mut changes = Promotions::default();
    let input = Snapshot::capture(task, Some(graph), &mut changes)?;
    let image = match &graph.mem {
        Some(mem) => mem.clone(),
        None => graph
            .thread_image
            .get_or_init(|| {
                GraphMemory::from_vec(Format::serialize_solidify(graph))
                    .map(Arc::new)
                    .map_err(|e| format!("cannot prepare thread program: {e}"))
            })
            .clone()?,
    };
    let worker = thread::Builder::new()
        .spawn(move || {
            // Drop the worker graph and all local Values before sweeping,
            // including during panic unwinding. join() reports the panic.
            struct WorkerHeap;
            impl Drop for WorkerHeap {
                fn drop(&mut self) {
                    crate::value::Registry::collect_cycles(&[]);
                }
            }
            let _heap = WorkerHeap;
            run_worker(image, entry, input)
        })
        .map_err(|e| format!("cannot start thread: {e}"))?;
    changes.commit();
    let handle = Handle(Rc::new(RefCell::new(Some(worker))));
    Ok(Value::ref_val(HeapObj::ThreadHandle(handle)))
}

fn run_worker(
    image: Arc<GraphMemory>,
    entry: SubGraphId,
    input: Snapshot,
) -> Result<Snapshot, String> {
    let mut graph =
        Format::load_shared(image).map_err(|e| format!("cannot load thread program: {e}"))?;
    graph.entry_subgraph = Some(entry);
    let (task, globals) = input.restore();
    for (slot, value) in graph.global_var_storage.iter().zip(globals) {
        *slot.lock().unwrap() = value;
    }
    // Match compute_closure_call: unwrap the outer closure cell only.
    // A captured var's inner cell is private to this worker.
    let Some(HeapObj::Closure(closure)) = task.heap_obj() else {
        unreachable!()
    };
    let mut args: Vec<_> = closure
        .upvalues
        .iter()
        .map(crate::ir::Compute::unwrap_cell)
        .collect();
    if closure.self_upvalue_idx >= 0 {
        args[closure.self_upvalue_idx as usize] = task.clone();
    }
    drop(task);
    let result = EngineRef::new(graph)
        .run_with_args(Some(args))
        .map_err(|()| "thread entry was cancelled".to_owned())?;
    let mut changes = Promotions::default();
    let output = Snapshot::capture(&result, None, &mut changes)
        .map_err(|e| format!("cannot return thread result: {e}"))?;
    changes.commit();
    Ok(output)
}

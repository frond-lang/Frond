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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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

#[derive(Debug)]
struct HandleInner {
    worker: Mutex<Option<Worker>>,
    finished: Arc<AtomicBool>,
}

#[derive(Debug, Clone)]
pub struct Handle(Arc<HandleInner>);

impl Handle {
    pub(crate) fn same_handle(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub(crate) fn join(handle: &Value) -> Result<Value, String> {
    let Some(HeapObj::ThreadHandle(handle)) = handle.heap_obj() else {
        return Err("invalid thread handle".into());
    };
    let worker = handle
        .0
        .worker
        .lock()
        .map_err(|_| "thread handle lock poisoned")?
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

pub(crate) fn is_finished(handle: &Value) -> Result<Value, String> {
    let Some(HeapObj::ThreadHandle(handle)) = handle.heap_obj() else {
        return Err("invalid thread handle".into());
    };
    Ok(Value::bool_val(handle.0.finished.load(Ordering::Acquire)))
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
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = finished.clone();
    let worker = thread::Builder::new()
        .spawn(move || {
            struct Finished(Arc<AtomicBool>);
            impl Drop for Finished {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let _finished = Finished(worker_finished);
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
    let handle = Handle(Arc::new(HandleInner {
        worker: Mutex::new(Some(worker)),
        finished,
    }));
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

#[cfg(test)]
mod handle_lifetime_tests {
    use super::*;
    use crate::engine::{Engine, Multi, QueueHandle};
    use crate::ir::{Builder::IrBuilder, Ir::RuntimeEvent};
    use crate::tooling::Common::Pipeline;
    use crate::value::AsyncStatus;
    use std::sync::mpsc;
    use std::time::Duration;

    // Use the real stdlib join loop, including its timer and the cancellation
    // policy set by lowering. The second entry shares its pending task handle.
    fn join_engine() -> Arc<Engine<Multi>> {
        let arena = bumpalo::Bump::new();
        let path = "JoinTest.frond";
        let source = "import std.os.Thread.{JoinHandle, ThreadError}
            fun observe_join(task: Async<Throw<i32, ThreadError>>): void { val _ = task.await() }
            fun main(worker: JoinHandle<i32>): void { val _ = worker.join().await() }";
        let parsed = Pipeline::parse_entry_module_lsp(&arena, source, path);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let module = &parsed.module;
        let (loader, std, deps) = Pipeline::load_all_modules(module, path, None);
        let (types, sema, _) = Pipeline::check_modules(&loader, &std, &deps, module, path);
        assert!(sema.errors.is_empty(), "{:?}", sema.errors);
        let modules = loader
            .builtin_modules()
            .map(|(_, m)| m)
            .chain(std.iter().filter_map(|key| loader.get_module_by_key(key)))
            .collect();
        let graph = IrBuilder::new(&sema, &types, module)
            .with_builtins(modules)
            .build();
        assert!(graph.ir_errors.is_empty(), "{:?}", graph.ir_errors);
        let EngineRef::Multi(engine) = EngineRef::new(graph) else {
            panic!("expected async join")
        };
        engine
    }

    fn cancel_join(keep_alias: bool) {
        let engine = join_engine();
        let ready = engine.ready_frames.as_ref().unwrap();
        let queue = QueueHandle::Single(ready);
        let (release, gate) = mpsc::channel();
        let (done, completion) = mpsc::channel();
        let timeout = Duration::from_secs(5);
        let finished = Arc::new(AtomicBool::new(false));
        let signal = finished.clone();
        let worker = thread::spawn(move || {
            gate.recv_timeout(timeout).map_err(|err| err.to_string())?;
            let result = Snapshot::capture(&Value::i32(42), None, &mut Promotions::default());
            signal.store(true, Ordering::Release);
            done.send(()).unwrap();
            result
        });
        let owner = Handle(Arc::new(HandleInner {
            worker: Mutex::new(Some(worker)),
            finished,
        }));
        let weak = Arc::downgrade(&owner.0);
        let alias = keep_alias.then(|| Value::ref_val(HeapObj::ThreadHandle(owner.clone())));
        let argument = Value::ref_val(HeapObj::ThreadHandle(owner));
        let first =
            engine.init_entry_frame(engine.graph.entry_subgraph.unwrap(), Some(vec![argument]));
        engine.process_frame(first, &queue);
        let event = engine.frames.borrow()[&first].suspend_event.unwrap();
        let RuntimeEvent::AsyncJoin(id) = event else {
            panic!("expected a pending join")
        };
        let root = crate::ir::Ir::FrameId(id.0);
        let handle = engine
            .async_join_runtime
            .borrow()
            .active_handle(root)
            .unwrap();
        let Some(HeapObj::AsyncVal(task)) = handle.heap_obj() else {
            unreachable!()
        };
        let observer = engine
            .graph
            .sg_names
            .iter()
            .position(|n| n.ends_with("observe_join"))
            .unwrap();
        let second =
            engine.init_entry_frame(SubGraphId(observer as u32), Some(vec![handle.clone()]));
        engine.process_frame(second, &queue);
        assert_eq!(engine.event_waiters.borrow()[&event], [first, second]);

        // Drive the wrapper until it polls the blocked worker and parks.
        for _ in 0..32 {
            if engine.timer_runtime.borrow().next_deadline().is_some() {
                break;
            }
            let id = ready
                .borrow_mut()
                .pop_front()
                .expect("join failed to suspend");
            engine.process_frame(id, &queue);
        }
        assert!(engine.timer_runtime.borrow().next_deadline().is_some());
        engine.cancel_frame(first, &queue);
        assert_eq!(engine.event_waiters.borrow()[&event], [second]);
        assert_eq!(task.status(), AsyncStatus::Running);
        engine.cancel_frame(second, &queue);
        assert_eq!(task.status(), AsyncStatus::Cancelling);
        for _ in 0..32 {
            let Some(id) = ready.borrow_mut().pop_front() else {
                break;
            };
            engine.process_frame(id, &queue);
        }
        assert_eq!(task.status(), AsyncStatus::Cancelled);
        assert!(engine.async_join_runtime.borrow().is_empty());
        assert!(engine.event_waiters.borrow().is_empty());
        assert!(engine.timer_runtime.borrow().next_deadline().is_none());
        assert_eq!(weak.strong_count(), usize::from(keep_alias));

        // The worker can only finish after cancellation released the captured
        // handle. Even the detached worker must still execute this step.
        release.send(()).unwrap();
        completion.recv_timeout(timeout).unwrap();
        if let Some(alias) = alias {
            assert_eq!(join(&alias).unwrap().as_i32(), 42);
            assert_eq!(join(&alias).unwrap_err(), "thread already joined");
        }
    }

    #[test]
    fn cancelled_join_preserves_another_handle() {
        cancel_join(true);
    }

    #[test]
    fn cancelled_join_releases_the_last_handle_and_detaches_the_worker() {
        cancel_join(false);
    }
}

//! Data shared by thread entry, join, channel messages and atomic operations.
//! No mutable Frond object or engine-local arena handle enters a snapshot.
//! Synchronization handles refer to shared state, each interpreter still
//! allocates its own wrapper on its own heap.

pub(crate) use super::Shared::Promotions;
use super::Shared::{SharedAtomic, SharedChannel, SharedRef};
use super::{
    ArrayValue, AtomicValue, Cell, ChannelValue, Closure, ErrorValue, HeapObj, Range,
    ReceiverValue, RecordRef, RecordShape, Scalar, ScalarSoA, SenderValue, ThrowPayload,
    ThrowValue, Value,
};
use crate::engine::Thread::Handle as ThreadHandle;
use crate::ir::Ir::DataFlowGraph;
use rustc_hash::FxHashMap;
use std::sync::Arc;

// An object table preserves aliases and cycles across captures, globals and
// nested fields without copying shared subtrees exponentially. The encoder's
// pointer keys are local and never enter the snapshot.
#[derive(Clone)]
enum Atom {
    Null,
    Void,
    Scalar(Scalar),
    Str(Arc<str>),
    Object(usize),
}

#[derive(Clone)]
enum Object {
    Atomic(SharedAtomic),
    Channel(Arc<SharedChannel>),
    Sender(Arc<SharedChannel>),
    Receiver(Arc<SharedChannel>),
    Record(Arc<RecordShape>, Vec<Atom>),
    Array(Vec<Atom>, Option<ScalarSoA>, Option<u64>, bool),
    Range(Range),
    Cell(Atom),
    Partial {
        func_id: u32,
        upvalues: Vec<Atom>,
        bound_args: Vec<Atom>,
        remaining_arity: u8,
        self_index: i32,
    },
    Closure {
        func_id: u32,
        arity: u8,
        upvalues: Vec<Atom>,
        self_index: i32,
        ref_bits: u8,
        cells: u8,
    },
    Throw(Result<Atom, Atom>),
    Error(ErrorValue),
    ThreadHandle(ThreadHandle),
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    objects: Vec<Object>,
    root: Atom,
    globals: Vec<Option<Atom>>,
}

struct Encoder<'a> {
    changes: &'a mut Promotions,
    seen: FxHashMap<usize, usize>,
    objects: Vec<Object>,
}

enum Builder {
    Atomic(SharedAtomic),
    Channel(Arc<SharedChannel>),
    Sender(Arc<SharedChannel>),
    Receiver(Arc<SharedChannel>),
    Record(Arc<RecordShape>),
    Array(Option<ScalarSoA>, Option<u64>, bool),
    Cell,
    Partial {
        func_id: u32,
        remaining_arity: u8,
        self_index: i32,
        upvalues: usize,
    },
    Closure {
        func_id: u32,
        arity: u8,
        self_index: i32,
        ref_bits: u8,
        cells: u8,
    },
    Throw(bool),
    Error(ErrorValue),
}

enum Work {
    Visit(Value),
    Finish {
        index: usize,
        builder: Builder,
        count: usize,
    },
}

impl Encoder<'_> {
    fn copy(&mut self, value: &Value) -> Result<Atom, String> {
        // Use an explicit work stack. Apart from avoiding native stack
        // exhaustion, this keeps the object table and alias handling exactly
        // the same for shallow and very deeply nested values.
        let mut work = vec![Work::Visit(value.clone())];
        let mut results = Vec::new();
        while let Some(task) = work.pop() {
            match task {
                Work::Visit(value) => {
                    let key = match &value {
                        Value::Void => {
                            results.push(Atom::Void);
                            continue;
                        }
                        Value::Null => {
                            results.push(Atom::Null);
                            continue;
                        }
                        Value::Scalar(s) => {
                            results.push(Atom::Scalar(*s));
                            continue;
                        }
                        Value::Str(s) => {
                            results.push(Atom::Str(s.clone()));
                            continue;
                        }
                        Value::Record(r) => crate::value::record_tagged_ptr(r),
                        Value::Ref(r) => Arc::as_ptr(r) as usize,
                    };
                    if let Some(previous) = self.seen.get(&key) {
                        results.push(Atom::Object(*previous));
                        continue;
                    }
                    let index = self.objects.len();
                    self.objects.push(Object::Cell(Atom::Null));
                    self.seen.insert(key, index);

                    let mut children = Vec::new();
                    let builder = match &value {
                        Value::Record(r) => {
                            let name = r.shape().type_name.as_ref();
                            if matches!(
                                name,
                                "Process"
                                    | "File"
                                    | "TcpStream"
                                    | "TcpListener"
                                    | "UdpSocket"
                                    | "AcceptResult"
                            ) {
                                return Err(format!("{name} cannot cross a thread boundary"));
                            }
                            children.extend((0..r.field_count()).map(|i| r.field(i)));
                            Builder::Record(r.shape().clone())
                        }
                        Value::Ref(r) => match r.as_ref() {
                            HeapObj::Array(a) => {
                                if a.scalar_soa.is_none() {
                                    children.extend(a.elements.iter().cloned());
                                }
                                Builder::Array(a.scalar_soa.clone(), a.fixed_size, a.elem_is_ref)
                            }
                            HeapObj::AtomicVal(a) => {
                                Builder::Atomic(a.share(r, self.changes)?)
                            }
                            HeapObj::ChannelVal(c) => {
                                Builder::Channel(c.share(self.changes)?)
                            }
                            HeapObj::SenderVal(s) => {
                                Builder::Sender(s.channel.share(self.changes)?)
                            }
                            HeapObj::ReceiverVal(r) => {
                                Builder::Receiver(r.channel.share(self.changes)?)
                            }
                            HeapObj::Cell(c) => {
                                children.push(c.get());
                                Builder::Cell
                            }
                            HeapObj::Range(r) => {
                                self.objects[index] = Object::Range(r.clone());
                                results.push(Atom::Object(index));
                                continue;
                            }
                            HeapObj::Partial(p) => {
                                children.extend(p.upvalues.iter().cloned());
                                children.extend(p.bound_args.iter().cloned());
                                Builder::Partial {
                                    func_id: p.func_id,
                                    remaining_arity: p.remaining_arity,
                                    self_index: p.self_upvalue_idx,
                                    upvalues: p.upvalues.len(),
                                }
                            }
                            HeapObj::Closure(c) if c.bound_args.is_empty() => {
                                children.extend(c.upvalues.iter().cloned());
                                Builder::Closure {
                                    func_id: c.func_id,
                                    arity: c.arity,
                                    self_index: c.self_upvalue_idx,
                                    ref_bits: c.upvalue_ref_bits,
                                    cells: c.cell_upvalues,
                                }
                            }
                            HeapObj::ThrowVal(t) => {
                                let is_ok = matches!(t.payload, ThrowPayload::Ok(_));
                                let value = match &t.payload {
                                    ThrowPayload::Ok(v) | ThrowPayload::Err(v) => v.clone(),
                                };
                                children.push(value);
                                Builder::Throw(is_ok)
                            }
                            HeapObj::ErrorVal(e) => Builder::Error(e.clone()),
                            HeapObj::ThreadHandle(handle) => {
                                self.objects[index] = Object::ThreadHandle(handle.clone());
                                results.push(Atom::Object(index));
                                continue;
                            }
                            HeapObj::AsyncVal(_) => {
                                return Err("Async<T> cannot cross a thread boundary".to_owned())
                            }
                            other => {
                                return Err(format!(
                                    "{} cannot cross a thread boundary",
                                    other.type_name()
                                ))
                            }
                        },
                        _ => unreachable!(),
                    };
                    let count = children.len();
                    work.push(Work::Finish {
                        index,
                        builder,
                        count,
                    });
                    for child in children.into_iter().rev() {
                        work.push(Work::Visit(child));
                    }
                }
                Work::Finish {
                    index,
                    builder,
                    count,
                } => {
                    let start = results
                        .len()
                        .checked_sub(count)
                        .ok_or("invalid transfer state")?;
                    let children = results.split_off(start);
                    let object = match builder {
                        Builder::Atomic(a) => Object::Atomic(a),
                        Builder::Channel(c) => Object::Channel(c),
                        Builder::Sender(c) => Object::Sender(c),
                        Builder::Receiver(c) => Object::Receiver(c),
                        Builder::Record(shape) => Object::Record(shape, children),
                        Builder::Array(soa, fixed, is_ref) => {
                            Object::Array(children, soa, fixed, is_ref)
                        }
                        Builder::Cell => Object::Cell(children.into_iter().next().unwrap()),
                        Builder::Partial {
                            func_id,
                            remaining_arity,
                            self_index,
                            upvalues,
                            ..
                        } => {
                            let (up, bound) = children.split_at(upvalues);
                            Object::Partial {
                                func_id,
                                upvalues: up.to_vec(),
                                bound_args: bound.to_vec(),
                                remaining_arity,
                                self_index,
                            }
                        }
                        Builder::Closure {
                            func_id,
                            arity,
                            self_index,
                            ref_bits,
                            cells,
                            ..
                        } => Object::Closure {
                            func_id,
                            arity,
                            upvalues: children,
                            self_index,
                            ref_bits,
                            cells,
                        },
                        Builder::Throw(is_ok) => {
                            let child = children.into_iter().next().unwrap();
                            Object::Throw(if is_ok { Ok(child) } else { Err(child) })
                        }
                        Builder::Error(e) => Object::Error(e),
                    };
                    self.objects[index] = object;
                    results.push(Atom::Object(index));
                }
            }
        }
        results
            .pop()
            .ok_or_else(|| "empty transfer value".to_owned())
    }
}

impl Snapshot {
    pub(crate) fn capture(
        value: &Value,
        graph: Option<&DataFlowGraph>,
        changes: &mut Promotions,
    ) -> Result<Self, String> {
        let snapshot = Self::encode(value, graph, changes)?;
        changes.finish()?;
        Ok(snapshot)
    }

    // Nested local channels and atomics use their own object table. Their
    // pending promotions are drained by the shared work queue.
    pub(super) fn payload(
        value: &Value,
        changes: &mut Promotions,
    ) -> Result<Self, String> {
        let snapshot = Self::payload_raw(value, changes)?;
        changes.finish()?;
        Ok(snapshot)
    }

    pub(super) fn payload_raw(
        value: &Value,
        changes: &mut Promotions,
    ) -> Result<Self, String> {
        Self::encode(value, None, changes)
    }

    fn encode(
        value: &Value,
        graph: Option<&DataFlowGraph>,
        changes: &mut Promotions,
    ) -> Result<Self, String> {
        let mut encoder = Encoder {
            changes,
            seen: FxHashMap::default(),
            objects: Vec::new(),
        };
        let root = encoder.copy(value)?;
        let mut globals = Vec::new();
        if let Some(graph) = graph {
            for slot in graph.global_var_storage.iter() {
                let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                globals.push(
                    guard
                        .as_ref()
                        .map(|v| encoder.copy(v))
                        .transpose()
                        .map_err(|e| format!("cannot copy global: {e}"))?,
                );
            }
        }
        Ok(Self {
            objects: encoder.objects,
            root,
            globals,
        })
    }

    // All nested objects are in this table, including closure captures.
    pub(super) fn handles(&self) -> impl Iterator<Item = SharedRef> + '_ {
        self.objects.iter().filter_map(|obj| match obj {
            Object::Atomic(a) => Some(SharedRef::Atomic(a.clone())),
            Object::Channel(c) | Object::Sender(c) | Object::Receiver(c) => {
                Some(SharedRef::Channel(c.clone()))
            }
            _ => None,
        })
    }

    pub(crate) fn restore(self) -> (Value, Vec<Option<Value>>) {
        let Self {
            objects,
            root,
            globals,
        } = self;
        // Temporary identity shells let forward references be materialized
        // before their targets. Cell shells are also the final objects for
        // Cell nodes, so self and mutual cell cycles keep their identity.
        let placeholders: Vec<Value> = objects
            .iter()
            .map(|obj| match obj {
                Object::Cell(_) => Value::ref_val(HeapObj::Cell(Cell::new(Value::NULL))),
                _ => Value::ref_val(HeapObj::Range(Range::new(0, 0, false))),
            })
            .collect();
        let mut values = placeholders.clone();
        for (index, obj) in objects.iter().enumerate() {
            if matches!(obj, Object::Cell(_)) {
                continue;
            }
            let get = |v: &Atom| v.clone().restore(&placeholders);
            values[index] = match obj {
                Object::Record(shape, fields) => Value::Record(RecordRef::new_from_iter(
                    shape.clone(),
                    fields.iter().map(get),
                )),
                Object::Array(elements, scalar_soa, fixed_size, elem_is_ref) => {
                    Value::ref_val(HeapObj::Array(ArrayValue {
                        elements: elements.iter().map(get).collect(),
                        scalar_soa: scalar_soa.clone(),
                        fixed_size: *fixed_size,
                        elem_is_ref: *elem_is_ref,
                    }))
                }
                Object::Atomic(data) => {
                    Value::ref_val(HeapObj::AtomicVal(AtomicValue::from_shared(data.clone())))
                }
                Object::Channel(data) => {
                    Value::ref_val(HeapObj::ChannelVal(ChannelValue::from_shared(data.clone())))
                }
                Object::Sender(data) => Value::ref_val(HeapObj::SenderVal(SenderValue {
                    channel: ChannelValue::from_shared(data.clone()),
                })),
                Object::Receiver(data) => Value::ref_val(HeapObj::ReceiverVal(ReceiverValue {
                    channel: ChannelValue::from_shared(data.clone()),
                })),
                Object::Cell(_) => unreachable!(),
                Object::Range(r) => Value::ref_val(HeapObj::Range(r.clone())),
                Object::Partial {
                    func_id,
                    upvalues,
                    bound_args,
                    remaining_arity,
                    self_index,
                } => Value::ref_val(HeapObj::Partial(crate::value::PartialApplication {
                    func_id: *func_id,
                    upvalues: upvalues.iter().map(get).collect(),
                    bound_args: bound_args.iter().map(get).collect(),
                    remaining_arity: *remaining_arity,
                    self_upvalue_idx: *self_index,
                    detached: true,
                })),
                Object::Closure {
                    func_id,
                    arity,
                    upvalues,
                    self_index,
                    ref_bits,
                    cells,
                } => Value::ref_val(HeapObj::Closure(Closure {
                    func_id: *func_id,
                    arity: *arity,
                    upvalues: upvalues.iter().map(get).collect(),
                    bound_args: Vec::new(),
                    self_upvalue_idx: *self_index,
                    upvalue_ref_bits: *ref_bits,
                    cell_upvalues: *cells,
                    detached: true,
                })),
                Object::Throw(payload) => Value::ref_val(HeapObj::ThrowVal(ThrowValue {
                    payload: match payload {
                        Ok(v) => ThrowPayload::Ok(get(v)),
                        Err(v) => ThrowPayload::Err(get(v)),
                    },
                })),
                Object::Error(e) => Value::ref_val(HeapObj::ErrorVal(e.clone())),
                Object::ThreadHandle(handle) => {
                    Value::ref_val(HeapObj::ThreadHandle(handle.clone()))
                }
            };
        }
        for (index, obj) in objects.iter().enumerate() {
            if let Object::Cell(value) = obj {
                let Value::Ref(cell) = &values[index] else {
                    unreachable!()
                };
                let HeapObj::Cell(cell) = cell.as_ref() else {
                    unreachable!()
                };
                cell.set(value.clone().restore(&placeholders));
            }
        }

        // Replace temporary shells in every edge with the corresponding
        // materialized value. The graph is still private to this thread, so
        // no interpreter can observe an object while these fields are filled.
        let mut placeholder_ids = FxHashMap::default();
        for (index, value) in placeholders.iter().enumerate() {
            if let Value::Ref(obj) = value {
                placeholder_ids.insert(Arc::as_ptr(obj) as usize, index);
            }
        }
        let targets = values.clone();
        for value in &mut values {
            match value {
                Value::Record(record) => {
                    for field in 0..record.field_count() {
                        let next =
                            resolve_placeholder(record.field(field), &placeholder_ids, &targets);
                        // SAFETY: restoration owns the graph and no field is
                        // being read by an interpreter until this pass ends.
                        unsafe { record.set_field(field, next) };
                    }
                }
                Value::Ref(obj) => {
                    // SAFETY: all objects being patched are still confined to
                    // this restoration call. No worker or caller can observe
                    // the values until the finished graph is returned.
                    let obj = unsafe { &mut *(Arc::as_ptr(obj) as *mut HeapObj) };
                    match obj {
                        HeapObj::Array(array) => {
                            for value in &mut array.elements {
                                *value =
                                    resolve_placeholder(value.clone(), &placeholder_ids, &targets);
                            }
                        }
                        HeapObj::Cell(cell) => {
                            cell.set(resolve_placeholder(cell.get(), &placeholder_ids, &targets));
                        }
                        HeapObj::Partial(partial) => {
                            for value in partial.upvalues.iter_mut().chain(&mut partial.bound_args)
                            {
                                *value =
                                    resolve_placeholder(value.clone(), &placeholder_ids, &targets);
                            }
                        }
                        HeapObj::Closure(closure) => {
                            for value in &mut closure.upvalues {
                                *value =
                                    resolve_placeholder(value.clone(), &placeholder_ids, &targets);
                            }
                        }
                        HeapObj::ThrowVal(throw) => {
                            let value = match &mut throw.payload {
                                ThrowPayload::Ok(value) | ThrowPayload::Err(value) => value,
                            };
                            *value = resolve_placeholder(value.clone(), &placeholder_ids, &targets);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        let globals = globals
            .into_iter()
            .map(|v| v.map(|a| a.restore(&values)))
            .collect();
        (root.restore(&values), globals)
    }
}

fn resolve_placeholder(
    value: Value,
    placeholder_ids: &FxHashMap<usize, usize>,
    targets: &[Value],
) -> Value {
    if let Value::Ref(obj) = &value {
        if let Some(index) = placeholder_ids.get(&(Arc::as_ptr(obj) as usize)) {
            return targets[*index].clone();
        }
    }
    value
}

impl Atom {
    fn restore(self, values: &[Value]) -> Value {
        match self {
            Self::Null => Value::NULL,
            Self::Void => Value::VOID,
            Self::Scalar(s) => Value::Scalar(s),
            Self::Str(s) => Value::Str(s),
            Self::Object(i) => values[i].clone(),
        }
    }
}

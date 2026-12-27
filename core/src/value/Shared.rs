//! Engine-local wrappers promote to synchronized, snapshot-backed storage
//! when first captured by a thread or placed in an already shared object.
//! A local channel can still carry arbitrary Values and preserve aliases.
use super::{
    record_tagged_ptr, value_equals, HeapObj, Registry, Scalar, Transfer::Snapshot, Value,
};
use parking_lot::{Condvar, Mutex, MutexGuard};
use rustc_hash::FxHashSet;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Instant;

const CYCLIC_VALUE: &str = "cyclic shared value";

/// channel send failure reason (runtime condition, not a programmer error).
#[derive(Debug, Clone, Copy)]
pub enum ChannelSendError {
    /// channel is closed
    Closed,
    Untransferable,
    Cyclic,
    /// bounded channel is full
    Full {
        capacity: usize,
    },
}

impl ChannelSendError {
    pub fn message(&self) -> &'static str {
        match self {
            ChannelSendError::Untransferable => "value cannot cross a shared channel",
            ChannelSendError::Cyclic => CYCLIC_VALUE,
            ChannelSendError::Closed => "send on closed channel",
            ChannelSendError::Full { .. } => "channel full",
        }
    }
}

// Local storage retains aliases, so promoting an entire graph just to check a
// write would change its semantics. Follow local edges only. Shared snapshots
// cannot point back to an engine-local object.
fn reaches_local(value: &Value, target: impl Fn(&HeapObj) -> bool) -> bool {
    fn enqueue(work: &mut Vec<Value>, v: &Value) {
        match v {
            Value::Ref(_) => work.push(v.clone()),
            Value::Record(r) if r.shape().value_region_bytes != 0 => work.push(v.clone()),
            _ => {}
        }
    }

    let mut work = Vec::new();
    let mut visited = FxHashSet::default();
    enqueue(&mut work, value);
    while let Some(v) = work.pop() {
        match v {
            Value::Ref(obj) => {
                if target(&obj) {
                    return true;
                }
                if visited.insert(Arc::as_ptr(&obj) as usize) {
                    Registry::for_each_child(&obj, &mut |child| enqueue(&mut work, child));
                }
            }
            Value::Record(r) => {
                if visited.insert(record_tagged_ptr(&r) | Registry::RECORD_TAG) {
                    for i in 0..r.field_count() {
                        enqueue(&mut work, &r.field(i));
                    }
                }
            }
            _ => unreachable!(),
        }
    }
    false
}

/// Sender end value
#[derive(Debug, Clone)]
pub struct SenderValue {
    pub channel: Arc<ChannelValue>,
}

/// Receiver end value
#[derive(Debug, Clone)]
pub struct ReceiverValue {
    pub channel: Arc<ChannelValue>,
}

// Encoding may discover a non-transferable value after it has promoted
// earlier captures. Keep their previous local storage until publication
// succeeds. This journal is private to the originating engine and is never
// placed in a snapshot or a worker.
#[derive(Default)]
pub(crate) struct Promotions(Vec<Promotion>, VecDeque<PendingPromotion>);

enum PendingPromotion {
    Atomic(SharedAtomic, Value),
    Channel(Arc<SharedChannel>, u64, Value),
}

enum Promotion {
    Atomic(Arc<HeapObj>, Value),
    Channel(Arc<ChannelValue>, Queue<Value>),
}

impl Promotions {
    pub(crate) fn commit(mut self) {
        self.0.clear();
        self.1.clear();
    }

    pub(crate) fn finish(&mut self) -> Result<(), String> {
        while let Some(pending) = self.1.pop_front() {
            match pending {
                PendingPromotion::Atomic(shared, value) => {
                    let published = Published::capture_raw(&value, self)?;
                    let _links = published.check_links(&shared)?;
                    shared.lock().value = published;
                }
                PendingPromotion::Channel(shared, _id, value) => {
                    let message = Snapshot::payload_raw(&value, self)?;
                    let _links = SharedRef::Channel(shared.clone()).check_links(&message)?;
                    shared.queue.lock().buffer.push_back(message);
                }
            }
        }
        Ok(())
    }
}

impl Drop for Promotions {
    fn drop(&mut self) {
        for change in self.0.drain(..).rev() {
            match change {
                Promotion::Atomic(owner, value) => {
                    let HeapObj::AtomicVal(a) = owner.as_ref() else {
                        unreachable!()
                    };
                    if let AtomicStorage::Shared(shared) = &*a.data.borrow() {
                        // finish() may have published provisional snapshots
                        // before a later nested edge reveals a cycle. Break
                        // those links before restoring the local wrapper so
                        // failed promotion cannot leave an Arc cycle behind.
                        shared.lock().value = Published::Void;
                    }
                    *a.data.borrow_mut() = AtomicStorage::Local(value);
                }
                Promotion::Channel(channel, queue) => {
                    if let ChannelStorage::Shared(shared) = &*channel.storage.borrow() {
                        shared.queue.lock().buffer.clear();
                    }
                    *channel.storage.borrow_mut() = ChannelStorage::Local(queue);
                }
            }
        }
    }
}

// The version and the published value always change under the same lock.
pub(super) type SharedAtomic = Arc<Mutex<AtomicState>>;

pub(super) struct AtomicState {
    value: Published,
    version: u64,
}

impl AtomicState {
    fn replace(&mut self, new: Published) -> Published {
        self.version = self.version.wrapping_add(1);
        std::mem::replace(&mut self.value, new)
    }
}

// A shared payload may itself contain synchronization handles. Serializing
// only insertions of such edges keeps two concurrent writers from creating
// a strong-reference cycle. Removing an edge needs no graph lock. Traverse
// iteratively, holding at most one object lock at a time.
static LINK_WRITES: Mutex<()> = Mutex::new(());

pub(super) enum SharedRef {
    Atomic(SharedAtomic),
    Channel(Arc<SharedChannel>),
}

impl SharedRef {
    fn address(&self) -> *const () {
        match self {
            Self::Atomic(a) => Arc::as_ptr(a).cast(),
            Self::Channel(c) => Arc::as_ptr(c).cast(),
        }
    }

    // Keep the returned guard through publication. Scalar updates and
    // messages without handles never acquire this lock.
    fn check_links(&self, value: &Snapshot) -> Result<Option<MutexGuard<'static, ()>>, String> {
        let mut pending: Vec<_> = value.handles().collect();
        if pending.is_empty() {
            return Ok(None);
        }
        let guard = LINK_WRITES.lock();
        let mut visited = FxHashSet::default();
        while let Some(next) = pending.pop() {
            if next.address() == self.address() {
                return Err(CYCLIC_VALUE.into());
            }
            if !visited.insert(next.address()) {
                continue;
            }
            match next {
                Self::Atomic(a) => {
                    if let Published::Other(snapshot) = &a.lock().value {
                        pending.extend(snapshot.handles());
                    }
                }
                Self::Channel(c) => {
                    for message in &c.queue.lock().buffer {
                        pending.extend(message.handles());
                    }
                }
            }
        }
        Ok(Some(guard))
    }
}

// Counters, flags and strings need no snapshot allocation. Readers can
// reconstruct a complex value after releasing the publication lock.
#[derive(Clone)]
enum Published {
    Scalar(Scalar),
    Str(Arc<str>),
    Other(Arc<Snapshot>),
    Void,
}

impl Published {
    fn capture(value: &Value, changes: &mut Promotions) -> Result<Self, String> {
        match value {
            Value::Scalar(s) => Ok(Self::Scalar(*s)),
            Value::Str(s) => Ok(Self::Str(s.clone())),
            _ => Ok(Self::Other(Arc::new(Snapshot::payload(value, changes)?))),
        }
    }

    fn capture_raw(value: &Value, changes: &mut Promotions) -> Result<Self, String> {
        match value {
            Value::Scalar(s) => Ok(Self::Scalar(*s)),
            Value::Str(s) => Ok(Self::Str(s.clone())),
            _ => Ok(Self::Other(Arc::new(Snapshot::payload_raw(
                value, changes,
            )?))),
        }
    }

    fn restore(self) -> Value {
        match self {
            Self::Scalar(s) => Value::Scalar(s),
            Self::Str(s) => Value::Str(s),
            Self::Other(snapshot) => Arc::unwrap_or_clone(snapshot).restore().0,
            Self::Void => Value::VOID,
        }
    }

    fn check_links(
        &self,
        shared: &SharedAtomic,
    ) -> Result<Option<MutexGuard<'static, ()>>, String> {
        match self {
            Self::Other(snapshot) => SharedRef::Atomic(shared.clone()).check_links(snapshot),
            _ => Ok(None),
        }
    }
}

enum AtomicStorage {
    Local(Value),
    Shared(SharedAtomic),
}

pub struct AtomicValue {
    data: RefCell<AtomicStorage>,
}

impl fmt::Debug for AtomicValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AtomicValue").finish_non_exhaustive()
    }
}

impl AtomicValue {
    pub fn new(value: Value) -> Self {
        Self {
            data: RefCell::new(AtomicStorage::Local(value)),
        }
    }

    pub(super) fn from_shared(data: SharedAtomic) -> Self {
        Self {
            data: RefCell::new(AtomicStorage::Shared(data)),
        }
    }

    pub(super) fn share(
        &self,
        owner: &Arc<HeapObj>,
        changes: &mut Promotions,
    ) -> Result<SharedAtomic, String> {
        let mut slot = self
            .data
            .try_borrow_mut()
            .map_err(|_| "cyclic atomic value")?;
        match &*slot {
            AtomicStorage::Shared(shared) => Ok(shared.clone()),
            AtomicStorage::Local(v) => {
                let pending = v.clone();
                let shared = Arc::new(Mutex::new(AtomicState {
                    value: Published::Void,
                    version: 0,
                }));
                let old = std::mem::replace(&mut *slot, AtomicStorage::Shared(shared.clone()));
                let AtomicStorage::Local(previous) = old else {
                    unreachable!()
                };
                changes.0.push(Promotion::Atomic(owner.clone(), previous));
                changes
                    .1
                    .push_back(PendingPromotion::Atomic(shared.clone(), pending));
                Ok(shared)
            }
        }
    }

    pub(super) fn same_storage(&self, other: &Self) -> bool {
        if std::ptr::eq(self, other) {
            return true;
        }
        match (&*self.data.borrow(), &*other.data.borrow()) {
            (AtomicStorage::Shared(a), AtomicStorage::Shared(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub(crate) fn each_local(&self, f: &mut dyn FnMut(&Value)) {
        if let AtomicStorage::Local(v) = &*self.data.borrow() {
            f(v);
        }
    }

    pub fn load(&self) -> Value {
        let observed = match &*self.data.borrow() {
            AtomicStorage::Local(v) => return v.clone(),
            AtomicStorage::Shared(shared) => shared.lock().value.clone(),
        };
        observed.restore()
    }

    // Keep the original Rust embedding API. Shared writes that cannot be
    // published leave the value intact. The interpreter uses the fallible
    // variants below to report the reason.
    pub fn store(&self, value: Value) {
        let _ = self.try_store(value);
    }

    pub fn swap(&self, value: Value) -> Value {
        self.try_swap(value).unwrap_or_else(|_| self.load())
    }

    pub fn compare_exchange(&self, expected: &Value, new: Value) -> bool {
        self.try_compare_exchange(expected, new).unwrap_or(false)
    }

    pub fn try_store(&self, value: Value) -> Result<(), String> {
        self.replace(value, false).map(drop)
    }

    pub fn try_swap(&self, value: Value) -> Result<Value, String> {
        self.replace(value, true)
    }

    fn check_local_write(&self, value: &Value) -> Result<(), String> {
        if reaches_local(
            value,
            |obj| matches!(obj, HeapObj::AtomicVal(a) if std::ptr::eq(a, self)),
        ) {
            return Err(CYCLIC_VALUE.into());
        }
        Ok(())
    }

    fn replace(&self, value: Value, return_old: bool) -> Result<Value, String> {
        let shared = match &mut *self.data.borrow_mut() {
            AtomicStorage::Local(v) => {
                self.check_local_write(&value)?;
                return Ok(std::mem::replace(v, value));
            }
            AtomicStorage::Shared(shared) => shared.clone(),
        };
        let mut changes = Promotions::default();
        let new = Published::capture(&value, &mut changes)?;
        let old = {
            let _links = new.check_links(&shared)?;
            shared.lock().replace(new)
        };
        changes.commit();
        Ok(if return_old {
            old.restore()
        } else {
            Value::VOID
        })
    }

    pub fn try_compare_exchange(&self, expected: &Value, new: Value) -> Result<bool, String> {
        let shared = match &mut *self.data.borrow_mut() {
            AtomicStorage::Local(v) => {
                if !value_equals(v, expected) {
                    return Ok(false);
                }
                self.check_local_write(&new)?;
                *v = new;
                return Ok(true);
            }
            AtomicStorage::Shared(shared) => shared.clone(),
        };
        // Scalar equality never inspects a heap object. Counter updates
        // take just one lock, even under contention.
        if let Value::Scalar(next) = &new {
            let mut slot = shared.lock();
            if let Published::Scalar(current) = &slot.value {
                if !value_equals(&Value::Scalar(*current), expected) {
                    return Ok(false);
                }
                slot.replace(Published::Scalar(*next));
                return Ok(true);
            }
        }
        // Semantic equality on arrays and records can load other atomics.
        // Compare outside the lock and revalidate before committing.
        let mut changes = Promotions::default();
        let mut replacement = None;
        loop {
            let (observed, version) = {
                let slot = shared.lock();
                (slot.value.clone(), slot.version)
            };
            if !value_equals(&observed.restore(), expected) {
                return Ok(false);
            }
            let next = match replacement.take() {
                None => Published::capture(&new, &mut changes)?,
                Some(v) => v,
            };
            let _links = next.check_links(&shared)?;
            let mut slot = shared.lock();
            if slot.version == version {
                slot.replace(next);
                break;
            }
            replacement = Some(next);
        }
        changes.commit();
        Ok(true)
    }
}

impl Clone for AtomicValue {
    fn clone(&self) -> Self {
        match &*self.data.borrow() {
            AtomicStorage::Local(value) => Self::new(value.clone()),
            AtomicStorage::Shared(data) => Self::from_shared(data.clone()),
        }
    }
}

// An inbox belongs to one engine. Producers only publish ids here, never
// touch a remote frame or try to wake an async task on another heap.
#[derive(Default)]
pub(crate) struct ChannelInbox {
    pending: AtomicBool,
    ready: Mutex<Vec<u64>>,
    changed: Condvar,
}

impl ChannelInbox {
    fn notify(&self, id: u64) {
        let mut ready = self.ready.lock();
        ready.push(id);
        self.pending.store(true, Ordering::Release);
        self.changed.notify_one();
    }

    pub(crate) fn take(&self) -> Vec<u64> {
        if !self.pending.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut ready = self.ready.lock();
        self.pending.store(false, Ordering::Relaxed);
        std::mem::take(&mut *ready)
    }

    // The same mutex protects the predicate and condvar. A send between
    // draining the inbox and parking is observed even if the wake came first.
    pub(crate) fn wait(&self, deadline: Option<Instant>) {
        let mut ready = self.ready.lock();
        if ready.is_empty() {
            match deadline {
                Some(at) => {
                    self.changed.wait_until(&mut ready, at);
                }
                None => self.changed.wait(&mut ready),
            }
        }
    }
}

static NEXT_CHANNEL: AtomicU64 = AtomicU64::new(0);

struct Queue<T> {
    buffer: VecDeque<T>,
    closed: bool,
    readers: Vec<Weak<ChannelInbox>>,
}

impl<T> Queue<T> {
    fn send(&mut self, id: u64, capacity: usize, message: T) -> Result<(), ChannelSendError> {
        if self.closed {
            return Err(ChannelSendError::Closed);
        }
        if capacity > 0 && self.buffer.len() >= capacity {
            return Err(ChannelSendError::Full { capacity });
        }
        self.buffer.push_back(message);
        self.notify(id);
        Ok(())
    }

    fn notify(&mut self, id: u64) {
        for listener in self.readers.drain(..) {
            if let Some(inbox) = listener.upgrade() {
                inbox.notify(id);
            }
        }
    }

    fn unsubscribe(&mut self, inbox: &Arc<ChannelInbox>) {
        let reader = Arc::downgrade(inbox);
        self.readers.retain(|r| !r.ptr_eq(&reader));
    }

    fn close(&mut self, id: u64) {
        self.closed = true;
        self.notify(id);
    }

    // Pop, check for EOF and subscribe under one lock. Competing receivers
    // may all be notified, but only the winner can remove this message.
    fn poll(&mut self, inbox: &Arc<ChannelInbox>) -> Option<Option<T>> {
        if let Some(v) = self.buffer.pop_front() {
            return Some(Some(v));
        }
        if self.closed {
            return Some(None);
        }
        let reader = Arc::downgrade(inbox);
        self.readers.retain(|r| r.strong_count() != 0);
        if !self.readers.iter().any(|r| r.ptr_eq(&reader)) {
            self.readers.push(reader);
        }
        None
    }
}

pub(super) struct SharedChannel {
    id: u64,
    capacity: usize,
    queue: Mutex<Queue<Snapshot>>,
}

enum ChannelStorage {
    Local(Queue<Value>),
    Shared(Arc<SharedChannel>),
}

pub struct ChannelValue {
    id: u64,
    capacity: usize,
    storage: RefCell<ChannelStorage>,
}

impl fmt::Debug for ChannelValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelValue")
            .field("id", &self.id)
            .field("capacity", &self.capacity)
            .finish()
    }
}

impl ChannelValue {
    pub fn new(capacity: usize) -> Self {
        Self {
            id: NEXT_CHANNEL.fetch_add(1, Ordering::Relaxed),
            capacity,
            storage: RefCell::new(ChannelStorage::Local(Queue {
                buffer: VecDeque::new(),
                closed: false,
                readers: Vec::new(),
            })),
        }
    }

    pub(super) fn from_shared(data: Arc<SharedChannel>) -> Arc<Self> {
        Arc::new(Self {
            id: data.id,
            capacity: data.capacity,
            storage: RefCell::new(ChannelStorage::Shared(data)),
        })
    }

    pub(super) fn share(
        self: &Arc<Self>,
        changes: &mut Promotions,
    ) -> Result<Arc<SharedChannel>, String> {
        let mut storage = self
            .storage
            .try_borrow_mut()
            .map_err(|_| "cyclic channel value")?;
        match &mut *storage {
            ChannelStorage::Shared(data) => Ok(data.clone()),
            ChannelStorage::Local(queue) => {
                // Don't drain the original queue on a failed conversion.
                let pending = queue.buffer.iter().cloned().collect::<Vec<_>>();
                let data = Arc::new(SharedChannel {
                    id: self.id,
                    capacity: self.capacity,
                    queue: Mutex::new(Queue {
                        buffer: VecDeque::new(),
                        closed: queue.closed,
                        readers: queue.readers.clone(),
                    }),
                });
                let old = std::mem::replace(&mut *storage, ChannelStorage::Shared(data.clone()));
                let ChannelStorage::Local(previous) = old else {
                    unreachable!()
                };
                changes.0.push(Promotion::Channel(self.clone(), previous));
                changes.1.extend(
                    pending
                        .into_iter()
                        .map(|value| PendingPromotion::Channel(data.clone(), self.id, value)),
                );
                Ok(data)
            }
        }
    }

    pub(crate) fn is_shared(&self) -> bool {
        matches!(*self.storage.borrow(), ChannelStorage::Shared(_))
    }

    pub(crate) fn each_buffered(&self, f: &mut dyn FnMut(&Value)) {
        if let ChannelStorage::Local(q) = &*self.storage.borrow() {
            q.buffer.iter().for_each(f);
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn send(&self, value: Value) -> Result<(), ChannelSendError> {
        let shared = match &mut *self.storage.borrow_mut() {
            ChannelStorage::Local(q) => {
                if reaches_local(&value, |obj| {
                    obj.channel()
                        .is_some_and(|ch| std::ptr::eq(ch.as_ref(), self))
                }) {
                    return Err(ChannelSendError::Cyclic);
                }
                return q.send(self.id, self.capacity, value);
            }
            ChannelStorage::Shared(data) => data.clone(),
        };
        let mut changes = Promotions::default();
        let message = Snapshot::payload(&value, &mut changes).map_err(|error| {
            if error == CYCLIC_VALUE {
                ChannelSendError::Cyclic
            } else {
                ChannelSendError::Untransferable
            }
        })?;
        {
            let _links = SharedRef::Channel(shared.clone())
                .check_links(&message)
                .map_err(|_| ChannelSendError::Cyclic)?;
            shared.queue.lock().send(self.id, self.capacity, message)?;
        }
        changes.commit();
        Ok(())
    }

    pub fn recv(&self) -> Option<Value> {
        match &mut *self.storage.borrow_mut() {
            ChannelStorage::Local(q) => q.buffer.pop_front(),
            ChannelStorage::Shared(data) => {
                let message = data.queue.lock().buffer.pop_front()?;
                Some(message.restore().0)
            }
        }
    }

    pub(crate) fn poll(&self, inbox: &Arc<ChannelInbox>) -> Option<Value> {
        let value = match &mut *self.storage.borrow_mut() {
            ChannelStorage::Local(q) => q.poll(inbox)?,
            ChannelStorage::Shared(data) => {
                let message = data.queue.lock().poll(inbox)?;
                message.map(|m| m.restore().0)
            }
        };
        Some(value.unwrap_or(Value::Null))
    }

    pub(crate) fn unsubscribe(&self, inbox: &Arc<ChannelInbox>) {
        match &mut *self.storage.borrow_mut() {
            ChannelStorage::Local(q) => q.unsubscribe(inbox),
            ChannelStorage::Shared(data) => data.queue.lock().unsubscribe(inbox),
        }
    }

    pub fn close(&self) {
        match &mut *self.storage.borrow_mut() {
            ChannelStorage::Local(q) => q.close(self.id),
            ChannelStorage::Shared(data) => data.queue.lock().close(self.id),
        }
    }

    pub fn is_closed(&self) -> bool {
        match &*self.storage.borrow() {
            ChannelStorage::Local(q) => q.closed,
            ChannelStorage::Shared(data) => data.queue.lock().closed,
        }
    }

    pub fn has_data(&self) -> bool {
        match &*self.storage.borrow() {
            ChannelStorage::Local(q) => !q.buffer.is_empty(),
            ChannelStorage::Shared(data) => !data.queue.lock().buffer.is_empty(),
        }
    }
}

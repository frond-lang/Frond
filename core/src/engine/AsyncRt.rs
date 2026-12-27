//! Async runtime + event handling: TimerRuntime / AsyncJoinRuntime + event arrival/cancel/timer
//! checks.

use super::*;
use crate::ir::Ir::Frame;
use crate::ir::Ir::*;
use crate::value::{AsyncStatus, ChannelValue, HeapObj, Value};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};
use std::sync::Arc;

/// Name of the `duration` field in a Timer event Record.
const TIMER_DURATION_NS_FIELD: &str = "duration_ns";

// =========================================================================
// TimerRuntime / AsyncJoinRuntime — out-of-graph runtimes
// =========================================================================

/// Timer runtime: a min-heap managing timer deadlines + firing checks.
///
/// See spec 3.5 EventSource::Timer. The event loop checks for expired timers on each iteration.
/// The heap top is the earliest-expiring entry; `next_deadline()` lets the event loop compute the
/// park timeout.
pub struct TimerRuntime {
    /// Min-heap (Reverse makes BinaryHeap behave as a min-heap).
    heap: BinaryHeap<Reverse<TimerHeapEntry>>,
    /// Monotonically-increasing id allocator (no longer a Vec index, so entries can be popped and
    /// re-pushed).
    next_id: u32,
    // A select may need to repoll after a different engine took its
    // message. Keep its original timeout until an arm wins or is cancelled.
    select_ids: HashSet<TimerId>,
    /// Set of fired ids that have not yet been queried by is_fired (lazily cleaned).
    fired_set: HashSet<TimerId>,
}

struct TimerHeapEntry {
    deadline: std::time::Instant,
    id: crate::ir::Ir::TimerId,
}

impl PartialEq for TimerHeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.deadline == other.deadline
    }
}
impl Eq for TimerHeapEntry {}
impl PartialOrd for TimerHeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for TimerHeapEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Ascending by deadline (min-heap: earliest expiry at the top).
        self.deadline.cmp(&other.deadline)
    }
}

impl TimerRuntime {
    pub fn new() -> Self {
        Self {
            heap: BinaryHeap::new(),
            next_id: 0,
            fired_set: HashSet::new(),
            select_ids: HashSet::new(),
        }
    }
    pub fn start(&mut self, duration: std::time::Duration) -> crate::ir::Ir::TimerId {
        assert!(self.next_id < u32::MAX, "TimerId overflow: too many timers");
        let id = crate::ir::Ir::TimerId(self.next_id);
        self.next_id += 1;
        self.heap.push(Reverse(TimerHeapEntry {
            deadline: std::time::Instant::now() + duration,
            id,
        }));
        id
    }
    fn start_select(&mut self, duration: std::time::Duration) -> TimerId {
        let id = self.start(duration);
        self.select_ids.insert(id);
        id
    }

    fn finish_select(&mut self, timers: &mut Vec<(usize, TimerId)>) {
        if timers.is_empty() {
            return;
        }
        self.heap
            .retain(|Reverse(entry)| !timers.iter().any(|&(_, id)| id == entry.id));
        for (_, id) in timers.drain(..) {
            self.select_ids.remove(&id);
            self.fired_set.remove(&id);
        }
    }

    /// Checks for expired timers, pops them, and returns the list of fired TimerIds.
    /// Returns immediately when the heap top has not expired (O(log n) pop).
    pub fn check_and_fire(&mut self) -> Vec<crate::ir::Ir::TimerId> {
        let now = std::time::Instant::now();
        let mut fired = Vec::new();
        while let Some(Reverse(entry)) = self.heap.peek() {
            if entry.deadline > now {
                break;
            }
            let Reverse(entry) = self.heap.pop().unwrap();
            fired.push(entry.id);
        }
        // Record into fired_set for is_fired queries.
        for id in &fired {
            self.fired_set.insert(*id);
        }
        fired
    }
    /// Checks whether a timer has fired; if so, consumes (removes) the entry.
    /// Consuming reads prevent fired_set from growing unbounded.
    pub fn is_fired(&mut self, id: crate::ir::Ir::TimerId) -> bool {
        self.fired_set.remove(&id)
    }
    /// Returns the nearest timer deadline (for the event loop to compute the park timeout).
    pub fn next_deadline(&self) -> Option<std::time::Instant> {
        self.heap.peek().map(|Reverse(e)| e.deadline)
    }
    /// Clear all recorded timer notifications.
    pub fn cleanup(&mut self) {
        self.fired_set.clear();
    }

    /// Retain only the listed notifications.
    pub fn cleanup_except(&mut self, keep: &[TimerId]) {
        self.fired_set.retain(|id| keep.contains(id));
    }

    /// Discard ordinary timer notifications after delivery. A select needs
    /// its fired id until the waiting frame actually runs again.
    fn finish_delivery(&mut self, fired: &[TimerId]) {
        for id in fired {
            if !self.select_ids.contains(id) {
                self.fired_set.remove(id);
            }
        }
    }
}

impl Default for TimerRuntime {
    fn default() -> Self {
        Self::new()
    }
}

/// Only live tasks are scheduler roots. Frame ids are never reused on this
/// thread, so a task's root frame also identifies its completion event.
/// After completion, the last user handle owns the result's lifetime.
#[derive(Default)]
pub struct AsyncJoinRuntime {
    active: std::collections::HashMap<FrameId, Value>,
    // During shutdown a defer can itself start and await a task. Give that
    // cleanup a chance to finish before cancelling any new orphan tasks.
    draining: HashSet<FrameId>,
}

impl AsyncJoinRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn register(&mut self, root: FrameId, handle: Value) {
        self.active.insert(root, handle);
    }

    pub(super) fn active_handle(&self, root: FrameId) -> Option<Value> {
        self.active.get(&root).cloned()
    }

    fn shutdown_batch(&mut self) -> Vec<FrameId> {
        if !self.draining.is_empty() {
            return Vec::new();
        }
        let mut roots: Vec<_> = self.active.keys().copied().collect();
        roots.sort_unstable_by_key(|id| id.0);
        self.draining.extend(&roots);
        roots
    }

    /// Mark the task before unwinding its stack. A defer may call cancel
    /// again, including while its parent frame is running inline.
    pub(super) fn begin_cancel(&self, id: FrameId) -> bool {
        let Some(HeapObj::AsyncVal(task)) = self.active.get(&id).and_then(Value::heap_obj) else {
            return false;
        };
        match task.status() {
            AsyncStatus::Cancelling
            | AsyncStatus::Completed
            | AsyncStatus::Cancelled
            | AsyncStatus::Failed => {
                return false;
            }
            AsyncStatus::Pending | AsyncStatus::Running => {}
        }
        task.set_status(AsyncStatus::Cancelling);
        true
    }

    pub(super) fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    pub(super) fn remove(&mut self, id: FrameId) -> Option<Value> {
        self.draining.remove(&id);
        self.active.remove(&id)
    }

    pub fn collect_roots(&self, out: &mut Vec<Value>) {
        out.extend(self.active.values().cloned());
    }

    pub fn debug_dump(&self) -> Vec<String> {
        self.active
            .keys()
            .map(|id| format!("task {id:?}"))
            .collect()
    }
}

pub(super) enum AwaitOutcome {
    Ready(Value),
    Waiting(RuntimeEvent),
    Cancelled,
}

impl<S: LockStrategy> Engine<S> {
    fn poll_channel(&self, channel: &Arc<ChannelValue>) -> Option<Value> {
        let result = channel.poll(&self.channel_inbox);
        if result.is_none() {
            self.channel_watches
                .borrow_mut()
                .entry(ChannelId(channel.id()))
                .or_insert_with(|| channel.clone());
        }
        result
    }

    pub(super) fn check_channels(&self, queue: &QueueHandle<'_>) {
        for id in self.channel_inbox.take() {
            let id = ChannelId(id);
            self.channel_watches.borrow_mut().remove(&id);
            self.on_event_arrived(RuntimeEvent::ChannelReady(id), Value::VOID, queue);
        }
    }

    pub(super) fn has_external_channel_wait(&self) -> bool {
        let waiters = self.event_waiters.lock();
        let mut watches = self.channel_watches.borrow_mut();
        watches.retain(|id, channel| {
            let active = waiters
                .get(&RuntimeEvent::ChannelReady(*id))
                .is_some_and(|w| !w.is_empty());
            if !active {
                channel.unsubscribe(&self.channel_inbox);
            }
            active
        });
        watches.values().any(|channel| channel.is_shared())
    }

    // Poll arms in source order. A channel read and the check for EOF
    // are one operation. If another receiver won, subscribe again.
    pub(super) fn poll_select(
        &self,
        frame: &mut Frame,
        info: &SelectInfo,
    ) -> Option<(SubGraphId, Option<Value>)> {
        let mut pending = Vec::new();
        let mut selected = None;
        for (index, branch) in info.branches.iter().enumerate() {
            let source = frame.get_value_by_global_ref(branch.event_source_node);
            let event = match branch.event_kind {
                EventSourceKind::Channel => {
                    let ch = source
                        .heap_obj()
                        .and_then(|h| h.channel())
                        .expect("select on non-channel");
                    if let Some(message) = self.poll_channel(ch) {
                        selected = Some((branch.subgraph_id, Some(message)));
                        break;
                    }
                    RuntimeEvent::ChannelReady(ChannelId(ch.id()))
                }
                EventSourceKind::Timer => {
                    let mut timers = self.timer_runtime.lock();
                    let id = match frame.select_timers.iter().find(|(i, _)| *i == index) {
                        Some(&(_, id)) => id,
                        None => {
                            let duration = std::time::Duration::from_nanos(source.as_i64() as u64);
                            let id = timers.start_select(duration);
                            frame.select_timers.push((index, id));
                            id
                        }
                    };
                    if timers.is_fired(id) {
                        selected = Some((branch.subgraph_id, None));
                        break;
                    }
                    RuntimeEvent::TimerFired(id)
                }
                _ => continue,
            };
            pending.push(event);
        }

        if selected.is_some() {
            if !frame.select_timers.is_empty() {
                self.timer_runtime
                    .lock()
                    .finish_select(&mut frame.select_timers);
            }
            if !pending.is_empty() {
                self.unregister_events(frame.id, pending);
            }
        } else {
            let mut waiters = self.event_waiters.lock();
            for event in pending {
                let bucket = waiters.entry(event).or_default();
                if bucket.last() != Some(&frame.id) {
                    bucket.push(frame.id);
                }
            }
        }
        selected
    }

    // Remove the losing registrations before re-running a select. Otherwise
    // messages and timeouts from a previous select can wake a later one.
    fn unregister_select(&self, frame: &Frame, gate: NodeId) {
        let Some(info) = self.graph.select_info_at(gate.0 as usize) else {
            return;
        };
        let events = info
            .branches
            .iter()
            .filter_map(|branch| {
                if branch.event_kind != EventSourceKind::Channel {
                    return None;
                }
                let source = frame.get_value_by_global_ref(branch.event_source_node);
                let ch = source.heap_obj()?.channel()?;
                Some(RuntimeEvent::ChannelReady(ChannelId(ch.id())))
            })
            .chain(
                frame
                    .select_timers
                    .iter()
                    .map(|&(_, id)| RuntimeEvent::TimerFired(id)),
            );
        self.unregister_events(frame.id, events);
    }

    // A single engine subscribes once per channel. Remove the subscription
    // only after the last frame has left its waiter bucket.
    fn unregister_events(
        &self,
        fid: FrameId,
        events: impl IntoIterator<Item = RuntimeEvent>,
    ) -> Vec<FrameId> {
        let mut waiters = self.event_waiters.lock();
        let mut watches = self.channel_watches.borrow_mut();
        let mut cancel_tasks = Vec::new();
        for event in events {
            let mut removed = false;
            if let Some(bucket) = waiters.get_mut(&event) {
                let before = bucket.len();
                bucket.retain(|&id| id != fid);
                removed = bucket.len() != before;
                if !bucket.is_empty() {
                    if removed {
                        if let RuntimeEvent::AsyncJoin(task_id) = event {
                            if let Some(HeapObj::AsyncVal(task)) = self
                                .async_join_runtime
                                .lock()
                                .active_handle(FrameId(task_id.0))
                                .as_ref()
                                .and_then(Value::heap_obj)
                            {
                                if task.remove_waiter() {
                                    cancel_tasks.push(FrameId(task_id.0));
                                }
                            }
                        }
                    }
                    continue;
                }
                waiters.remove(&event);
            }
            if removed {
                if let RuntimeEvent::AsyncJoin(task_id) = event {
                    if let Some(HeapObj::AsyncVal(task)) = self
                        .async_join_runtime
                        .lock()
                        .active_handle(FrameId(task_id.0))
                        .as_ref()
                        .and_then(Value::heap_obj)
                    {
                        if task.remove_waiter() {
                            cancel_tasks.push(FrameId(task_id.0));
                        }
                    }
                }
            }
            if let RuntimeEvent::ChannelReady(id) = event {
                if let Some(channel) = watches.remove(&id) {
                    channel.unsubscribe(&self.channel_inbox);
                }
            }
        }
        cancel_tasks
    }

    /// Task completion and timer delivery only run on this event loop.
    /// A shared channel subscribes under its queue lock and notifies the
    /// inbox, which is drained on the next turn. Nothing can wake a frame
    /// between the readiness check and local waiter registration.
    pub(super) fn resolve_check_and_register_await(
        &self,
        pending: &PendingAwait,
        fid: FrameId,
        queue: &QueueHandle<'_>,
    ) -> AwaitOutcome {
        let event = match pending.event_kind {
            EventSourceKind::AsyncJoin => {
                let Some(HeapObj::AsyncVal(task)) = pending.event_obj.heap_obj() else {
                    // Compatibility with inline results in older graphs.
                    return AwaitOutcome::Ready(pending.event_obj.clone());
                };
                match task.status() {
                    AsyncStatus::Completed => {
                        return AwaitOutcome::Ready(
                            task.value().expect("missing task result").clone(),
                        );
                    }
                    AsyncStatus::Cancelled | AsyncStatus::Failed => return AwaitOutcome::Cancelled,
                    AsyncStatus::Pending if task.task_id().is_none() => {
                        let Some((subgraph, args)) = task.take_pending_call() else {
                            // Preserve the old inline-value fallback for handles
                            // created by the legacy arena API.
                            return AwaitOutcome::Ready(pending.event_obj.clone());
                        };
                        let root = self.init_entry_frame(SubGraphId(subgraph), Some(args));
                        task.set_task_id(root.0);
                        task.set_status(AsyncStatus::Running);
                        self.async_join_runtime
                            .lock()
                            .register(root, pending.event_obj.clone());
                        queue.push(root);
                    }
                    AsyncStatus::Pending | AsyncStatus::Running | AsyncStatus::Cancelling => {}
                }
                let Some(id) = task.task_id() else {
                    return AwaitOutcome::Ready(pending.event_obj.clone());
                };
                RuntimeEvent::AsyncJoin(AsyncHandleId(id))
            }
            EventSourceKind::Channel => {
                let ch = pending
                    .event_obj
                    .heap_obj()
                    .and_then(|h| h.channel())
                    .expect("await on non-channel value");
                if let Some(value) = self.poll_channel(ch) {
                    return AwaitOutcome::Ready(value);
                }
                RuntimeEvent::ChannelReady(ChannelId(ch.id()))
            }
            EventSourceKind::Timer => {
                let duration_ns = match pending.event_obj.as_record() {
                    Some(r) => {
                        let i = r
                            .shape()
                            .field_names
                            .position(TIMER_DURATION_NS_FIELD)
                            .expect("timer event record missing duration_ns field");
                        r.field(i).as_i64()
                    }
                    None => pending.event_obj.as_i64(),
                };
                let duration = std::time::Duration::from_nanos(duration_ns.max(0) as u64);
                RuntimeEvent::TimerFired(self.timer_runtime.lock().start(duration))
            }
            EventSourceKind::SubgraphComplete => unreachable!("subgraph completion in await"),
        };
        if let RuntimeEvent::AsyncJoin(task_id) = event {
            if let Some(HeapObj::AsyncVal(task)) = self
                .async_join_runtime
                .lock()
                .active_handle(FrameId(task_id.0))
                .as_ref()
                .and_then(Value::heap_obj)
            {
                task.add_waiter();
            }
        }
        self.event_waiters
            .lock()
            .entry(event)
            .or_default()
            .push(fid);
        AwaitOutcome::Waiting(event)
    }

    /// Injects the event value into the waiting frame and wakes it (sets Ready + pushes to the
    /// ready queue + notifies downstream). For select frames and channel-await frames, re-pushes
    /// the await node (no value injected) so compute_await re-executes and reads the actual channel
    /// data; for other ordinary await frames, injects the event value. Returns true on successful
    /// handling, false if the frame is not in the WaitingEvent state (already woken by another
    /// event). Shared by on_event_arrived and the pending_events consumption in process_frame.
    pub(super) fn apply_event_to_frame(&self, frame: &mut Frame, value: Value) -> bool {
        let await_node = match frame.suspend_state {
            SuspendState::WaitingEvent(node) => node,
            _ => {
                return false;
            }
        };
        let node_offset = frame.node_offset;
        let await_graph_id = NodeId(await_node.0 + node_offset);

        // select frame (gate node has SelectInfo): re-push the gate node, do not inject a value.
        let is_select = self.graph.has_select_info(await_graph_id.0 as usize);
        // Channel await: the ChannelReady event carries VOID (not the recv'd value).
        // Re-push the await node so compute_await polls the channel again,
        // obtaining the actual value. If the channel is empty
        // (data consumed by another waiter), the frame re-suspends and re-registers.
        let is_channel_await = matches!(frame.suspend_event, Some(RuntimeEvent::ChannelReady(_)));
        if is_select {
            self.unregister_select(frame, await_graph_id);
        }
        if is_select || is_channel_await {
            frame.state = FrameState::Ready;
            frame.suspend_state = SuspendState::NotSuspended;
            frame.suspend_event = None;
            frame.push_ready(await_node);
        } else {
            // Ordinary await frame: inject the event value into the await node.
            let consumer_count = self.graph.downstream_count(await_graph_id.0 as usize);
            frame.set_value(await_node, value, consumer_count);
            frame.state = FrameState::Ready;
            frame.suspend_state = SuspendState::NotSuspended;
            frame.suspend_event = None;
            notify_downstream(
                frame,
                &self.graph,
                await_node,
                await_graph_id,
                NodeId(node_offset),
            );
        }
        true
    }

    /// Event arrival: injects the value into the waiting frame and wakes it. Returns the number of
    /// woken waiters.
    pub(super) fn on_event_arrived(
        &self,
        event: RuntimeEvent,
        value: Value,
        queue: &QueueHandle<'_>,
    ) -> usize {
        // Find the frames waiting on this event (short critical section).
        let waiters: Vec<FrameId> = {
            let mut event_waiters = self.event_waiters.lock();
            // Take this event's whole bucket: registration order preserved,
            // O(bucket) instead of a full-table scan per arrival.
            event_waiters.remove(&event).unwrap_or_default()
        };
        if let RuntimeEvent::AsyncJoin(task_id) = event {
            if let Some(HeapObj::AsyncVal(task)) = self
                .async_join_runtime
                .lock()
                .active_handle(FrameId(task_id.0))
                .as_ref()
                .and_then(Value::heap_obj)
            {
                for _ in 0..waiters.len() {
                    task.remove_waiter();
                }
            }
        }
        let mut delivered = 0usize;

        for fid in waiters {
            // Check-then-take under one frames-lock critical section: ONLY a frame
            // that is genuinely suspended WaitingEvent — on THIS event, or in the
            // select form (WaitingEvent with suspend_event=None, registered for
            // several events at once) — is taken out. Anything else (cached loop
            // body mid-relaunch, already woken by another path, stale
            // registration) stays in the map untouched. The old take-first/
            // apply-later flow transiently removed such frames and reinserted
            // them WITHOUT a queue push — stranding Ready-but-unqueued frames
            // forever (the third Multi await-loop hang) — and its remove/
            // reinsert window raced the loop-body relaunch's frames.remove(bfid)
            // into creating a duplicate body and orphaning the original.
            let frame_box = {
                let mut frames = self.frames.lock();
                let waiting_on_this = match frames.get(&fid) {
                    Some(f) => {
                        matches!(f.suspend_state, SuspendState::WaitingEvent(_))
                            && (f.suspend_event == Some(event) || f.suspend_event.is_none())
                    }
                    None => {
                        // The frame is being processed by process_frame (not in the
                        // HashMap). Stash the event; process_frame will consume it
                        // after reinserting the frame (race fallback). The waiter
                        // has already been removed from event_waiters above, so no
                        // duplicate cleanup is needed.
                        self.pending_events
                            .lock()
                            .entry(fid)
                            .or_default()
                            .push((event, value.clone()));
                        delivered += 1;
                        continue;
                    }
                };
                if waiting_on_this {
                    frames.remove(&fid)
                } else {
                    None
                }
            };
            let Some(mut frame_box) = frame_box else {
                // Not waiting on this event anymore: leave the frame exactly as it
                // is — no remove, no reinsert, no stranding.
                continue;
            };
            let frame: &mut Frame = &mut *frame_box;

            if !self.apply_event_to_frame(frame, value.clone()) {
                // Defensive only: the check above guarantees the frame was
                // WaitingEvent on this event, and nothing can change it while it
                // is out of the map. Reinsert as-is if this ever fires.
                self.frames.lock().insert(fid, frame_box);
                continue;
            }

            // Put the frame back + enqueue (same Box, address unchanged).
            self.frames.lock().insert(fid, frame_box);
            queue.push(fid);
            delivered += 1;
        }
        delivered
    }

    /// A cancelled task wakes its waiters by cancelling their frames.
    pub(super) fn cancel_event_waiters(&self, event: RuntimeEvent, queue: &QueueHandle<'_>) {
        let waiters = self.event_waiters.lock().remove(&event).unwrap_or_default();
        if let RuntimeEvent::AsyncJoin(task_id) = event {
            if let Some(HeapObj::AsyncVal(task)) = self
                .async_join_runtime
                .lock()
                .active_handle(FrameId(task_id.0))
                .as_ref()
                .and_then(Value::heap_obj)
            {
                for _ in 0..waiters.len() {
                    task.remove_waiter();
                }
            }
        }
        for waiter in waiters {
            self.cancel_frame(waiter, queue);
        }
    }

    /// Follow synchronous calls to the innermost frame. An awaited task
    /// owns a separate stack, so only unregister this frame's wait for it.
    /// A missing live frame is on the currently executing inline call stack.
    /// Return true to unwind that stack at the cancel node itself.
    pub(super) fn cancel_frame(&self, mut id: FrameId, queue: &QueueHandle<'_>) -> bool {
        let mut frames = self.frames.lock();
        let mut cancel_tasks = Vec::new();
        loop {
            let Some(frame) = frames.get_mut(&id) else {
                return true;
            };
            match &mut frame.suspend_state {
                SuspendState::WaitingSubgraph(child) => {
                    id = *child;
                    continue;
                }
                SuspendState::WaitingDefer { cancelled, .. } => {
                    // A second request must not interrupt an in-flight defer.
                    *cancelled = true;
                    return false;
                }
                _ => {}
            }
            if !matches!(frame.state, FrameState::Suspended | FrameState::Ready) {
                return false;
            }
            if let Some(event) = frame.suspend_event.take() {
                cancel_tasks.extend(self.unregister_events(id, [event]));
                if let RuntimeEvent::TimerFired(timer) = event {
                    let mut timers = self.timer_runtime.lock();
                    timers.heap.retain(|Reverse(entry)| entry.id != timer);
                    timers.fired_set.remove(&timer);
                }
            } else if let SuspendState::WaitingEvent(node) = frame.suspend_state {
                self.unregister_select(frame, NodeId(node.0 + frame.node_offset));
            }
            self.timer_runtime
                .lock()
                .finish_select(&mut frame.select_timers);
            self.pending_events.lock().remove(&id);
            self.pending_completions.lock().remove(&id);
            // Ready frames already have a queue slot, including newly spawned tasks.
            if frame.state == FrameState::Suspended {
                queue.push(id);
            }
            frame.state = FrameState::Cancelling;
            frame.suspend_state = SuspendState::NotSuspended;
            drop(frames);
            for task_id in cancel_tasks {
                if task_id != id && self.async_join_runtime.lock().begin_cancel(task_id) {
                    self.cancel_frame(task_id, queue);
                }
            }
            return false;
        }
    }

    /// Keep the event loop alive until cancellation and all cleanup finish.
    pub(super) fn finished_result(&self, queue: &QueueHandle<'_>) -> Option<Result<Value, ()>> {
        let mut result = self.result.lock();
        result.as_ref()?;
        let mut tasks = self.async_join_runtime.lock();
        if tasks.is_empty() {
            return result.take();
        }
        let roots = tasks.shutdown_batch();
        drop(tasks);
        drop(result);
        if !roots.is_empty() {
            let protected = self.cleanup_dependencies();
            for root in roots {
                if !protected.contains(&root) && self.async_join_runtime.lock().begin_cancel(root) {
                    self.cancel_frame(root, queue);
                }
            }
        }
        None
    }

    /// An already running defer may be awaiting another task when the
    /// thread entry returns. Follow that wait through synchronous calls
    /// and nested awaits so shutdown does not interrupt the cleanup.
    fn cleanup_dependencies(&self) -> HashSet<FrameId> {
        let mut protected = HashSet::new();
        let frames = self.frames.lock();
        for parent in frames.values() {
            let SuspendState::WaitingDefer { child, .. } = parent.suspend_state else {
                continue;
            };
            let mut id = child;
            while let Some(frame) = frames.get(&id) {
                match (frame.suspend_state, frame.suspend_event) {
                    (SuspendState::WaitingSubgraph(child), _) => id = child,
                    (SuspendState::WaitingEvent(_), Some(RuntimeEvent::AsyncJoin(task))) => {
                        id = FrameId(task.0);
                        if !protected.insert(id) {
                            break;
                        }
                    }
                    // Nested defers are visited by the outer loop.
                    _ => break,
                }
            }
        }
        protected
    }

    /// Checks for timer events.
    pub(super) fn check_timers(&self, queue: &QueueHandle<'_>) {
        let fired_timers = self.timer_runtime.lock().check_and_fire();
        for tid in &fired_timers {
            self.on_event_arrived(RuntimeEvent::TimerFired(*tid), Value::VOID, queue);
        }
        if !fired_timers.is_empty() {
            self.timer_runtime.lock().finish_delivery(&fired_timers);
        }
    }
}

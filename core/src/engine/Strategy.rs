//! Concurrency strategies: LockStrategy / Single / Multi / QueueHandle + the
//! deterministic event loop.
//!
//! M3b (2026-09): the multi-worker pool is DELETED. Both strategy variants
//! execute graphs on ONE thread (the caller's) — Single for entries with no
//! suspension point, Multi (the async-capable variant) via the deterministic
//! event loop. The "one thread executes graphs" invariant the value layer
//! (`Arc<HeapObj>` in-place mutation, `Cell`'s UnsafeCell, the thread_local
//! GLOBAL_ARENA) and the frame-chain machinery were designed around is now an
//! architectural property, not a hope. The retired FROND_EVENTLOOP /
//! FROND_WORKERS variables are ignored.

use super::*;
use crate::ir::Ir::*;
use crate::value::{Value, ValueArena};
use std::cell::{RefCell, RefMut};
use std::ops::DerefMut;
use parking_lot::Mutex as ParkingMutex;
use hashbrown::{HashMap, HashSet};
use std::sync::Arc;

// =========================================================================
// LockStrategy — compile-time lock strategy (single-threaded RefCell vs multi-threaded ParkingMutex)
// =========================================================================

/// Lock strategy: decides the field-wrapping type at compile time (single-threaded RefCell vs
/// multi-threaded ParkingMutex).
pub trait LockStrategy: 'static {
    type Mutex<T>: Lockable<T>;
}

/// Lockable trait: provides a `lock()` method that returns a guard.
pub trait Lockable<T> {
    type Guard<'a>: DerefMut<Target = T>
    where
        Self: 'a;
    fn lock(&self) -> Self::Guard<'_>;
}

// Single-threaded strategy: RefCell (borrow flag, ~2ns, no syscall).
pub struct Single;
impl LockStrategy for Single {
    type Mutex<T> = RefCell<T>;
}
impl<T> Lockable<T> for RefCell<T> {
    type Guard<'a>
        = RefMut<'a, T>
    where
        T: 'a;
    fn lock(&self) -> Self::Guard<'_> {
        self.borrow_mut()
    }
}

/// Async-capable strategy: representationally identical to [`Single`] (see
/// the module doc — the multi-worker pool was deleted in M3b).
pub struct Multi;
impl LockStrategy for Multi {
    type Mutex<T> = RefCell<T>;
}

/// Frame-queue abstraction. EventLoop pushes are IDEMPOTENT: at most one
/// pending queue entry per frame — the duplicate-entry family's root fix
/// (see `Engine::queued_dedup`).
pub enum QueueHandle<'a> {
    Single(&'a RefCell<std::collections::VecDeque<FrameId>>),
    EventLoop {
        queue: &'a RefCell<std::collections::VecDeque<FrameId>>,
        dedup: &'a ParkingMutex<HashSet<FrameId>>,
    },
}
impl QueueHandle<'_> {
    pub fn push(&self, fid: FrameId) {
        match self {
            Self::Single(q) => q.borrow_mut().push_back(fid),
            Self::EventLoop { queue, dedup } => {
                let mut set = dedup.lock();
                if set.insert(fid) {
                    queue.borrow_mut().push_back(fid);
                }
            }
        }
    }
}

// =========================================================================
// impl Engine<Single> — single-threaded mode
// =========================================================================

impl Engine<Single> {
    /// Creates a single-threaded Engine (wraps every field with RefCell).
    pub(super) fn new_single(graph: DataFlowGraph) -> Self {
        let graph = Arc::new(graph);
        Self {
            graph: graph.clone(),
            frames: RefCell::new(HashMap::new()),
            next_frame_id: RefCell::new(FrameId(0)),
            arena: RefCell::new(ValueArena::new()),
            timer_runtime: RefCell::new(TimerRuntime::new()),
            async_join_runtime: RefCell::new(AsyncJoinRuntime::new()),
            channel_inbox: Arc::default(),
            channel_watches: RefCell::default(),
            event_waiters: RefCell::new(std::collections::HashMap::new()),
            pending_completions: RefCell::new(HashMap::new()),
            pending_events: RefCell::new(HashMap::new()),
            result: RefCell::new(None),
            frame_pool: RefCell::new(Vec::new()),
            ready_frames: Some(RefCell::new(std::collections::VecDeque::new())),
            queued_dedup: None,
            _strategy: std::marker::PhantomData,
        }
    }

    /// Single-threaded event loop (replaces run_event_loop + run_entry).
    ///
    /// Idle policy (queue empty + pending events present):
    /// - Park for a shared channel notification or the next timer, whichever comes first.
    /// - Yield while local async work is pending.
    /// - Without pending work and without waiters: panic (deadlock detection).
    pub(super) fn run_single(&self, args: Option<Vec<Value>>) -> Result<Value, ()> {
        let entry_sg = self.graph.entry_subgraph.expect("no entry subgraph");
        let fid = self.init_entry_frame(entry_sg, args);
        let rq = self.ready_frames.as_ref().unwrap();
        rq.borrow_mut().push_back(fid);


        // Progress-based livelock watchdog: only iterations that find the queue empty
        // (park / yield / timer waits) count toward the guard — every processed frame
        // is real progress and resets it. Legitimately long computations (including
        // user-level infinite loops that keep doing work) never trip it; a scheduler
        // livelock (queue empty forever while waiters/timers exist but are never
        // notified) still does. Hard deadlock (nothing pending at all) is caught
        // separately below.
        let mut idle_spins: u64 = 0;
        loop {
            let queue = QueueHandle::Single(rq);
            self.check_channels(&queue);
            // Pop first (the RefMut is released at the end of the statement), then handle the
            // empty-queue logic.
            let fid = rq.borrow_mut().pop_front();
            let fid = match fid {
                Some(f) => f,
                None => {
                    idle_spins += 1;
                    if idle_spins > 200_000_000 {
                        panic!(
                            "event loop stuck: {idle_spins} idle iterations without a ready \
                             frame (livelock suspected: waiters/timers present but never notified)"
                        );
                    }
                    // Queue empty: check timers (check_timers -> on_event_arrived -> push needs borrow_mut).
                    self.check_timers(&queue);
                    if let Some(result) = self.finished_result(&queue) {
                        return result;
                    }
                    // Still no ready frame: decide the park policy.
                    if rq.borrow().is_empty() {
                        let next_deadline = self.timer_runtime.lock().next_deadline();
                        let ew_empty = self.event_waiters.lock().is_empty();
                        if ew_empty && next_deadline.is_none() {
                            panic!(
                                "event loop exhausted: no ready frames and no pending events"
                            );
                        }
                        if next_deadline.is_some() || self.has_external_channel_wait() {
                            self.channel_inbox.wait(next_deadline);
                        } else {
                            std::thread::yield_now();
                        }
                    }
                    continue;
                }
            };
            self.process_frame(fid, &queue);
            idle_spins = 0;
            if let Some(result) = self.finished_result(&queue) {
                return result;
            }
        }
    }
}

// =========================================================================
// impl Engine<Multi> — multi-worker mode
// =========================================================================

impl Engine<Multi> {
    /// Async-capable engine — representationally identical to
    /// [`Engine<Single>`]; see the module doc (the worker pool was deleted in
    /// M3b: it was the last home of the cross-worker UB family, and the
    /// FROND_EVENTLOOP=0 escape hatch proved ~2/3-flaky on macOS arm64's
    /// weakly-ordered memory).
    pub(super) fn new_multi(graph: DataFlowGraph) -> Self {
        let graph = Arc::new(graph);
        Self {
            graph: graph.clone(),
            frames: RefCell::new(HashMap::new()),
            next_frame_id: RefCell::new(FrameId(0)),
            arena: RefCell::new(ValueArena::new()),
            timer_runtime: RefCell::new(TimerRuntime::new()),
            async_join_runtime: RefCell::new(AsyncJoinRuntime::new()),
            channel_inbox: Arc::default(),
            channel_watches: RefCell::default(),
            event_waiters: RefCell::new(std::collections::HashMap::new()),
            pending_completions: RefCell::new(HashMap::new()),
            pending_events: RefCell::new(HashMap::new()),
            result: RefCell::new(None),
            frame_pool: RefCell::new(Vec::new()),
            ready_frames: Some(RefCell::new(std::collections::VecDeque::new())),
            queued_dedup: Some(ParkingMutex::new(HashSet::new())),
            _strategy: std::marker::PhantomData,
        }
    }

    /// Async-capable entry point: the deterministic event loop, on this thread.
    pub(super) fn run_multi(self: Arc<Self>, args: Option<Vec<Value>>) -> Result<Value, ()> {
        self.run_event_loop_multi(args)
    }
}

// =========================================================================
// Deterministic event loop (Multi) — the sole async scheduler since M3b
// =========================================================================

impl Engine<Multi> {
    /// Deterministic single-threaded event loop for async-capable graphs.
    ///
    /// Executes every frame on the caller's thread with FIFO, idempotent
    /// queueing — the value layer's "one thread executes graphs" invariant
    /// holds by construction (no cross-worker access to heap objects, cells,
    /// frame chains, or the GLOBAL_ARENA). Idle policy mirrors the proven
    /// safety nets: timer poll, stranded-frame rescue sweep (BOTH stash
    /// tables) and a provably-permanent-wait exit
    /// with a full state dump when there is no timer or shared channel
    /// that could resume a blocked frame.
    fn run_event_loop_multi(self: Arc<Self>, args: Option<Vec<Value>>) -> Result<Value, ()> {
        let entry_sg = self.graph.entry_subgraph.expect("no entry subgraph");
        let fid = self.init_entry_frame(entry_sg, args);
        let rq = self.ready_frames.as_ref().unwrap();
        let dedup = self.queued_dedup.as_ref().unwrap();
        {
            let mut set = dedup.lock();
            if set.insert(fid) {
                rq.borrow_mut().push_back(fid);
            }
        }

        let mut idle_spins: u64 = 0;
        loop {
            let queue = QueueHandle::EventLoop { queue: &rq, dedup };
            self.check_channels(&queue);
            let fid = {
                let mut set = dedup.lock();
                let f = rq.borrow_mut().pop_front();
                if let Some(f) = &f {
                    set.remove(f);
                }
                f
            };
            let fid = match fid {
                Some(f) => f,
                None => {
                    idle_spins += 1;
                    if idle_spins > 200_000_000 {
                        panic!(
                            "event loop stuck: {idle_spins} idle iterations without a ready \
                             frame (livelock suspected)"
                        );
                    }
                    self.check_timers(&queue);
                    if let Some(result) = self.finished_result(&queue) {
                        return result;
                    }
                    if rq.borrow().is_empty() {
                        if idle_spins.is_multiple_of(65_536) {
                            self.rescue_stranded_frames_multi(&rq, dedup);
                        }
                        let next_deadline = self.timer_runtime.lock().next_deadline();
                        if !rq.borrow().is_empty() {
                            continue;
                        }
                        if next_deadline.is_none() && !self.has_external_channel_wait() {
                            self.dump_deadlock_state_multi();
                            panic!(
                                "event loop: provably permanent wait (no runnable frames, \
                                 no timers, undeliverable waiters)"
                            );
                        }
                        self.channel_inbox.wait(next_deadline);
                    }
                    continue;
                }
            };
            self.process_frame(fid, &queue);
            idle_spins = 0;
            if let Some(result) = self.finished_result(&queue) {
                return result;
            }
        }
    }

    /// Requeue frames that are provably ready-to-run but hold no queue entry
    /// (Ready-but-unqueued; Suspended carrying a stashed event OR completion —
    /// only a dispatch drains stashes). Defer-waiters are excluded.
    fn rescue_stranded_frames_multi(
        &self,
        rq: &RefCell<std::collections::VecDeque<FrameId>>,
        dedup: &ParkingMutex<HashSet<FrameId>>,
    ) {
        let mut rescued: Vec<FrameId> = Vec::new();
        {
            let mut stashed: HashSet<FrameId> = {
                let pe = self.pending_events.lock();
                pe.keys().copied().collect()
            };
            {
                let pc = self.pending_completions.lock();
                stashed.extend(pc.keys().copied());
            }
            let frames = self.frames.lock();
            for (fid, f) in frames.iter() {
                if f.state == FrameState::Ready {
                    rescued.push(*fid);
                } else if f.state == FrameState::Suspended
                    && stashed.contains(fid)
                    && !matches!(f.suspend_state, SuspendState::WaitingDefer { .. })
                {
                    rescued.push(*fid);
                }
            }
        }
        if !rescued.is_empty() {
            let mut set = dedup.lock();
            let mut q = rq.borrow_mut();
            for fid in rescued {
                if set.insert(fid) {
                    q.push_back(fid);
                }
            }
        }
    }

    /// Full engine state dump at the provable-deadlock exit (post-mortem for
    /// any future lost-wakeup report).
    fn dump_deadlock_state_multi(&self) {
        eprintln!("[DEADLOCK-EXIT] provably permanent waiters — engine state:");
        for (evt, waiters) in self.event_waiters.lock().iter() {
            if waiters.is_empty() {
                continue; // stale empty bucket (post-delivery residue)
            }
            eprintln!("  waiter evt={evt:?} frames={waiters:?}");
        }
        for (fid, f) in self.frames.lock().iter() {
            eprintln!(
                "  frame {fid:?} sg={} state={:?} suspend={:?} event={:?}",
                f.subgraph_id.0, f.state, f.suspend_state, f.suspend_event
            );
        }
        let pe = self.pending_events.lock();
        if !pe.is_empty() {
            eprintln!("  pending_events keys={:?}", pe.keys().collect::<Vec<_>>());
        }
        let pc = self.pending_completions.lock();
        if !pc.is_empty() {
            eprintln!("  pending_completions keys={:?}", pc.keys().collect::<Vec<_>>());
        }
        for line in self.async_join_runtime.lock().debug_dump() {
            eprintln!("  join: {line}");
        }
    }
}

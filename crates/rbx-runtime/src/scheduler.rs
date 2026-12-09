use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::{Result, RuntimeError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TaskId {
    pub slot: u32,
    pub generation: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunPhase {
    RenderStepped = 0,
    Stepped = 1,
    Heartbeat = 2,
    Deferred = 3,
}

impl RunPhase {
    pub const ALL: [Self; 4] = [
        Self::RenderStepped,
        Self::Stepped,
        Self::Heartbeat,
        Self::Deferred,
    ];

    fn index(self) -> usize {
        self as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerConfig {
    pub max_live_tasks: usize,
    pub default_drain_budget: usize,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            max_live_tasks: 4_096,
            default_drain_budget: 128,
        }
    }
}

#[derive(Debug, Clone)]
struct Slot {
    generation: u32,
    alive: bool,
    queued: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrainReport {
    pub phase: RunPhase,
    pub ran: Vec<TaskId>,
    pub skipped_stale: usize,
    pub remaining: usize,
    pub budget_exhausted: bool,
}

/// Deterministic cooperative callback scheduler with generation-tagged handles.
///
/// Callbacks are one-shot: completing a callback releases its slot. Recurring
/// systems re-register explicitly, and every drain has a hard callback ceiling so
/// self-respawning work cannot starve rendering on a slow CPU.
#[derive(Debug, Clone)]
pub struct TaskScheduler {
    config: SchedulerConfig,
    slots: Vec<Slot>,
    free: Vec<u32>,
    live: usize,
    queues: [VecDeque<TaskId>; 4],
    timed: BTreeMap<(u64, u64), TaskId>,
    seq: u64,
    sim_time_ns: u64,
}

impl Default for TaskScheduler {
    fn default() -> Self {
        Self::new(SchedulerConfig::default()).expect("default scheduler config is valid")
    }
}

impl TaskScheduler {
    pub fn new(config: SchedulerConfig) -> Result<Self> {
        if config.max_live_tasks == 0 || config.default_drain_budget == 0 {
            return Err(RuntimeError::InvalidScheduler(format!("{config:?}")));
        }
        Ok(Self {
            config,
            slots: Vec::new(),
            free: Vec::new(),
            live: 0,
            queues: std::array::from_fn(|_| VecDeque::new()),
            timed: BTreeMap::new(),
            seq: 0,
            sim_time_ns: 0,
        })
    }

    pub fn sim_time_ns(&self) -> u64 {
        self.sim_time_ns
    }

    pub fn live_count(&self) -> usize {
        self.live
    }

    pub fn timed_count(&self) -> usize {
        self.timed.len()
    }

    pub fn queued_count(&self, phase: RunPhase) -> usize {
        self.queues[phase.index()].len()
    }

    pub fn is_alive(&self, id: TaskId) -> bool {
        self.slots
            .get(id.slot as usize)
            .is_some_and(|s| s.alive && s.generation == id.generation)
    }

    fn allocate(&mut self) -> Result<TaskId> {
        if self.live >= self.config.max_live_tasks {
            return Err(RuntimeError::TaskLimit(self.config.max_live_tasks));
        }
        if let Some(idx) = self.free.pop() {
            let slot = &mut self.slots[idx as usize];
            slot.generation = slot.generation.wrapping_add(1).max(1);
            slot.alive = true;
            slot.queued = false;
            self.live += 1;
            Ok(TaskId {
                slot: idx,
                generation: slot.generation,
            })
        } else {
            let idx = u32::try_from(self.slots.len())
                .map_err(|_| RuntimeError::TaskLimit(self.config.max_live_tasks))?;
            self.slots.push(Slot {
                generation: 1,
                alive: true,
                queued: false,
            });
            self.live += 1;
            Ok(TaskId {
                slot: idx,
                generation: 1,
            })
        }
    }

    fn release(&mut self, id: TaskId) -> bool {
        let Some(slot) = self.slots.get_mut(id.slot as usize) else {
            return false;
        };
        if !slot.alive || slot.generation != id.generation {
            return false;
        }
        slot.alive = false;
        slot.queued = false;
        self.live = self.live.saturating_sub(1);
        self.free.push(id.slot);
        true
    }

    pub fn spawn_in(&mut self, phase: RunPhase) -> Result<TaskId> {
        let id = self.allocate()?;
        self.slots[id.slot as usize].queued = true;
        self.queues[phase.index()].push_back(id);
        Ok(id)
    }

    pub fn spawn(&mut self) -> Result<TaskId> {
        self.spawn_in(RunPhase::Stepped)
    }

    pub fn defer(&mut self) -> Result<TaskId> {
        self.spawn_in(RunPhase::Deferred)
    }

    pub fn delay(&mut self, delay_ns: u64) -> Result<TaskId> {
        let id = self.allocate()?;
        // Zero-delay tasks wake on the next simulated nanosecond/step, never re-entering
        // the same timestamp repeatedly.
        let delta = delay_ns.max(1);
        let wake = self.sim_time_ns.saturating_add(delta);
        self.seq = self.seq.wrapping_add(1);
        self.timed.insert((wake, self.seq), id);
        Ok(id)
    }

    pub fn cancel(&mut self, id: TaskId) -> bool {
        self.release(id)
    }

    pub fn advance_sim_time(&mut self, new_time_ns: u64) -> usize {
        if new_time_ns <= self.sim_time_ns {
            return 0;
        }
        self.sim_time_ns = new_time_ns;
        self.promote_due()
    }

    pub fn promote_due(&mut self) -> usize {
        let now = self.sim_time_ns;
        let mut promoted = 0usize;
        while let Some(key @ (wake, _)) = self.timed.first_key_value().map(|(k, _)| *k) {
            if wake > now {
                break;
            }
            let id = self.timed.remove(&key).unwrap();
            if self.is_alive(id) {
                self.slots[id.slot as usize].queued = true;
                self.queues[RunPhase::Stepped.index()].push_back(id);
                promoted += 1;
            }
        }
        promoted
    }

    pub fn drain(&mut self, phase: RunPhase, max_callbacks: usize) -> DrainReport {
        let cap = if max_callbacks == 0 {
            self.config.default_drain_budget
        } else {
            max_callbacks
        };
        let mut ran = Vec::with_capacity(cap.min(256));
        let mut skipped_stale = 0usize;
        for _ in 0..cap {
            let Some(id) = self.queues[phase.index()].pop_front() else {
                break;
            };
            if !self.is_alive(id) {
                skipped_stale += 1;
                continue;
            }
            if self.release(id) {
                ran.push(id);
            } else {
                skipped_stale += 1;
            }
        }
        let remaining = self.queues[phase.index()].len();
        DrainReport {
            phase,
            ran,
            skipped_stale,
            remaining,
            budget_exhausted: remaining > 0,
        }
    }

    /// Remove dead IDs from queues; timed dead entries are reclaimed lazily or here.
    pub fn compact(&mut self) {
        let Self {
            slots,
            queues,
            timed,
            ..
        } = self;
        let alive = |id: &TaskId| {
            slots
                .get(id.slot as usize)
                .is_some_and(|s| s.alive && s.generation == id.generation)
        };
        for q in queues.iter_mut() {
            q.retain(alive);
        }
        timed.retain(|_, id| alive(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_order_cancel_and_stale_generation_safety() {
        let mut s = TaskScheduler::default();
        let a = s.spawn().unwrap();
        let b = s.spawn().unwrap();
        let c = s.defer().unwrap();
        assert!(s.cancel(a));
        assert!(!s.cancel(a));
        let d = s.spawn().unwrap();
        assert_eq!(d.slot, a.slot, "slot reused");
        assert_ne!(d.generation, a.generation, "generation bumped");
        assert!(!s.is_alive(a));
        assert!(s.is_alive(d));

        let r = s.drain(RunPhase::Stepped, 10);
        assert_eq!(r.ran, vec![b, d]);
        assert_eq!(r.skipped_stale, 1);
        assert_eq!(s.live_count(), 1);
        let def = s.drain(RunPhase::Deferred, 10);
        assert_eq!(def.ran, vec![c]);
        assert_eq!(s.live_count(), 0);
    }

    #[test]
    fn drain_budget_bounds_respawning_work() {
        let mut s = TaskScheduler::default();
        for _ in 0..500 {
            s.spawn().unwrap();
        }
        let r1 = s.drain(RunPhase::Stepped, 32);
        assert_eq!(r1.ran.len(), 32);
        assert!(r1.budget_exhausted);
        assert_eq!(r1.remaining, 468);
        s.compact();
        assert_eq!(s.queued_count(RunPhase::Stepped), 468);
    }

    #[test]
    fn timed_tasks_wake_in_timestamp_then_insertion_order() {
        let mut s = TaskScheduler::default();
        let late = s.delay(50).unwrap();
        let early1 = s.delay(10).unwrap();
        let early2 = s.delay(10).unwrap();
        let zero = s.delay(0).unwrap();
        assert_eq!(s.promote_due(), 0);
        s.advance_sim_time(10);
        let r = s.drain(RunPhase::Stepped, 10);
        // `zero` is clamped to wake at t=1, so by t=10 it is due ahead of t=10 entries.
        assert_eq!(r.ran, vec![zero, early1, early2]);
        s.advance_sim_time(50);
        let r2 = s.drain(RunPhase::Stepped, 10);
        assert_eq!(r2.ran, vec![late]);
        s.advance_sim_time(51);
        let r3 = s.drain(RunPhase::Stepped, 10);
        assert!(r3.ran.is_empty());
    }

    #[test]
    fn live_limit_is_enforced_and_recoverable() {
        let mut s = TaskScheduler::new(SchedulerConfig {
            max_live_tasks: 2,
            default_drain_budget: 8,
        })
        .unwrap();
        let a = s.spawn().unwrap();
        let _b = s.spawn().unwrap();
        assert_eq!(s.spawn(), Err(RuntimeError::TaskLimit(2)));
        assert!(s.cancel(a));
        assert!(s.spawn().is_ok());
    }
}

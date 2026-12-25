//! Scheduling policy. SBF does the switching; this decides who runs next.
//!
//! 64-bit systems share the CPU fairly, as Linux does: every task has a
//! virtual run time that grows while it runs, and the one that has had the
//! least goes next. A task that slept or waited comes back a little behind
//! the others (never far), so input, interrupts and short jobs run at
//! once, yet no number of tasks waking each other can keep a busy one,
//! like an interface drawing a frame, from its share.
//!
//! Microcontrollers run a handful of tasks: round robin.

use sbf::sync::SpinLock;
use sbf::task::{SchedPolicy, TaskId};

#[cfg(target_pointer_width = "64")]
mod policy {
    use super::*;
    use crate::map::Map;
    use alloc::vec::Vec;

    /// How far behind the others a task that waited may start.
    const CREDIT: u64 = 4_000;
    /// The running task goes on unless another is behind it by this much.
    const GRANULARITY: u64 = 500;

    struct Run {
        id: TaskId,
        since: u64,
        vtime: u64,
    }

    struct State {
        ready: Vec<(u64, TaskId)>,
        /// Virtual run times of tasks that ran (microseconds).
        past: Map<TaskId, u64>,
        running: Option<Run>,
        /// Virtual time of the furthest-behind task run lately: where new
        /// tasks start.
        floor: u64,
    }

    pub struct Fair(SpinLock<State>);

    pub static POLICY: Fair =
        Fair(SpinLock::new(State { ready: Vec::new(), past: Map::new(), running: None, floor: 0 }));

    impl State {
        /// Adds what the running task has used to its account.
        fn charge(&mut self) -> u64 {
            let now = sbf::time::uptime_us();
            if let Some(r) = &mut self.running {
                r.vtime += now.saturating_sub(r.since);
                r.since = now;
                self.past.insert(r.id, r.vtime);
            }
            now
        }
    }

    impl SchedPolicy for Fair {
        fn name(&self) -> &'static str {
            "fair"
        }

        fn enqueue(&self, id: TaskId) {
            let mut s = self.0.lock();
            s.charge();
            let least = s.floor.saturating_sub(CREDIT);
            let v = s.past.get(&id).copied().unwrap_or(s.floor).max(least);
            s.ready.push((v, id));
            if s.past.len() > 128 {
                // tasks long gone or asleep: they would restart at `least`
                s.past.retain(|_, v| *v > least);
            }
        }

        fn pick_next(&self) -> Option<TaskId> {
            let mut s = self.0.lock();
            let now = s.charge();
            let last = s.running.take().map(|r| r.id);
            let mut best = 0;
            for i in 1..s.ready.len() {
                if s.ready[i].0 < s.ready[best].0 {
                    best = i;
                }
            }
            let least = s.ready.get(best)?.0;
            if let Some(i) = s.ready.iter().position(|r| Some(r.1) == last && r.0 <= least + GRANULARITY) {
                best = i;
            }
            // (order among equals is kept: first come, first served)
            let (vtime, id) = s.ready.remove(best);
            s.floor = s.floor.max(least);
            s.running = Some(Run { id, since: now, vtime });
            Some(id)
        }
    }
}

#[cfg(target_pointer_width = "32")]
mod policy {
    use super::*;
    use alloc::collections::VecDeque;

    pub struct RoundRobin(SpinLock<VecDeque<TaskId>>);

    pub static POLICY: RoundRobin = RoundRobin(SpinLock::new(VecDeque::new()));

    impl SchedPolicy for RoundRobin {
        fn name(&self) -> &'static str {
            "round-robin"
        }
        fn enqueue(&self, id: TaskId) {
            self.0.lock().push_back(id);
        }
        fn pick_next(&self) -> Option<TaskId> {
            self.0.lock().pop_front()
        }
    }
}

pub use policy::POLICY;

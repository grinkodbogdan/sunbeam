//! Round-robin scheduling policy. OXF does the switching; this decides
//! who runs next.

use alloc::collections::VecDeque;
use oxf::sync::SpinLock;
use oxf::task::{SchedPolicy, TaskId};

pub struct RoundRobin {
    queue: SpinLock<VecDeque<TaskId>>,
}

pub static ROUND_ROBIN: RoundRobin = RoundRobin { queue: SpinLock::new(VecDeque::new()) };

impl SchedPolicy for RoundRobin {
    fn name(&self) -> &'static str {
        "round-robin"
    }

    fn enqueue(&self, id: TaskId) {
        self.queue.lock().push_back(id);
    }

    fn pick_next(&self) -> Option<TaskId> {
        self.queue.lock().pop_front()
    }
}

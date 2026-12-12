//! Round-robin scheduling policy. SBF does the switching; this decides
//! who runs next. A task an event woke goes to the front: it was waiting
//! (for an interrupt, input, a reply) and usually runs briefly, so the
//! latency of interrupts and input does not grow with how many tasks are
//! busy computing.

use alloc::collections::VecDeque;
use sbf::sync::SpinLock;
use sbf::task::{SchedPolicy, TaskId};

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

    // (The phones, where input latency is felt; the x86 kernel keeps its
    // 512 KiB budget without the extra queue code.)
    #[cfg(target_arch = "aarch64")]
    fn enqueue_woken(&self, id: TaskId) {
        self.queue.lock().push_front(id);
    }

    fn pick_next(&self) -> Option<TaskId> {
        self.queue.lock().pop_front()
    }
}

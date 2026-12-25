//! Kernel tasks.
//!
//! SBF owns the mechanism (stacks, context switch, sleep/wake state); the
//! scheduling *policy* is a safe-Rust core service that implements
//! [`SchedPolicy`] and registers it with [`set_policy`].
//!
//! Scheduling is preemptive: the tick (and any wake-up) requests a
//! reschedule that happens at the end of the interrupt, on the
//! interrupted task's own stack. Tasks also switch in `yield_now`,
//! `sleep_ms`, `WaitQueue::wait_until` and `exit`.
//!
//! Task 0 is the idle task: the boot context, which runs [`idle`].

use crate::mem::frame::{self, Purpose, Segment};
use crate::sync::{IrqGuard, SpinLock};
use crate::{arch, profile, time, trap};
use alloc::boxed::Box;
use alloc::vec::Vec;

const STACK_FRAMES: usize = profile::TASK_STACK / frame::FRAME_SIZE;
const CANARY: u64 = 0x0D15_EA5E_0D15_EA5E;
const IDLE: usize = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(u32);

impl TaskId {
    pub fn as_u32(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Running,
    Ready,
    Blocked,
    Sleeping,
    Dead,
}

impl TaskState {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Running => "running",
            TaskState::Ready => "ready",
            TaskState::Blocked => "blocked",
            TaskState::Sleeping => "sleeping",
            TaskState::Dead => "dead",
        }
    }
}

/// A scheduling policy. Called with the scheduler lock held and
/// interrupts disabled: implementations must be short and must not call
/// back into the task API.
pub trait SchedPolicy: Sync {
    fn name(&self) -> &'static str;
    /// `id` became runnable.
    fn enqueue(&self, id: TaskId);
    /// `id` was blocked and an event woke it (an interrupt, data, a
    /// lock): it should run soon, ahead of tasks that used their time.
    fn enqueue_woken(&self, id: TaskId) {
        self.enqueue(id);
    }
    /// Choose the next task to run, or `None` to idle.
    fn pick_next(&self) -> Option<TaskId>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskError {
    OutOfMemory,
    NoPolicy,
    PolicyAlreadySet,
}

#[derive(Clone, Copy, Debug)]
pub struct TaskInfo {
    pub id: TaskId,
    pub name: &'static str,
    pub state: TaskState,
    pub switches: u64,
    pub stack_bytes: usize,
}

struct Tcb {
    id: TaskId,
    name: &'static str,
    state: TaskState,
    sp: usize,
    stack: Option<Segment>,
    wake_at: u64,
    switches: u64,
}

struct Sched {
    slots: Vec<Option<Tcb>>,
    current: usize,
    next_id: u32,
    policy: Option<&'static dyn SchedPolicy>,
}

static SCHED: SpinLock<Sched> = SpinLock::new(Sched { slots: Vec::new(), current: IDLE, next_id: 1, policy: None });

impl Sched {
    fn ensure_idle(&mut self) {
        if self.slots.is_empty() {
            self.slots.push(Some(Tcb {
                id: TaskId(0),
                name: "idle",
                state: TaskState::Running,
                sp: 0,
                stack: None,
                wake_at: 0,
                switches: 0,
            }));
        }
    }

    fn index_of(&self, id: TaskId) -> Option<usize> {
        self.slots.iter().position(|s| s.as_ref().is_some_and(|t| t.id == id))
    }

    fn tcb(&mut self, i: usize) -> &mut Tcb {
        self.slots[i].as_mut().expect("empty task slot")
    }
}

/// Installs the scheduling policy. Must happen before the first spawn.
pub fn set_policy(p: &'static dyn SchedPolicy) -> Result<(), TaskError> {
    let mut s = SCHED.lock();
    if s.policy.is_some() {
        return Err(TaskError::PolicyAlreadySet);
    }
    s.ensure_idle();
    s.policy = Some(p);
    Ok(())
}

pub fn policy_name() -> &'static str {
    SCHED.lock().policy.map(|p| p.name()).unwrap_or("none")
}

/// Starts a kernel task running `f` on its own stack (profile::TASK_STACK).
pub fn spawn<F>(name: &'static str, f: F) -> Result<TaskId, TaskError>
where
    F: FnOnce() + Send + 'static,
{
    if SCHED.lock().policy.is_none() {
        return Err(TaskError::NoPolicy);
    }
    let stack = frame::alloc_segment(STACK_FRAMES, Purpose::Stack).ok_or(TaskError::OutOfMemory)?;
    let entry: Box<Box<dyn FnOnce() + Send>> = Box::new(Box::new(f));
    let arg = Box::into_raw(entry) as usize;
    // SAFETY: the segment is freshly allocated and exclusively ours, mapped
    // and TASK_STACK bytes long. The canary sits in the lowest word.
    let sp = unsafe {
        (stack.kaddr() as *mut u64).write(CANARY);
        arch::init_task_stack(stack.kaddr() + stack.len(), arg)
    };

    let mut s = SCHED.lock();
    s.ensure_idle();
    let id = TaskId(s.next_id);
    s.next_id += 1;
    let tcb = Tcb { id, name, state: TaskState::Ready, sp, stack: Some(stack), wake_at: 0, switches: 0 };
    match s.slots.iter().skip(1).position(|t| t.is_none()) {
        Some(i) => s.slots[i + 1] = Some(tcb),
        None => s.slots.push(Some(tcb)),
    }
    let policy = s.policy.expect("checked above");
    policy.enqueue(id);
    Ok(id)
}

/// Scheduling decision. Caller has interrupts disabled. Updates the
/// task states and returns (where to save the outgoing stack pointer,
/// stack pointer to resume) or None if the current task keeps running.
fn decide(new_state: TaskState) -> Option<(*mut usize, usize)> {
    {
        let mut g = SCHED.lock();
        let s = &mut *g;
        let policy = s.policy?;
        let cur = s.current;

        // Reap dead tasks (never the current one: we are on its stack).
        for i in 1..s.slots.len() {
            if i != cur && s.slots[i].as_ref().is_some_and(|t| t.state == TaskState::Dead) {
                s.slots[i] = None; // drops the stack Segment -> frames freed
            }
        }

        {
            let t = s.tcb(cur);
            if let Some(stack) = &t.stack {
                // SAFETY: the stack segment is owned by this TCB; reading its
                // first word is in bounds.
                let canary = unsafe { (stack.kaddr() as *const u64).read_volatile() };
                if canary != CANARY {
                    panic!("kernel stack overflow in task '{}'", t.name);
                }
            }
            t.state = if cur == IDLE { TaskState::Ready } else { new_state };
            if new_state == TaskState::Ready && cur != IDLE {
                policy.enqueue(t.id);
            }
        }

        let next = loop {
            match policy.pick_next() {
                None => break IDLE,
                Some(id) => {
                    if let Some(i) = s.index_of(id) {
                        if s.tcb(i).state == TaskState::Ready {
                            break i;
                        }
                    }
                }
            }
        };
        if next == cur {
            s.tcb(cur).state = TaskState::Running;
            return None;
        }
        let n = s.tcb(next);
        n.state = TaskState::Running;
        n.switches += 1;
        let load = n.sp;
        s.current = next;
        let save = &mut s.tcb(cur).sp as *mut usize;
        Some((save, load))
    }
}

/// Core switch. Caller must have interrupts disabled. Returns false if the
/// current task keeps running.
fn reschedule(new_state: TaskState) -> bool {
    match decide(new_state) {
        Some((save, load)) => {
            // SAFETY: interrupts are off and there is one CPU. The slot
            // vector is only resized by spawn() in task context, so `save`
            // stays valid until the switch stores to it. `load` was produced
            // by init_task_stack or by a previous switch. (SMP will need
            // per-CPU run state.)
            unsafe { arch::switch(save, load) };
            true
        }
        None => false,
    }
}

/// True once the scheduler has a policy (tasks may exist).
pub(crate) fn started() -> bool {
    SCHED.try_lock().is_some_and(|s| s.policy.is_some())
}

/// Preemption from the tail of an interrupt (interrupts disabled, trap
/// depth already back to zero).
#[allow(dead_code)] // Cortex-M preempts via PendSV instead
pub(crate) fn preempt() {
    reschedule(TaskState::Ready);
}

/// Preemption for backends that switch in a dedicated exception
/// (Cortex-M PendSV): the caller has already saved the outgoing context
/// at `cur_sp`; returns the stack pointer to resume.
#[allow(dead_code)]
pub(crate) fn preempt_from_exception(cur_sp: usize) -> usize {
    match decide(TaskState::Ready) {
        Some((save, load)) => {
            // SAFETY: see reschedule(); `save` points into the TCB of the
            // task whose context the caller just saved at `cur_sp`.
            unsafe { *save = cur_sp };
            load
        }
        None => cur_sp,
    }
}

fn assert_task_context(what: &str) {
    assert!(!trap::in_interrupt(), "{} called from interrupt context", what);
}

pub fn yield_now() {
    assert_task_context("yield_now");
    let _g = IrqGuard::new();
    reschedule(TaskState::Ready);
}

/// Ends the current task. Its stack is freed by the next reschedule.
pub fn exit() -> ! {
    assert_task_context("exit");
    let _g = IrqGuard::new();
    assert!(SCHED.lock().current != IDLE, "idle task cannot exit");
    reschedule(TaskState::Dead);
    unreachable!("dead task resumed");
}

pub fn sleep_ms(ms: u64) {
    sleep_us(ms.saturating_mul(1000));
}

/// Sleeps at least `us` microseconds (at least until the next timer tick
/// on microcontrollers).
pub fn sleep_us(us: u64) {
    assert_task_context("sleep_us");
    let _g = IrqGuard::new();
    set_alarm(time::uptime_us().saturating_add(us.max(1)));
    reschedule(TaskState::Sleeping);
}

/// The current task, about to sleep, is to wake at uptime `at`.
fn set_alarm(at: u64) {
    let mut s = SCHED.lock();
    let cur = s.current;
    assert!(cur != IDLE, "idle task cannot sleep");
    s.tcb(cur).wake_at = at;
    time::wake_by(at);
}

pub fn current() -> TaskId {
    let mut s = SCHED.lock();
    s.ensure_idle();
    let cur = s.current;
    s.tcb(cur).id
}

/// For the panic handler: never blocks.
pub(crate) fn try_current_name() -> Option<&'static str> {
    let s = SCHED.try_lock()?;
    s.slots.get(s.current)?.as_ref().map(|t| t.name)
}

pub fn snapshot() -> Vec<TaskInfo> {
    let s = SCHED.lock();
    s.slots
        .iter()
        .flatten()
        .map(|t| TaskInfo {
            id: t.id,
            name: t.name,
            state: t.state,
            switches: t.switches,
            stack_bytes: t.stack.as_ref().map(|s| s.len()).unwrap_or(0),
        })
        .collect()
}

fn wake(id: TaskId) {
    let mut s = SCHED.lock();
    if let Some(i) = s.index_of(id) {
        let t = s.tcb(i);
        if matches!(t.state, TaskState::Blocked | TaskState::Sleeping) {
            t.state = TaskState::Ready;
            if let Some(p) = s.policy {
                p.enqueue_woken(id);
            }
            trap::request_resched();
        }
    }
}

/// Wakes the tasks that sleep until `now` or earlier. Returns whether
/// there were any, and when the next one is due.
pub(crate) fn expire(now: u64) -> (bool, u64) {
    let (mut woke, mut next) = (false, u64::MAX);
    let mut s = SCHED.lock();
    let Some(p) = s.policy else { return (woke, next) };
    for t in s.slots.iter_mut().flatten() {
        if t.state != TaskState::Sleeping {
            continue;
        }
        if t.wake_at <= now {
            t.state = TaskState::Ready;
            p.enqueue_woken(t.id);
            woke = true;
        } else {
            next = next.min(t.wake_at);
        }
    }
    (woke, next)
}

/// The boot context becomes the idle task. Never returns.
pub fn idle() -> ! {
    {
        let mut s = SCHED.lock();
        s.ensure_idle();
        assert!(s.current == IDLE, "idle() called from a spawned task");
    }
    loop {
        arch::cpu::disable_irqs();
        if !reschedule(TaskState::Ready) {
            arch::cpu::wait_for_interrupt();
        }
    }
}

// SAFETY: unique symbol name, called only by sbf_task_trampoline.
#[unsafe(no_mangle)]
extern "C" fn sbf_task_start(arg: usize) -> ! {
    // SAFETY: `arg` is the pointer spawn() produced with Box::into_raw for
    // this task; the trampoline passes it exactly once.
    let f: Box<Box<dyn FnOnce() + Send>> = unsafe { Box::from_raw(arg as *mut Box<dyn FnOnce() + Send>) };
    // SAFETY: tasks only run after framework init (IDT live); sbf_switch
    // started us with IF=0.
    unsafe { arch::cpu::enable_irqs() };
    f();
    exit()
}

/// Tasks waiting for a condition that an interrupt handler or another
/// task makes true.
pub struct WaitQueue {
    waiters: SpinLock<Vec<TaskId>>,
}

impl WaitQueue {
    pub const fn new() -> Self {
        WaitQueue { waiters: SpinLock::new(Vec::new()) }
    }

    /// Blocks until `cond()` returns true. `cond` runs with interrupts
    /// disabled, so a wake-up between check and sleep cannot be lost.
    pub fn wait_until(&self, mut cond: impl FnMut() -> bool) {
        assert_task_context("WaitQueue::wait_until");
        loop {
            let _g = IrqGuard::new();
            if cond() {
                return;
            }
            let me = current();
            assert!(me.0 != 0, "idle task cannot block");
            self.waiters.lock().push(me);
            reschedule(TaskState::Blocked);
        }
    }

    /// Like `wait_until`, but gives up at `deadline_us` (uptime): the task
    /// sleeps until a wake-up or the deadline, whichever comes first (no
    /// polling). True if `cond()` held.
    pub fn wait_until_deadline(&self, mut cond: impl FnMut() -> bool, deadline_us: u64) -> bool {
        assert_task_context("WaitQueue::wait_until_deadline");
        loop {
            let _g = IrqGuard::new();
            if cond() {
                return true;
            }
            if !self.sleep_queued(deadline_us) {
                return cond();
            }
        }
    }

    /// Sleeps until this queue is woken or `deadline_us` passes, once (for
    /// callers that re-check their own conditions, like poll). False when
    /// the deadline had already passed.
    pub fn wait_once_deadline(&self, deadline_us: u64) -> bool {
        assert_task_context("WaitQueue::wait_once_deadline");
        let _g = IrqGuard::new();
        self.sleep_queued(deadline_us)
    }

    /// (interrupts disabled by the caller)
    fn sleep_queued(&self, deadline_us: u64) -> bool {
        let now = time::uptime_us();
        if now >= deadline_us {
            return false;
        }
        let me = current();
        assert!(me.0 != 0, "idle task cannot block");
        self.waiters.lock().push(me);
        set_alarm(deadline_us);
        reschedule(TaskState::Sleeping);
        // woken or timed out: our entry may still be queued
        self.waiters.lock().retain(|&id| id != me);
        true
    }

    /// Wakes every waiter. Safe to call from interrupt handlers.
    pub fn wake_all(&self) {
        let waiters = core::mem::take(&mut *self.waiters.lock());
        for id in waiters {
            wake(id);
        }
    }
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

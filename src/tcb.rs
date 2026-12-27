//! The task control block.

use core::{
    ptr,
    sync::atomic::{AtomicPtr, AtomicU8, Ordering::Relaxed},
};

use crate::{
    critical::{Cs, CsCell},
    error::{Error, Result},
    list::{Link, Linked, List},
    port,
    sync::RawMutex,
    time::Ticks,
};

pub(crate) type TaskRef = &'static Tcb;

/// Link for the ready queue and for wait queues.
pub(crate) struct Queued;

impl Linked for Queued {
    type Item = Tcb;

    #[inline]
    fn link(task: &Tcb) -> &Link<Tcb> {
        &task.queued
    }
}

/// Link for the timeout queue.
pub(crate) struct Timed;

impl Linked for Timed {
    type Item = Tcb;

    #[inline]
    fn link(task: &Tcb) -> &Link<Tcb> {
        &task.timed
    }
}

/// Tasks waiting for a kernel object, most urgent first.
pub(crate) type WaitQueue = List<Queued>;

/// What a task is doing. Suspension is independent of this and counted in [`Tcb::suspended`].
///
/// `repr(u8)` makes `Vacant` all zeros. Without that, a `static` `Task` would be placed in `.data`
/// and its whole stack would take up flash.
#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum State {
    /// Not spawned yet, or finished. The storage is free.
    Vacant,
    /// Being spawned, or stopped without having finished by itself. The storage is in use.
    Dormant,
    /// Able to run.
    Ready,
    /// Waiting for time to pass.
    Sleeping,
    /// Waiting for a signal to the task itself.
    WaitingForSignal,
    /// Waiting for a future to make progress.
    WaitingForWaker,
    /// Waiting for a mutex.
    WaitingForMutex(&'static RawMutex),
    /// Waiting for any other object, in the queue given.
    Waiting(&'static WaitQueue),
}

impl State {
    /// The wait queue that a task in this state belongs to.
    #[inline]
    pub fn wait_queue(self) -> Option<&'static WaitQueue> {
        match self {
            State::WaitingForMutex(mutex) => Some(&mutex.waiters),
            State::Waiting(waiters) => Some(waiters),
            _ => None,
        }
    }

    /// Whether there is a task at all.
    #[inline]
    pub fn is_active(self) -> bool {
        !matches!(self, State::Vacant | State::Dormant)
    }
}

/// Whether the future that a task is running has been woken while the task was not waiting for that.
#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Wake {
    /// The task is not running a future.
    Irrelevant,
    No,
    Yes,
}

/// How a wait ended.
#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Outcome {
    /// It has not ended yet.
    Pending,
    /// The task got what it was waiting for.
    Done,
    /// The timeout expired first.
    TimedOut,
    /// Another task or an interrupt handler has put an end to it.
    Cancelled,
}

#[repr(C)]
pub(crate) struct Tcb {
    /// Stack pointer while the task is not running. Written and read by the context switch.
    pub sp: AtomicPtr<u32>,
    /// The context switch refuses to save registers below this address.
    pub stack_limit: AtomicPtr<u32>,

    pub queued: Link<Tcb>,
    pub timed: Link<Tcb>,
    /// Tick at which the current delay or timeout ends. Only meaningful in the timeout queue.
    pub deadline: CsCell<Ticks>,

    pub state: CsCell<State>,
    /// Data on the stack of the task that the object it is waiting for may access. Only
    /// meaningful in the queue of a [`Waiters`](crate::waiters::Waiters), which knows the type.
    pub lent: AtomicPtr<()>,
    /// Mutexes owned by the task, linked through [`RawMutex::next_owned`].
    pub owned: CsCell<Option<&'static RawMutex>>,
    pub name: CsCell<Option<&'static str>>,

    pub time_slice: CsCell<u16>,
    pub slice_left: CsCell<u16>,
    /// How many signals to the task it has not waited for yet.
    pub signals: CsCell<u16>,

    /// Effective priority: `base_priority`, or a more urgent one inherited through a mutex.
    pub priority: CsCell<u8>,
    pub base_priority: CsCell<u8>,
    /// How many times the task has been suspended without being resumed.
    pub suspended: CsCell<u8>,
    /// Whether the next wait is to be cancelled.
    pub cancelled: CsCell<bool>,
    pub wake: CsCell<Wake>,
    /// An [`Outcome`]. Atomic because the task reads its own without taking the kernel lock.
    outcome: AtomicU8,
}

impl Tcb {
    pub const fn new() -> Self {
        Tcb {
            sp: AtomicPtr::new(ptr::null_mut()),
            stack_limit: AtomicPtr::new(ptr::null_mut()),
            queued: Link::new(),
            timed: Link::new(),
            deadline: CsCell::new(0),
            state: CsCell::new(State::Vacant),
            lent: AtomicPtr::new(ptr::null_mut()),
            owned: CsCell::new(None),
            name: CsCell::new(None),
            time_slice: CsCell::new(0),
            slice_left: CsCell::new(0),
            signals: CsCell::new(0),
            priority: CsCell::new(0),
            base_priority: CsCell::new(0),
            suspended: CsCell::new(0),
            cancelled: CsCell::new(false),
            wake: CsCell::new(Wake::Irrelevant),
            outcome: AtomicU8::new(Outcome::Pending as u8),
        }
    }

    /// Whether the task belongs in the ready queue.
    #[inline]
    pub fn is_runnable(&self, cs: Cs<'_>) -> bool {
        matches!(self.state.get(cs), State::Ready) && self.suspended.get(cs) == 0
    }

    /// The priority that the task should have, given who waits for its mutexes.
    pub fn effective_priority(&self, cs: Cs<'_>) -> u8 {
        let mut priority = self.base_priority.get(cs);
        let mut owned = self.owned.get(cs);
        while let Some(mutex) = owned {
            if let Some(waiter) = mutex.waiters.front(cs) {
                priority = priority.min(waiter.priority.get(cs));
            }
            owned = mutex.next_owned.get(cs);
        }
        priority
    }

    #[inline]
    pub fn set_outcome(&self, outcome: Outcome) {
        self.outcome.store(outcome as u8, Relaxed);
    }

    /// Returns how the wait that the calling task has just begun ended.
    #[inline]
    pub fn outcome(&self) -> Result<()> {
        const DONE: u8 = Outcome::Done as u8;
        const TIMED_OUT: u8 = Outcome::TimedOut as u8;
        const CANCELLED: u8 = Outcome::Cancelled as u8;
        loop {
            // The context switch away from this task happens here at the latest.
            port::barrier();
            match self.outcome.load(Relaxed) {
                DONE => return Ok(()),
                TIMED_OUT => return Err(Error::Timeout),
                CANCELLED => return Err(Error::Cancelled),
                _ => {}
            }
        }
    }
}

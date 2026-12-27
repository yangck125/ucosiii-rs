//! Wait queues of objects that exchange data with the tasks waiting for them.
//!
//! Handing data over directly, instead of only telling a task that there is some, makes sure that
//! nobody else can take it before that task gets to run.

#![allow(unsafe_code)]

use core::{marker::PhantomData, ptr, sync::atomic::Ordering::Relaxed};

use crate::{
    critical::{self, Cs},
    error::Result,
    kernel,
    tcb::{State, TaskRef, Tcb, WaitQueue},
    time::Ticks,
};

/// A wait queue in which each task lends an `X` on its stack to the object.
pub(crate) struct Waiters<X: 'static> {
    queue: WaitQueue,
    /// Whoever ends a wait accesses the `X` of another task, so it has to be `Sync`.
    _lent: PhantomData<X>,
}

impl<X: 'static> Waiters<X> {
    pub const fn new() -> Self {
        Waiters { queue: WaitQueue::new(), _lent: PhantomData }
    }

    /// Like [`kernel::wait`], but lends `x` to whoever ends the wait.
    #[inline]
    pub fn wait(
        &'static self,
        x: &X,
        timeout: Option<Ticks>,
        attempt: impl FnOnce(Cs<'_>) -> Result<bool>,
    ) -> Result<()> {
        let waiting = critical::with_mask(|cs, outer| -> Result<_> {
            if attempt(cs)? {
                return Ok(None);
            }
            let task = kernel::begin_wait(cs, outer, State::Waiting(&self.queue), timeout)?;
            task.lent.store(ptr::from_ref(x).cast_mut().cast(), Relaxed);
            Ok(Some(task))
        })?;
        waiting.map_or(Ok(()), Tcb::outcome)
    }

    /// The most urgent waiting task, and what it has lent.
    #[inline]
    pub fn front<'cs>(&self, cs: Cs<'cs>) -> Option<(TaskRef, &'cs X)> {
        self.queue.front(cs).map(|task| (task, Self::lent_by(cs, task)))
    }

    /// Calls `f` for each waiting task and what it has lent. It may end the wait of that task.
    #[inline]
    pub fn for_each<'cs>(&self, cs: Cs<'cs>, mut f: impl FnMut(TaskRef, &'cs X)) {
        self.queue.for_each(cs, |task| f(task, Self::lent_by(cs, task)));
    }

    /// `task` must be in the queue of a `Waiters<X>`.
    #[inline]
    fn lent_by<'cs>(_: Cs<'cs>, task: TaskRef) -> &'cs X {
        // SAFETY: only `wait` adds tasks to the queue, so the pointer comes from there and refers
        // to an `X`. It stays valid for as long as `wait` does not return. For that, the task has
        // to be taken out of the queue and then to run, which it cannot during this critical
        // section.
        unsafe { &*task.lent.load(Relaxed).cast::<X>() }
    }
}

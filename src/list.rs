//! Intrusive lists of tasks.
//!
//! The links are part of the TCB, so queuing a task never allocates and removing one takes
//! constant time. A TCB has two of them: one for the ready queue or a wait queue, as a task is
//! never in both, and one for the timer queue.

use core::{marker::PhantomData, ptr};

use crate::{
    critical::{Cs, CsCell},
    tcb::{TaskRef, Tcb},
};

/// The neighbours of a task in a list; `None` while it is not in one.
pub(crate) struct Link {
    next: CsCell<Option<TaskRef>>,
    prev: CsCell<Option<TaskRef>>,
}

impl Link {
    pub const fn new() -> Self {
        Link { next: CsCell::new(None), prev: CsCell::new(None) }
    }

    #[cfg(not(target_os = "none"))]
    pub fn is_linked(&self, cs: Cs<'_>) -> bool {
        self.next.get(cs).is_some()
    }
}

/// Selects which link of the TCB a list uses.
pub(crate) trait Linked {
    fn link(task: &Tcb) -> &Link;
}

/// Link for the ready queue and for wait queues.
pub(crate) struct Queued;

impl Linked for Queued {
    #[inline]
    fn link(task: &Tcb) -> &Link {
        &task.queued
    }
}

/// Link for the timer queue.
pub(crate) struct Timed;

impl Linked for Timed {
    #[inline]
    fn link(task: &Tcb) -> &Link {
        &task.timed
    }
}

/// A circular doubly linked list. Being circular, it needs one pointer instead of two, and
/// moving the first task to the end is a single store.
pub(crate) struct List<L> {
    head: CsCell<Option<TaskRef>>,
    _link: PhantomData<L>,
}

impl<L: Linked> List<L> {
    pub const fn new() -> Self {
        List { head: CsCell::new(None), _link: PhantomData }
    }

    #[inline]
    pub fn front(&self, cs: Cs<'_>) -> Option<TaskRef> {
        self.head.get(cs)
    }

    pub fn push_back(&self, cs: Cs<'_>, task: TaskRef) {
        match self.head.get(cs) {
            Some(head) => Self::link_before(cs, head, task),
            None => {
                L::link(task).next.set(cs, Some(task));
                L::link(task).prev.set(cs, Some(task));
                self.head.set(cs, Some(task));
            }
        }
    }

    pub fn push_front(&self, cs: Cs<'_>, task: TaskRef) {
        self.push_back(cs, task);
        self.head.set(cs, Some(task));
    }

    /// Inserts `task` in front of the first element that `precedes` accepts. The list must be
    /// sorted accordingly; elements that compare equal stay in insertion order.
    pub fn insert_sorted(&self, cs: Cs<'_>, task: TaskRef, precedes: impl Fn(TaskRef) -> bool) {
        let Some(head) = self.head.get(cs) else { return self.push_back(cs, task) };
        // Checking the last element first makes the common case, appending, independent of the
        // length, and guarantees that the search below ends.
        if !precedes(Self::prev(cs, head)) {
            return Self::link_before(cs, head, task);
        }
        let mut at = head;
        while !precedes(at) {
            at = Self::next(cs, at);
        }
        Self::link_before(cs, at, task);
        if ptr::eq(at, head) {
            self.head.set(cs, Some(task));
        }
    }

    /// Removes `task`, which must be in this list or in none; the latter is a no-op.
    pub fn remove(&self, cs: Cs<'_>, task: TaskRef) {
        let link = L::link(task);
        let (Some(next), Some(prev)) = (link.next.replace(cs, None), link.prev.replace(cs, None))
        else {
            return;
        };
        if ptr::eq(next, task) {
            return self.head.set(cs, None);
        }
        L::link(prev).next.set(cs, Some(next));
        L::link(next).prev.set(cs, Some(prev));
        if self.head.get(cs).is_some_and(|head| ptr::eq(head, task)) {
            self.head.set(cs, Some(next));
        }
    }

    /// Moves the first element to the end.
    pub fn rotate(&self, cs: Cs<'_>) {
        if let Some(head) = self.head.get(cs) {
            self.head.set(cs, Some(Self::next(cs, head)));
        }
    }

    /// Links `task` between `at` and its predecessor.
    fn link_before(cs: Cs<'_>, at: TaskRef, task: TaskRef) {
        let prev = Self::prev(cs, at);
        L::link(task).next.set(cs, Some(at));
        L::link(task).prev.set(cs, Some(prev));
        L::link(prev).next.set(cs, Some(task));
        L::link(at).prev.set(cs, Some(task));
    }

    // An element of a list always has neighbours, itself if need be, so the fallbacks in these
    // two are never used. They only spare the kernel a panicking branch.

    #[inline]
    fn next(cs: Cs<'_>, task: TaskRef) -> TaskRef {
        L::link(task).next.get(cs).unwrap_or(task)
    }

    #[inline]
    fn prev(cs: Cs<'_>, task: TaskRef) -> TaskRef {
        L::link(task).prev.get(cs).unwrap_or(task)
    }

    /// Calls `f` for each element, after checking that the links agree in both directions.
    #[cfg(not(target_os = "none"))]
    pub fn audit(&self, cs: Cs<'_>, mut f: impl FnMut(TaskRef)) {
        let Some(head) = self.head.get(cs) else { return };
        let mut at = head;
        loop {
            let next = L::link(at).next.get(cs).expect("list element without successor");
            let back = L::link(next).prev.get(cs).expect("list element without predecessor");
            assert!(ptr::eq(back, at), "list links disagree");
            f(at);
            if ptr::eq(next, head) {
                return;
            }
            at = next;
        }
    }
}

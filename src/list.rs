//! Intrusive lists of tasks and timers.
//!
//! The links are part of the elements, so queuing one never allocates and removing one takes
//! constant time. A TCB has two of them: one for the ready queue or a wait queue, as a task is
//! never in both, and one for the timeout queue.

use core::ptr;

use crate::critical::{Cs, CsCell};

/// The neighbours of an element in a list; `None` while it is not in one.
pub(crate) struct Link<T: 'static> {
    next: CsCell<Option<&'static T>>,
    prev: CsCell<Option<&'static T>>,
}

impl<T> Link<T> {
    pub const fn new() -> Self {
        Link { next: CsCell::new(None), prev: CsCell::new(None) }
    }

    #[inline]
    pub fn is_linked(&self, cs: Cs<'_>) -> bool {
        self.next.get(cs).is_some()
    }
}

/// Determines what a list consists of, and which link of these elements it uses.
pub(crate) trait Linked {
    type Item: 'static;

    fn link(item: &Self::Item) -> &Link<Self::Item>;
}

/// A circular doubly linked list. Being circular, it needs one pointer instead of two, and
/// moving the first element to the end is a single store.
pub(crate) struct List<L: Linked> {
    head: CsCell<Option<&'static L::Item>>,
}

impl<L: Linked> List<L> {
    pub const fn new() -> Self {
        List { head: CsCell::new(None) }
    }

    #[inline]
    pub fn front(&self, cs: Cs<'_>) -> Option<&'static L::Item> {
        self.head.get(cs)
    }

    pub fn push_back(&self, cs: Cs<'_>, item: &'static L::Item) {
        match self.head.get(cs) {
            Some(head) => Self::link_before(cs, head, item),
            None => {
                L::link(item).next.set(cs, Some(item));
                L::link(item).prev.set(cs, Some(item));
                self.head.set(cs, Some(item));
            }
        }
    }

    pub fn push_front(&self, cs: Cs<'_>, item: &'static L::Item) {
        self.push_back(cs, item);
        self.head.set(cs, Some(item));
    }

    /// Inserts `item` in front of the first element that `precedes` accepts. The list must be
    /// sorted accordingly; elements that compare equal stay in insertion order.
    pub fn insert_sorted(
        &self,
        cs: Cs<'_>,
        item: &'static L::Item,
        precedes: impl Fn(&'static L::Item) -> bool,
    ) {
        let Some(head) = self.head.get(cs) else { return self.push_back(cs, item) };
        // Checking the last element first makes the common case, appending, independent of the
        // length, and guarantees that the search below ends.
        if !precedes(Self::prev(cs, head)) {
            return Self::link_before(cs, head, item);
        }
        let mut at = head;
        while !precedes(at) {
            at = Self::next(cs, at);
        }
        Self::link_before(cs, at, item);
        if ptr::eq(at, head) {
            self.head.set(cs, Some(item));
        }
    }

    /// Removes `item`, which must be in this list or in none; the latter is a no-op.
    pub fn remove(&self, cs: Cs<'_>, item: &'static L::Item) {
        let link = L::link(item);
        let (Some(next), Some(prev)) = (link.next.replace(cs, None), link.prev.replace(cs, None))
        else {
            return;
        };
        if ptr::eq(next, item) {
            return self.head.set(cs, None);
        }
        L::link(prev).next.set(cs, Some(next));
        L::link(next).prev.set(cs, Some(prev));
        if self.head.get(cs).is_some_and(|head| ptr::eq(head, item)) {
            self.head.set(cs, Some(next));
        }
    }

    /// Moves the first element to the end.
    pub fn rotate(&self, cs: Cs<'_>) {
        if let Some(head) = self.head.get(cs) {
            self.head.set(cs, Some(Self::next(cs, head)));
        }
    }

    /// Calls `f` for each element, which it may remove, but no other.
    pub fn for_each(&self, cs: Cs<'_>, mut f: impl FnMut(&'static L::Item)) {
        let Some(head) = self.head.get(cs) else { return };
        let last = Self::prev(cs, head);
        let mut at = head;
        loop {
            let next = Self::next(cs, at);
            f(at);
            if ptr::eq(at, last) {
                return;
            }
            at = next;
        }
    }

    /// Links `item` between `at` and its predecessor.
    fn link_before(cs: Cs<'_>, at: &'static L::Item, item: &'static L::Item) {
        let prev = Self::prev(cs, at);
        L::link(item).next.set(cs, Some(at));
        L::link(item).prev.set(cs, Some(prev));
        L::link(prev).next.set(cs, Some(item));
        L::link(at).prev.set(cs, Some(item));
    }

    // An element of a list always has neighbours, itself if need be, so the fallbacks in these
    // two are never used. They only spare the kernel a panicking branch.

    #[inline]
    fn next(cs: Cs<'_>, item: &'static L::Item) -> &'static L::Item {
        L::link(item).next.get(cs).unwrap_or(item)
    }

    #[inline]
    fn prev(cs: Cs<'_>, item: &'static L::Item) -> &'static L::Item {
        L::link(item).prev.get(cs).unwrap_or(item)
    }

    /// Calls `f` for each element, after checking that the links agree in both directions.
    #[cfg(not(target_os = "none"))]
    pub fn audit(&self, cs: Cs<'_>, mut f: impl FnMut(&'static L::Item)) {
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

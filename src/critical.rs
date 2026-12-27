//! The kernel lock and the cells it protects.
//!
//! All mutable kernel state lives in [`CsCell`]s, which hand out copies and never references.
//! That rules out the aliasing `&mut` that intrusive lists otherwise invite, and it makes
//! nested critical sections harmless.

#![allow(unsafe_code)]

use core::{cell::Cell, marker::PhantomData, mem};

use crate::port::{self, Mask};

/// Proof that kernel-aware interrupts are masked, i.e. that nothing else can run.
#[derive(Clone, Copy)]
pub(crate) struct Cs<'cs>(PhantomData<*mut &'cs ()>);

impl Cs<'_> {
    /// # Safety
    /// Nothing else may access kernel state for as long as the token exists.
    #[inline]
    pub unsafe fn new() -> Self {
        Cs(PhantomData)
    }
}

/// Runs `f` with the kernel lock held, then restores the previous interrupt mask.
#[inline]
pub(crate) fn with<R>(f: impl FnOnce(Cs<'_>) -> R) -> R {
    with_mask(|cs, _| f(cs))
}

/// Like [`with`], but also passes the interrupt mask that was in effect before.
#[inline]
pub(crate) fn with_mask<R>(f: impl FnOnce(Cs<'_>, Mask) -> R) -> R {
    struct Restore(Mask);

    impl Drop for Restore {
        #[inline]
        fn drop(&mut self) {
            // SAFETY: undoes the `mask()` below; the token has gone out of scope by now.
            unsafe { port::unmask(self.0) }
        }
    }

    let outer = Restore(port::mask());
    // SAFETY: interrupts are masked on the only core until `outer` is dropped.
    f(unsafe { Cs::new() }, outer.0)
}

/// A cell that can only be accessed while the kernel lock is held.
#[repr(transparent)]
pub(crate) struct CsCell<T>(Cell<T>);

// SAFETY: every access requires a `Cs`, which proves that no other context is running.
unsafe impl<T: Send> Sync for CsCell<T> {}

impl<T> CsCell<T> {
    pub const fn new(value: T) -> Self {
        CsCell(Cell::new(value))
    }

    #[inline]
    pub fn set(&self, _: Cs<'_>, value: T) {
        self.0.set(value);
    }

    #[inline]
    pub fn replace(&self, _: Cs<'_>, value: T) -> T {
        self.0.replace(value)
    }

    #[inline]
    pub fn into_inner(self) -> T {
        self.0.into_inner()
    }
}

impl<T> CsCell<Option<T>> {
    /// Puts `value` into the cell, which must be empty. Unlike with `set`, the compiler does not
    /// have to generate code for dropping what was there before.
    #[inline]
    pub fn fill(&self, _: Cs<'_>, value: T) {
        mem::forget(self.0.replace(Some(value)));
    }

    #[inline]
    pub fn take(&self, _: Cs<'_>) -> Option<T> {
        self.0.take()
    }
}

impl<T: Copy> CsCell<T> {
    #[inline]
    pub fn get(&self, _: Cs<'_>) -> T {
        self.0.get()
    }
}

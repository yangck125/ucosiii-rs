//! The scheduler lock.

use core::marker::PhantomData;

use crate::{error::Result, kernel};

/// Keeps the scheduler from switching to another task until it is dropped.
#[derive(Debug)]
#[must_use = "the scheduler is unlocked as soon as the guard is dropped"]
pub struct SchedulerLock {
    /// The task that locked the scheduler has to unlock it.
    _not_send: PhantomData<*const ()>,
}

/// Locks the scheduler: the calling task keeps running even if more urgent ones become ready.
///
/// Interrupts are still served. Until the lock is dropped, calls that would have to wait fail
/// with [`Error::SchedulerLocked`](crate::Error::SchedulerLocked). Locks can be nested.
///
/// This is also the way to signal several semaphores before any of the woken tasks runs.
#[doc(alias = "OSSchedLock")]
#[doc(alias = "OSSchedUnlock")]
pub fn lock() -> Result<SchedulerLock> {
    kernel::lock()?;
    Ok(SchedulerLock { _not_send: PhantomData })
}

impl Drop for SchedulerLock {
    fn drop(&mut self) {
        kernel::unlock();
    }
}

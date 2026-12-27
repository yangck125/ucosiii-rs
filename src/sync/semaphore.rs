use core::fmt;

use crate::{
    critical::{self, CsCell},
    error::{Error, Result},
    kernel,
    tcb::{Outcome, State, WaitQueue},
    time::Ticks,
};

/// A counting semaphore.
///
/// ```no_run
/// use ucosiii::sync::Semaphore;
///
/// static DATA_READY: Semaphore = Semaphore::new(0);
///
/// fn on_interrupt() {
///     let _ = DATA_READY.signal();
/// }
///
/// fn consumer() {
///     while DATA_READY.wait().is_ok() {
///         // process the data
///     }
/// }
/// ```
pub struct Semaphore {
    waiters: WaitQueue,
    /// Zero as long as there are waiters.
    count: CsCell<u32>,
}

impl Semaphore {
    /// Creates a semaphore that can be taken `count` times before it has to be signalled.
    #[doc(alias = "OSSemCreate")]
    pub const fn new(count: u32) -> Self {
        Semaphore { waiters: WaitQueue::new(), count: CsCell::new(count) }
    }

    /// Takes the semaphore, waiting for as long as necessary.
    #[doc(alias = "OSSemPend")]
    pub fn wait(&'static self) -> Result<()> {
        self.take(None)
    }

    /// Takes the semaphore, waiting for at most `ticks`. With 0, this is [`try_wait`].
    ///
    /// [`try_wait`]: Self::try_wait
    pub fn wait_timeout(&'static self, ticks: Ticks) -> Result<()> {
        self.take(Some(ticks))
    }

    /// Takes the semaphore if that is possible immediately, or else returns
    /// [`Error::WouldBlock`].
    pub fn try_wait(&'static self) -> Result<()> {
        self.take(Some(0))
    }

    fn take(&'static self, timeout: Option<Ticks>) -> Result<()> {
        kernel::wait(State::Waiting(&self.waiters), timeout, |cs| {
            let count = self.count.get(cs);
            if count > 0 {
                self.count.set(cs, count - 1);
            }
            Ok(count > 0)
        })
    }

    /// Hands the semaphore to the most urgent waiting task, or increments the count if there is
    /// none.
    ///
    /// If that task is more urgent than the running one, it runs right away. From an interrupt
    /// handler, that is as soon as no handler is active any more.
    #[doc(alias = "OSSemPost")]
    pub fn signal(&self) -> Result<()> {
        critical::with(|cs| {
            if let Some(task) = self.waiters.front(cs) {
                kernel::end_wait(cs, task, Outcome::Done);
                kernel::reschedule(cs);
            } else {
                let count = self.count.get(cs).checked_add(1).ok_or(Error::Overflow)?;
                self.count.set(cs, count);
            }
            Ok(())
        })
    }

    /// Returns how many times the semaphore can be taken without waiting.
    pub fn count(&self) -> u32 {
        critical::with(|cs| self.count.get(cs))
    }

    /// Sets the count. Fails with [`Error::HasWaiters`] if tasks are waiting.
    #[doc(alias = "OSSemSet")]
    pub fn set(&self, count: u32) -> Result<()> {
        critical::with(|cs| {
            if self.waiters.front(cs).is_some() {
                return Err(Error::HasWaiters);
            }
            self.count.set(cs, count);
            Ok(())
        })
    }
}

impl fmt::Debug for Semaphore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Semaphore").field("count", &self.count()).finish_non_exhaustive()
    }
}

use core::fmt;

/// Why a kernel call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[non_exhaustive]
pub enum Error {
    /// The timeout expired.
    #[doc(alias = "OS_ERR_TIMEOUT")]
    Timeout,
    /// [`TaskHandle::cancel_wait`](crate::task::TaskHandle::cancel_wait) was called for the task.
    #[doc(alias = "OS_ERR_PEND_ABORT")]
    Cancelled,
    /// A `try_` call could not complete immediately.
    #[doc(alias = "OS_ERR_PEND_WOULD_BLOCK")]
    WouldBlock,
    /// The call is not allowed in an interrupt handler.
    InIsr,
    /// The call would have to wait, but interrupts are masked.
    InCriticalSection,
    /// The call would have to wait, but the scheduler is locked.
    #[doc(alias = "OS_ERR_SCHED_LOCKED")]
    SchedulerLocked,
    /// The call would have to wait, but the kernel has not been started.
    #[doc(alias = "OS_ERR_OS_NOT_RUNNING")]
    NotStarted,
    /// A semaphore count, suspension depth or lock depth would overflow.
    Overflow,
    /// The calling task already owns the mutex.
    #[doc(alias = "OS_ERR_MUTEX_OWNER")]
    AlreadyOwned,
    /// The task cannot be deleted while it owns a mutex.
    OwnsMutex,
    /// The object cannot be modified while tasks are waiting for it.
    HasWaiters,
    /// The priority is not less than [`PRIORITY_LEVELS`](crate::config::PRIORITY_LEVELS).
    InvalidPriority,
    /// The [`Task`](crate::task::Task) has been spawned already and its storage is still in use.
    InUse,
    /// The task has finished or was deleted.
    NotActive,
    /// The task is not suspended.
    NotSuspended,
    /// The task is not in a delay.
    NotDelayed,
}

/// Result of a kernel call.
pub type Result<T, E = Error> = core::result::Result<T, E>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::Timeout => "timed out",
            Error::Cancelled => "the wait was cancelled",
            Error::WouldBlock => "would block",
            Error::InIsr => "not allowed in an interrupt handler",
            Error::InCriticalSection => "cannot wait with interrupts masked",
            Error::SchedulerLocked => "cannot wait with the scheduler locked",
            Error::NotStarted => "the kernel has not been started",
            Error::Overflow => "counter overflow",
            Error::AlreadyOwned => "mutex is already owned by the caller",
            Error::OwnsMutex => "task owns a mutex",
            Error::HasWaiters => "tasks are waiting for the object",
            Error::InvalidPriority => "invalid priority",
            Error::InUse => "task storage is in use",
            Error::NotActive => "task is not active",
            Error::NotSuspended => "task is not suspended",
            Error::NotDelayed => "task is not delayed",
        })
    }
}

impl core::error::Error for Error {}

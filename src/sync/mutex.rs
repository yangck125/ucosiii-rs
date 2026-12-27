#![allow(unsafe_code)]

use core::{
    cell::UnsafeCell,
    fmt,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    ptr,
    sync::atomic::{AtomicU8, Ordering::Relaxed},
};

use crate::{
    critical::{self, Cs, CsCell},
    error::{Error, Result},
    kernel, port,
    task::TaskHandle,
    tcb::{Outcome, State, TaskRef, WaitQueue},
    time::Ticks,
};

/// The locking part of a mutex: ownership and priority inheritance.
pub(crate) struct RawMutex {
    pub waiters: WaitQueue,
    /// Set as long as there are waiters.
    pub owner: CsCell<Option<TaskRef>>,
    /// The next mutex that belongs to the same owner, see [`Tcb::owned`](crate::tcb::Tcb::owned).
    pub next_owned: CsCell<Option<&'static RawMutex>>,
}

impl RawMutex {
    const fn new() -> Self {
        RawMutex {
            waiters: WaitQueue::new(),
            owner: CsCell::new(None),
            next_owned: CsCell::new(None),
        }
    }

    fn lock(&'static self, timeout: Option<Ticks>) -> Result<()> {
        kernel::wait(State::WaitingForMutex(self), timeout, |cs| {
            if port::in_isr() {
                return Err(Error::InIsr);
            }
            let task = kernel::current(cs);
            match self.owner.get(cs) {
                None => {
                    self.set_owner(cs, task);
                    Ok(true)
                }
                Some(owner) if ptr::eq(owner, task) => Err(Error::AlreadyOwned),
                Some(_) => Ok(false),
            }
        })
    }

    /// Passes the mutex on to the most urgent waiter. Must be called by the owner.
    fn unlock(&'static self) {
        critical::with(|cs| {
            let Some(owner) = self.owner.get(cs) else { return };
            self.clear_owner(cs, owner);
            // Without waiters, the owner cannot have inherited anything through this mutex.
            let Some(heir) = self.waiters.front(cs) else { return };
            self.set_owner(cs, heir);
            kernel::end_wait(cs, heir, Outcome::Done);
            kernel::update_priority(cs, owner);
            kernel::reschedule(cs);
        });
    }

    fn set_owner(&'static self, cs: Cs<'_>, task: TaskRef) {
        self.owner.set(cs, Some(task));
        self.next_owned.set(cs, task.owned.replace(cs, Some(self)));
    }

    fn clear_owner(&'static self, cs: Cs<'_>, owner: TaskRef) {
        self.owner.set(cs, None);
        // Mutexes are usually released in reverse order, so this is found at once.
        let mut slot = &owner.owned;
        while let Some(mutex) = slot.get(cs) {
            if ptr::eq(mutex, self) {
                return slot.set(cs, self.next_owned.replace(cs, None));
            }
            slot = &mutex.next_owned;
        }
    }

    fn owner(&self) -> Option<TaskHandle> {
        critical::with(|cs| self.owner.get(cs)).and_then(TaskHandle::new)
    }
}

/// Protects data shared by tasks, with priority inheritance.
///
/// While a task waits for the mutex, the owner runs at the priority of that task if it is more
/// urgent than its own. This works across several mutexes and through chains of owners which are
/// waiting for other mutexes themselves.
///
/// ```no_run
/// use ucosiii::sync::Mutex;
///
/// static TOTAL: Mutex<u32> = Mutex::new(0);
///
/// fn add(n: u32) -> ucosiii::Result<()> {
///     *TOTAL.lock()? += n;
///     Ok(())
/// }
/// ```
pub struct Mutex<T: ?Sized> {
    raw: RawMutex,
    data: UnsafeCell<T>,
}

// SAFETY: only one task at a time has access to the data. `T` need not be `Sync` for that, but it
// must be `Send` as the task can be a different one each time.
unsafe impl<T: ?Sized + Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    /// Creates an unlocked mutex.
    #[doc(alias = "OSMutexCreate")]
    pub const fn new(value: T) -> Self {
        Mutex { raw: RawMutex::new(), data: UnsafeCell::new(value) }
    }
}

impl<T: ?Sized> Mutex<T> {
    /// Locks the mutex, waiting for as long as necessary.
    ///
    /// Fails with [`Error::AlreadyOwned`] if the calling task has locked it already. See
    /// [`ReentrantMutex`] if you need that.
    #[doc(alias = "OSMutexPend")]
    pub fn lock(&'static self) -> Result<MutexGuard<T>> {
        self.lock_for(None)
    }

    /// Locks the mutex, waiting for at most `ticks`. With 0, this is [`try_lock`].
    ///
    /// [`try_lock`]: Self::try_lock
    pub fn lock_timeout(&'static self, ticks: Ticks) -> Result<MutexGuard<T>> {
        self.lock_for(Some(ticks))
    }

    /// Locks the mutex if it is free, or else returns [`Error::WouldBlock`].
    pub fn try_lock(&'static self) -> Result<MutexGuard<T>> {
        self.lock_for(Some(0))
    }

    fn lock_for(&'static self, timeout: Option<Ticks>) -> Result<MutexGuard<T>> {
        self.raw.lock(timeout)?;
        Ok(MutexGuard { mutex: self, _not_send: PhantomData })
    }

    /// Returns the task that has locked the mutex, if any. `main` is not a task.
    pub fn owner(&self) -> Option<TaskHandle> {
        self.raw.owner()
    }
}

impl<T: ?Sized> fmt::Debug for Mutex<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mutex").field("owner", &self.owner()).finish_non_exhaustive()
    }
}

/// Gives access to the data of a [`Mutex`], and unlocks it when dropped.
#[must_use = "the mutex is unlocked as soon as the guard is dropped"]
pub struct MutexGuard<T: ?Sized + 'static> {
    mutex: &'static Mutex<T>,
    /// The task that locked the mutex has to unlock it.
    _not_send: PhantomData<*const ()>,
}

// SAFETY: sharing the guard only shares `&T`.
unsafe impl<T: ?Sized + Sync> Sync for MutexGuard<T> {}

impl<T: ?Sized> Deref for MutexGuard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the guard proves that this task owns the mutex.
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T: ?Sized> DerefMut for MutexGuard<T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as above, and there is only one guard at a time.
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<T: ?Sized> Drop for MutexGuard<T> {
    #[doc(alias = "OSMutexPost")]
    fn drop(&mut self) {
        self.mutex.raw.unlock();
    }
}

format_like_target!(MutexGuard<Sized>);

/// A [`Mutex`] that its owner can lock repeatedly.
///
/// Because there can be several guards at the same time, they only give shared access to the
/// data. Use a [`Cell`](core::cell::Cell) or [`RefCell`](core::cell::RefCell) to modify it.
pub struct ReentrantMutex<T: ?Sized> {
    raw: RawMutex,
    /// Number of guards. Only accessed by the owner.
    depth: AtomicU8,
    data: T,
}

// SAFETY: as for `Mutex`. All guards that exist at the same time belong to the same task.
unsafe impl<T: ?Sized + Send> Sync for ReentrantMutex<T> {}

impl<T> ReentrantMutex<T> {
    /// Creates an unlocked mutex.
    #[doc(alias = "OSMutexCreate")]
    pub const fn new(value: T) -> Self {
        ReentrantMutex { raw: RawMutex::new(), depth: AtomicU8::new(0), data: value }
    }
}

impl<T: ?Sized> ReentrantMutex<T> {
    /// Locks the mutex, waiting for as long as necessary.
    ///
    /// The number of guards is limited to 255; more fail with [`Error::Overflow`].
    pub fn lock(&'static self) -> Result<ReentrantMutexGuard<T>> {
        self.lock_for(None)
    }

    /// Locks the mutex, waiting for at most `ticks`. With 0, this is [`try_lock`].
    ///
    /// [`try_lock`]: Self::try_lock
    pub fn lock_timeout(&'static self, ticks: Ticks) -> Result<ReentrantMutexGuard<T>> {
        self.lock_for(Some(ticks))
    }

    /// Locks the mutex unless another task owns it, or else returns [`Error::WouldBlock`].
    pub fn try_lock(&'static self) -> Result<ReentrantMutexGuard<T>> {
        self.lock_for(Some(0))
    }

    fn lock_for(&'static self, timeout: Option<Ticks>) -> Result<ReentrantMutexGuard<T>> {
        let depth = match self.raw.lock(timeout) {
            Ok(()) => 1,
            Err(Error::AlreadyOwned) => {
                self.depth.load(Relaxed).checked_add(1).ok_or(Error::Overflow)?
            }
            Err(error) => return Err(error),
        };
        self.depth.store(depth, Relaxed);
        Ok(ReentrantMutexGuard { mutex: self, _not_send: PhantomData })
    }

    /// Returns the task that has locked the mutex, if any. `main` is not a task.
    pub fn owner(&self) -> Option<TaskHandle> {
        self.raw.owner()
    }
}

impl<T: ?Sized> fmt::Debug for ReentrantMutex<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReentrantMutex").field("owner", &self.owner()).finish_non_exhaustive()
    }
}

/// Gives shared access to the data of a [`ReentrantMutex`]. Dropping the last guard unlocks it.
#[must_use = "the mutex may be unlocked as soon as the guard is dropped"]
pub struct ReentrantMutexGuard<T: ?Sized + 'static> {
    mutex: &'static ReentrantMutex<T>,
    /// The task that locked the mutex has to unlock it.
    _not_send: PhantomData<*const ()>,
}

// SAFETY: sharing the guard only shares `&T`.
unsafe impl<T: ?Sized + Sync> Sync for ReentrantMutexGuard<T> {}

impl<T: ?Sized> Deref for ReentrantMutexGuard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.mutex.data
    }
}

impl<T: ?Sized> Drop for ReentrantMutexGuard<T> {
    fn drop(&mut self) {
        let depth = self.mutex.depth.load(Relaxed) - 1;
        self.mutex.depth.store(depth, Relaxed);
        if depth == 0 {
            self.mutex.raw.unlock();
        }
    }
}

format_like_target!(ReentrantMutexGuard<Sized>);

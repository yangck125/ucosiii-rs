//! Memory pools: a fixed number of values that tasks and interrupt handlers take and return.

#![allow(unsafe_code)]

use core::{
    cell::UnsafeCell,
    fmt,
    marker::PhantomData,
    mem::{ManuallyDrop, MaybeUninit},
    ops::{Deref, DerefMut},
    ptr,
};

use crate::{
    critical::{self, Cs, CsCell},
    error::{Error, Result},
    kernel,
    tcb::Outcome,
    time::Ticks,
    waiters::Waiters,
};

/// `N` values of type `T`, usually buffers, that are given out one by one.
///
/// Taking a value and returning it takes constant time and, unlike with a heap, memory cannot
/// become fragmented.
///
/// Together with a [`Queue`](crate::sync::Queue), a pool passes on large messages without copying
/// them. If the queue is at least as long as the pool is large, it cannot be full:
///
/// ```no_run
/// use ucosiii::{pool::{Pool, Pooled}, sync::Queue};
///
/// type Packet = [u8; 128];
/// static PACKETS: Pool<Packet, 4> = Pool::new([[0; 128]; 4]);
/// static RECEIVED: Queue<Pooled<Packet>, 4> = Queue::new();
///
/// fn on_interrupt() {
///     // If there is none, all of them are waiting to be processed.
///     if let Ok(mut packet) = PACKETS.try_get() {
///         packet[0] = 1; // read it from the hardware
///         let _ = RECEIVED.try_send(packet);
///     }
/// }
///
/// fn receiver() -> ucosiii::Result<()> {
///     loop {
///         let packet = RECEIVED.recv()?;
///         // process it; it returns to the pool when it goes out of scope
///     }
/// }
/// ```
pub struct Pool<T: 'static, const N: usize> {
    shared: Shared<T>,
    slots: [Slot<T>; N],
}

/// The part of a pool that does not depend on its size.
struct Shared<T: 'static> {
    /// Tasks waiting for a value to be returned, which goes into the cell.
    waiters: Waiters<CsCell<Option<Pooled<T>>>>,
    /// The slot that was returned last, unless it has been taken since. The others follow.
    free: CsCell<Option<&'static Slot<T>>>,
    /// The slots from this index on have never been taken. They are not in the list, because a
    /// `const fn` cannot create references to the pool that it returns.
    untouched: CsCell<u16>,
    taken: CsCell<u16>,
}

struct Slot<T: 'static> {
    /// The slot that follows in the list of free ones.
    next: CsCell<Option<&'static Slot<T>>>,
    value: UnsafeCell<T>,
}

// SAFETY: the value is only accessed through a `Pooled`, of which there is one at a time. It may
// belong to a different task each time, for which `T` has to be `Send`.
unsafe impl<T: Send> Sync for Slot<T> {}

impl<T, const N: usize> Pool<T, N> {
    /// Creates a pool of the given values. It is a compile-time error if these are none or more
    /// than 65535.
    ///
    /// They are not reset when they are returned: whoever takes a value finds it as the previous
    /// user has left it.
    #[doc(alias = "OSMemCreate")]
    pub const fn new(values: [T; N]) -> Self {
        const { assert!(N > 0 && N <= u16::MAX as usize, "unsupported pool size") };
        // Like `values.map(…)`, which is not available in a `const fn`.
        let values = ManuallyDrop::new(values);
        let mut slots = [const { MaybeUninit::<Slot<T>>::uninit() }; N];
        let mut i = 0;
        while i < N {
            // SAFETY: this moves every value once, and they are not dropped.
            let value = unsafe { ptr::from_ref(&values).cast::<T>().add(i).read() };
            slots[i].write(Slot { next: CsCell::new(None), value: UnsafeCell::new(value) });
            i += 1;
        }
        Pool {
            shared: Shared {
                waiters: Waiters::new(),
                free: CsCell::new(None),
                untouched: CsCell::new(0),
                taken: CsCell::new(0),
            },
            // SAFETY: all of them have been initialised, and are not dropped here either.
            slots: unsafe { ptr::from_ref(&slots).cast::<[Slot<T>; N]>().read() },
        }
    }

    /// Takes a value, waiting for as long as there is none.
    pub fn get(&'static self) -> Result<Pooled<T>> {
        self.get_for(None)
    }

    /// Takes a value, waiting for at most `ticks` if there is none. With 0, this is
    /// [`try_get`](Self::try_get).
    pub fn get_timeout(&'static self, ticks: Ticks) -> Result<Pooled<T>> {
        self.get_for(Some(ticks))
    }

    /// Takes a value, or returns [`Error::WouldBlock`] if there is none.
    #[doc(alias = "OSMemGet")]
    pub fn try_get(&'static self) -> Result<Pooled<T>> {
        self.get_for(Some(0))
    }

    fn get_for(&'static self, timeout: Option<Ticks>) -> Result<Pooled<T>> {
        let taken = CsCell::new(None);
        let result = self.shared.waiters.wait(&taken, timeout, |cs| {
            let Some(slot) = self.take_slot(cs) else { return Ok(false) };
            taken.fill(cs, self.shared.pooled(slot));
            Ok(true)
        });
        // If there is a value, the wait was successful.
        taken.into_inner().ok_or(result.err().unwrap_or(Error::WouldBlock))
    }

    fn take_slot(&'static self, cs: Cs<'_>) -> Option<&'static Slot<T>> {
        let Shared { free, untouched, taken, .. } = &self.shared;
        let slot = if let Some(slot) = free.get(cs) {
            free.set(cs, slot.next.get(cs));
            slot
        } else {
            let index = untouched.get(cs);
            let slot = self.slots.get(usize::from(index))?;
            untouched.set(cs, index + 1);
            slot
        };
        taken.set(cs, taken.get(cs) + 1);
        Some(slot)
    }

    /// Returns how many values can be taken at the moment.
    pub fn available(&self) -> usize {
        N - usize::from(critical::with(|cs| self.shared.taken.get(cs)))
    }

    /// Returns how many values there are altogether, i.e. `N`.
    pub const fn capacity(&self) -> usize {
        N
    }
}

impl<T, const N: usize> fmt::Debug for Pool<T, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pool")
            .field("available", &self.available())
            .field("capacity", &N)
            .finish_non_exhaustive()
    }
}

impl<T> Shared<T> {
    /// `slot` must belong to this pool, and nobody else may be using it.
    fn pooled(&'static self, slot: &'static Slot<T>) -> Pooled<T> {
        Pooled { slot, pool: self, _value: PhantomData }
    }

    fn put_back(&'static self, cs: Cs<'_>, slot: &'static Slot<T>) {
        if let Some((task, cell)) = self.waiters.front(cs) {
            cell.fill(cs, self.pooled(slot));
            kernel::end_wait(cs, task, Outcome::Done);
            kernel::reschedule(cs);
        } else {
            slot.next.set(cs, self.free.replace(cs, Some(slot)));
            self.taken.set(cs, self.taken.get(cs) - 1);
        }
    }
}

/// A value taken from a [`Pool`], to which it returns when this is dropped.
///
/// It can be sent to other tasks, for example with a [`Queue`](crate::sync::Queue).
pub struct Pooled<T: 'static> {
    slot: &'static Slot<T>,
    pool: &'static Shared<T>,
    /// Sharing this shares the value.
    _value: PhantomData<T>,
}

impl<T> Deref for Pooled<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: this is the only `Pooled` for the slot.
        unsafe { &*self.slot.value.get() }
    }
}

impl<T> DerefMut for Pooled<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as above.
        unsafe { &mut *self.slot.value.get() }
    }
}

impl<T> Drop for Pooled<T> {
    #[doc(alias = "OSMemPut")]
    fn drop(&mut self) {
        critical::with(|cs| self.pool.put_back(cs, self.slot));
    }
}

format_like_target!(Pooled);

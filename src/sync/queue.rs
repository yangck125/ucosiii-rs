#![allow(unsafe_code)]

use core::{fmt, mem::MaybeUninit};

use crate::{
    critical::{self, Cs, CsCell},
    error::{Error, Result},
    kernel,
    tcb::Outcome,
    time::Ticks,
    waiters::Waiters,
};

/// A queue of up to `N` messages, which passes them from tasks and interrupt handlers to tasks.
///
/// A message that arrives while a task is waiting for one is handed to it directly. If several are
/// waiting, the most urgent one gets it.
///
/// ```no_run
/// use ucosiii::sync::Queue;
///
/// static KEYS: Queue<u8, 16> = Queue::new();
///
/// fn on_interrupt(key: u8) {
///     // If the queue is full, the key is lost.
///     let _ = KEYS.try_send(key);
/// }
///
/// fn echo() -> ucosiii::Result<()> {
///     loop {
///         let key = KEYS.recv()?;
///         // process it
///     }
/// }
/// ```
///
/// Messages are copied while interrupts are masked, so they should be small. To pass on large
/// ones, take them from a [`Pool`](crate::pool::Pool): then the queue only holds references.
pub struct Queue<T: 'static, const N: usize> {
    /// If the queue is empty, these tasks wait for something to be put into the cell. If it is
    /// full, they wait for something to be taken out.
    waiters: Waiters<CsCell<Option<T>>>,
    /// Index of the oldest message.
    first: CsCell<u16>,
    len: CsCell<u16>,
    /// The `len` slots from `first` on, continuing at the start of the array after its end, are
    /// initialised.
    slots: [CsCell<MaybeUninit<T>>; N],
}

impl<T, const N: usize> Default for Queue<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> Queue<T, N> {
    /// Creates an empty queue. It is a compile-time error if `N` is 0 or more than 65535.
    #[doc(alias = "OSQCreate")]
    pub const fn new() -> Self {
        const { assert!(N > 0 && N <= u16::MAX as usize, "unsupported queue length") };
        Queue {
            waiters: Waiters::new(),
            first: CsCell::new(0),
            len: CsCell::new(0),
            slots: [const { CsCell::new(MaybeUninit::uninit()) }; N],
        }
    }

    /// Sends a message, waiting for as long as the queue is full.
    ///
    /// If several tasks are waiting for space, the message of the most urgent one comes first.
    pub fn send(&'static self, message: T) -> Result<(), SendError<T>> {
        self.send_with(message, None, Self::push_back)
    }

    /// Sends a message, waiting for at most `ticks` if the queue is full. With 0, this is
    /// [`try_send`](Self::try_send).
    pub fn send_timeout(&'static self, message: T, ticks: Ticks) -> Result<(), SendError<T>> {
        self.send_with(message, Some(ticks), Self::push_back)
    }

    /// Sends a message, unless the queue is full. In this case, the error is
    /// [`Error::WouldBlock`].
    #[doc(alias = "OSQPost")]
    pub fn try_send(&'static self, message: T) -> Result<(), SendError<T>> {
        self.send_with(message, Some(0), Self::push_back)
    }

    /// Like [`try_send`](Self::try_send), but the message will be received before all those which
    /// are in the queue already.
    #[doc(alias = "OS_OPT_POST_LIFO")]
    pub fn try_send_front(&'static self, message: T) -> Result<(), SendError<T>> {
        self.send_with(message, Some(0), Self::push_front)
    }

    #[inline]
    fn send_with(
        &'static self,
        message: T,
        timeout: Option<Ticks>,
        push: impl FnOnce(&Self, Cs<'_>, T),
    ) -> Result<(), SendError<T>> {
        let message = CsCell::new(Some(message));
        let result = self.waiters.wait(&message, timeout, |cs| {
            if usize::from(self.len.get(cs)) == N {
                return Ok(false);
            }
            // As there is space, the tasks in the wait queue are not waiting for that.
            let receiver = self.waiters.front(cs);
            if let Some(message) = message.take(cs) {
                match receiver {
                    Some((task, cell)) => {
                        cell.fill(cs, message);
                        kernel::end_wait(cs, task, Outcome::Done);
                        kernel::reschedule(cs);
                    }
                    None => push(self, cs, message),
                }
            }
            Ok(true)
        });
        // The message is still there if and only if nobody has taken it.
        match (result, message.into_inner()) {
            (Err(error), Some(message)) => Err(SendError { error, message }),
            _ => Ok(()),
        }
    }

    /// Takes the oldest message out of the queue, waiting for as long as there is none.
    #[doc(alias = "OSQPend")]
    pub fn recv(&'static self) -> Result<T> {
        self.recv_for(None)
    }

    /// Takes the oldest message out of the queue, waiting for at most `ticks` if there is none.
    /// With 0, this is [`try_recv`](Self::try_recv).
    pub fn recv_timeout(&'static self, ticks: Ticks) -> Result<T> {
        self.recv_for(Some(ticks))
    }

    /// Takes the oldest message out of the queue, or returns [`Error::WouldBlock`] if there is
    /// none.
    #[doc(alias = "OSQFlush")]
    pub fn try_recv(&'static self) -> Result<T> {
        self.recv_for(Some(0))
    }

    #[inline]
    fn recv_for(&'static self, timeout: Option<Ticks>) -> Result<T> {
        let received = CsCell::new(None);
        let result = self.waiters.wait(&received, timeout, |cs| {
            let Some(message) = self.pop_front(cs) else { return Ok(false) };
            received.fill(cs, message);
            // The queue was not empty, so if a task is waiting, it is because there was no space.
            if let Some((sender, cell)) = self.waiters.front(cs) {
                if let Some(message) = cell.take(cs) {
                    self.push_back(cs, message);
                }
                kernel::end_wait(cs, sender, Outcome::Done);
                kernel::reschedule(cs);
            }
            Ok(true)
        });
        // If there is a message, the wait was successful.
        received.into_inner().ok_or(result.err().unwrap_or(Error::WouldBlock))
    }

    /// Returns the number of messages in the queue.
    pub fn len(&self) -> usize {
        critical::with(|cs| self.len.get(cs)).into()
    }

    /// Returns whether there are no messages in the queue.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns whether there is no space for another message.
    pub fn is_full(&self) -> bool {
        self.len() == N
    }

    /// Returns how many messages fit into the queue, i.e. `N`.
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Index of the slot `offset` places behind that of the oldest message, for up to `N` places.
    #[inline]
    fn index(&self, cs: Cs<'_>, offset: usize) -> usize {
        let index = usize::from(self.first.get(cs)) + offset;
        // Cortex-M0 cannot divide, but most often, the compiler does not need that here.
        if N.is_power_of_two() || index < N { index % N } else { index - N }
    }

    /// There must be space.
    fn push_back(&self, cs: Cs<'_>, message: T) {
        let len = self.len.get(cs);
        self.slots[self.index(cs, len.into())].set(cs, MaybeUninit::new(message));
        self.len.set(cs, len + 1);
    }

    /// There must be space.
    fn push_front(&self, cs: Cs<'_>, message: T) {
        let first = self.index(cs, N - 1);
        self.slots[first].set(cs, MaybeUninit::new(message));
        self.first.set(cs, first as u16);
        self.len.set(cs, self.len.get(cs) + 1);
    }

    fn pop_front(&self, cs: Cs<'_>) -> Option<T> {
        let len = self.len.get(cs).checked_sub(1)?;
        let message = self.slots[self.index(cs, 0)].replace(cs, MaybeUninit::uninit());
        self.first.set(cs, self.index(cs, 1) as u16);
        self.len.set(cs, len);
        // SAFETY: `len` was not 0, so the slot was initialised. It no longer counts as such.
        Some(unsafe { message.assume_init() })
    }
}

impl<T, const N: usize> fmt::Debug for Queue<T, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Queue")
            .field("len", &self.len())
            .field("capacity", &N)
            .finish_non_exhaustive()
    }
}

/// Why a message was not sent, and the message itself.
///
/// Can be converted to an [`Error`], so that `?` works in functions which return that.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SendError<T> {
    /// Why the message was not sent.
    pub error: Error,
    /// The message.
    pub message: T,
}

impl<T> From<SendError<T>> for Error {
    fn from(error: SendError<T>) -> Self {
        error.error
    }
}

impl<T> fmt::Debug for SendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendError").field("error", &self.error).finish_non_exhaustive()
    }
}

impl<T> fmt::Display for SendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "message not sent: {}", self.error)
    }
}

#[cfg(feature = "defmt")]
impl<T> defmt::Format for SendError<T> {
    fn format(&self, f: defmt::Formatter<'_>) {
        defmt::write!(f, "SendError({})", self.error);
    }
}

impl<T> core::error::Error for SendError<T> {}

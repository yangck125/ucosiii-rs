//! Creating and controlling tasks.

#![allow(unsafe_code)]

use core::{
    cell::UnsafeCell,
    fmt,
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::Ordering::Relaxed,
};

use crate::{
    config::{MIN_STACK_WORDS, PRIORITY_LEVELS, STACK_GUARD},
    critical,
    error::{Error, Result},
    kernel, port,
    tcb::{State, TaskRef, Tcb},
    time::Ticks,
};

pub use crate::future::{block_on, block_on_timeout};

/// Fills unused stack. Both halves are equal so that Thumb can compare with it directly.
pub(crate) const STACK_PAINT: u32 = 0xA5A5_A5A5;

/// Stack memory. The alignment is what the Arm procedure call standard asks for.
#[repr(C, align(8))]
pub(crate) struct Stack<const WORDS: usize>(UnsafeCell<StackMemory<WORDS>>);

#[repr(C)]
struct StackMemory<const WORDS: usize> {
    /// The MPU can only protect an area that is aligned to its size.
    _align: [<AlignTo<STACK_GUARD> as Align>::Unit; 0],
    guard: [MaybeUninit<u32>; GUARD_WORDS],
    words: [MaybeUninit<u32>; WORDS],
}

const GUARD_WORDS: usize = STACK_GUARD / 4;

// The context switch derives the position of the guard from that of the stack.
const _: () = assert!(offset_of!(StackMemory<1>, words) == STACK_GUARD);

/// `repr(align(…))` only accepts literals, so this finds the type that has it for a constant.
trait Align {
    type Unit;
}

struct AlignTo<const BYTES: usize>;

impl Align for AlignTo<0> {
    type Unit = ();
}

macro_rules! impl_align {
    ($($bytes:literal)*) => { $(
        const _: () = {
            #[repr(align($bytes))]
            pub struct Unit;

            impl Align for AlignTo<$bytes> {
                type Unit = Unit;
            }
        };
    )* };
}

impl_align! { 32 64 128 256 }

// SAFETY: only accessed through raw pointers, by whoever has claimed it.
unsafe impl<const WORDS: usize> Sync for Stack<WORDS> {}

impl<const WORDS: usize> Stack<WORDS> {
    pub const fn new() -> Self {
        Stack(UnsafeCell::new(StackMemory {
            _align: [],
            guard: [MaybeUninit::uninit(); GUARD_WORDS],
            words: [MaybeUninit::uninit(); WORDS],
        }))
    }

    /// Prepares the stack for use by `tcb` and returns its end.
    ///
    /// # Safety
    /// The stack must not be in use, and `tcb` must be dormant.
    pub unsafe fn prepare(&'static self, tcb: &Tcb) -> *mut u32 {
        let start = self.0.get().cast::<u32>();
        for i in 0..GUARD_WORDS + WORDS {
            // SAFETY: in bounds, and nobody else is using the memory.
            unsafe { start.add(i).write(STACK_PAINT) };
        }
        let base = start.wrapping_add(GUARD_WORDS);
        tcb.stack_limit.store(base.wrapping_add(port::RESERVED_WORDS), Relaxed);
        base.wrapping_add(WORDS)
    }
}

/// A task with a stack of `STACK_WORDS` 32-bit words. Put it in a `static` and [`spawn`] it.
///
/// ```no_run
/// use ucosiii::{task::Task, time::{delay, ms}};
///
/// static BLINK: Task<256> = Task::new();
///
/// fn blink(pin: u8) -> ! {
///     loop {
///         // toggle the pin
///         let _ = delay(ms(500));
///     }
/// }
///
/// BLINK.spawn("blink", 5, || blink(13)).unwrap();
/// ```
///
/// [`spawn`]: Self::spawn
#[repr(C)]
pub struct Task<const STACK_WORDS: usize> {
    /// Comes first, so that it does not grow into `tcb` when it overflows. The context switch
    /// needs that to be intact in order to notice.
    stack: Stack<STACK_WORDS>,
    tcb: Tcb,
}

impl<const STACK_WORDS: usize> Default for Task<STACK_WORDS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const STACK_WORDS: usize> Task<STACK_WORDS> {
    /// Reserves the memory for a task.
    pub const fn new() -> Self {
        Task { stack: Stack::new(), tcb: Tcb::new() }
    }

    /// Starts a task that runs `entry`. Priority 0 is the most urgent.
    ///
    /// The task ends when `entry` returns, after which it can be spawned again. As `entry` is
    /// moved to the stack of the task, it is a convenient way to pass peripherals and other
    /// values to it.
    ///
    /// Tasks can be spawned before the kernel is started and by other tasks, but not by interrupt
    /// handlers. A stack that is too small to be useful is a compile-time error.
    #[doc(alias = "OSTaskCreate")]
    pub fn spawn<F, R>(
        &'static self,
        name: &'static str,
        priority: u8,
        entry: F,
    ) -> Result<TaskHandle>
    where
        F: FnOnce() -> R + Send + 'static,
    {
        const {
            let entry_words = (size_of::<F>() + align_of::<F>()).div_ceil(4);
            assert!(STACK_WORDS >= MIN_STACK_WORDS + entry_words, "the stack is too small");
        }
        if port::in_isr() {
            return Err(Error::InIsr);
        }
        check_priority(priority)?;
        kernel::reserve(&self.tcb)?;

        // SAFETY: the line above has reserved the memory for this call, and the assertion makes
        // sure that everything fits.
        unsafe {
            let end = self.stack.prepare(&self.tcb);
            let align = align_of::<F>().max(8);
            let entry_ptr = end
                .wrapping_byte_sub(size_of::<F>())
                .map_addr(|address| address & !(align - 1))
                .cast::<F>();
            debug_assert!(entry_ptr.is_aligned());
            entry_ptr.write(entry);
            port::init_context(&self.tcb, entry_ptr.cast(), run::<F, R>, entry_ptr.cast());
        }
        critical::with(|cs| kernel::activate(cs, &self.tcb, name, priority));
        Ok(TaskHandle(&self.tcb))
    }
}

impl<const STACK_WORDS: usize> fmt::Debug for Task<STACK_WORDS> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Task").field("stack_words", &STACK_WORDS).finish_non_exhaustive()
    }
}

fn check_priority(priority: u8) -> Result<()> {
    if usize::from(priority) < PRIORITY_LEVELS { Ok(()) } else { Err(Error::InvalidPriority) }
}

/// Where every task starts.
///
/// # Safety
/// `entry` must point to an `F`, which is moved out of there.
unsafe extern "C-unwind" fn run<F: FnOnce() -> R, R>(entry: *mut ()) -> ! {
    // SAFETY: guaranteed by the caller.
    let entry = unsafe { entry.cast::<F>().read() };
    drop(entry());
    kernel::exit()
}

/// Refers to a task that has been spawned.
///
/// The handle does not keep the task alive. When the task has ended, most operations fail with
/// [`Error::NotActive`]; when it has been spawned again, the handle refers to the new one.
#[derive(Clone, Copy)]
pub struct TaskHandle(pub(crate) TaskRef);

impl TaskHandle {
    /// Returns `None` for the idle task, which must not be tampered with. Before the kernel is
    /// started, that is what `main` counts as.
    pub(crate) fn new(task: TaskRef) -> Option<Self> {
        if ptr::eq(task, &kernel::IDLE) { None } else { Some(TaskHandle(task)) }
    }

    /// Returns the name given to [`Task::spawn`].
    pub fn name(&self) -> &'static str {
        critical::with(|cs| self.0.name.get(cs)).unwrap_or_default()
    }

    /// Returns the priority at which the task runs at the moment. It is more urgent than the one
    /// that the task was given while it owns a mutex that a more urgent task waits for.
    pub fn priority(&self) -> u8 {
        critical::with(|cs| self.0.priority.get(cs))
    }

    /// Changes the priority given to [`Task::spawn`], and returns the previous one.
    ///
    /// If this makes another task the most urgent one that is ready, that one runs immediately. What
    /// the task has inherited through a mutex is not affected.
    #[doc(alias = "OSTaskChangePrio")]
    pub fn set_priority(&self, priority: u8) -> Result<u8> {
        check_priority(priority)?;
        kernel::set_priority(self.0, priority)
    }

    /// Returns what the task is doing.
    pub fn state(&self) -> TaskState {
        critical::with(|cs| match self.0.state.get(cs) {
            State::Vacant | State::Dormant => TaskState::Dormant,
            _ if self.0.suspended.get(cs) > 0 => TaskState::Suspended,
            State::Ready => TaskState::Ready,
            State::Sleeping => TaskState::Delayed,
            _ => TaskState::Waiting,
        })
    }

    /// Ends the task's [`wait_signal`], or lets the next one succeed.
    ///
    /// Every task has a semaphore of its own, which this increments. If only a single task is to
    /// wait for something, this saves a [`Semaphore`](crate::sync::Semaphore), and time.
    #[doc(alias = "OSTaskSemPost")]
    pub fn signal(&self) -> Result<()> {
        kernel::signal(self.0)
    }

    /// Keeps the task from running until it is [resumed](Self::resume) as many times as it was
    /// suspended. If it is waiting for something, it continues to do so in the meantime.
    ///
    /// A task can suspend itself, except when it is not allowed to wait.
    #[doc(alias = "OSTaskSuspend")]
    pub fn suspend(&self) -> Result<()> {
        kernel::suspend(self.0)
    }

    /// Reverts one call of [`suspend`](Self::suspend).
    #[doc(alias = "OSTaskResume")]
    pub fn resume(&self) -> Result<()> {
        kernel::resume(self.0)
    }

    /// Makes a task that is in [`delay`](crate::time::delay) return from it immediately, as if the
    /// time was over.
    #[doc(alias = "OSTimeDlyResume")]
    pub fn cancel_delay(&self) -> Result<()> {
        kernel::cancel_delay(self.0)
    }

    /// Makes the call in which the task is waiting fail with [`Error::Cancelled`], no matter what it
    /// is waiting for. If it is not waiting, this happens to the next call that would have to.
    ///
    /// This is how to ask a task to end, if it returns when a call fails:
    ///
    /// ```no_run
    /// use ucosiii::{sync::Queue, task::Task};
    ///
    /// static ECHO: Task<256> = Task::new();
    /// static KEYS: Queue<u8, 16> = Queue::new();
    ///
    /// fn echo() -> ucosiii::Result<()> {
    ///     loop {
    ///         let key = KEYS.recv()?;
    ///         // process it
    ///     }
    /// }
    ///
    /// let task = ECHO.spawn("echo", 5, echo).unwrap();
    /// task.cancel_wait().unwrap();
    /// ```
    ///
    /// The task still gets what is available without waiting: in this example, it processes the keys
    /// that are in the queue already.
    #[doc(alias = "OSSemPendAbort")]
    #[doc(alias = "OSMutexPendAbort")]
    #[doc(alias = "OSQPendAbort")]
    #[doc(alias = "OSFlagPendAbort")]
    pub fn cancel_wait(&self) -> Result<()> {
        kernel::cancel_wait(self.0)
    }

    /// Stops the task for good. If it is the calling task, this does not return.
    ///
    /// Prefer to let tasks end by returning, see [`cancel_wait`](Self::cancel_wait). Stopping one
    /// from the outside does not drop the values on its stack, and for that reason it cannot be
    /// spawned again. A task that owns a mutex cannot be deleted, because it may have been
    /// interrupted while modifying the data.
    #[doc(alias = "OSTaskDel")]
    pub fn delete(&self) -> Result<()> {
        kernel::delete(self.0)
    }

    /// Sets how many ticks the task runs before others of the same priority get their turn, 0
    /// meaning that it is not limited. The default is [`TIME_SLICE`](crate::config::TIME_SLICE).
    #[doc(alias = "OSTaskTimeQuantaSet")]
    pub fn set_time_slice(&self, ticks: u16) {
        kernel::set_time_slice(self.0, ticks);
    }

    /// Returns how many words of the stack the task has never used. This is not exact, but close
    /// enough to choose a suitable size.
    #[doc(alias = "OSTaskStkChk")]
    pub fn stack_unused(&self) -> usize {
        let base = self.0.stack_limit.load(Relaxed).wrapping_sub(port::RESERVED_WORDS);
        let mut unused = 0;
        // SAFETY: a handle implies that the stack was prepared. The initial context at its end
        // is not painted, so this stays in bounds. The task may be using the memory, hence the
        // volatile reads.
        while unsafe { ptr::read_volatile(base.wrapping_add(unused)) } == STACK_PAINT {
            unused += 1;
        }
        unused
    }
}

impl PartialEq for TaskHandle {
    fn eq(&self, other: &Self) -> bool {
        ptr::eq(self.0, other.0)
    }
}

impl Eq for TaskHandle {}

impl fmt::Debug for TaskHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("TaskHandle").field(&self.name()).finish()
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for TaskHandle {
    fn format(&self, f: defmt::Formatter<'_>) {
        defmt::write!(f, "TaskHandle({})", self.name());
    }
}

/// What a task is doing, see [`TaskHandle::state`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[non_exhaustive]
pub enum TaskState {
    /// It has finished or was deleted.
    Dormant,
    /// It is running, or will as soon as no more urgent task does.
    Ready,
    /// It is in a [`delay`](crate::time::delay).
    Delayed,
    /// It is waiting for a kernel object, a signal or a future.
    Waiting,
    /// It is suspended, whatever else it is doing.
    Suspended,
}

/// Returns the calling task, or the interrupted one in an interrupt handler. There is none before
/// the kernel is started and while it is idle.
pub fn current() -> Option<TaskHandle> {
    TaskHandle::new(critical::with(kernel::current))
}

/// Lets the other ready tasks of the same priority run before the calling task continues.
#[doc(alias = "OSSchedRoundRobinYield")]
pub fn yield_now() -> Result<()> {
    kernel::yield_now()
}

/// Waits until somebody [signals](TaskHandle::signal) the calling task.
///
/// Signals are counted, so each of them ends one wait, no matter when it happens.
///
/// ```no_run
/// use ucosiii::task::{self, Task};
///
/// static RECEIVER: Task<256> = Task::new();
///
/// fn receiver() -> ucosiii::Result<()> {
///     loop {
///         task::wait_signal()?;
///         // read what has been received
///     }
/// }
///
/// let task = RECEIVER.spawn("receiver", 5, receiver).unwrap();
/// // Usually in an interrupt handler:
/// task.signal().unwrap();
/// ```
#[doc(alias = "OSTaskSemPend")]
pub fn wait_signal() -> Result<()> {
    kernel::wait_signal(None)
}

/// Like [`wait_signal`], but waits for at most `ticks`. With 0, this is [`try_wait_signal`].
pub fn wait_signal_timeout(ticks: Ticks) -> Result<()> {
    kernel::wait_signal(Some(ticks))
}

/// Like [`wait_signal`], but returns [`Error::WouldBlock`] if there has not been any signal.
#[doc(alias = "OSTaskSemSet")]
pub fn try_wait_signal() -> Result<()> {
    kernel::wait_signal(Some(0))
}

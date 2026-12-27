//! Simulation of the kernel in an ordinary process, for tests on the development machine.
//!
//! Available on every target with an operating system. Each task is a thread, but only the one
//! that the kernel has scheduled ever runs; the others wait for it to pass the baton. Time is
//! simulated as well: a tick happens when all tasks are waiting, or when a task calls [`tick`] to
//! stand for a period of computation. The outcome of a test therefore never depends on the
//! speed or load of the machine.
//!
//! Interrupts occur where the test says so, see [`interrupt`] and [`on_unmask`].
//!
//! ```
//! use ucosiii::{sim, sync::Semaphore, time};
//!
//! static NEVER: Semaphore = Semaphore::new(0);
//!
//! sim::run(10, || {
//!     assert_eq!(NEVER.wait_timeout(500), Err(ucosiii::Error::Timeout));
//!     assert_eq!(time::now(), 500);
//! });
//! ```

#![allow(unsafe_code)]

use std::{
    any::Any,
    boxed::Box,
    cell::Cell,
    mem,
    panic::{self, AssertUnwindSafe},
    ptr,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    vec::Vec,
};

use super::Entry;
use crate::{
    critical::{self, Cs},
    kernel::{self, IDLE, SWITCH},
    task::{Task, TaskHandle},
    tcb::TaskRef,
    time::{self, Ticks},
    timer,
};

// ---- The simulated processor. Only the thread that has the baton accesses it. ----

/// PRIMASK.
static MASKED: AtomicBool = AtomicBool::new(false);
/// Whether an interrupt handler is active.
static IN_ISR: AtomicBool = AtomicBool::new(false);
/// Whether PendSV is pending.
static SWITCH_PENDING: AtomicBool = AtomicBool::new(false);

/// Set at the end of the simulation. From then on there are no more context switches.
static OVER: AtomicBool = AtomicBool::new(false);

type Hook = Box<dyn FnMut() + Send>;
static ON_UNMASK: Mutex<Option<Hook>> = Mutex::new(None);

#[derive(Clone, Copy)]
pub(crate) struct Mask(bool);

impl Mask {
    pub fn is_masked(self) -> bool {
        self.0
    }
}

std::thread_local! {
    /// Whether this thread takes part in the simulation, i.e. only runs when it has the baton.
    static PARTICIPANT: Cell<bool> = const { Cell::new(false) };
}

fn assert_participant() {
    assert!(PARTICIPANT.get(), "the kernel can only be used by the tasks of a simulation");
}

pub(crate) fn mask() -> Mask {
    assert_participant();
    Mask(MASKED.swap(true, Relaxed))
}

pub(crate) unsafe fn unmask(outer: Mask) {
    MASKED.store(outer.0, Relaxed);
    if outer.0 || in_isr() || OVER.load(Relaxed) {
        return;
    }
    let hook = lock(&ON_UNMASK).take();
    if let Some(mut hook) = hook {
        IN_ISR.store(true, Relaxed);
        hook();
        IN_ISR.store(false, Relaxed);
        *lock(&ON_UNMASK) = Some(hook);
    }
    switch_if_pending();
}

pub(crate) fn in_isr() -> bool {
    IN_ISR.load(Relaxed)
}

pub(crate) fn pend_switch() {
    SWITCH_PENDING.store(true, Relaxed);
}

/// Pending switches take place in [`unmask`] already.
pub(crate) fn barrier() {}

/// Being busy takes no time in the simulation.
#[cfg(feature = "embedded-hal")]
pub(crate) fn busy_wait(_count: u32, _per_second: u32) -> bool {
    true
}

/// Nothing is saved on the simulated stack.
pub(crate) const RESERVED_WORDS: usize = 0;

/// Starts the thread for a task. What serves as its stack pointer is the address of its baton.
pub(crate) unsafe fn init_context(task: TaskRef, end: *mut u32, entry: Entry, arg: *mut ()) {
    struct Start(Entry, *mut ());
    // SAFETY: the closure that `arg` points to is `Send`, and nobody else uses the pointer.
    unsafe impl Send for Start {}

    // `TaskHandle::stack_unused` relies on finding something that is not paint.
    // SAFETY: the caller provides a valid stack.
    unsafe { end.wrapping_sub(1).write(0) };

    let baton = Arc::new(Baton::default());
    let start = Start(entry, arg);
    let thread = thread::spawn({
        let baton = baton.clone();
        move || {
            PARTICIPANT.set(true);
            let Err(payload) = panic::catch_unwind(AssertUnwindSafe(|| {
                baton.wait();
                let Start(entry, arg) = { start };
                // SAFETY: the kernel has scheduled the task for the first time.
                unsafe { entry(arg) }
            }));
            if !payload.is::<Stopped>() {
                finish(Some(payload));
            }
        }
    });
    task.sp.store(Arc::as_ptr(&baton).cast_mut().cast(), Relaxed);
    lock(&THREADS).push(Thread { task, baton, thread });
}

/// What PendSV does on a real processor.
fn switch_if_pending() {
    while !OVER.load(Relaxed) && SWITCH_PENDING.swap(false, Relaxed) {
        // SAFETY: this thread has the baton, and there are no interrupts here.
        let cs = unsafe { Cs::new() };
        let from = SWITCH.current.get(cs);
        let to = SWITCH.next.get(cs);
        if ptr::eq(from, to) {
            continue;
        }
        SWITCH.current.set(cs, to);
        let ended = !from.state.get(cs).is_active() && !ptr::eq(from, &IDLE);
        // The storage of a task that has ended may be reused once another one runs.
        let baton = (!ended).then(|| baton_of(from));
        baton_of(to).pass();
        match baton {
            Some(baton) => baton.wait(),
            None => panic::resume_unwind(Box::new(Stopped)),
        }
    }
}

// ---- Threads ----

/// Unwinding with this payload ends a thread without failing the test.
struct Stopped;

/// Whoever is waiting for a baton gets to run when it is passed.
#[derive(Default)]
struct Baton {
    passed: Mutex<bool>,
    changed: Condvar,
}

struct Thread {
    task: TaskRef,
    baton: Arc<Baton>,
    thread: JoinHandle<()>,
}

/// All that were started in this simulation, whether they have ended or not.
static THREADS: Mutex<Vec<Thread>> = Mutex::new(Vec::new());
/// Belongs to the thread that called [`run`], which acts as the idle task.
static IDLE_BATON: Baton = Baton { passed: Mutex::new(false), changed: Condvar::new() };

impl Baton {
    fn pass(&self) {
        *lock(&self.passed) = true;
        self.changed.notify_one();
    }

    fn wait(&self) {
        let passed = lock(&self.passed);
        let mut passed = self
            .changed
            .wait_while(passed, |passed| !*passed)
            .unwrap_or_else(PoisonError::into_inner);
        *passed = false;
        drop(passed);
        if OVER.load(Relaxed) && !ptr::eq(self, &IDLE_BATON) {
            panic::resume_unwind(Box::new(Stopped));
        }
    }
}

fn baton_of(task: TaskRef) -> &'static Baton {
    if ptr::eq(task, &IDLE) {
        return &IDLE_BATON;
    }
    // SAFETY: set by `init_context`. `THREADS` keeps the baton alive until the thread has ended.
    unsafe { &*task.sp.load(Relaxed).cast::<Baton>() }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- Running a simulation ----

type Panic = Box<dyn Any + Send>;

/// The panic that ended the simulation.
static PANIC: Mutex<Option<Panic>> = Mutex::new(None);

/// Ends the simulation. The calling thread must not access the kernel any more.
fn finish(panic: Option<Panic>) {
    if !OVER.swap(true, Relaxed) {
        *lock(&PANIC) = panic;
        IDLE_BATON.pass();
    }
}

/// Starts a fresh kernel, runs `main` as a task of the given priority, and stops all tasks when
/// it returns. Panics if a task panics, or if all of them wait for something that cannot happen.
///
/// There is one kernel per process, so simulations started by different threads run one after
/// the other. A simulation cannot start another one.
pub fn run(priority: u8, main: impl FnOnce() + Send + 'static) {
    run_from(0, priority, main);
}

/// Like [`run`], but starts with the given value of the tick counter.
pub fn run_from(first_tick: Ticks, priority: u8, main: impl FnOnce() + Send + 'static) {
    /// More than any test needs. Reaching it means that `main` waits for something in vain.
    const MAX_IDLE_TICKS: u32 = 20_000_000;
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    static MAIN: Task<1024> = Task::new();

    assert!(!PARTICIPANT.get(), "a simulation cannot start another one");
    let _guard = lock(&ONE_AT_A_TIME);
    PARTICIPANT.set(true);
    for flag in [&MASKED, &IN_ISR, &SWITCH_PENDING, &OVER] {
        flag.store(false, Relaxed);
    }
    critical::with(|cs| {
        kernel::reset(cs, first_tick);
        timer::reset(cs);
    });

    let main = move || {
        main();
        finish(None);
        panic::resume_unwind(Box::new(Stopped))
    };
    let main: Box<dyn FnOnce() + Send> = Box::new(main);
    MAIN.spawn("main", priority, main).unwrap();
    critical::with(kernel::start);

    // This thread is now the idle task: it continues here whenever all tasks are waiting.
    let mut idle_ticks = 0;
    while !OVER.load(Relaxed) {
        let deadlocked = kernel::until_next_timeout().is_none() && lock(&ON_UNMASK).is_none();
        if deadlocked || idle_ticks == MAX_IDLE_TICKS {
            finish(Some(Box::new("all tasks are waiting, and nothing will wake them")));
        } else {
            idle_ticks += 1;
            tick();
        }
    }

    // Clean up, so that all objects can be used by another simulation. Threads end one by one
    // because that drops what is on their stacks, such as mutex guards, which involves the kernel.
    // No task may be waiting any more by then, or it would become the next owner of the mutex.
    *lock(&ON_UNMASK) = None;
    let threads = mem::take(&mut *lock(&THREADS));
    critical::with(|cs| threads.iter().for_each(|t| kernel::evict(cs, t.task)));
    for Thread { task, baton, thread } in threads {
        baton.pass();
        let _ = thread.join();
        critical::with(|cs| kernel::release(cs, task));
    }
    // Not passed to anybody if this thread itself has found the deadlock.
    *lock(&IDLE_BATON.passed) = false;
    PARTICIPANT.set(false);
    let panic = lock(&PANIC).take();
    if let Some(payload) = panic {
        panic::resume_unwind(payload);
    }
}

/// Runs `handler` as an interrupt handler that interrupts the calling task.
///
/// Must not be called while interrupts are masked.
pub fn interrupt(handler: impl FnOnce()) {
    assert_participant();
    assert!(!MASKED.load(Relaxed), "interrupts are masked");
    let nested = IN_ISR.swap(true, Relaxed);
    handler();
    IN_ISR.store(nested, Relaxed);
    if !nested {
        switch_if_pending();
    }
}

/// Lets one tick pass, as if the calling task had been busy.
pub fn tick() {
    interrupt(time::tick);
}

/// Calls `handler` as an interrupt handler every time that the kernel unmasks interrupts, until
/// the simulation ends.
///
/// Since the kernel only accesses its data with interrupts masked, these are all the points at
/// which an interrupt can make a difference to it.
pub fn on_unmask(handler: impl FnMut() + Send + 'static) {
    *lock(&ON_UNMASK) = Some(Box::new(handler));
}

/// Calls `f` with interrupts masked.
pub fn with_interrupts_masked<R>(f: impl FnOnce() -> R) -> R {
    critical::with(|_| f())
}

/// Checks the internal data of the kernel. `tasks` should be all the tasks that have been
/// spawned; mistakes related to others may go unnoticed.
pub fn audit(tasks: &[TaskHandle]) {
    assert_participant();
    let tasks: Vec<TaskRef> = tasks.iter().map(|task| task.0).collect();
    // `on_unmask` handlers call this too, hence no `critical::with`, which would recurse.
    // SAFETY: this thread has the baton, and there are no interrupts here.
    let cs = unsafe { Cs::new() };
    kernel::audit(cs, &tasks);
    timer::audit(cs);
}

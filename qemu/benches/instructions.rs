//! Counts the instructions that typical operations take.

#![no_std]
#![no_main]

use core::hint::black_box;

use cortex_m::{Peripherals, asm, peripheral::SCB};
use cortex_m_rt::entry;
use cortex_m_semihosting::hprintln;
use portable_atomic::{AtomicU32, Ordering::Relaxed};
use qemu_tests::{CORE_CLOCK_HZ, INSTRUCTIONS_PER_SECOND, Irq, TIMER_CLOCK_HZ, succeed, timer};
use ucosiii::{
    pool::Pool,
    sync::{EventFlags, Mutex, Queue, Semaphore, Until},
    task::{self, Task, TaskHandle},
    time::delay,
    timer::{self as kernel_timer, Timer},
};

/// How often every operation is repeated, as the timers of most boards count slower than the
/// processor.
const ROUNDS: u32 = 1000;

static BENCH: Task<512> = Task::new();
static URGENT: Task<256> = Task::new();
static SIGNALLED: Task<256> = Task::new();
static SLEEPERS: [Task<256>; 2] = [const { Task::new() }; 2];
static TIMER_TASK: Task<256> = Task::new();

static FREE: Semaphore = Semaphore::new(0);
static MUTEX: Mutex<()> = Mutex::new(());
static QUEUE: Queue<u32, 4> = Queue::new();
static FLAGS: EventFlags = EventFlags::new(0);
static POOL: Pool<[u32; 16], 4> = Pool::new([[0; 16]; 4]);
static TIMER: Timer = Timer::new(|| {});
static WAKE: Semaphore = Semaphore::new(0);

/// When an urgent task has started running.
static WOKEN: AtomicU32 = AtomicU32::new(0);

/// Prints how many instructions it takes on average until the time that `f` returns.
fn measure(name: &str, f: impl FnMut() -> u32) {
    let instructions = total(f).saturating_sub(total(timer::now));
    hprintln!("{:<42}{:>5}", name, (instructions + ROUNDS / 2) / ROUNDS);
}

#[inline(never)]
fn total(mut f: impl FnMut() -> u32) -> u32 {
    let mut sum = 0;
    for i in 0..ROUNDS {
        // Another phase of the timer every time, so that the average becomes exact.
        asm::delay(i % 61);
        let start = timer::now();
        sum += f().wrapping_sub(start);
    }
    (u64::from(sum) * u64::from(INSTRUCTIONS_PER_SECOND) / u64::from(TIMER_CLOCK_HZ)) as u32
}

fn bench(signalled: TaskHandle) {
    delay(2).unwrap();
    measure("semaphore signal + wait", || {
        let _ = FREE.signal();
        let _ = FREE.wait();
        timer::now()
    });
    measure("task signal + wait", || {
        let _ = task::current().map(|task| task.signal());
        let _ = task::wait_signal();
        timer::now()
    });
    measure("mutex lock + unlock", || {
        drop(black_box(MUTEX.lock()));
        timer::now()
    });
    measure("queue send + receive", || {
        let _ = QUEUE.try_send(1);
        let _ = black_box(QUEUE.try_recv());
        timer::now()
    });
    measure("flags set + wait", || {
        FLAGS.set(1);
        let _ = black_box(FLAGS.wait(Until::any(1).consume()));
        timer::now()
    });
    measure("pool get + return", || {
        drop(black_box(POOL.get()));
        timer::now()
    });
    measure("timer start + stop", || {
        TIMER.start_once(100);
        black_box(TIMER.stop());
        timer::now()
    });
    measure("signal until a more urgent task runs", || {
        let _ = WAKE.signal();
        WOKEN.load(Relaxed)
    });
    measure("signal, switch there and back", || {
        let _ = WAKE.signal();
        timer::now()
    });
    measure("task signal, switch there and back", || {
        let _ = signalled.signal();
        timer::now()
    });
    Irq::A.enable(0x80, || {
        let _ = WAKE.signal();
    });
    measure("interrupt until the task it wakes runs", || {
        Irq::A.trigger();
        WOKEN.load(Relaxed)
    });
    measure("tick without anything to do", || {
        SCB::set_pendst();
        asm::dsb();
        asm::isb();
        timer::now()
    });
    succeed()
}

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();
    timer::start();
    URGENT
        .spawn("urgent", 5, || {
            loop {
                let _ = WAKE.wait();
                WOKEN.store(timer::now(), Relaxed);
            }
        })
        .unwrap();
    let signalled = SIGNALLED
        .spawn("signalled", 5, || {
            loop {
                let _ = task::wait_signal();
                WOKEN.store(timer::now(), Relaxed);
            }
        })
        .unwrap();
    BENCH.spawn("bench", 10, move || bench(signalled)).unwrap();
    for task in &SLEEPERS {
        task.spawn("sleeper", 11, || delay(1_000_000)).unwrap();
    }
    TIMER_TASK.spawn("timers", 4, kernel_timer::run).unwrap();
    ucosiii::start(peripherals.SYST, CORE_CLOCK_HZ)
}

//! Shows how many words of stack a task needs that does nothing but call the kernel.

#![no_std]
#![no_main]

use cortex_m::Peripherals;
use cortex_m_rt::entry;
use cortex_m_semihosting::hprintln;
use qemu_tests::{CORE_CLOCK_HZ, succeed};
use ucosiii::{
    pool::Pool,
    sync::{EventFlags, Mutex, Queue, Semaphore, Until},
    task::{self, Task},
    time::delay,
    timer::{self, Timer},
};

const WORDS: usize = 512;

static BENCH: Task<1024> = Task::new();
static NEVER: Semaphore = Semaphore::new(0);
static MUTEX: Mutex<u32> = Mutex::new(0);
static EMPTY: Queue<u32, 1> = Queue::new();
static FLAGS: EventFlags = EventFlags::new(0);
static POOL: Pool<u32, 1> = Pool::new([0]);
static TIMER: Timer = Timer::new(|| {});

fn measure<R: 'static>(name: &'static str, entry: fn() -> R) {
    static TASK: Task<WORDS> = Task::new();
    let task = TASK.spawn(name, 5, entry).unwrap();
    // The task has finished when this returns.
    delay(3).unwrap();
    hprintln!("{:<42}{:>5}", name, WORDS - task.stack_unused());
}

fn bench() {
    measure("nothing", || {});
    measure("delay", || delay(1));
    measure("task::wait_signal_timeout", || task::wait_signal_timeout(1));
    measure("semaphore wait_timeout", || NEVER.wait_timeout(1));
    measure("mutex lock + unlock", || MUTEX.lock().map(drop));
    measure("queue recv_timeout", || EMPTY.recv_timeout(1));
    measure("flags wait_timeout", || FLAGS.wait_timeout(Until::any(1), 1));
    let _taken = POOL.get();
    measure("pool get_timeout", || POOL.get_timeout(1).map(drop));
    TIMER.start_periodic(1, 1);
    // Does not finish, so this has to be the last one.
    measure("timer::run", timer::run);
    succeed()
}

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();
    BENCH.spawn("bench", 10, bench).unwrap();
    ucosiii::start(peripherals.SYST, CORE_CLOCK_HZ)
}

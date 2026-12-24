//! Shows how many words of stack a task needs that does nothing but call the kernel.

#![no_std]
#![no_main]

use cortex_m::Peripherals;
use cortex_m_rt::entry;
use cortex_m_semihosting::hprintln;
use qemu_tests::succeed;
use ucosiii::{
    sync::{Mutex, Semaphore},
    task::Task,
    time::delay,
};

const WORDS: usize = 512;

static BENCH: Task<1024> = Task::new();
static NEVER: Semaphore = Semaphore::new(0);
static MUTEX: Mutex<u32> = Mutex::new(0);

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
    measure("semaphore wait_timeout", || NEVER.wait_timeout(1));
    measure("mutex lock + unlock", || MUTEX.lock().map(drop));
    succeed()
}

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();
    BENCH.spawn("bench", 10, bench).unwrap();
    ucosiii::start(peripherals.SYST, 1_000_000)
}

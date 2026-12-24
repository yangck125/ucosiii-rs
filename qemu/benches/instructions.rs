//! Counts the instructions that typical operations take.

#![no_std]
#![no_main]

use core::{
    hint::black_box,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

use cortex_m::{Peripherals, asm, peripheral::SCB};
use cortex_m_rt::entry;
use cortex_m_semihosting::hprintln;
use qemu_tests::{Irq, succeed};
use ucosiii::{
    sync::{Mutex, Semaphore},
    task::Task,
    time::delay,
};

static BENCH: Task<512> = Task::new();
static URGENT: Task<256> = Task::new();
static SLEEPERS: [Task<256>; 2] = [const { Task::new() }; 2];

static FREE: Semaphore = Semaphore::new(0);
static MUTEX: Mutex<()> = Mutex::new(());
static WAKE: Semaphore = Semaphore::new(0);
/// Registers of TIM2, a timer that counts nanoseconds, i.e. instructions.
const TIM2_CONTROL: *mut u32 = 0x4000_0000 as _;
const TIM2_COUNTER: *const u32 = 0x4000_0024 as _;
const TIM2_LIMIT: *mut u32 = 0x4000_002C as _;

#[inline(always)]
fn instructions() -> u32 {
    // SAFETY: the register can always be read.
    unsafe { TIM2_COUNTER.read_volatile() }
}

/// When the urgent task has started running.
static WOKEN: AtomicU32 = AtomicU32::new(0);

/// Returns the time that `f` says it took, or the shortest one if it varies.
fn measure(name: &str, mut f: impl FnMut(u32) -> u32) {
    let mut best = u32::MAX;
    for _ in 0..50 {
        let start = instructions();
        best = best.min(f(start).wrapping_sub(start));
    }
    let start = instructions();
    let overhead = instructions() - start;
    hprintln!("{:<42}{:>5}", name, best - overhead);
}

fn bench() {
    delay(2).unwrap();
    measure("semaphore signal + wait", |_| {
        let _ = FREE.signal();
        let _ = FREE.wait();
        instructions()
    });
    measure("mutex lock + unlock", |_| {
        drop(black_box(MUTEX.lock()));
        instructions()
    });
    measure("signal until a more urgent task runs", |_| {
        let _ = WAKE.signal();
        WOKEN.load(Relaxed)
    });
    measure("signal, switch there and back", |_| {
        let _ = WAKE.signal();
        instructions()
    });
    Irq::A.enable(0x80, || {
        let _ = WAKE.signal();
    });
    measure("interrupt until the task it wakes runs", |_| {
        Irq::A.trigger();
        WOKEN.load(Relaxed)
    });
    measure("tick without anything to do", |_| {
        SCB::set_pendst();
        asm::dsb();
        asm::isb();
        instructions()
    });
    succeed()
}

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();
    // SAFETY: nothing else uses the timer.
    unsafe {
        TIM2_LIMIT.write_volatile(u32::MAX);
        TIM2_CONTROL.write_volatile(1);
    }
    BENCH.spawn("bench", 10, bench).unwrap();
    URGENT
        .spawn("urgent", 5, || {
            loop {
                let _ = WAKE.wait();
                WOKEN.store(instructions(), Relaxed);
            }
        })
        .unwrap();
    for task in &SLEEPERS {
        task.spawn("sleeper", 11, || delay(1_000_000)).unwrap();
    }
    ucosiii::start(peripherals.SYST, 16_000_000)
}

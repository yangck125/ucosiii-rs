//! `UCOSIII_IRQ_CEILING`: interrupts above it preempt the kernel, but must not call it.

#![no_std]
#![no_main]

use cortex_m::Peripherals;
#[cfg(mainline)]
use cortex_m::register::basepri;
use cortex_m_rt::entry;
use cortex_m_semihosting::hprintln;
use portable_atomic::{AtomicU32, Ordering::Relaxed};
use qemu_tests::{CORE_CLOCK_HZ, Irq, duration, expect_panic, succeed, timer};
use ucosiii::{
    config::{IRQ_CEILING, TICK_HZ},
    sync::Semaphore,
    task::Task,
    time::now,
};

/// Time between ticks, in processor cycles.
const TICK_CYCLES: u32 = duration(6000, CORE_CLOCK_HZ);

static MAIN: Task<512> = Task::new();
static SEMAPHORE: Semaphore = Semaphore::new(0);

/// How often an interrupt has occurred within a critical section of the kernel.
static KERNEL_PREEMPTED: AtomicU32 = AtomicU32::new(0);

fn run_test(ceiling: u8) {
    /// Less than the time between ticks, and not a divisor of it.
    const PERIOD: u32 = 920;

    timer::start();
    Irq::Timer.enable(0, || {
        // Processors that do not have this register do not support the setting.
        #[cfg(mainline)]
        if basepri::read() != 0 {
            KERNEL_PREEMPTED.fetch_add(1, Relaxed);
        }
        timer::interrupt_after(PERIOD);
    });
    timer::interrupt_after(PERIOD);
    while now() < 500 {
        SEMAPHORE.signal().unwrap();
        SEMAPHORE.wait().unwrap();
    }
    Irq::Timer.disable();
    let preempted = KERNEL_PREEMPTED.load(Relaxed);
    assert!(preempted > 100, "{preempted}");

    // An interrupt at the ceiling may call the kernel, one above may not.
    Irq::A.enable(ceiling, || SEMAPHORE.signal().unwrap());
    Irq::A.trigger();
    assert_eq!(SEMAPHORE.count(), 1);
    expect_panic("kernel call from an interrupt above UCOSIII_IRQ_CEILING");
    Irq::A.enable(ceiling - 0x10, || SEMAPHORE.signal().unwrap());
    Irq::A.trigger();
    unreachable!();
}

#[entry]
fn main() -> ! {
    let Some(ceiling) = IRQ_CEILING else {
        hprintln!("skipped, as UCOSIII_IRQ_CEILING is not set");
        succeed()
    };
    let peripherals = Peripherals::take().unwrap();
    MAIN.spawn("main", 10, move || run_test(ceiling.get())).unwrap();
    ucosiii::start(peripherals.SYST, TICK_CYCLES * TICK_HZ)
}

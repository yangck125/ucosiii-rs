//! `UCOSIII_IRQ_CEILING`: interrupts above it preempt the kernel, but must not call it.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use cortex_m::{Peripherals, register::basepri};
use cortex_m_rt::entry;
use cortex_m_semihosting::hprintln;
use qemu_tests::{Irq, expect_panic, succeed, timer};
use ucosiii::{config::IRQ_CEILING, sync::Semaphore, task::Task, time::now};

static MAIN: Task<512> = Task::new();
static SEMAPHORE: Semaphore = Semaphore::new(0);

/// How often an interrupt has occurred within a critical section of the kernel.
static KERNEL_PREEMPTED: AtomicU32 = AtomicU32::new(0);

fn run_test(ceiling: u8) {
    Irq::Timer.enable(0, || {
        if basepri::read() != 0 {
            KERNEL_PREEMPTED.fetch_add(1, Relaxed);
        }
        timer::interrupt_after(23);
    });
    timer::interrupt_after(23);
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
    ucosiii::start(peripherals.SYST, 150_000)
}

//! Mistakes that the kernel has to notice, as they would do damage or stop the program without a word.
//! Each of them ends with a panic, from which this goes on with the next one.

#![no_std]
#![no_main]

use cortex_m_rt::entry;
use embedded_hal::delay::DelayNs;
use qemu_tests::{expect_panic, expect_panic_then};
use ucosiii::{task::Task, time::Delay};

static TASK: Task<1024> = Task::new();

/// There is no clock yet with which this could be measured, and nothing else that could run.
#[entry]
fn delay_in_main() -> ! {
    expect_panic_then("no delay possible: the kernel has not been started", start);
    Delay.delay_ms(1);
    unreachable!()
}

fn start() -> ! {
    TASK.spawn("test", 5, delay_in_critical_section).unwrap();
    ucosiii::start_without_tick()
}

/// Without SysTick, there still is no such clock, so the only way to pass the time is to wait.
fn delay_in_critical_section() {
    expect_panic_then("no delay possible: cannot wait with interrupts masked", start_again);
    critical_section::with(|_| Delay.delay_ms(1));
    unreachable!()
}

/// This would destroy the idle task.
fn start_again() -> ! {
    expect_panic("the kernel can only be started once, from main");
    ucosiii::start_without_tick()
}

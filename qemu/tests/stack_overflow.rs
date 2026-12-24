//! A task that overflows its stack is stopped at the next context switch.

#![no_std]
#![no_main]

use core::hint::black_box;

use cortex_m::Peripherals;
use cortex_m_rt::entry;
use qemu_tests::expect_panic;
use ucosiii::{
    task::{self, Task},
    time::delay,
};

#[repr(C)]
struct Memory {
    /// Overwritten when the stack overflows, instead of something important.
    below: [u32; 64],
    task: Task<256>,
}

static MEMORY: Memory = Memory { below: [0; 64], task: Task::new() };

#[inline(never)]
fn recurse(depth: u32) {
    let local = black_box([depth; 4]);
    if depth == 0 {
        delay(1).unwrap();
    } else {
        recurse(depth - 1);
    }
    black_box(local);
}

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();
    black_box(&MEMORY.below);
    MEMORY
        .task
        .spawn("recursive", 5, || {
            for depth in 0.. {
                recurse(depth);
                // Before that, a panic would be a false alarm.
                if task::current().unwrap().stack_unused() < 50 {
                    expect_panic("stack overflow in task 'recursive'");
                }
            }
        })
        .unwrap();
    ucosiii::start(peripherals.SYST, 150_000)
}

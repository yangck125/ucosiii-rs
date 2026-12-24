//! Starting the kernel again would destroy the idle task, so it has to be refused.

#![no_std]
#![no_main]

use cortex_m_rt::entry;
use qemu_tests::expect_panic;
use ucosiii::task::Task;

static TASK: Task<512> = Task::new();

#[entry]
fn main() -> ! {
    TASK.spawn("restarts", 5, || -> () {
        expect_panic("the kernel can only be started once, from main");
        ucosiii::start_without_tick()
    })
    .unwrap();
    ucosiii::start_without_tick()
}

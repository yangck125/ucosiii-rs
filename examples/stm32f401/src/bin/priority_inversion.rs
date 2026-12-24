//! How priority inheritance bounds the time that an urgent task waits for a mutex.
//!
//! While HIGH waits for the mutex that LOW owns, LOW runs at the priority of HIGH. Without that,
//! MEDIUM would keep LOW from running, and thereby HIGH as well, for as long as it likes.

#![no_std]
#![no_main]

use cortex_m::{Peripherals, asm};
use cortex_m_rt::entry;
use defmt::info;
use stm32f401_examples::CORE_CLOCK_HZ;
use ucosiii::{
    sync::Mutex,
    task::{self, Task},
    time::{delay, ms, now},
};

static HIGH: Task<256> = Task::new();
static MEDIUM: Task<256> = Task::new();
static LOW: Task<256> = Task::new();

/// Counts how often it was locked.
static SHARED: Mutex<u32> = Mutex::new(0);

fn high() -> ucosiii::Result<()> {
    delay(ms(50))?;
    loop {
        let start = now();
        let mut count = SHARED.lock()?;
        *count += 1;
        info!("[HIGH] got the mutex after {} ticks, lock #{}", now().wrapping_sub(start), *count);
        drop(count);
        delay(ms(100))?;
    }
}

fn medium() -> ucosiii::Result<()> {
    loop {
        // About 9 of every 10 ms.
        asm::delay(CORE_CLOCK_HZ / 1000 * 9);
        delay(ms(1))?;
    }
}

fn low() -> ucosiii::Result<()> {
    let me = task::current().unwrap();
    loop {
        let mut count = SHARED.lock()?;
        *count += 1;
        info!("[LOW] working with the mutex, lock #{}", *count);
        for _ in 0..20 {
            asm::delay(CORE_CLOCK_HZ / 1000);
        }
        info!("[LOW] done, running at priority {}", me.priority());
        drop(count);
        delay(ms(200))?;
    }
}

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();

    LOW.spawn("low", 15, low).unwrap();
    MEDIUM.spawn("medium", 10, medium).unwrap();
    HIGH.spawn("high", 5, high).unwrap();

    info!("starting");
    ucosiii::start(peripherals.SYST, CORE_CLOCK_HZ)
}

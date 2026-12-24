//! A producer that wakes a consumer through a semaphore.

#![no_std]
#![no_main]

use cortex_m::Peripherals;
use cortex_m_rt::entry;
use defmt::info;
use stm32f401_examples::CORE_CLOCK_HZ;
use ucosiii::{
    sync::Semaphore,
    task::Task,
    time::{delay, ms},
};

static PRODUCER: Task<256> = Task::new();
static CONSUMER: Task<256> = Task::new();

static ITEMS: Semaphore = Semaphore::new(0);

fn producer() -> ucosiii::Result<()> {
    for n in 1u32.. {
        info!("[P] producing #{}", n);
        // The consumer is more urgent, so it runs before this call returns.
        ITEMS.signal()?;
        delay(ms(200))?;
    }
    Ok(())
}

fn consumer() -> ucosiii::Result<()> {
    for n in 1u32.. {
        ITEMS.wait()?;
        info!("[C] consumed #{}", n);
        cortex_m::asm::delay(10_000);
    }
    Ok(())
}

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();

    PRODUCER.spawn("producer", 15, producer).unwrap();
    CONSUMER.spawn("consumer", 10, consumer).unwrap();

    info!("starting");
    ucosiii::start(peripherals.SYST, CORE_CLOCK_HZ)
}

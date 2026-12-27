//! Blinks the LED on a Nucleo-F401RE, with a second task running at the same priority.

#![no_std]
#![no_main]

use cortex_m::Peripherals;
use cortex_m_rt::entry;
use defmt::info;
use stm32_metapac::{
    GPIOA, RCC,
    gpio::vals::{Moder, Ot},
};
use stm32f401_examples::CORE_CLOCK_HZ;
use ucosiii::{
    task::Task,
    time::{delay, delay_until, ms, now, secs},
};

static BLINK: Task<256> = Task::new();
static HEARTBEAT: Task<256> = Task::new();

/// The LED is connected to PA5.
const LED: usize = 5;

fn blink() -> ucosiii::Result<()> {
    RCC.ahb1enr().modify(|w| w.set_gpioaen(true));
    GPIOA.moder().modify(|w| w.set_moder(LED, Moder::OUTPUT));
    GPIOA.otyper().modify(|w| w.set_ot(LED, Ot::PUSH_PULL));
    loop {
        GPIOA.bsrr().write(|w| w.set_bs(LED, true));
        info!("LED on");
        delay(ms(500))?;

        GPIOA.bsrr().write(|w| w.set_br(LED, true));
        info!("LED off");
        delay(ms(500))?;
    }
}

fn heartbeat() -> ucosiii::Result<()> {
    let mut next = now();
    loop {
        info!("still alive");
        // Unlike with `delay`, it does not matter how long this has taken.
        next = next.wrapping_add(secs(1));
        delay_until(next)?;
    }
}

#[entry]
fn main() -> ! {
    let peripherals = Peripherals::take().unwrap();

    BLINK.spawn("blink", 5, blink).unwrap();
    HEARTBEAT.spawn("heartbeat", 5, heartbeat).unwrap();

    info!("starting");
    ucosiii::start(peripherals.SYST, CORE_CLOCK_HZ)
}

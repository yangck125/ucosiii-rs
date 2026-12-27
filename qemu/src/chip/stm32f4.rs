//! The STM32F401 on a Nucleo-F401RE, and the STM32F405 on the Netduino Plus 2 that QEMU emulates.

use core::ptr;

/// The first one runs from its internal oscillator after a reset.
pub const CORE_CLOCK_HZ: u32 = if cfg!(chip = "stm32f401") { 16_000_000 } else { 168_000_000 };
pub const TIMER_CLOCK_HZ: u32 = if cfg!(chip = "stm32f401") { 16_000_000 } else { 1_000_000_000 };

/// EXTI0 to EXTI2, which only occur when triggered by software, and TIM5.
pub const IRQ_NUMBERS: [u16; 4] = [6, 7, 8, 50];

const RCC_APB1ENR: usize = 0x4002_3840;
/// Serves as a clock.
const TIM2: usize = 0x4000_0000;
/// Raises interrupts.
const TIM5: usize = 0x4000_0C00;

const CONTROL: usize = 0x00;
const INTERRUPT_ENABLE: usize = 0x0C;
const STATUS: usize = 0x10;
const COUNTER: usize = 0x24;
const LIMIT: usize = 0x2C;

fn write(address: usize, value: u32) {
    // SAFETY: these registers exist, and none of them affects memory.
    unsafe { ptr::with_exposed_provenance_mut::<u32>(address).write_volatile(value) }
}

fn read(address: usize) -> u32 {
    // SAFETY: as above.
    unsafe { ptr::with_exposed_provenance::<u32>(address).read_volatile() }
}

pub fn start_clock() {
    write(RCC_APB1ENR, read(RCC_APB1ENR) | 1 << 3 | 1);
    // The timers may be used no sooner than two cycles later.
    read(RCC_APB1ENR);
    write(TIM2 + LIMIT, u32::MAX);
    write(TIM2 + CONTROL, 1);
}

pub fn clock() -> u32 {
    read(TIM2 + COUNTER)
}

pub fn interrupt_after(time: u32) {
    /// Stop after having counted to the limit once.
    const ONE_PULSE: u32 = 1 << 3;
    // QEMU (at least 8.2) adds the current time to the time at which the interrupt is due, instead of
    // the remaining time. This cancels it out.
    let start = if cfg!(chip = "stm32f405") { clock() } else { 0 };
    write(TIM5 + CONTROL, 0);
    write(TIM5 + COUNTER, start);
    write(TIM5 + LIMIT, time);
    write(TIM5 + STATUS, 0);
    write(TIM5 + INTERRUPT_ENABLE, 1);
    write(TIM5 + CONTROL, ONE_PULSE | 1);
}
